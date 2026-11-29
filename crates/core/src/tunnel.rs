//! SSH tunnels (CONCEPT 8 and 11, "SSH tunnels"): a profile can name a
//! bastion, and every connection the connection manager opens for it then
//! runs through one SSH session to that host.
//!
//! Cluster nodes, redirect targets and replicas are addresses the server
//! announces, so the tunnel does not forward one fixed port: it forwards
//! any `host:port` on demand, and the name is resolved on the bastion. The
//! mechanism is the client crate's resolver hook. For each connect the
//! tunnel opens a `direct-tcpip` channel to the real address, binds a port
//! on 127.0.0.1 that accepts exactly one connection, and hands that port to
//! the client crate, which connects to it and keeps doing TLS against the
//! real host name. The listener is gone after that one connection, so the
//! forward is not left open to other local processes.
//!
//! The host key is checked against the user's `~/.ssh/known_hosts` (read,
//! never written) and a file of the app's own. An unknown key fails the
//! connect with [`Error::HostKey`], which carries the fingerprint for the
//! user to accept; [`trust_host_key`] then records it in the app's file.
//!
//! The bastion may sit behind others ([`SshConfig::jumps`], OpenSSH's
//! `ProxyJump`): each is logged in to through a channel of the one before,
//! with its own host key check and its own login. A login that needs
//! something that is not stored (a passphrase, a password, the answers of
//! a keyboard-interactive login) asks the tunnel's [`Prompter`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use tokio::net::TcpListener;

use crate::error::{Error, Result};
use crate::prompt::{Field, Prompter, Question};

/// How the tunnel proves who the user is.
#[derive(Clone, PartialEq, Eq)]
pub enum SshAuth {
    /// The keys of the running SSH agent (`SSH_AUTH_SOCK`), one after another.
    Agent,
    /// A private key file. Without a stored passphrase an encrypted key
    /// asks for it. A certificate is presented with the key when one is
    /// named, or when `<path>-cert.pub` exists, as OpenSSH does.
    KeyFile {
        path: PathBuf,
        passphrase: Option<String>,
        certificate: Option<PathBuf>,
    },
    /// A password; `None` asks for it at login.
    Password(Option<String>),
    /// Keyboard-interactive: the server asks, the user answers, for as
    /// many rounds as the server wants (one-time codes, a PAM password).
    Interactive,
    /// What `ssh` does when nothing is said: the agent's keys, then these
    /// identity files, then, with someone to ask, keyboard-interactive and
    /// a password. For hosts that come from `~/.ssh/config` and for jump
    /// hosts, which have no login of their own in a connection.
    Default {
        identities: Vec<PathBuf>,
        certificate: Option<PathBuf>,
    },
}

/// One SSH server to log in to.
#[derive(Clone, PartialEq, Eq)]
pub struct SshHop {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
}

impl SshHop {
    fn at(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
}

/// The bastion of a profile.
#[derive(Clone, PartialEq, Eq)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// The app's own known-hosts file; keys the user accepted are in it.
    pub known_hosts: Option<PathBuf>,
    /// Hosts to go through first, in order, to reach the bastion.
    pub jumps: Vec<SshHop>,
}

impl std::fmt::Debug for SshAuth {
    /// Never prints a password or a passphrase.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SshAuth::Agent => write!(f, "agent"),
            SshAuth::KeyFile { path, passphrase, .. } => {
                write!(
                    f,
                    "key {}{}",
                    path.display(),
                    if passphrase.is_some() { " (passphrase)" } else { "" }
                )
            }
            SshAuth::Password(_) => write!(f, "password"),
            SshAuth::Interactive => write!(f, "keyboard-interactive"),
            SshAuth::Default { identities, .. } => write!(f, "agent, {} key file(s), then asking", identities.len()),
        }
    }
}

impl std::fmt::Debug for SshConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}:{} ({:?})", self.user, self.host, self.port, self.auth)?;
        for hop in &self.jumps {
            write!(f, " via {} ({:?})", hop.at(), hop.auth)?;
        }
        Ok(())
    }
}

impl SshConfig {
    /// `user@host[:port]`, as on a command line.
    pub fn parse(text: &str, auth: SshAuth) -> Result<SshConfig> {
        let bad = || Error::Config(format!("not user@host[:port]: {text:?}"));
        let (user, rest) = text.split_once('@').ok_or_else(bad)?;
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().map_err(|_| bad())?),
            None => (rest, 22),
        };
        if user.is_empty() || host.is_empty() {
            return Err(bad());
        }
        Ok(SshConfig {
            host: host.to_string(),
            port,
            user: user.to_string(),
            auth,
            known_hosts: None,
            jumps: Vec::new(),
        })
    }

    /// Every server to log in to, in order; the bastion is the last.
    fn hops(&self) -> Vec<SshHop> {
        let mut hops = self.jumps.clone();
        hops.push(SshHop {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            auth: self.auth.clone(),
        });
        hops
    }
}

/// A host key the tunnel did not accept, for the user to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    pub host: String,
    pub port: u16,
    /// `SHA256:...`
    pub fingerprint: String,
    /// The key in OpenSSH form, what [`trust_host_key`] takes.
    pub openssh: String,
    /// A different key is on record for this host: refused, not offered.
    pub changed: bool,
}

/// Record a host key the user accepted in the app's known-hosts file.
pub fn trust_host_key(file: &Path, key: &HostKey) -> Result<()> {
    if key.changed {
        return Err(Error::Tunnel(format!(
            "the key of {}:{} differs from the one on record; remove the old entry by hand if the change is expected",
            key.host, key.port
        )));
    }
    let public = keys::PublicKey::from_openssh(&key.openssh).map_err(|e| Error::Tunnel(format!("not a public key: {e}")))?;
    // host keys another local user could add to would defeat the check
    if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        crate::private::create_dir(dir)?;
    }
    crate::private::create_file(file)?;
    keys::known_hosts::learn_known_hosts_path(&key.host, key.port, &public, file)
        .map_err(|e| Error::Tunnel(format!("could not write {}: {e}", file.display())))
}

/// A host whose key the user accepted, as the app's known-hosts file
/// records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedHost {
    pub host: String,
    pub port: u16,
    /// `SHA256:...`, or empty when the line holds no readable key.
    pub fingerprint: String,
}

/// `host` or `[host]:port` at the start of a known-hosts line.
fn known_host_of(line: &str) -> Option<(String, u16, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (name, key) = line.split_once(char::is_whitespace)?;
    let (host, port) = match name.strip_prefix('[').and_then(|n| n.split_once("]:")) {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (name, 22),
    };
    Some((host.to_string(), port, key.trim()))
}

/// The hosts in the app's known-hosts file. A missing file is no hosts.
pub fn trusted_hosts(file: &Path) -> Result<Vec<TrustedHost>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::Io(e)),
    };
    Ok(text
        .lines()
        .filter_map(known_host_of)
        .map(|(host, port, key)| TrustedHost {
            host,
            port,
            fingerprint: keys::PublicKey::from_openssh(key)
                .map(|k| k.fingerprint(HashAlg::Sha256).to_string())
                .unwrap_or_default(),
        })
        .collect())
}

/// Take a host out of the app's known-hosts file, so that its next key is
/// a first contact again. `false`: it was not in the file.
pub fn forget_host_key(file: &Path, host: &str, port: u16) -> Result<bool> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::Io(e)),
    };
    let keep: Vec<&str> = text
        .lines()
        .filter(|line| known_host_of(line).is_none_or(|(h, p, _)| h != host || p != port))
        .collect();
    if keep.len() == text.lines().count() {
        return Ok(false);
    }
    let mut out = keep.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    // written in place: the file keeps the permissions it was created with
    std::fs::write(file, out).map_err(Error::Io)?;
    Ok(true)
}

/// What the SSH client is told about the server it reached.
struct Verifier {
    host: String,
    port: u16,
    known_hosts: Option<PathBuf>,
    /// The key that was not accepted, for the error.
    refused: Arc<Mutex<Option<HostKey>>>,
}

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let key = server_public_key.public_key();
        let mut changed = false;
        // the user's own file first, then the app's; a file that is missing is no match
        let user_file = keys::check_known_hosts(&self.host, self.port, &key);
        let app_file = match &self.known_hosts {
            Some(path) if path.exists() => keys::check_known_hosts_path(&self.host, self.port, &key, path),
            _ => Ok(false),
        };
        for outcome in [user_file, app_file] {
            match outcome {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(keys::Error::KeyChanged { .. }) => changed = true,
                Err(_) => {}
            }
        }
        if let Ok(mut slot) = self.refused.lock() {
            *slot = Some(HostKey {
                host: self.host.clone(),
                port: self.port,
                fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
                openssh: key.to_openssh().unwrap_or_default(),
                changed,
            });
        }
        Ok(false)
    }
}

/// The logins of one tunnel: the jump hosts, then the bastion. A hop lives
/// on a channel of the one before it, so all of them are kept.
struct Chain(Vec<Handle<Verifier>>);

impl Chain {
    fn bastion(&self) -> &Handle<Verifier> {
        self.0.last().expect("a chain has at least the bastion")
    }

    fn is_closed(&self) -> bool {
        self.0.iter().any(Handle::is_closed)
    }
}

type Session = Arc<Chain>;

/// How often a wrong passphrase or password may be typed again.
const TRIES: usize = 3;

/// One SSH session to a bastion, opened on first use and again after it
/// was lost, shared by every connection of a profile.
pub struct Tunnel {
    config: SshConfig,
    session: tokio::sync::Mutex<Option<Session>>,
    forwards: AtomicU64,
    logins: AtomicU64,
    /// Whom to ask for what a login needs and the profile does not hold.
    prompter: Mutex<Option<Arc<dyn Prompter>>>,
    /// What was answered, so a login after a lost session does not ask
    /// again. In memory, for as long as the tunnel lives.
    answers: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tunnel({:?}, {} forwards)", self.config, self.forwards())
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the one-shot listener waits for the client crate to connect.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);

fn tunnel_err(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Tunnel(format!("{what}: {e}"))
}

impl Tunnel {
    /// A tunnel that logs in when the first connection asks for it.
    pub fn new(config: SshConfig) -> Arc<Tunnel> {
        Arc::new(Tunnel {
            config,
            session: tokio::sync::Mutex::new(None),
            forwards: AtomicU64::new(0),
            logins: AtomicU64::new(0),
            prompter: Mutex::new(None),
            answers: Mutex::new(HashMap::new()),
        })
    }

    /// Name whom a login may ask. Without one, a login that needs an
    /// answer fails.
    pub fn set_prompter(&self, prompter: Arc<dyn Prompter>) {
        if let Ok(mut slot) = self.prompter.lock() {
            *slot = Some(prompter);
        }
    }

    /// Ask the user; an error when there is no one to ask or they declined.
    async fn ask(&self, question: Question, at: &str) -> Result<Vec<String>> {
        let prompter = self.prompter.lock().ok().and_then(|p| p.clone());
        let Some(prompter) = prompter else {
            let what = question.fields.first().map_or("an answer", |f| f.label.as_str()).to_lowercase();
            return Err(Error::Tunnel(format!(
                "SSH login as {at}: the {what} is not stored and there is no one to ask"
            )));
        };
        let wanted = question.fields.len();
        match prompter.ask(question).await {
            Some(answers) if answers.len() == wanted => Ok(answers),
            _ => Err(Error::Tunnel(format!("SSH login as {at} was cancelled"))),
        }
    }

    fn remembered(&self, what: &str) -> Option<String> {
        self.answers.lock().ok()?.get(what).cloned()
    }

    fn remember(&self, what: String, answer: &str) {
        if let Ok(mut answers) = self.answers.lock() {
            answers.insert(what, answer.to_string());
        }
    }

    /// A tunnel that is logged in, so a wrong password or an unknown host
    /// key is reported before anything else happens.
    pub async fn open(config: SshConfig) -> Result<Arc<Tunnel>> {
        let tunnel = Tunnel::new(config);
        tunnel.session().await?;
        Ok(tunnel)
    }

    /// Log in if the tunnel is not open (or no longer is).
    pub async fn ensure(&self) -> Result<()> {
        self.session().await.map(|_| ())
    }

    pub fn config(&self) -> &SshConfig {
        &self.config
    }

    /// Connections forwarded so far.
    pub fn forwards(&self) -> u64 {
        self.forwards.load(Ordering::Relaxed)
    }

    /// SSH logins so far: one, unless the session was lost in between.
    pub fn logins(&self) -> u64 {
        self.logins.load(Ordering::Relaxed)
    }

    /// The live session, logging in (again) when there is none.
    async fn session(&self) -> Result<Session> {
        let mut slot = self.session.lock().await;
        if let Some(s) = slot.as_ref()
            && !s.is_closed()
        {
            return Ok(Arc::clone(s));
        }
        let session = Arc::new(self.login().await?);
        self.logins.fetch_add(1, Ordering::Relaxed);
        *slot = Some(Arc::clone(&session));
        Ok(session)
    }

    async fn login(&self) -> Result<Chain> {
        let mut chain: Vec<Handle<Verifier>> = Vec::new();
        let mut through: Option<String> = None;
        for hop in self.config.hops() {
            let at = hop.at();
            let refused = Arc::new(Mutex::new(None));
            let verifier = Verifier {
                host: hop.host.clone(),
                port: hop.port,
                known_hosts: self.config.known_hosts.clone(),
                refused: Arc::clone(&refused),
            };
            let config = Arc::new(client::Config {
                nodelay: true,
                keepalive_interval: Some(Duration::from_secs(30)),
                ..Default::default()
            });
            // the first hop is a socket; every further one is a channel of
            // the hop before, so its name is resolved there
            let connect = async {
                match (chain.last(), &through) {
                    (Some(previous), Some(via)) => {
                        let channel = previous
                            .channel_open_direct_tcpip(hop.host.as_str(), u32::from(hop.port), "127.0.0.1", 0)
                            .await
                            .map_err(|e| tunnel_err(&format!("{}:{} could not be reached through {via}", hop.host, hop.port), e))?;
                        Ok(client::connect_stream(config, channel.into_stream(), verifier).await)
                    }
                    _ => Ok(client::connect(config, (hop.host.as_str(), hop.port), verifier).await),
                }
            };
            let mut session = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
                Err(_) => {
                    return Err(Error::Tunnel(format!(
                        "SSH to {at}: no answer within {} s",
                        CONNECT_TIMEOUT.as_secs()
                    )));
                }
                Ok(Err(e)) => return Err(e),
                Ok(Ok(Err(e))) => {
                    // the handshake stopped at the host key: say which key
                    if let Some(key) = refused.lock().ok().and_then(|mut k| k.take()) {
                        return Err(Error::HostKey(Box::new(key)));
                    }
                    return Err(tunnel_err(&format!("SSH to {at}"), e));
                }
                Ok(Ok(Ok(s))) => s,
            };
            if !self.authenticate(&mut session, &hop, &at).await? {
                return Err(Error::Tunnel(format!("SSH login as {at} was not accepted")));
            }
            tracing::info!(host = %at, via = through.as_deref().unwrap_or("-"), "ssh login");
            chain.push(session);
            through = Some(format!("{}:{}", hop.host, hop.port));
        }
        Ok(Chain(chain))
    }

    /// Prove who the user is to one hop. `Ok(false)`: the server said no.
    async fn authenticate(&self, session: &mut Handle<Verifier>, hop: &SshHop, at: &str) -> Result<bool> {
        let failed = |e: russh::Error| tunnel_err(&format!("SSH login as {at}"), e);
        match &hop.auth {
            SshAuth::Agent => agent_login(session, &hop.user, at).await,
            SshAuth::Password(Some(password)) => Ok(session.authenticate_password(&hop.user, password).await.map_err(failed)?.success()),
            SshAuth::Password(None) => self.password_login(session, hop, at).await,
            SshAuth::KeyFile {
                path,
                passphrase,
                certificate,
            } => {
                let key = self.load_key(path, passphrase.as_deref(), at).await?;
                self.key_login(session, hop, at, key, path, certificate.as_ref()).await
            }
            SshAuth::Interactive => self.interactive_login(session, hop, at).await,
            SshAuth::Default { identities, certificate } => {
                // no agent, or one without a key the server takes, is not an error here
                match agent_login(session, &hop.user, at).await {
                    Ok(true) => return Ok(true),
                    Ok(false) => {}
                    Err(e) => tracing::debug!("{at}: {e}"),
                }
                let can_ask = self.prompter.lock().is_ok_and(|p| p.is_some());
                for path in identities {
                    // a key that cannot be opened (no one to ask for its
                    // passphrase, or the user declined) is passed over
                    let key = match self.load_key(path, None, at).await {
                        Ok(key) => key,
                        Err(e) => {
                            tracing::debug!("{at}: {e}");
                            continue;
                        }
                    };
                    if self.key_login(session, hop, at, key, path, certificate.as_ref()).await? {
                        return Ok(true);
                    }
                }
                if !can_ask {
                    return Ok(false);
                }
                if self.interactive_login(session, hop, at).await? {
                    return Ok(true);
                }
                self.password_login(session, hop, at).await
            }
        }
    }

    /// A password that is asked for, with a second and third chance.
    async fn password_login(&self, session: &mut Handle<Verifier>, hop: &SshHop, at: &str) -> Result<bool> {
        let failed = |e: russh::Error| tunnel_err(&format!("SSH login as {at}"), e);
        let slot = format!("password:{at}");
        let mut password = self.remembered(&slot);
        for attempt in 0..TRIES {
            let typed = match password.take() {
                Some(p) => p,
                None => {
                    let again = if attempt > 0 { "That password was not accepted." } else { "" };
                    let question = Question::secret(format!("Password for {at}"), again, "Password");
                    self.ask(question, at).await?.remove(0)
                }
            };
            if session.authenticate_password(&hop.user, &typed).await.map_err(failed)?.success() {
                self.remember(slot, &typed);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Log in with a key, and with its certificate when one is named or
    /// lies beside the key as `<key>-cert.pub`, where OpenSSH looks too.
    async fn key_login(
        &self,
        session: &mut Handle<Verifier>,
        hop: &SshHop,
        at: &str,
        key: keys::PrivateKey,
        path: &Path,
        certificate: Option<&PathBuf>,
    ) -> Result<bool> {
        let failed = |e: russh::Error| tunnel_err(&format!("SSH login as {at}"), e);
        let key = Arc::new(key);
        let beside = PathBuf::from(format!("{}-cert.pub", path.display()));
        let certificate = certificate.cloned().or_else(|| beside.exists().then_some(beside));
        if let Some(file) = certificate {
            let cert = keys::load_openssh_certificate(&file).map_err(|e| tunnel_err(&format!("the certificate {}", file.display()), e))?;
            return Ok(session
                .authenticate_openssh_cert(&hop.user, key, cert)
                .await
                .map_err(failed)?
                .success());
        }
        let hash = session.best_supported_rsa_hash().await.map_err(failed)?.flatten();
        Ok(session
            .authenticate_publickey(&hop.user, PrivateKeyWithHashAlg::new(key, hash))
            .await
            .map_err(failed)?
            .success())
    }

    /// Keyboard-interactive: every round of the server's questions goes to
    /// the prompter as it was asked.
    async fn interactive_login(&self, session: &mut Handle<Verifier>, hop: &SshHop, at: &str) -> Result<bool> {
        use client::KeyboardInteractiveAuthResponse as Reply;
        let failed = |e: russh::Error| tunnel_err(&format!("SSH login as {at}"), e);
        let mut reply = session
            .authenticate_keyboard_interactive_start(&hop.user, None)
            .await
            .map_err(failed)?;
        // a server that never stops asking is not one to wait for
        for _ in 0..16 {
            let (name, instructions, prompts) = match reply {
                Reply::Success => return Ok(true),
                Reply::Failure { .. } => return Ok(false),
                Reply::InfoRequest {
                    name,
                    instructions,
                    prompts,
                } => (name, instructions, prompts),
            };
            // a round without prompts only wants to be acknowledged
            let answers = if prompts.is_empty() {
                Vec::new()
            } else {
                let question = Question {
                    title: if name.trim().is_empty() { format!("Log in to {at}") } else { name },
                    instructions,
                    fields: prompts
                        .into_iter()
                        .map(|p| Field {
                            label: p.prompt.trim().trim_end_matches(':').to_string(),
                            echo: p.echo,
                        })
                        .collect(),
                };
                self.ask(question, at).await?
            };
            reply = session.authenticate_keyboard_interactive_respond(answers).await.map_err(failed)?;
        }
        Ok(false)
    }

    /// Read a private key. One that is encrypted and has no stored
    /// passphrase asks for it, and remembers the one that opened it.
    async fn load_key(&self, path: &Path, passphrase: Option<&str>, at: &str) -> Result<keys::PrivateKey> {
        let unusable = |e: keys::Error| tunnel_err(&format!("the key file {}", path.display()), e);
        let slot = format!("passphrase:{}", path.display());
        let known = passphrase.map(str::to_string).or_else(|| self.remembered(&slot));
        match keys::load_secret_key(path, known.as_deref()) {
            Ok(key) => return Ok(key),
            Err(keys::Error::KeyIsEncrypted) if passphrase.is_none() => {}
            Err(e) => return Err(unusable(e)),
        }
        let mut last = None;
        for attempt in 0..TRIES {
            let again = if attempt > 0 { "That passphrase did not open the key." } else { "" };
            let question = Question::secret(format!("Passphrase for {}", path.display()), again, "Passphrase");
            let typed = self.ask(question, at).await?.remove(0);
            match keys::load_secret_key(path, Some(&typed)) {
                Ok(key) => {
                    self.remember(slot, &typed);
                    return Ok(key);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(unusable(last.expect("at least one try")))
    }

    /// A port on 127.0.0.1 that carries exactly one connection to
    /// `host:port` as the bastion sees it. The channel is opened before
    /// this returns, so an address the bastion cannot reach is an error
    /// here and not a connection that hangs.
    pub async fn forward(&self, host: &str, port: u16) -> Result<SocketAddr> {
        // a redirect names an IPv6 host in brackets
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let via = format!("{}:{}", self.config.host, self.config.port);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(Error::Io)?;
        let local = listener.local_addr().map_err(Error::Io)?;
        let mut session = self.session().await?;
        let mut channel = session
            .bastion()
            .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", u32::from(local.port()))
            .await;
        if channel.is_err() && session.is_closed() {
            // the session died since it was last used: one new login
            session = self.session().await?;
            channel = session
                .bastion()
                .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", u32::from(local.port()))
                .await;
        }
        let channel = channel.map_err(|e| tunnel_err(&format!("{host}:{port} could not be reached through {via}"), e))?;
        self.forwards.fetch_add(1, Ordering::Relaxed);
        tokio::spawn(async move {
            // one connection, from this process, then the port is closed
            let accepted = tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await;
            drop(listener);
            let Ok(Ok((mut socket, _))) = accepted else { return };
            let _ = socket.set_nodelay(true);
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
        });
        Ok(local)
    }
}

#[cfg(unix)]
async fn agent_login(session: &mut Handle<Verifier>, user: &str, at: &str) -> Result<bool> {
    let mut agent = keys::agent::client::AgentClient::connect_env()
        .await
        .map_err(|e| tunnel_err("the SSH agent (SSH_AUTH_SOCK)", e))?;
    let identities = agent.request_identities().await.map_err(|e| tunnel_err("the SSH agent", e))?;
    if identities.is_empty() {
        return Err(Error::Tunnel("the SSH agent holds no keys".into()));
    }
    let hash = session
        .best_supported_rsa_hash()
        .await
        .map_err(|e| tunnel_err(&format!("SSH login as {at}"), e))?
        .flatten();
    for identity in identities {
        let key = identity.public_key().into_owned();
        let hash = if key.algorithm().is_rsa() { hash } else { None };
        match session.authenticate_publickey_with(user, key, hash, &mut agent).await {
            Ok(r) if r.success() => return Ok(true),
            Ok(_) => {}
            Err(e) => return Err(tunnel_err(&format!("SSH login as {at} with a key of the agent"), e)),
        }
    }
    Ok(false)
}

#[cfg(not(unix))]
async fn agent_login(_session: &mut Handle<Verifier>, _user: &str, _at: &str) -> Result<bool> {
    Err(Error::Tunnel(
        "the SSH agent is not supported on this platform yet; use a key file or a password".into(),
    ))
}

/// The tunnel as the client crate's resolver: every address it asks for
/// becomes a one-shot local port (see the module documentation).
pub(crate) struct TunnelResolver(pub Arc<Tunnel>);

impl redis::io::AsyncDNSResolver for TunnelResolver {
    fn resolve<'a, 'b: 'a>(&'a self, host: &'b str, port: u16) -> redis::RedisFuture<'a, Box<dyn Iterator<Item = SocketAddr> + Send + 'a>> {
        Box::pin(async move {
            match self.0.forward(host, port).await {
                Ok(addr) => Ok(Box::new(std::iter::once(addr)) as Box<dyn Iterator<Item = SocketAddr> + Send>),
                // a transport error to the client crate: no RESP2 retry, and the router reconnects once
                Err(e) => Err(redis::RedisError::from(std::io::Error::other(e.to_string()))),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bastion_is_written_as_user_at_host() {
        let c = SshConfig::parse("ops@bastion.example:2222", SshAuth::Agent).unwrap();
        assert_eq!((c.user.as_str(), c.host.as_str(), c.port), ("ops", "bastion.example", 2222));
        assert_eq!(SshConfig::parse("ops@10.0.0.1", SshAuth::Agent).unwrap().port, 22);
        for bad in ["bastion", "@host", "user@", "user@host:x"] {
            assert!(SshConfig::parse(bad, SshAuth::Agent).is_err(), "{bad}");
        }
    }

    #[test]
    fn secrets_never_reach_a_debug_line() {
        let mut c = SshConfig::parse("ops@bastion:22", SshAuth::Password(Some("hunter2".into()))).unwrap();
        assert_eq!(format!("{c:?}"), "ops@bastion:22 (password)");
        c.auth = SshAuth::KeyFile {
            path: "/home/ops/.ssh/id_ed25519".into(),
            passphrase: Some("correct horse".into()),
            certificate: None,
        };
        let shown = format!("{c:?} {:?}", Tunnel::new(c.clone()));
        assert!(
            !shown.contains("correct horse") && shown.contains("id_ed25519 (passphrase)"),
            "{shown}"
        );
    }

    #[test]
    fn a_changed_host_key_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("known_hosts");
        let key = HostKey {
            host: "bastion".into(),
            port: 22,
            fingerprint: "SHA256:x".into(),
            openssh: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti".into(),
            changed: true,
        };
        assert!(trust_host_key(&file, &key).is_err());
        assert!(!file.exists());
        let key = HostKey { changed: false, ..key };
        trust_host_key(&file, &key).unwrap();
        let public = keys::PublicKey::from_openssh(&key.openssh).unwrap();
        assert!(keys::check_known_hosts_path("bastion", 22, &public, &file).unwrap());

        // the file is listed and a host can be taken out again
        let other = HostKey {
            host: "gate.example".into(),
            port: 2222,
            ..key.clone()
        };
        trust_host_key(&file, &other).unwrap();
        let listed = trusted_hosts(&file).unwrap();
        assert_eq!(
            listed.iter().map(|t| (t.host.as_str(), t.port)).collect::<Vec<_>>(),
            [("bastion", 22), ("gate.example", 2222)]
        );
        assert!(listed[0].fingerprint.starts_with("SHA256:"), "{listed:?}");
        assert!(!forget_host_key(&file, "gate.example", 22).unwrap(), "another port is another host");
        assert!(forget_host_key(&file, "gate.example", 2222).unwrap());
        assert_eq!(trusted_hosts(&file).unwrap().len(), 1);
        assert!(!keys::check_known_hosts_path("gate.example", 2222, &public, &file).unwrap());
        assert!(keys::check_known_hosts_path("bastion", 22, &public, &file).unwrap());
        assert!(!forget_host_key(&dir.path().join("no-such-file"), "bastion", 22).unwrap());
        assert!(trusted_hosts(&dir.path().join("no-such-file")).unwrap().is_empty());
        assert!(!keys::check_known_hosts_path("other", 22, &public, &file).unwrap());
        assert!(
            trust_host_key(
                &file,
                &HostKey {
                    openssh: "nonsense".into(),
                    ..key
                }
            )
            .is_err()
        );
    }
}
