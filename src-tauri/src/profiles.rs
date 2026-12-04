//! Stored connections (CONCEPT 3.4). Profiles are a small JSON file in the
//! app data dir; each has a stable UUID that names its index folder in the
//! cache dir and its entry in the OS keychain. The file never holds a
//! password, only whether one was put into the keychain.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use keyfold_core::{IndexMode, NodeAddr, Profile, ScanProfile, ScanTarget, Tag};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::session::{ConnectionDto, Session};
use crate::{Sessions, adopt, secrets};

const FILE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredProfile {
    /// UUID, assigned on first save; index folder and keychain entry.
    pub id: String,
    pub name: String,
    /// The section of the connection list this one is shown in; `None`
    /// is the unnamed first section.
    #[serde(default)]
    pub group: Option<String>,
    pub host: String,
    pub port: u16,
    /// The path of a Unix socket to connect to instead of `host` and
    /// `port`, which are kept for when the user switches back.
    #[serde(default)]
    pub socket: Option<String>,
    /// Ask these sentinels for the primary instead of connecting to
    /// `host` and `port`.
    #[serde(default)]
    pub sentinel: Option<StoredSentinel>,
    /// The sentinels' password is in the OS keychain.
    #[serde(default)]
    pub sentinel_secret_saved: bool,
    /// The database a connect opens; the header switches from there.
    #[serde(default)]
    pub db: i64,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub tls_insecure: bool,
    /// A private CA and a client certificate.
    #[serde(default)]
    pub tls_files: StoredTlsFiles,
    /// `dev`, `staging` or `prod`
    pub tag: String,
    /// `fast`, `normal`, `polite`; `None` follows the tag.
    #[serde(default)]
    pub scan_profile: Option<String>,
    /// `auto`, `primary` or `replica`
    #[serde(default = "default_target")]
    pub scan_target: String,
    /// `None` follows the tag (on for prod).
    #[serde(default)]
    pub ephemeral_index: Option<bool>,
    /// `full`, `onDemand` or `none`; `None` decides by the database's size.
    #[serde(default)]
    pub index_mode: Option<String>,
    /// A password for this profile is in the OS keychain.
    #[serde(default)]
    pub password_saved: bool,
    /// Reach the server through this SSH bastion (CONCEPT 8).
    #[serde(default)]
    pub ssh: Option<StoredSsh>,
    /// The bastion's password or key passphrase is in the OS keychain.
    #[serde(default)]
    pub ssh_secret_saved: bool,
    /// Keep a trigram table in every index of this connection (CONCEPT
    /// 3.3). Set where it is used, by the search header, not in the editor.
    #[serde(default)]
    pub substring_index: bool,
    /// Switch live updates on at every connect (CONCEPT 7). Set by the
    /// header's toggle.
    #[serde(default)]
    pub live: bool,
    /// Levels of the tree the user always or never wants folded (CONCEPT
    /// 5.6), set from the tree's menu.
    #[serde(default)]
    pub fold_rules: Vec<StoredFoldRule>,
}

/// A fold rule of one level in one logical database. The level is named
/// as it crosses the IPC: its prefix as text, and as hex when it is not
/// UTF-8.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredFoldRule {
    pub db: i64,
    pub prefix: String,
    #[serde(default)]
    pub prefix_raw: Option<String>,
    /// `force` or `forbid`
    pub rule: String,
}

/// What a session takes from its stored connection besides the profile.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionSettings {
    pub substring_index: bool,
    pub live: bool,
    /// The rules of the session's database, by the level's prefix bytes.
    pub fold_rules: Vec<(Vec<u8>, keyfold_core::fold::Override)>,
}

impl StoredProfile {
    /// The settings a session on database `db` starts with. A rule that
    /// cannot be read is left out.
    pub fn session_settings(&self, db: i64) -> SessionSettings {
        let fold_rules = self
            .fold_rules
            .iter()
            .filter(|r| r.db == db)
            .filter_map(|r| {
                let rule = match r.rule.as_str() {
                    "force" => keyfold_core::fold::Override::Force,
                    "forbid" => keyfold_core::fold::Override::Forbid,
                    _ => return None,
                };
                crate::wire::bytes_from(&r.prefix, r.prefix_raw.as_deref())
                    .ok()
                    .map(|prefix| (prefix, rule))
            })
            .collect();
        SessionSettings {
            substring_index: self.substring_index,
            live: self.live,
            fold_rules,
        }
    }
}

/// The sentinels of a stored connection. Their password is in the
/// keychain under its own entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSentinel {
    /// The name the sentinels watch the primary under.
    pub master: String,
    /// `host:port`, asked in this order.
    pub nodes: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
}

impl StoredSentinel {
    fn validated(mut self) -> Result<StoredSentinel, String> {
        self.master = self.master.trim().to_string();
        self.username = self.username.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        if self.master.is_empty() || self.master.contains(char::is_whitespace) {
            return Err("the sentinels need the name of the primary they watch".into());
        }
        self.nodes = self.nodes.iter().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect();
        if self.nodes.is_empty() {
            return Err("list at least one sentinel as host:port".into());
        }
        self.addrs()?;
        Ok(self)
    }

    /// A sentinel without a port listens on 26379.
    fn addrs(&self) -> Result<Vec<NodeAddr>, String> {
        self.nodes
            .iter()
            .map(|n| {
                let (host, port) = match n.rsplit_once(':') {
                    Some((host, port)) => (host, port.parse::<u16>().ok().filter(|p| *p > 0)),
                    None => (n.as_str(), Some(26379)),
                };
                match port {
                    Some(port) if !host.is_empty() && !host.contains(char::is_whitespace) && !host.contains('/') => Ok(NodeAddr {
                        host: host.to_string(),
                        port,
                    }),
                    _ => Err(format!("not a sentinel address (host:port): {n:?}")),
                }
            })
            .collect()
    }
}

/// PEM files of a TLS connection, as the paths the user entered. Only the
/// paths are stored; the files are read at every connect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTlsFiles {
    #[serde(default)]
    pub ca: Option<String>,
    #[serde(default)]
    pub cert: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
}

impl StoredTlsFiles {
    fn validated(self, tls: bool) -> Result<StoredTlsFiles, String> {
        let trim = |p: Option<String>| p.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        let files = StoredTlsFiles {
            ca: trim(self.ca),
            cert: trim(self.cert),
            key: trim(self.key),
        };
        if !tls {
            return Ok(StoredTlsFiles::default());
        }
        if files.cert.is_some() != files.key.is_some() {
            return Err("a client certificate and its key are given together".into());
        }
        Ok(files)
    }

    fn to_core(&self) -> keyfold_core::TlsFiles {
        keyfold_core::TlsFiles {
            ca: self.ca.as_deref().map(expand_home),
            cert: self.cert.as_deref().map(expand_home),
            key: self.key.as_deref().map(expand_home),
        }
    }
}

/// `~/` at the start of a path the user typed is their home directory.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// The SSH bastion of a stored connection. Its password or key passphrase
/// is never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSsh {
    pub host: String,
    /// `None`: 22, or what `~/.ssh/config` says with `use_config`.
    #[serde(default)]
    pub port: Option<u16>,
    /// May be empty with `use_config`: the file's user, else the local one.
    #[serde(default)]
    pub user: String,
    /// `agent`, `key`, `password` or `interactive` (keyboard-interactive:
    /// the server asks, the user answers at every login)
    pub auth: String,
    /// The private key file, for `key`.
    #[serde(default)]
    pub key_path: Option<String>,
    /// A certificate to present with the key. Without one, a file named
    /// `<key>-cert.pub` beside the key is used when it exists.
    #[serde(default)]
    pub cert_path: Option<String>,
    /// Read `~/.ssh/config`: `host` may be an alias there, and the file
    /// supplies what the connection leaves out (the real host name, user,
    /// port, identity files, jump hosts). Off for connections stored
    /// before the setting existed, so nothing changes under them.
    #[serde(default)]
    pub use_config: bool,
    /// Hosts to go through first, as `ssh -J` takes them:
    /// `[user@]host[:port]`, comma separated.
    #[serde(default)]
    pub jump: Option<String>,
}

impl StoredSsh {
    fn validated(mut self) -> Result<StoredSsh, String> {
        self.host = self.host.trim().to_string();
        self.user = self.user.trim().to_string();
        self.key_path = self.key_path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        if self.host.is_empty() || self.host.contains(char::is_whitespace) || self.host.contains('/') {
            return Err(format!("not an SSH host name: {:?}", self.host));
        }
        self.jump = self.jump.map(|j| j.trim().to_string()).filter(|j| !j.is_empty());
        if self.user.is_empty() && !self.use_config {
            return Err("the SSH tunnel needs a user name".into());
        }
        if self.port == Some(0) {
            return Err("the SSH port must be between 1 and 65535".into());
        }
        let me = keyfold_core::ssh_config::Local {
            file: None,
            home: PathBuf::new(),
            user: "user".into(),
        };
        keyfold_core::ssh_config::resolve(&self.spec(keyfold_core::tunnel::SshAuth::Agent), &me).map_err(|e| e.to_string())?;
        self.cert_path = self.cert_path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        match self.auth.as_str() {
            "agent" | "password" | "interactive" => {
                self.key_path = None;
                self.cert_path = None;
            }
            "key" => {
                if self.key_path.is_none() {
                    return Err("choose the private key file for the SSH tunnel".into());
                }
            }
            other => return Err(format!("unknown SSH login method {other:?}")),
        }
        Ok(self)
    }

    /// Whether this login has a secret the keychain can hold: a key's
    /// passphrase or a password. Neither has to be stored; what is missing
    /// is asked for at login.
    fn keeps_secret(&self) -> bool {
        matches!(self.auth.as_str(), "key" | "password")
    }

    /// What the connection says about its tunnel, for the resolver.
    fn spec(&self, auth: keyfold_core::tunnel::SshAuth) -> keyfold_core::ssh_config::Spec {
        keyfold_core::ssh_config::Spec {
            host: self.host.clone(),
            port: self.port,
            user: Some(self.user.clone()).filter(|u| !u.is_empty()),
            auth,
            jump: self.jump.clone(),
        }
    }

    /// `~/` in a key path is the user's home directory.
    fn key_file(&self) -> Option<PathBuf> {
        self.key_path.as_deref().map(expand_home)
    }
}

fn default_target() -> String {
    "auto".into()
}

/// What a profile connects to, as one comparable text: a change of it
/// means another server, whose keys must not meet the old index.
fn address(socket: Option<&str>, sentinel: Option<&StoredSentinel>, host: &str, port: u16) -> String {
    match (socket.map(str::trim).filter(|s| !s.is_empty()), sentinel) {
        (Some(socket), _) => socket.to_string(),
        (None, Some(s)) => format!("sentinel:{}", s.master.trim()),
        (None, None) => format!("{}:{port}", host.trim()),
    }
}

impl StoredProfile {
    fn address(&self) -> String {
        address(self.socket.as_deref(), self.sentinel.as_ref(), &self.host, self.port)
    }

    /// The session profile with every secret the keychain holds for it,
    /// and whether the server's password should be there and is not (the
    /// keychain was cleared, or the connections file came from another
    /// machine): then it is asked for, for this session.
    fn to_profile_from_keychain(&self, known_hosts: Option<PathBuf>) -> Result<(Profile, bool), String> {
        let get = |saved: bool, account: &str, what: &str| -> Result<Option<String>, String> {
            if !saved {
                return Ok(None);
            }
            Ok(Some(secrets::get(account)?.ok_or_else(|| {
                format!(
                    "the {what} of {:?} is no longer in the OS keychain; edit the connection and enter it again",
                    self.name
                )
            })?))
        };
        let password = if self.password_saved { secrets::get(&self.id)? } else { None };
        let password_missing = self.password_saved && password.is_none();
        let ssh_secret = if self.ssh_secret_saved {
            secrets::get(&secrets::ssh_account(&self.id))?
        } else {
            None
        };
        let sentinel_secret = get(
            self.sentinel_secret_saved,
            &secrets::sentinel_account(&self.id),
            "sentinel password",
        )?;
        let mut profile = self.to_profile_with(password, ssh_secret, known_hosts)?;
        if let Some(s) = &mut profile.sentinel {
            s.password = sentinel_secret;
        }
        Ok((profile, password_missing))
    }

    /// Trim the text fields and refuse what a connect could not use.
    pub fn validated(mut self) -> Result<StoredProfile, String> {
        self.name = self.name.trim().to_string();
        self.host = self.host.trim().to_string();
        self.username = self.username.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        if self.name.is_empty() {
            return Err("the connection needs a name".into());
        }
        self.group = self.group.map(|g| g.trim().to_string()).filter(|g| !g.is_empty());
        if self.group.as_ref().is_some_and(|g| g.chars().count() > 60) {
            return Err("a group name has at most 60 characters".into());
        }
        self.socket = self.socket.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(socket) = &self.socket {
            if !cfg!(unix) {
                return Err("Unix sockets need a Unix system".into());
            }
            if !socket.starts_with('/') && !socket.starts_with("~/") {
                return Err(format!("the socket needs its full path: {socket:?}"));
            }
            if self.ssh.is_some() {
                return Err("a Unix socket is not reached through an SSH tunnel".into());
            }
            self.tls = false;
            self.sentinel = None;
        } else if let Some(sentinel) = self.sentinel.take() {
            self.sentinel = Some(sentinel.validated()?);
        } else {
            if self.host.is_empty() || self.host.contains(char::is_whitespace) || self.host.contains('/') {
                return Err(format!("not a host name: {:?}", self.host));
            }
            if self.port == 0 {
                return Err("the port must be between 1 and 65535".into());
            }
        }
        if self.db < 0 {
            return Err(format!("no database {}", self.db));
        }
        self.tag = Tag::parse(&self.tag)
            .ok_or_else(|| format!("unknown tag {:?}", self.tag))?
            .as_str()
            .to_string();
        if let Some(p) = &self.scan_profile {
            ScanProfile::parse(p).ok_or_else(|| format!("unknown scan profile {p:?}"))?;
        }
        ScanTarget::parse(&self.scan_target).ok_or_else(|| format!("unknown scan target {:?}", self.scan_target))?;
        if let Some(m) = &self.index_mode {
            self.index_mode = Some(
                IndexMode::parse(m)
                    .ok_or_else(|| format!("unknown index mode {m:?}"))?
                    .as_str()
                    .to_string(),
            );
        }
        if !self.tls {
            self.tls_insecure = false;
        }
        self.tls_files = self.tls_files.validated(self.tls)?;
        if self.sentinel.is_none() {
            self.sentinel_secret_saved = false;
        }
        self.ssh = self.ssh.map(StoredSsh::validated).transpose()?;
        if self.ssh.as_ref().is_none_or(|s| !s.keeps_secret()) {
            self.ssh_secret_saved = false;
        }
        Ok(self)
    }

    /// The profile a session runs on. The password and the bastion's
    /// secret come from the keychain; `known_hosts` is the app's own file.
    pub fn to_profile_with(
        &self,
        password: Option<String>,
        ssh_secret: Option<String>,
        known_hosts: Option<PathBuf>,
    ) -> Result<Profile, String> {
        use keyfold_core::ssh_config::{Local, resolve};
        use keyfold_core::tunnel::SshAuth;
        let ssh = match &self.ssh {
            None => None,
            Some(s) => {
                let auth = match s.auth.as_str() {
                    "agent" => SshAuth::Agent,
                    "key" => SshAuth::KeyFile {
                        path: s.key_file().ok_or("the SSH tunnel has no key file")?,
                        passphrase: ssh_secret,
                        certificate: s.cert_path.as_deref().map(expand_home),
                    },
                    "password" => SshAuth::Password(ssh_secret),
                    "interactive" => SshAuth::Interactive,
                    other => return Err(format!("unknown SSH login method {other:?}")),
                };
                let mut config = resolve(&s.spec(auth), &Local::of_this_user(s.use_config)).map_err(|e| e.to_string())?;
                config.known_hosts = known_hosts;
                Some(config)
            }
        };
        let socket = self.socket.as_deref().map(expand_home);
        let sentinel = match &self.sentinel {
            Some(s) => Some(keyfold_core::SentinelConfig {
                master: s.master.clone(),
                nodes: s.addrs()?,
                username: s.username.clone(),
                password: None,
            }),
            None => None,
        };
        let (host, port) = match (&socket, &sentinel) {
            (Some(path), _) => (path.to_string_lossy().into_owned(), 0),
            (None, Some(s)) => (s.master.clone(), 0),
            (None, None) => (self.host.clone(), self.port),
        };
        Ok(Profile {
            id: self.id.clone(),
            name: self.name.clone(),
            host,
            port,
            socket,
            sentinel,
            username: self.username.clone(),
            password,
            db: self.db,
            tls: self.tls,
            tls_insecure: self.tls_insecure,
            tls_files: self.tls_files.to_core(),
            tag: Tag::parse(&self.tag).ok_or_else(|| format!("unknown tag {:?}", self.tag))?,
            ephemeral_index: self.ephemeral_index,
            substring_index: self.substring_index,
            scan_profile: match &self.scan_profile {
                Some(p) => Some(ScanProfile::parse(p).ok_or_else(|| format!("unknown scan profile {p:?}"))?),
                None => None,
            },
            scan_target: ScanTarget::parse(&self.scan_target).ok_or_else(|| format!("unknown scan target {:?}", self.scan_target))?,
            live: self.live,
            index_mode: match &self.index_mode {
                Some(m) => Some(IndexMode::parse(m).ok_or_else(|| format!("unknown index mode {m:?}"))?),
                None => None,
            },
            ssh,
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfileFile {
    version: u32,
    profiles: Vec<StoredProfile>,
}

/// The profile file. Every change reads, edits and rewrites it under one
/// lock; the file is replaced by a rename so a crash leaves the old one.
pub struct ProfileStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ProfileStore {
    pub fn new(path: PathBuf) -> ProfileStore {
        ProfileStore {
            path,
            lock: Mutex::new(()),
        }
    }

    fn read(&self) -> Result<Vec<StoredProfile>, String> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("could not read {}: {e}", self.path.display())),
        };
        let file: ProfileFile = serde_json::from_str(&text).map_err(|e| format!("{} is not a profile file: {e}", self.path.display()))?;
        if file.version > FILE_VERSION {
            return Err(format!(
                "{} was written by a newer version of the app (format {})",
                self.path.display(),
                file.version
            ));
        }
        Ok(file.profiles)
    }

    fn write(&self, profiles: Vec<StoredProfile>) -> Result<(), String> {
        let file = ProfileFile {
            version: FILE_VERSION,
            profiles,
        };
        let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
        let fail = |e: std::io::Error| format!("could not write {}: {e}", self.path.display());
        if let Some(dir) = self.path.parent() {
            keyfold_core::private::own_dir(dir).map_err(fail)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        keyfold_core::private::create_file(&tmp).map_err(fail)?;
        std::fs::write(&tmp, text).map_err(fail)?;
        std::fs::rename(&tmp, &self.path).map_err(fail)
    }

    pub fn list(&self) -> Result<Vec<StoredProfile>, String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        self.read()
    }

    pub fn get(&self, id: &str) -> Result<Option<StoredProfile>, String> {
        Ok(self.list()?.into_iter().find(|p| p.id == id))
    }

    /// Insert the profile, or replace the one with its id in place.
    pub fn upsert(&self, profile: StoredProfile) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        let mut all = self.read()?;
        match all.iter_mut().find(|p| p.id == profile.id) {
            Some(slot) => *slot = profile,
            None => all.push(profile),
        }
        self.write(all)
    }

    /// Change one stored profile; `false` when the id is not stored.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut StoredProfile)) -> Result<bool, String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        let mut all = self.read()?;
        let Some(slot) = all.iter_mut().find(|p| p.id == id) else {
            return Ok(false);
        };
        change(slot);
        self.write(all)?;
        Ok(true)
    }

    /// Add profiles at the end, in order.
    pub fn append(&self, profiles: Vec<StoredProfile>) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        let mut all = self.read()?;
        all.extend(profiles);
        self.write(all)
    }

    /// Insert a new profile directly after the one with id `after`, or at
    /// the end when that one is gone.
    pub fn insert_after(&self, after: &str, profile: StoredProfile) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        let mut all = self.read()?;
        let at = all.iter().position(|p| p.id == after).map_or(all.len(), |i| i + 1);
        all.insert(at, profile);
        self.write(all)
    }

    /// Move a profile one place up or down among those of its group,
    /// which need not be neighbours in the file. `false`: it is the first
    /// or last of its group already, or not stored.
    pub fn shift(&self, id: &str, up: bool) -> Result<bool, String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        let mut all = self.read()?;
        let Some(at) = all.iter().position(|p| p.id == id) else {
            return Ok(false);
        };
        let same = |i: &usize| all[*i].group == all[at].group;
        let other = if up {
            (0..at).rev().find(same)
        } else {
            (at + 1..all.len()).find(same)
        };
        let Some(other) = other else { return Ok(false) };
        all.swap(at, other);
        self.write(all)?;
        Ok(true)
    }

    pub fn remove(&self, id: &str) -> Result<Option<StoredProfile>, String> {
        let _guard = self.lock.lock().map_err(|_| "profile store poisoned")?;
        let mut all = self.read()?;
        let Some(at) = all.iter().position(|p| p.id == id) else {
            return Ok(None);
        };
        let removed = all.remove(at);
        self.write(all)?;
        Ok(Some(removed))
    }
}

/// Index folder of a stored profile. Only a UUID names one, so an id from
/// the webview can never point a delete anywhere else.
fn index_dir(cache_dir: &Path, id: &str) -> Result<PathBuf, String> {
    let uuid = uuid::Uuid::parse_str(id).map_err(|_| format!("not a profile id: {id:?}"))?;
    Ok(cache_dir.join("indexes").join(uuid.hyphenated().to_string()))
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

fn remove_index(cache_dir: &Path, id: &str) -> Result<(), String> {
    let dir = index_dir(cache_dir, id)?;
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not delete {}: {e}", dir.display())),
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

async fn refuse_if_open(sessions: &Sessions, id: &str, what: &str) -> Result<(), String> {
    if sessions.map.read().await.values().any(|s| s.profile.id == id) {
        return Err(format!("disconnect before you {what}"));
    }
    Ok(())
}

/// A stored profile as the connection list shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRow {
    #[serde(flatten)]
    profile: StoredProfile,
    /// Size of the profile's index folder on disk.
    index_bytes: u64,
}

#[tauri::command]
pub async fn profiles_list(app: AppHandle, store: State<'_, Arc<ProfileStore>>) -> Result<Vec<ProfileRow>, String> {
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let store = Arc::clone(&store);
    blocking(move || {
        Ok(store
            .list()?
            .into_iter()
            .map(|profile| ProfileRow {
                index_bytes: index_dir(&cache_dir, &profile.id).map(|d| dir_size(&d)).unwrap_or(0),
                profile,
            })
            .collect())
    })
    .await
}

/// What the editor sends: a profile without an id is a new one. It is
/// also an entry of an export file: everything the editor shows, and so
/// no secret and nothing that says one is stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    #[serde(default)]
    group: Option<String>,
    host: String,
    port: u16,
    #[serde(default)]
    socket: Option<String>,
    #[serde(default)]
    sentinel: Option<StoredSentinel>,
    db: i64,
    username: Option<String>,
    tls: bool,
    tls_insecure: bool,
    #[serde(default)]
    tls_files: StoredTlsFiles,
    tag: String,
    scan_profile: Option<String>,
    scan_target: String,
    ephemeral_index: Option<bool>,
    #[serde(default)]
    index_mode: Option<String>,
    #[serde(default)]
    ssh: Option<StoredSsh>,
}

/// The stored form of what the editor holds: the id and the "a secret is
/// in the keychain" flags of the connection it edits, or a new id.
fn stored_from(profile: ProfileInput, existing: Option<&StoredProfile>) -> Result<StoredProfile, String> {
    StoredProfile {
        id: existing.map_or_else(|| uuid::Uuid::new_v4().hyphenated().to_string(), |e| e.id.clone()),
        name: profile.name,
        group: profile.group,
        host: profile.host,
        port: profile.port,
        socket: profile.socket,
        sentinel: profile.sentinel,
        sentinel_secret_saved: existing.is_some_and(|e| e.sentinel_secret_saved),
        db: profile.db,
        username: profile.username,
        tls: profile.tls,
        tls_insecure: profile.tls_insecure,
        tls_files: profile.tls_files,
        tag: profile.tag,
        scan_profile: profile.scan_profile.filter(|p| !p.is_empty()),
        scan_target: profile.scan_target,
        ephemeral_index: profile.ephemeral_index,
        index_mode: profile.index_mode.filter(|m| !m.is_empty()),
        password_saved: existing.is_some_and(|e| e.password_saved),
        ssh: profile.ssh,
        ssh_secret_saved: existing.is_some_and(|e| e.ssh_secret_saved),
        substring_index: existing.is_some_and(|e| e.substring_index),
        live: existing.is_some_and(|e| e.live),
        fold_rules: existing.map(|e| e.fold_rules.clone()).unwrap_or_default(),
    }
    .validated()
}

/// What answered a connection test.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    server: String,
    version: String,
    mode: String,
    role: String,
    protocol: u8,
    dbsize: Option<u64>,
    replicas: usize,
    /// Until the connection stood, logins of a tunnel included.
    millis: u64,
}

/// A secret for a test: what was typed, nothing when the user is removing
/// it, else what the keychain holds for the stored connection. One that is
/// missing there is asked for by the login, as at a connect.
fn secret_for_test(typed: Option<String>, saved: bool, account: &str) -> Result<Option<String>, String> {
    match typed {
        Some(s) if s.is_empty() => Ok(None),
        Some(s) => Ok(Some(s)),
        None if saved => secrets::get(account),
        None => Ok(None),
    }
}

/// Try the connection the editor holds, saved or not: connect as a session
/// would (tunnel, sentinels, TLS, the questions of a login), ask the server
/// who it is, and disconnect. Nothing is stored and no index is opened.
/// The secrets follow the editor's fields the way a save would.
#[tauri::command]
pub async fn profile_test(
    app: AppHandle,
    store: State<'_, Arc<ProfileStore>>,
    profile: ProfileInput,
    password: Option<String>,
    ssh_secret: Option<String>,
    sentinel_secret: Option<String>,
) -> Result<TestResult, String> {
    let known_hosts = known_hosts_file(&app)?;
    let store = Arc::clone(&store);
    let profile = blocking(move || {
        let existing = match &profile.id {
            Some(id) => Some(store.get(id)?.ok_or_else(|| format!("no stored connection {id}"))?),
            None => None,
        };
        let stored = stored_from(profile, existing.as_ref())?;
        let password = secret_for_test(password, stored.password_saved, &stored.id)?;
        let ssh_secret = secret_for_test(ssh_secret, stored.ssh_secret_saved, &secrets::ssh_account(&stored.id))?;
        let sentinel_secret = secret_for_test(
            sentinel_secret,
            stored.sentinel_secret_saved,
            &secrets::sentinel_account(&stored.id),
        )?;
        let mut profile = stored.to_profile_with(password, ssh_secret, Some(known_hosts))?;
        if let Some(s) = &mut profile.sentinel {
            s.password = sentinel_secret;
        }
        Ok(profile)
    })
    .await?;
    let mut manager = keyfold_core::ConnectionManager::new(profile.clone());
    if let Some(prompter) = crate::prompts::prompter() {
        manager = manager.with_prompter(prompter);
    }
    let started = std::time::Instant::now();
    let mut conn = manager.connect().await.map_err(crate::session::connect_error)?;
    let millis = started.elapsed().as_millis() as u64;
    let caps = keyfold_core::capability::probe(&mut conn, profile.db)
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(name = %profile.name, server = %caps.server, version = %caps.version, millis, "connection test");
    Ok(TestResult {
        server: caps.server.to_string(),
        version: caps.version.clone(),
        mode: caps.mode.clone(),
        role: caps.role.clone(),
        protocol: caps.protocol,
        dbsize: caps.dbsize,
        replicas: caps.replicas.len(),
        millis,
    })
}

/// Create or change a stored connection. `password`: `None` keeps what
/// the keychain has, an empty string removes it, anything else replaces
/// it. The keychain is written first; when it refuses, nothing is saved.
///
/// The index folder belongs to the profile id, so a change of host or port
/// drops it: those keys came from another server and would otherwise be
/// merged with the new server's.
#[tauri::command]
pub async fn profile_save(
    app: AppHandle,
    sessions: State<'_, Sessions>,
    store: State<'_, Arc<ProfileStore>>,
    profile: ProfileInput,
    password: Option<String>,
    ssh_secret: Option<String>,
    sentinel_secret: Option<String>,
) -> Result<StoredProfile, String> {
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let open = match &profile.id {
        Some(id) => sessions.map.read().await.values().any(|s| &s.profile.id == id),
        None => false,
    };
    let store = Arc::clone(&store);
    blocking(move || {
        let existing = match &profile.id {
            Some(id) => Some(store.get(id)?.ok_or_else(|| format!("no stored connection {id}"))?),
            None => None,
        };
        let moved = existing
            .as_ref()
            .is_some_and(|e| e.address() != address(profile.socket.as_deref(), profile.sentinel.as_ref(), &profile.host, profile.port));
        if moved && open {
            return Err("disconnect before you change the address".into());
        }
        let mut stored = stored_from(profile, existing.as_ref())?;
        match password.as_deref() {
            None => {}
            Some("") => {
                if stored.password_saved {
                    secrets::delete(&stored.id)?;
                }
                stored.password_saved = false;
            }
            Some(p) => {
                secrets::set(&stored.id, p)?;
                stored.password_saved = true;
            }
        }
        let had_secret = existing.as_ref().is_some_and(|e| e.ssh_secret_saved);
        let wants_secret = stored.ssh.as_ref().is_some_and(StoredSsh::keeps_secret);
        let account = secrets::ssh_account(&stored.id);
        match ssh_secret.as_deref() {
            _ if !wants_secret => {
                if had_secret {
                    secrets::delete(&account)?;
                }
                stored.ssh_secret_saved = false;
            }
            None => stored.ssh_secret_saved = had_secret,
            Some("") => {
                if had_secret {
                    secrets::delete(&account)?;
                }
                stored.ssh_secret_saved = false;
            }
            Some(secret) => {
                secrets::set(&account, secret)?;
                stored.ssh_secret_saved = true;
            }
        }
        let had_secret = existing.as_ref().is_some_and(|e| e.sentinel_secret_saved);
        let account = secrets::sentinel_account(&stored.id);
        match sentinel_secret.as_deref() {
            None if stored.sentinel.is_some() => stored.sentinel_secret_saved = had_secret,
            Some(secret) if stored.sentinel.is_some() && !secret.is_empty() => {
                secrets::set(&account, secret)?;
                stored.sentinel_secret_saved = true;
            }
            _ => {
                if had_secret {
                    secrets::delete(&account)?;
                }
                stored.sentinel_secret_saved = false;
            }
        }
        store.upsert(stored.clone())?;
        if moved {
            remove_index(&cache_dir, &stored.id)?;
        }
        tracing::info!(id = %stored.id, name = %stored.name, new = existing.is_none(), moved, "stored connection saved");
        Ok(stored)
    })
    .await
}

/// Delete a stored connection with its keychain entry and index folder.
#[tauri::command]
pub async fn profile_delete(
    app: AppHandle,
    sessions: State<'_, Sessions>,
    store: State<'_, Arc<ProfileStore>>,
    id: String,
) -> Result<(), String> {
    refuse_if_open(&sessions, &id, "delete this connection").await?;
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let store = Arc::clone(&store);
    blocking(move || {
        let Some(removed) = store.remove(&id)? else {
            return Err(format!("no stored connection {id}"));
        };
        if removed.password_saved
            && let Err(e) = secrets::delete(&id)
        {
            tracing::warn!(%id, "keychain entry not removed: {e}");
        }
        if removed.ssh_secret_saved
            && let Err(e) = secrets::delete(&secrets::ssh_account(&id))
        {
            tracing::warn!(%id, "keychain entry of the SSH tunnel not removed: {e}");
        }
        if removed.sentinel_secret_saved
            && let Err(e) = secrets::delete(&secrets::sentinel_account(&id))
        {
            tracing::warn!(%id, "keychain entry of the sentinels not removed: {e}");
        }
        remove_index(&cache_dir, &id)?;
        tracing::info!(%id, name = %removed.name, "stored connection deleted");
        Ok(())
    })
    .await
}

/// Drop the index folder of a stored connection; the next connect rescans.
#[tauri::command]
pub async fn profile_clear_index(app: AppHandle, sessions: State<'_, Sessions>, id: String) -> Result<(), String> {
    refuse_if_open(&sessions, &id, "clear its index").await?;
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    blocking(move || remove_index(&cache_dir, &id)).await
}

/// An index folder that belongs to no stored connection: a connect by URL
/// leaves one per server and database (`host_port_db`), and a profile
/// whose delete failed half way leaves its UUID folder.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OrphanIndex {
    name: String,
    bytes: u64,
}

/// The folders under `indexes/` whose name is not in `stored`, by name.
fn orphan_indexes(cache_dir: &Path, stored: &[String]) -> Vec<OrphanIndex> {
    let Ok(entries) = std::fs::read_dir(cache_dir.join("indexes")) else {
        return Vec::new();
    };
    let mut out: Vec<OrphanIndex> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .filter(|(name, _)| !stored.contains(name))
        .map(|(name, path)| OrphanIndex {
            bytes: dir_size(&path),
            name,
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Delete one orphan folder. The name has to be one the listing shows, so
/// nothing the webview sends can name a path outside `indexes/` or the
/// folder of a stored connection.
fn remove_orphan_index(cache_dir: &Path, stored: &[String], name: &str) -> Result<(), String> {
    if !orphan_indexes(cache_dir, stored).iter().any(|o| o.name == name) {
        return Err(format!("no such index folder: {name:?}"));
    }
    let dir = cache_dir.join("indexes").join(name);
    std::fs::remove_dir_all(&dir).map_err(|e| format!("could not delete {}: {e}", dir.display()))
}

#[tauri::command]
pub async fn indexes_orphans(app: AppHandle, store: State<'_, Arc<ProfileStore>>) -> Result<Vec<OrphanIndex>, String> {
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let store = Arc::clone(&store);
    blocking(move || {
        let stored: Vec<String> = store.list()?.into_iter().map(|p| p.id).collect();
        Ok(orphan_indexes(&cache_dir, &stored))
    })
    .await
}

#[tauri::command]
pub async fn index_orphan_clear(
    app: AppHandle,
    sessions: State<'_, Sessions>,
    store: State<'_, Arc<ProfileStore>>,
    name: String,
) -> Result<(), String> {
    refuse_if_open(&sessions, &name, "clear its index").await?;
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let store = Arc::clone(&store);
    blocking(move || {
        let stored: Vec<String> = store.list()?.into_iter().map(|p| p.id).collect();
        remove_orphan_index(&cache_dir, &stored, &name)
    })
    .await
}

/// The format number of an export file; a file with a higher one was
/// written by a newer version and is not guessed at.
const EXPORT_VERSION: u32 = 1;

/// An export file. The entries are read one by one, so that one this
/// version cannot use does not keep the others out.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportFile {
    keyfold_connections: u32,
    connections: Vec<serde_json::Value>,
}

impl From<&StoredProfile> for ProfileInput {
    /// What an export holds of a stored connection: no id, and by the
    /// shape of the type no secret and no keychain flag.
    fn from(p: &StoredProfile) -> ProfileInput {
        ProfileInput {
            id: None,
            name: p.name.clone(),
            group: p.group.clone(),
            host: p.host.clone(),
            port: p.port,
            socket: p.socket.clone(),
            sentinel: p.sentinel.clone(),
            db: p.db,
            username: p.username.clone(),
            tls: p.tls,
            tls_insecure: p.tls_insecure,
            tls_files: p.tls_files.clone(),
            tag: p.tag.clone(),
            scan_profile: p.scan_profile.clone(),
            scan_target: p.scan_target.clone(),
            ephemeral_index: p.ephemeral_index,
            index_mode: p.index_mode.clone(),
            ssh: p.ssh.clone(),
        }
    }
}

/// The text of an export file for these connections.
fn export_text(profiles: &[StoredProfile]) -> Result<String, String> {
    let connections = profiles
        .iter()
        .map(|p| serde_json::to_value(ProfileInput::from(p)).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    serde_json::to_string_pretty(&ExportFile {
        keyfold_connections: EXPORT_VERSION,
        connections,
    })
    .map_err(|e| e.to_string())
}

/// An entry of an import file that was left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    name: String,
    reason: String,
}

/// The connections of an export file, each under a new id and with no
/// secret stored. `taken` are the names in use: an imported connection
/// whose name is one of them is marked "(imported)", so the two can be
/// told apart. An entry that cannot be used is skipped with the reason.
fn import_text(text: &str, taken: &[String]) -> Result<(Vec<StoredProfile>, Vec<Skipped>), String> {
    let file: ExportFile = serde_json::from_str(text).map_err(|e| format!("not a file of Keyfold connections: {e}"))?;
    if file.keyfold_connections > EXPORT_VERSION {
        return Err(format!(
            "the file was written by a newer version of the app (format {})",
            file.keyfold_connections
        ));
    }
    let mut taken: Vec<String> = taken.to_vec();
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    for (i, entry) in file.connections.into_iter().enumerate() {
        let name = entry
            .get("name")
            .and_then(|n| n.as_str())
            .map_or_else(|| format!("entry {}", i + 1), str::to_string);
        let parsed = serde_json::from_value::<ProfileInput>(entry)
            .map_err(|e| e.to_string())
            .and_then(|input| stored_from(ProfileInput { id: None, ..input }, None));
        match parsed {
            Ok(mut profile) => {
                if taken.contains(&profile.name) {
                    let base = format!("{} (imported)", profile.name);
                    profile.name = std::iter::once(base.clone())
                        .chain((2..).map(|n| format!("{base} {n}")))
                        .find(|candidate| !taken.contains(candidate))
                        .expect("the numbers do not run out");
                }
                taken.push(profile.name.clone());
                added.push(profile);
            }
            Err(reason) => skipped.push(Skipped { name, reason }),
        }
    }
    Ok((added, skipped))
}

/// Write an export of `profiles` to `path`, readable by the user alone:
/// it names hosts, users and key files.
fn export_to(path: &Path, profiles: &[StoredProfile]) -> Result<(), String> {
    let text = export_text(profiles)?;
    let fail = |e: std::io::Error| format!("could not write {}: {e}", path.display());
    keyfold_core::private::create_file(path).map_err(fail)?;
    std::fs::write(path, text).map_err(fail)
}

/// What an import did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    /// The file that was read.
    path: String,
    added: usize,
    skipped: Vec<Skipped>,
}

/// Read an export file into the store. Stored connections are never
/// changed: everything in the file is added at the end.
fn import_from(path: &Path, store: &ProfileStore) -> Result<ImportReport, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let taken: Vec<String> = store.list()?.into_iter().map(|p| p.name).collect();
    let (added, skipped) = import_text(&text, &taken)?;
    let count = added.len();
    if count > 0 {
        store.append(added)?;
    }
    Ok(ImportReport {
        path: path.to_string_lossy().into_owned(),
        added: count,
        skipped,
    })
}

/// Ask where to save and export stored connections there: those named by
/// `ids`, or all. The file holds no secret. `None`: the dialog was closed.
#[tauri::command]
pub async fn profiles_export(
    app: AppHandle,
    store: State<'_, Arc<ProfileStore>>,
    ids: Option<Vec<String>>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let store = Arc::clone(&store);
    let profiles = blocking(move || {
        let all = store.list()?;
        Ok(match ids {
            Some(ids) => all.into_iter().filter(|p| ids.contains(&p.id)).collect::<Vec<_>>(),
            None => all,
        })
    })
    .await?;
    if profiles.is_empty() {
        return Err("there is no connection to export".into());
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Export connections")
        .set_file_name("keyfold-connections.json")
        .add_filter("Keyfold connections", &["json"])
        .save_file(move |picked| {
            let _ = tx.send(picked);
        });
    let Some(picked) = rx.await.map_err(|_| "the file dialog went away".to_string())? else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| e.to_string())?;
    blocking(move || {
        export_to(&path, &profiles)?;
        tracing::info!(path = %path.display(), count = profiles.len(), "connections exported");
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
}

/// Ask for an export file and add its connections. `None`: the dialog was
/// closed.
#[tauri::command]
pub async fn profiles_import(app: AppHandle, store: State<'_, Arc<ProfileStore>>) -> Result<Option<ImportReport>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Import connections")
        .add_filter("Keyfold connections", &["json"])
        .pick_file(move |picked| {
            let _ = tx.send(picked);
        });
    let Some(picked) = rx.await.map_err(|_| "the file dialog went away".to_string())? else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(|e| e.to_string())?;
    let store = Arc::clone(&store);
    blocking(move || {
        let report = import_from(&path, &store)?;
        tracing::info!(path = %path.display(), added = report.added, skipped = report.skipped.len(), "connections imported");
        Ok(Some(report))
    })
    .await
}

/// The name of a copy: "orders (copy)", then "orders (copy 2)" and so on,
/// whichever no stored connection has yet.
fn copy_name(name: &str, taken: &[StoredProfile]) -> String {
    let free = |candidate: &String| !taken.iter().any(|p| &p.name == candidate);
    std::iter::once(format!("{name} (copy)"))
        .chain((2..).map(|n| format!("{name} (copy {n})")))
        .find(free)
        .expect("the numbers do not run out")
}

/// Copy a stored connection: everything but its id, its name and its
/// index. The copy stands directly after the original, in the same group.
/// Its secrets are copied in the keychain entry by entry; one that cannot
/// be copied is simply not there, and is asked for at the first connect.
#[tauri::command]
pub async fn profile_duplicate(store: State<'_, Arc<ProfileStore>>, id: String) -> Result<StoredProfile, String> {
    let store = Arc::clone(&store);
    blocking(move || {
        let original = store.get(&id)?.ok_or_else(|| format!("no stored connection {id}"))?;
        let mut copy = StoredProfile {
            id: uuid::Uuid::new_v4().hyphenated().to_string(),
            name: copy_name(&original.name, &store.list()?),
            ..original.clone()
        };
        let carry = |saved: bool, from: &str, to: &str| -> bool {
            if !saved {
                return false;
            }
            match secrets::get(from).and_then(|s| s.map(|s| secrets::set(to, &s)).transpose()) {
                Ok(Some(())) => true,
                Ok(None) => false,
                Err(e) => {
                    tracing::warn!(%id, "a secret was not copied to the duplicate: {e}");
                    false
                }
            }
        };
        copy.password_saved = carry(original.password_saved, &original.id, &copy.id);
        copy.ssh_secret_saved = carry(
            original.ssh_secret_saved,
            &secrets::ssh_account(&original.id),
            &secrets::ssh_account(&copy.id),
        );
        copy.sentinel_secret_saved = carry(
            original.sentinel_secret_saved,
            &secrets::sentinel_account(&original.id),
            &secrets::sentinel_account(&copy.id),
        );
        store.insert_after(&original.id, copy.clone())?;
        tracing::info!(from = %original.id, id = %copy.id, name = %copy.name, "stored connection duplicated");
        Ok(copy)
    })
    .await
}

/// Move a stored connection up or down within its group. Nothing happens
/// at the end of the group.
#[tauri::command]
pub async fn profile_move(store: State<'_, Arc<ProfileStore>>, id: String, up: bool) -> Result<(), String> {
    let store = Arc::clone(&store);
    blocking(move || store.shift(&id, up).map(|_| ())).await
}

/// The editor's fields from a pasted `redis://` or `valkey://` URL.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UrlParts {
    name: String,
    host: String,
    port: u16,
    socket: Option<String>,
    db: i64,
    username: Option<String>,
    password: Option<String>,
    tls: bool,
    tls_insecure: bool,
}

#[tauri::command]
pub fn profile_from_url(url: String) -> Result<UrlParts, String> {
    let p = Profile::from_url(url.trim()).map_err(|e| e.to_string())?;
    let socket = p.socket.as_ref().map(|s| s.to_string_lossy().into_owned());
    Ok(UrlParts {
        name: p.addr().to_string(),
        host: if socket.is_some() { "127.0.0.1".into() } else { p.host },
        port: if socket.is_some() { 6379 } else { p.port },
        socket,
        db: p.db,
        username: p.username,
        password: p.password,
        tls: p.tls,
        tls_insecure: p.tls_insecure,
    })
}

/// Connect a stored profile: its password comes from the keychain, its
/// index lives in the folder named by its id.
#[tauri::command]
pub async fn connect_profile(
    app: AppHandle,
    sessions: State<'_, Sessions>,
    store: State<'_, Arc<ProfileStore>>,
    profile_id: String,
) -> Result<ConnectionDto, String> {
    let store = Arc::clone(&store);
    let wanted = profile_id.clone();
    let known_hosts = known_hosts_file(&app)?;
    let (mut profile, password_missing) = blocking(move || {
        let stored = store.get(&wanted)?.ok_or_else(|| format!("no stored connection {wanted}"))?;
        stored.to_profile_from_keychain(Some(known_hosts))
    })
    .await?;
    if password_missing {
        let question = keyfold_core::prompt::Question::secret(
            format!("Password for {}", profile.name),
            "It is no longer in the OS keychain. What you enter is used for this session; edit the connection to store it again.",
            "Password",
        );
        let answer = match crate::prompts::prompter() {
            Some(prompter) => prompter.ask(question).await,
            None => None,
        };
        let Some(password) = answer.and_then(|mut a| a.pop()) else {
            return Err(format!(
                "the password of {:?} is no longer in the OS keychain; edit the connection and enter it again",
                profile.name
            ));
        };
        profile.password = Some(password);
    }
    let cache_dir = app.path().app_cache_dir().map_err(|e| e.to_string())?;
    let id = sessions.new_id();
    let session = Arc::new(Session::open_profile(id, profile, cache_dir, None).await?);
    let settings = crate::prepare(&app, &session).await;
    adopt(&app, &sessions, Arc::clone(&session)).await?;
    crate::resume(&app, &session, &settings).await;
    session.dto().await
}

/// SSH host keys the user accepted live in the app's own file (CONCEPT
/// 3.4); the user's `~/.ssh/known_hosts` is read, never written.
pub fn known_hosts_file(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(|e| e.to_string())?.join("known_hosts"))
}

/// A host key the user read and accepted, as a connect reported it
/// (`ssh-host-key-unknown`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyInput {
    host: String,
    port: u16,
    fingerprint: String,
    openssh: String,
}

/// Record an SSH host key the user accepted. A key that differs from one
/// on record is never offered, so this only ever adds a first key.
#[tauri::command]
pub async fn ssh_trust(app: AppHandle, key: HostKeyInput) -> Result<(), String> {
    let file = known_hosts_file(&app)?;
    blocking(move || {
        let key = keyfold_core::tunnel::HostKey {
            host: key.host,
            port: key.port,
            fingerprint: key.fingerprint,
            openssh: key.openssh,
            changed: false,
        };
        keyfold_core::tunnel::trust_host_key(&file, &key).map_err(|e| e.to_string())?;
        tracing::info!(host = %key.host, port = key.port, fingerprint = %key.fingerprint, "ssh host key trusted");
        Ok(())
    })
    .await
}

/// A host whose SSH key the user accepted, for the list in the preferences.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedHostDto {
    host: String,
    port: u16,
    fingerprint: String,
}

/// The SSH hosts the app trusts on the user's word (its own file; the
/// user's `~/.ssh/known_hosts` is not listed, the app never writes it).
#[tauri::command]
pub async fn ssh_known_hosts(app: AppHandle) -> Result<Vec<TrustedHostDto>, String> {
    let file = known_hosts_file(&app)?;
    blocking(move || {
        let hosts = keyfold_core::tunnel::trusted_hosts(&file).map_err(|e| e.to_string())?;
        Ok(hosts
            .into_iter()
            .map(|h| TrustedHostDto {
                host: h.host,
                port: h.port,
                fingerprint: h.fingerprint,
            })
            .collect())
    })
    .await
}

/// Forget a trusted SSH host: its key is asked about again at the next
/// connect. This is how a key that was replaced on purpose is let in.
#[tauri::command]
pub async fn ssh_forget(app: AppHandle, host: String, port: u16) -> Result<(), String> {
    let file = known_hosts_file(&app)?;
    blocking(move || {
        let removed = keyfold_core::tunnel::forget_host_key(&file, &host, port).map_err(|e| e.to_string())?;
        tracing::info!(%host, port, removed, "ssh host key forgotten");
        Ok(())
    })
    .await
}

/// Let the user pick a file (a key, a certificate) and return its path.
/// The webview gets the path as text and reads nothing itself.
#[tauri::command]
pub async fn choose_file(app: AppHandle, title: String) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file().set_title(title);
    if let Some(home) = std::env::home_dir() {
        let ssh = home.join(".ssh");
        dialog = dialog.set_directory(if ssh.is_dir() { ssh } else { home });
    }
    dialog.pick_file(move |picked| {
        let _ = tx.send(picked);
    });
    let picked = rx.await.map_err(|_| "the file dialog went away".to_string())?;
    match picked {
        None => Ok(None),
        Some(file) => Ok(Some(file.into_path().map_err(|e| e.to_string())?.to_string_lossy().into_owned())),
    }
}

/// Keep a header change to the scan options on the stored profile, when
/// the session runs on one.
pub async fn remember_scan_options(store: &Arc<ProfileStore>, profile_id: &str, profile: ScanProfile, target: ScanTarget) {
    let store = Arc::clone(store);
    let id = profile_id.to_string();
    let saved = blocking(move || {
        store.update(&id, |p| {
            p.scan_profile = Some(profile.as_str().to_string());
            p.scan_target = target.as_str().to_string();
        })
    })
    .await;
    if let Err(e) = saved {
        tracing::warn!("scan options not saved on the profile: {e}");
    }
}

/// Keep a change of the index mode on the stored profile, when the
/// session runs on one.
pub async fn remember_index_mode(store: &Arc<ProfileStore>, profile_id: &str, mode: Option<IndexMode>) {
    let store = Arc::clone(store);
    let id = profile_id.to_string();
    let saved = blocking(move || store.update(&id, |p| p.index_mode = mode.map(|m| m.as_str().to_string()))).await;
    if let Err(e) = saved {
        tracing::warn!("index mode not saved on the profile: {e}");
    }
}

/// The settings of a session's stored connection for its database; the
/// defaults for a connect by URL, which has none.
pub async fn session_settings(store: &Arc<ProfileStore>, profile_id: &str, db: i64) -> SessionSettings {
    let store = Arc::clone(store);
    let id = profile_id.to_string();
    match blocking(move || store.get(&id)).await {
        Ok(Some(p)) => p.session_settings(db),
        Ok(None) => SessionSettings::default(),
        Err(e) => {
            tracing::warn!("stored settings not read: {e}");
            SessionSettings::default()
        }
    }
}

/// Keep the trigram switch on the stored profile, when the session runs
/// on one.
pub async fn remember_substring_index(store: &Arc<ProfileStore>, profile_id: &str, on: bool) {
    let store = Arc::clone(store);
    let id = profile_id.to_string();
    if let Err(e) = blocking(move || store.update(&id, |p| p.substring_index = on)).await {
        tracing::warn!("trigram setting not saved on the profile: {e}");
    }
}

/// Keep the live-updates switch on the stored profile, when the session
/// runs on one.
pub async fn remember_live(store: &Arc<ProfileStore>, profile_id: &str, on: bool) {
    let store = Arc::clone(store);
    let id = profile_id.to_string();
    if let Err(e) = blocking(move || store.update(&id, |p| p.live = on)).await {
        tracing::warn!("live setting not saved on the profile: {e}");
    }
}

/// Keep a fold rule of one level on the stored profile, when the session
/// runs on one. `rule` is `force` or `forbid`; anything else removes the
/// level's rule.
pub async fn remember_fold_rule(
    store: &Arc<ProfileStore>,
    profile_id: &str,
    db: i64,
    prefix: String,
    prefix_raw: Option<String>,
    rule: String,
) {
    let store = Arc::clone(store);
    let id = profile_id.to_string();
    let saved = blocking(move || store.update(&id, |p| p.set_fold_rule(db, prefix, prefix_raw, &rule))).await;
    if let Err(e) = saved {
        tracing::warn!("fold rule not saved on the profile: {e}");
    }
}

impl StoredProfile {
    fn set_fold_rule(&mut self, db: i64, prefix: String, prefix_raw: Option<String>, rule: &str) {
        self.fold_rules
            .retain(|r| !(r.db == db && r.prefix == prefix && r.prefix_raw == prefix_raw));
        if rule == "force" || rule == "forbid" {
            self.fold_rules.push(StoredFoldRule {
                db,
                prefix,
                prefix_raw,
                rule: rule.to_string(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> (ProfileStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("keyfold-profiles-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (ProfileStore::new(dir.join("data").join("profiles.json")), dir)
    }

    fn sample(id: &str, name: &str) -> StoredProfile {
        StoredProfile {
            id: id.into(),
            name: name.into(),
            group: None,
            host: "cache.example".into(),
            port: 6380,
            socket: None,
            sentinel: None,
            sentinel_secret_saved: false,
            db: 2,
            username: Some("browser".into()),
            tls: true,
            tls_insecure: false,
            tls_files: StoredTlsFiles::default(),
            tag: "staging".into(),
            scan_profile: None,
            scan_target: "auto".into(),
            ephemeral_index: None,
            index_mode: None,
            password_saved: true,
            ssh: None,
            ssh_secret_saved: false,
            substring_index: false,
            live: false,
            fold_rules: Vec::new(),
        }
    }

    #[test]
    fn the_index_mode_is_optional_and_normalised() {
        let mut p = sample("a", "A");
        assert_eq!(
            p.clone().validated().unwrap().to_profile_with(None, None, None).unwrap().index_mode,
            None
        );
        p.index_mode = Some("on-demand".into());
        let v = p.validated().unwrap();
        assert_eq!(v.index_mode.as_deref(), Some("onDemand"));
        assert_eq!(v.to_profile_with(None, None, None).unwrap().index_mode, Some(IndexMode::OnDemand));
        let mut bad = sample("a", "A");
        bad.index_mode = Some("some".into());
        assert!(bad.validated().is_err());
        let old: StoredProfile = serde_json::from_str(r#"{"id":"x","name":"n","host":"h","port":1,"tag":"dev"}"#).unwrap();
        assert_eq!(old.index_mode, None);
    }

    #[test]
    fn the_ssh_tunnel_of_a_profile_is_checked_and_carries_no_secret() {
        use keyfold_core::tunnel::SshAuth;
        let ssh = |auth: &str, key: Option<&str>| StoredSsh {
            host: " bastion.example ".into(),
            port: Some(2222),
            user: " ops ".into(),
            use_config: false,
            jump: None,
            auth: auth.into(),
            key_path: key.map(str::to_string),
            cert_path: Some(" /keys/id-cert.pub ".into()),
        };
        let mut p = sample("a", "A");
        p.ssh = Some(ssh("key", Some("/keys/id_ed25519")));
        p.ssh_secret_saved = true;
        let v = p.clone().validated().unwrap();
        let s = v.ssh.clone().unwrap();
        assert_eq!((s.host.as_str(), s.user.as_str(), s.port), ("bastion.example", "ops", Some(2222)));
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("id_ed25519") && json.contains("\"sshSecretSaved\":true"), "{json}");
        let profile = v
            .to_profile_with(None, Some("the passphrase".into()), Some("/data/known_hosts".into()))
            .unwrap();
        let config = profile.ssh.unwrap();
        assert_eq!(
            config.auth,
            SshAuth::KeyFile {
                path: "/keys/id_ed25519".into(),
                passphrase: Some("the passphrase".into()),
                certificate: Some("/keys/id-cert.pub".into()),
            }
        );
        assert_eq!(config.known_hosts.as_deref(), Some(std::path::Path::new("/data/known_hosts")));
        assert!(!format!("{config:?}").contains("the passphrase"));

        for auth in ["agent", "interactive"] {
            p.ssh = Some(ssh(auth, Some("ignored")));
            let v = p.clone().validated().unwrap();
            let s = v.ssh.as_ref().unwrap();
            assert!(!v.ssh_secret_saved && s.key_path.is_none() && s.cert_path.is_none(), "{auth}");
        }
        assert_eq!(
            p.clone()
                .validated()
                .unwrap()
                .to_profile_with(None, None, None)
                .unwrap()
                .ssh
                .unwrap()
                .auth,
            SshAuth::Interactive
        );
        p.ssh = Some(ssh("password", None));
        let v = p.clone().validated().unwrap();
        assert!(v.ssh_secret_saved, "a stored password stays stored");
        assert_eq!(
            v.to_profile_with(None, None, None).unwrap().ssh.unwrap().auth,
            SshAuth::Password(None)
        );
        assert_eq!(
            v.to_profile_with(None, Some("pw".into()), None).unwrap().ssh.unwrap().auth,
            SshAuth::Password(Some("pw".into()))
        );

        for bad in [
            ssh("key", None),
            ssh("telnet", None),
            StoredSsh {
                user: " ".into(),
                ..ssh("agent", None)
            },
            StoredSsh {
                port: Some(0),
                ..ssh("agent", None)
            },
            StoredSsh {
                jump: Some("first,@second".into()),
                ..ssh("agent", None)
            },
            StoredSsh {
                host: "a b".into(),
                ..ssh("agent", None)
            },
        ] {
            p.ssh = Some(bad.clone());
            assert!(p.clone().validated().is_err(), "{bad:?}");
        }
        p.ssh = None;
        assert!(!p.clone().validated().unwrap().ssh_secret_saved);
        let old: StoredProfile = serde_json::from_str(r#"{"id":"x","name":"n","host":"h","port":1,"tag":"dev"}"#).unwrap();
        assert!(old.ssh.is_none() && !old.ssh_secret_saved);
        assert_eq!(secrets::ssh_account("6f1c"), "6f1c:ssh");
    }

    #[test]
    fn profiles_survive_a_reopen_in_order() {
        let (store, dir) = temp_store("roundtrip");
        assert!(store.list().unwrap().is_empty(), "no file yet is an empty list");
        store.upsert(sample("a", "orders")).unwrap();
        store.upsert(sample("b", "sessions")).unwrap();
        store
            .upsert(StoredProfile {
                name: "orders (eu)".into(),
                ..sample("a", "")
            })
            .unwrap();

        let reopened = ProfileStore::new(dir.join("data").join("profiles.json"));
        let names: Vec<String> = reopened.list().unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["orders (eu)", "sessions"], "an update keeps its place");

        assert!(reopened.update("b", |p| p.scan_target = "replica".into()).unwrap());
        assert!(!reopened.update("missing", |_| ()).unwrap());
        assert_eq!(reopened.get("b").unwrap().unwrap().scan_target, "replica");
        assert_eq!(reopened.remove("a").unwrap().map(|p| p.id).as_deref(), Some("a"));
        assert!(reopened.remove("a").unwrap().is_none());
        assert_eq!(reopened.list().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn rule(db: i64, prefix: &str, rule: &str) -> StoredFoldRule {
        StoredFoldRule {
            db,
            prefix: prefix.into(),
            prefix_raw: None,
            rule: rule.into(),
        }
    }

    /// What is set where it is used (CONCEPT 3.3, 5.6, 7) is kept with
    /// the connection: a file from before has none of it, a save from the
    /// editor does not lose it, and an export does not carry it.
    #[test]
    fn the_settings_of_a_connection_are_kept_with_it() {
        let old: StoredProfile = serde_json::from_str(r#"{"id":"x","name":"n","host":"h","port":1,"tag":"dev"}"#).unwrap();
        assert!(!old.substring_index && !old.live && old.fold_rules.is_empty());
        assert_eq!(old.session_settings(0), SessionSettings::default());

        let stored = StoredProfile {
            substring_index: true,
            live: true,
            fold_rules: vec![rule(0, "user:", "forbid"), rule(2, "user:", "force")],
            ..sample("a", "orders")
        };
        let session = stored.to_profile_with(None, None, None).unwrap();
        assert!(session.substring_index && session.live);

        let (store, dir) = temp_store("settings");
        store.upsert(stored.clone()).unwrap();
        let reopened = ProfileStore::new(dir.join("data").join("profiles.json"));
        assert_eq!(reopened.get("a").unwrap().unwrap(), stored);

        let edited = stored_from(
            ProfileInput {
                name: "orders (eu)".into(),
                ..ProfileInput::from(&stored)
            },
            Some(&stored),
        )
        .unwrap();
        assert_eq!(edited.name, "orders (eu)");
        assert!(edited.substring_index && edited.live);
        assert_eq!(edited.fold_rules, stored.fold_rules);
        let fresh = stored_from(ProfileInput::from(&stored), None).unwrap();
        assert!(!fresh.substring_index && !fresh.live && fresh.fold_rules.is_empty());

        let text = export_text(std::slice::from_ref(&stored)).unwrap();
        for absent in ["substringIndex", "live", "foldRules"] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fold_rules_are_per_database_and_one_per_level() {
        let mut p = sample("a", "orders");
        p.set_fold_rule(0, "user:".into(), None, "force");
        p.set_fold_rule(0, "user:".into(), None, "forbid");
        p.set_fold_rule(2, "user:".into(), None, "force");
        p.set_fold_rule(0, "bin:\\xff:".into(), Some("62696e3aff3a".into()), "force");
        p.set_fold_rule(0, "order:".into(), None, "sometimes");
        assert_eq!(p.fold_rules.len(), 3);

        use keyfold_core::fold::Override;
        let mut zero = p.session_settings(0).fold_rules;
        zero.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            zero,
            [(b"bin:\xff:".to_vec(), Override::Force), (b"user:".to_vec(), Override::Forbid)]
        );
        assert_eq!(p.session_settings(2).fold_rules, [(b"user:".to_vec(), Override::Force)]);
        assert!(p.session_settings(5).fold_rules.is_empty());

        p.set_fold_rule(0, "user:".into(), None, "none");
        assert_eq!(p.session_settings(0).fold_rules.len(), 1);
        assert_eq!(p.session_settings(2).fold_rules.len(), 1, "another database keeps its rule");

        p.fold_rules.push(rule(0, "odd:", "maybe"));
        p.fold_rules.push(StoredFoldRule {
            prefix_raw: Some("zz".into()),
            ..rule(0, "bad:", "force")
        });
        assert_eq!(p.session_settings(0).fold_rules.len(), 1, "what cannot be read is left out");
    }

    #[tokio::test]
    async fn a_change_where_it_is_used_reaches_the_stored_connection() {
        let (store, dir) = temp_store("remember");
        store.upsert(sample("a", "orders")).unwrap();
        let store = Arc::new(store);
        remember_substring_index(&store, "a", true).await;
        remember_live(&store, "a", true).await;
        remember_fold_rule(&store, "a", 3, "user:".into(), None, "forbid".into()).await;
        let got = session_settings(&store, "a", 3).await;
        assert!(got.substring_index && got.live);
        assert_eq!(got.fold_rules, [(b"user:".to_vec(), keyfold_core::fold::Override::Forbid)]);

        remember_live(&store, "a", false).await;
        remember_fold_rule(&store, "a", 3, "user:".into(), None, "none".into()).await;
        let got = session_settings(&store, "a", 3).await;
        assert!(got.substring_index && !got.live && got.fold_rules.is_empty());

        remember_live(&store, "127.0.0.1_6379_0", true).await;
        assert_eq!(session_settings(&store, "127.0.0.1_6379_0", 0).await, SessionSettings::default());
        assert_eq!(store.list().unwrap().len(), 1, "a connect by URL stores nothing");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_file_holds_no_password_and_is_private() {
        let (store, dir) = temp_store("private");
        store.upsert(sample("a", "orders")).unwrap();
        let path = dir.join("data").join("profiles.json");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"passwordSaved\": true"));
        assert!(!text.to_lowercase().contains("\"password\""), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_newer_or_broken_file_is_refused_not_overwritten() {
        let (store, dir) = temp_store("newer");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let path = dir.join("data").join("profiles.json");
        std::fs::write(&path, r#"{"version": 99, "profiles": []}"#).unwrap();
        assert!(store.list().unwrap_err().contains("newer version"));
        assert!(store.upsert(sample("a", "orders")).is_err());
        assert!(std::fs::read_to_string(&path).unwrap().contains("99"));
        std::fs::write(&path, "not json").unwrap();
        assert!(store.upsert(sample("a", "orders")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_replaces_host_and_port_and_takes_no_tls_or_tunnel() {
        let with = |socket: &str| StoredProfile {
            socket: Some(socket.into()),
            host: "".into(),
            ..sample("a", "A")
        };
        let v = with(" /run/valkey.sock ").validated().unwrap();
        assert_eq!((v.socket.as_deref(), v.tls), (Some("/run/valkey.sock"), false));
        let p = v.to_profile_with(None, None, None).unwrap();
        assert_eq!(
            (p.host.as_str(), p.port, p.addr().to_string().as_str()),
            ("/run/valkey.sock", 0, "/run/valkey.sock")
        );
        assert_eq!(p.socket, Some(PathBuf::from("/run/valkey.sock")));
        assert_eq!(v.address(), "/run/valkey.sock");
        assert_ne!(v.address(), sample("a", "A").address());

        assert!(
            with("valkey.sock").validated().is_err(),
            "a relative path depends on where the app was started"
        );
        assert!(with("  ").validated().is_err());
        let tunnelled = StoredProfile {
            ssh: Some(StoredSsh {
                host: "b".into(),
                port: None,
                user: "u".into(),
                auth: "agent".into(),
                key_path: None,
                cert_path: None,
                use_config: false,
                jump: None,
            }),
            ..with("/run/valkey.sock")
        };
        assert!(tunnelled.validated().is_err());
    }

    #[test]
    fn a_connection_moves_among_those_of_its_group() {
        let (store, dir) = temp_store("shift");
        for (id, group) in [("a", None), ("x", Some("Shop")), ("b", None), ("y", Some("Shop")), ("c", None)] {
            store
                .upsert(StoredProfile {
                    group: group.map(str::to_string),
                    ..sample(id, id)
                })
                .unwrap();
        }
        let order = || store.list().unwrap().iter().map(|p| p.id.clone()).collect::<Vec<_>>().join("");
        assert!(store.shift("c", true).unwrap());
        assert_eq!(order(), "axcyb", "past the other group's entry, which stays where it is");
        assert!(store.shift("x", false).unwrap());
        assert_eq!(order(), "aycxb");
        assert!(!store.shift("a", true).unwrap());
        assert!(!store.shift("b", false).unwrap());
        assert!(!store.shift("y", true).unwrap());
        assert!(!store.shift("nobody", true).unwrap());
        assert_eq!(order(), "aycxb");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_gets_a_free_name_and_stands_after_its_original() {
        let (store, dir) = temp_store("copy");
        for (id, name) in [("a", "orders"), ("b", "stock"), ("c", "orders (copy)")] {
            store.upsert(sample(id, name)).unwrap();
        }
        let all = store.list().unwrap();
        assert_eq!(copy_name("stock", &all), "stock (copy)");
        assert_eq!(copy_name("orders", &all), "orders (copy 2)");
        assert_eq!(copy_name("orders (copy)", &all), "orders (copy) (copy)");

        store.insert_after("a", sample("a2", "orders (copy 2)")).unwrap();
        store.insert_after("gone", sample("z", "last")).unwrap();
        let order: Vec<String> = store.list().unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(order, ["a", "a2", "b", "c", "z"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_test_takes_what_was_typed_and_never_a_secret_being_removed() {
        assert_eq!(secret_for_test(Some("typed".into()), true, "x").unwrap().as_deref(), Some("typed"));
        assert_eq!(secret_for_test(Some(String::new()), true, "x").unwrap(), None);
        assert_eq!(secret_for_test(None, false, "x").unwrap(), None);
    }

    #[test]
    fn an_export_holds_what_the_editor_shows_and_no_more() {
        let stored = StoredProfile {
            group: Some("Shop".into()),
            password_saved: true,
            ssh_secret_saved: true,
            sentinel_secret_saved: true,
            ssh: Some(StoredSsh {
                host: "bastion".into(),
                port: None,
                user: "ops".into(),
                auth: "key".into(),
                key_path: Some("~/.ssh/id_work".into()),
                cert_path: None,
                use_config: true,
                jump: Some("gate".into()),
            }),
            ..sample("6f1c0c0e-0000-4000-8000-000000000001", "orders")
        };
        let text = export_text(std::slice::from_ref(&stored)).unwrap();
        for absent in ["6f1c0c0e", "\"id\"", "Saved", "password", "secret"] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
        assert!(
            text.contains("\"keyfoldConnections\": 1") && text.contains("~/.ssh/id_work"),
            "{text}"
        );

        let (added, skipped) = import_text(&text, &[]).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        let back = &added[0];
        assert!(uuid::Uuid::parse_str(&back.id).is_ok() && back.id != stored.id);
        assert!(!back.password_saved && !back.ssh_secret_saved && !back.sentinel_secret_saved);
        let same = StoredProfile {
            id: stored.id.clone(),
            password_saved: true,
            ssh_secret_saved: true,
            ..back.clone()
        };
        assert_eq!(same, stored.validated().unwrap());
    }

    #[test]
    fn an_import_adds_what_it_can_use_and_says_what_it_left_out() {
        let good = |name: &str| serde_json::to_value(ProfileInput::from(&sample("x", name))).unwrap();
        let mut bad_tag = good("broken");
        bad_tag["tag"] = "qa".into();
        let mut by_hand = good("orders");
        by_hand["tag"] = "Production".into();
        let mut with_id = good("stock");
        with_id["id"] = "6f1c0c0e-0000-4000-8000-000000000001".into();
        let file = serde_json::json!({
            "keyfoldConnections": 1,
            "connections": [by_hand, bad_tag, with_id, good("orders"), {"host": "h"}],
        })
        .to_string();
        let (added, skipped) = import_text(&file, &["orders".into(), "orders (imported)".into()]).unwrap();
        let names: Vec<&str> = added.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["orders (imported) 2", "stock", "orders (imported) 3"]);
        assert_eq!(added[0].tag, "prod");
        assert_ne!(
            added[1].id, "6f1c0c0e-0000-4000-8000-000000000001",
            "an id in the file is not taken over"
        );
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        assert_eq!(skipped[0].name, "broken");
        assert!(skipped[0].reason.contains("qa"), "{skipped:?}");
        assert_eq!(skipped[1].name, "entry 5");

        let newer = serde_json::json!({ "keyfoldConnections": 2, "connections": [] }).to_string();
        assert!(import_text(&newer, &[]).unwrap_err().contains("newer version"));
        assert!(import_text(r#"{"version":1,"profiles":[]}"#, &[]).is_err());
        assert!(import_text("not json", &[]).is_err());
    }

    #[test]
    fn an_export_file_is_private_and_an_import_never_touches_what_is_stored() {
        let (store, dir) = temp_store("export");
        store.upsert(sample("a", "orders")).unwrap();
        store.upsert(sample("b", "stock")).unwrap();
        let file = dir.join("out").join("connections.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        export_to(&file, &store.list().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let report = import_from(&file, &store).unwrap();
        assert_eq!((report.added, report.skipped.len()), (2, 0));
        let all = store.list().unwrap();
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["orders", "stock", "orders (imported)", "stock (imported)"]);
        assert_eq!((all[0].id.as_str(), all[1].id.as_str()), ("a", "b"));
        assert!(all[0].password_saved && !all[2].password_saved);
        assert!(import_from(&dir.join("no-such-file.json"), &store).is_err());
        assert_eq!(store.list().unwrap().len(), 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_group_name_is_trimmed_optional_and_short() {
        let with = |group: &str| StoredProfile {
            group: Some(group.into()),
            ..sample("a", "A")
        };
        assert_eq!(with("  Shop ").validated().unwrap().group.as_deref(), Some("Shop"));
        assert_eq!(with("   ").validated().unwrap().group, None);
        assert!(with(&"g".repeat(61)).validated().is_err());
        let old: StoredProfile = serde_json::from_str(r#"{"id":"a","name":"A","host":"h","port":6379,"tag":"dev"}"#).unwrap();
        assert_eq!(old.group, None);
    }

    #[test]
    fn jump_hosts_and_the_ssh_configuration_are_optional_extras() {
        let old: StoredSsh = serde_json::from_str(r#"{"host":"bastion","port":2200,"user":"ops","auth":"agent"}"#).unwrap();
        assert_eq!((old.port, old.use_config, old.jump.clone()), (Some(2200), false, None));
        let mut p = sample("a", "A");
        p.ssh = Some(StoredSsh {
            jump: Some(" first, admin@second:2222 ".into()),
            ..old.clone()
        });
        let v = p.clone().validated().unwrap();
        assert_eq!(v.ssh.as_ref().unwrap().jump.as_deref(), Some("first, admin@second:2222"));
        let config = v.to_profile_with(None, None, None).unwrap().ssh.unwrap();
        assert_eq!((config.host.as_str(), config.port, config.user.as_str()), ("bastion", 2200, "ops"));
        let jumps: Vec<String> = config.jumps.iter().map(|h| format!("{}:{}", h.host, h.port)).collect();
        assert_eq!(jumps, ["first:22", "second:2222"]);
        assert_eq!(config.jumps[1].user, "admin");

        let nameless = StoredSsh {
            user: " ".into(),
            port: None,
            ..old
        };
        p.ssh = Some(nameless.clone());
        assert!(p.clone().validated().is_err());
        p.ssh = Some(StoredSsh {
            use_config: true,
            ..nameless
        });
        let v = p.validated().unwrap();
        assert_eq!((v.ssh.as_ref().unwrap().user.as_str(), v.ssh.as_ref().unwrap().port), ("", None));
    }

    #[test]
    fn sentinels_replace_the_address_and_carry_no_password() {
        let with = |master: &str, nodes: &[&str]| StoredProfile {
            sentinel: Some(StoredSentinel {
                master: master.into(),
                nodes: nodes.iter().map(|n| n.to_string()).collect(),
                username: Some(" ".into()),
            }),
            sentinel_secret_saved: true,
            host: "".into(),
            ..sample("a", "A")
        };
        let v = with(" orders ", &[" s1.example:26379 ", "", "s2.example"]).validated().unwrap();
        let s = v.sentinel.clone().unwrap();
        assert_eq!((s.master.as_str(), s.username), ("orders", None));
        assert_eq!(s.nodes, ["s1.example:26379", "s2.example"]);
        let p = v.to_profile_with(Some("server-pw".into()), None, None).unwrap();
        let config = p.sentinel.unwrap();
        assert_eq!(
            config.nodes.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["s1.example:26379", "s2.example:26379"]
        );
        assert_eq!((config.master.as_str(), config.password), ("orders", None));
        assert_eq!((p.host.as_str(), p.port), ("orders", 0));
        assert_eq!(v.address(), with("orders", &["other:1"]).address());
        assert_ne!(v.address(), with("stock", &["s1.example:26379"]).address());
        assert!(serde_json::to_string(&v).unwrap().contains("sentinelSecretSaved"));

        assert!(with("", &["s1:26379"]).validated().is_err());
        assert!(with("orders", &[]).validated().is_err());
        assert!(with("orders", &["s1:port"]).validated().is_err());
        assert!(with("orders", &["s1:0"]).validated().is_err());
        let plain = StoredProfile {
            sentinel_secret_saved: true,
            ..sample("a", "A")
        }
        .validated()
        .unwrap();
        assert!(!plain.sentinel_secret_saved);
    }

    #[test]
    fn tls_files_need_tls_and_a_certificate_needs_its_key() {
        let files = |ca: &str, cert: &str, key: &str| StoredTlsFiles {
            ca: Some(ca.into()),
            cert: Some(cert.into()),
            key: Some(key.into()),
        };
        let with = |tls: bool, f: StoredTlsFiles| StoredProfile {
            tls,
            tls_files: f,
            ..sample("a", "A")
        };
        let v = with(true, files(" /etc/ca.pem ", " ", "")).validated().unwrap();
        assert_eq!(
            v.tls_files,
            StoredTlsFiles {
                ca: Some("/etc/ca.pem".into()),
                cert: None,
                key: None
            }
        );
        let v = with(true, files("", "~/c.pem", "~/k.pem")).validated().unwrap();
        let core = v.to_profile_with(None, None, None).unwrap().tls_files;
        assert_eq!(core.ca, None);
        assert_eq!(core.cert, std::env::home_dir().map(|h| h.join("c.pem")));
        assert!(with(true, files("", "c.pem", "")).validated().is_err());
        assert!(with(true, files("", "", "k.pem")).validated().is_err());
        let v = with(false, files("ca", "c", "k")).validated().unwrap();
        assert_eq!(v.tls_files, StoredTlsFiles::default());
        let old: StoredProfile = serde_json::from_str(r#"{"id":"a","name":"A","host":"h","port":6379,"tag":"dev","tls":true}"#).unwrap();
        assert_eq!(old.tls_files, StoredTlsFiles::default());
    }

    #[test]
    fn validation_trims_and_refuses_unusable_fields() {
        let ok = StoredProfile {
            name: "  orders ".into(),
            host: " cache.example ".into(),
            username: Some("  ".into()),
            tls: false,
            tls_insecure: true,
            ..sample("a", "")
        }
        .validated()
        .unwrap();
        assert_eq!(
            (ok.name.as_str(), ok.host.as_str(), ok.username, ok.tls_insecure),
            ("orders", "cache.example", None, false)
        );
        for bad in [
            StoredProfile {
                name: " ".into(),
                ..sample("a", "x")
            },
            StoredProfile {
                host: "".into(),
                ..sample("a", "x")
            },
            StoredProfile {
                host: "redis://h".into(),
                ..sample("a", "x")
            },
            StoredProfile {
                port: 0,
                ..sample("a", "x")
            },
            StoredProfile {
                db: -1,
                ..sample("a", "x")
            },
            StoredProfile {
                tag: "live".into(),
                ..sample("a", "x")
            },
            StoredProfile {
                scan_profile: Some("turbo".into()),
                ..sample("a", "x")
            },
            StoredProfile {
                scan_target: "any".into(),
                ..sample("a", "x")
            },
        ] {
            assert!(bad.clone().validated().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_stored_profile_becomes_a_session_profile() {
        let stored = StoredProfile {
            tag: "prod".into(),
            scan_profile: Some("normal".into()),
            scan_target: "replica".into(),
            ..sample("6f1c0c0e-0000-4000-8000-000000000001", "orders")
        };
        let p = stored.to_profile_with(Some("secret".into()), None, None).unwrap();
        assert_eq!(
            (p.id.as_str(), p.name.as_str(), p.db, p.port),
            (stored.id.as_str(), "orders", 2, 6380)
        );
        assert_eq!(p.password.as_deref(), Some("secret"));
        assert_eq!(
            (p.tag, p.scan_profile, p.scan_target),
            (Tag::Prod, Some(ScanProfile::Normal), ScanTarget::Replica)
        );
        assert!(p.tls && p.ephemeral_index());
        assert_eq!(p.with_db(5).id, stored.id);
    }

    #[test]
    fn orphan_indexes_are_the_folders_no_stored_connection_owns() {
        let cache = std::env::temp_dir().join(format!("keyfold-orphans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let stored = vec!["6f1c0c0e-0000-4000-8000-000000000001".to_string()];
        assert_eq!(orphan_indexes(&cache, &stored), Vec::new(), "no cache directory yet");
        let indexes = cache.join("indexes");
        for name in [stored[0].as_str(), "127.0.0.1_6379_0", "db.example_6380_3"] {
            std::fs::create_dir_all(indexes.join(name)).unwrap();
            std::fs::write(indexes.join(name).join("db0.sqlite"), [0u8; 10]).unwrap();
        }
        std::fs::write(indexes.join("stray-file"), b"x").unwrap();
        std::fs::write(cache.join("outside"), b"x").unwrap();
        let names = |c: &Path| {
            orphan_indexes(c, &stored)
                .into_iter()
                .map(|o| (o.name, o.bytes))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&cache),
            vec![("127.0.0.1_6379_0".to_string(), 10), ("db.example_6380_3".to_string(), 10)]
        );

        for bad in [
            stored[0].as_str(),
            "",
            ".",
            "..",
            "../outside",
            "127.0.0.1_6379_0/..",
            "stray-file",
            "nope",
        ] {
            assert!(remove_orphan_index(&cache, &stored, bad).is_err(), "{bad:?}");
        }
        assert!(indexes.join(&stored[0]).join("db0.sqlite").exists());
        assert!(cache.join("outside").exists());
        remove_orphan_index(&cache, &stored, "127.0.0.1_6379_0").unwrap();
        assert_eq!(names(&cache), vec![("db.example_6380_3".to_string(), 10)]);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn only_a_uuid_names_an_index_folder() {
        let cache = Path::new("/cache");
        let id = "6f1c0c0e-0000-4000-8000-000000000001";
        assert_eq!(index_dir(cache, id).unwrap(), Path::new("/cache/indexes").join(id));
        for bad in ["", "..", "../../etc", "127.0.0.1_6379_0", "a/b"] {
            assert!(index_dir(cache, bad).is_err(), "{bad:?}");
        }
    }
}
