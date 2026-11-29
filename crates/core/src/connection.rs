//! Connection profiles and per-node connections.
//!
//! One [`ConnectionManager`] per profile opens connections to the profile's
//! address or, for a cluster, to any node of it ([`ConnectionManager::connect_to`]).
//! Topology lives in [`crate::cluster`] and routing in [`crate::route`]; the
//! crate's cluster abstraction is deliberately not used (CONCEPT 10.1).

use std::path::PathBuf;
use std::time::Duration;

use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, ConnectionAddr, ConnectionInfo, ErrorKind, Pipeline, ProtocolVersion, RedisConnectionInfo, Value};

use crate::cluster::NodeAddr;
use crate::error::{Error, Result};
use crate::scan::ScanProfile;

const LIB_NAME: &str = "keyfold";
const LIB_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Environment tag of a connection. Prod changes defaults (polite scan,
/// ephemeral index, confirmed writes); it never changes what is possible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tag {
    #[default]
    Dev,
    Staging,
    Prod,
}

impl Tag {
    pub fn as_str(self) -> &'static str {
        match self {
            Tag::Dev => "dev",
            Tag::Staging => "staging",
            Tag::Prod => "prod",
        }
    }

    pub fn parse(s: &str) -> Option<Tag> {
        match s.to_ascii_lowercase().as_str() {
            "dev" | "development" => Some(Tag::Dev),
            "staging" | "stage" => Some(Tag::Staging),
            "prod" | "production" => Some(Tag::Prod),
            _ => None,
        }
    }
}

/// Which nodes a scan reads from (CONCEPT 4, "prefer replicas").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanTarget {
    /// A replica when one is reachable, else the primary.
    #[default]
    Auto,
    Primary,
    /// Replicas only; the scan refuses to start without one.
    Replica,
}

impl ScanTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            ScanTarget::Auto => "auto",
            ScanTarget::Primary => "primary",
            ScanTarget::Replica => "replica",
        }
    }

    pub fn parse(s: &str) -> Option<ScanTarget> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(ScanTarget::Auto),
            "primary" | "master" => Some(ScanTarget::Primary),
            "replica" | "replicas" => Some(ScanTarget::Replica),
            _ => None,
        }
    }
}

/// How much of the keyspace a connection indexes (CONCEPT 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexMode {
    /// A background scan of everything, kept on disk.
    #[default]
    Full,
    /// A sample seeds the tree; a subtree is scanned when it is opened.
    OnDemand,
    /// Nothing is indexed: plain `SCAN` pages and jump-to-key.
    None,
}

impl IndexMode {
    pub fn as_str(self) -> &'static str {
        match self {
            IndexMode::Full => "full",
            IndexMode::OnDemand => "onDemand",
            IndexMode::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<IndexMode> {
        match s.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
            "full" => Some(IndexMode::Full),
            "ondemand" => Some(IndexMode::OnDemand),
            "none" | "noindex" => Some(IndexMode::None),
            _ => None,
        }
    }
}

/// A connection profile as the user authors it. Credentials are carried in
/// memory only; persistence of the password belongs to the OS keychain.
#[derive(Debug, Clone)]
pub struct Profile {
    /// Stable identifier, used as the index folder name. Never the display name.
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub db: i64,
    pub tls: bool,
    /// Skip certificate verification. Only for explicit user choice.
    pub tls_insecure: bool,
    /// A private CA and a client certificate, as files.
    pub tls_files: TlsFiles,
    /// Reach the profile's own node over this Unix socket. `host` then
    /// holds the path as text and `port` is 0, so the node has an address
    /// like any other; nodes the server announces stay TCP.
    pub socket: Option<PathBuf>,
    /// Ask these sentinels where the primary is instead of connecting to
    /// `host` and `port` (see [`crate::sentinel`]).
    pub sentinel: Option<SentinelConfig>,
    pub tag: Tag,
    /// `None` means "follow the tag": on for prod, off otherwise.
    pub ephemeral_index: Option<bool>,
    pub substring_index: bool,
    /// Gentleness of the scan; `None` follows the tag (polite on prod,
    /// fast otherwise).
    pub scan_profile: Option<ScanProfile>,
    pub scan_target: ScanTarget,
    /// Keep the index live from keyspace notifications (CONCEPT 7, opt-in).
    pub live: bool,
    /// `None` decides by size: full up to the auto-index threshold, on
    /// demand above it.
    pub index_mode: Option<IndexMode>,
    /// Reach the server through this SSH bastion (CONCEPT 8).
    pub ssh: Option<crate::tunnel::SshConfig>,
}

/// The sentinels that watch a primary, and the name they know it by. They
/// have credentials of their own; TLS and the SSH tunnel are the profile's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentinelConfig {
    /// The name in `sentinel monitor <name> ...`.
    pub master: String,
    /// Asked in this order; the first whose answer holds up is believed.
    pub nodes: Vec<NodeAddr>,
    pub username: Option<String>,
    pub password: Option<String>,
}

/// Whom a connection is opened to: its credentials and database differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Peer {
    Server,
    Sentinel,
}

/// PEM files for a TLS connection, read each time a connection is opened.
/// They apply to every node of the profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsFiles {
    /// Certificates to trust instead of the system's trust store.
    pub ca: Option<PathBuf>,
    /// The client certificate (chain) the server asks for, with `key`.
    pub cert: Option<PathBuf>,
    /// The unencrypted private key of `cert`.
    pub key: Option<PathBuf>,
}

impl TlsFiles {
    pub fn is_empty(&self) -> bool {
        self.ca.is_none() && self.cert.is_none() && self.key.is_none()
    }

    /// What the files hold, or `None` when none is named.
    fn read(&self) -> Result<Option<redis::TlsCertificates>> {
        if self.is_empty() {
            return Ok(None);
        }
        let read =
            |what: &str, path: &PathBuf| std::fs::read(path).map_err(|e| Error::Config(format!("the {what} {}: {e}", path.display())));
        let client_tls = match (&self.cert, &self.key) {
            (Some(cert), Some(key)) => Some(redis::ClientTlsConfig {
                client_cert: read("client certificate", cert)?,
                client_key: read("client key", key)?,
            }),
            (None, None) => None,
            _ => return Err(Error::Config("a client certificate and its key are given together".into())),
        };
        let root_cert = self.ca.as_ref().map(|p| read("CA file", p)).transpose()?;
        Ok(Some(redis::TlsCertificates { client_tls, root_cert }))
    }
}

/// Id of a profile that exists only as a URL (CLI, quick connect).
fn url_id(host: &str, port: u16, db: i64) -> String {
    if port == 0 {
        // a socket path: a folder name must not contain its separators
        let path: String = host
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        return format!("unix{path}_{db}");
    }
    format!("{host}_{port}_{db}")
}

impl Profile {
    /// Build a profile from a `redis://`, `rediss://`, `valkey://` or
    /// `valkeys://` URL, or from `unix://`, `redis+unix://` or
    /// `valkey+unix://` with the path of a socket (`?db=1` selects a
    /// database). The id is derived from host, port and db so that
    /// the CLI gets a stable index file per target.
    pub fn from_url(url: &str) -> Result<Profile> {
        let parsed = redis::parse_redis_url(url).ok_or_else(|| Error::Config(format!("not a server URL: {url}")))?;
        let info: ConnectionInfo = redis::IntoConnectionInfo::into_connection_info(parsed)?;
        let mut socket = None;
        let (host, port, tls, tls_insecure) = match info.addr() {
            ConnectionAddr::Tcp(h, p) => (h.clone(), *p, false, false),
            ConnectionAddr::TcpTls { host, port, insecure, .. } => (host.clone(), *port, true, *insecure),
            ConnectionAddr::Unix(p) => {
                socket = Some(p.clone());
                (p.to_string_lossy().into_owned(), 0, false, false)
            }
            other => return Err(Error::Config(format!("unsupported address kind: {other:?}"))),
        };
        let addr = NodeAddr { host: host.clone(), port };
        let r: &RedisConnectionInfo = info.redis_settings();
        let db = r.db();
        Ok(Profile {
            id: url_id(&host, port, db),
            name: format!("{addr}/{db}"),
            host,
            port,
            username: r.username().map(str::to_string),
            password: r.password().map(str::to_string),
            db,
            tls,
            tls_insecure,
            tls_files: TlsFiles::default(),
            socket,
            sentinel: None,
            tag: Tag::Dev,
            ephemeral_index: None,
            substring_index: false,
            scan_profile: None,
            scan_target: ScanTarget::Auto,
            live: false,
            index_mode: None,
            ssh: None,
        })
    }

    /// The same server and credentials on another logical database. A
    /// profile built from a URL carries the database in its id and name,
    /// so both follow; a stored profile keeps its id (the index folder,
    /// which holds one file per database) and its display name.
    pub fn with_db(&self, db: i64) -> Profile {
        let mut other = Profile { db, ..self.clone() };
        if self.id == url_id(&self.host, self.port, self.db) {
            other.id = url_id(&self.host, self.port, db);
            other.name = format!("{}/{db}", self.addr());
        }
        other
    }

    /// The scan profile in force: the explicit one, else by tag.
    pub fn scan_profile(&self) -> ScanProfile {
        self.scan_profile.unwrap_or(if self.tag == Tag::Prod {
            ScanProfile::Polite
        } else {
            ScanProfile::Fast
        })
    }

    /// The address the profile names.
    pub fn addr(&self) -> NodeAddr {
        NodeAddr {
            host: self.host.clone(),
            port: self.port,
        }
    }

    /// Whether the index for this profile lives in memory and dies with the
    /// session. Prod connections default to ephemeral.
    pub fn ephemeral_index(&self) -> bool {
        self.ephemeral_index.unwrap_or(self.tag == Tag::Prod)
    }

    fn connection_info(&self, protocol: ProtocolVersion, node: &NodeAddr, peer: Peer) -> ConnectionInfo {
        let addr = if let Some(socket) = self.socket.as_ref().filter(|_| peer == Peer::Server && *node == self.addr()) {
            ConnectionAddr::Unix(socket.clone())
        } else if self.tls {
            ConnectionAddr::TcpTls {
                host: node.host.clone(),
                port: node.port,
                insecure: self.tls_insecure,
                tls_params: None,
            }
        } else {
            ConnectionAddr::Tcp(node.host.clone(), node.port)
        };
        // a sentinel has no databases and its own users
        let sentinel = self.sentinel.as_ref().filter(|_| peer == Peer::Sentinel);
        let (db, username, password) = match sentinel {
            Some(s) => (0, &s.username, &s.password),
            None => (self.db, &self.username, &self.password),
        };
        let mut redis = RedisConnectionInfo::default()
            .set_db(db)
            .set_protocol(protocol)
            .set_lib_name(LIB_NAME, LIB_VERSION);
        if let Some(u) = username {
            redis = redis.set_username(u);
        }
        if let Some(p) = password {
            redis = redis.set_password(p);
        }
        redis::IntoConnectionInfo::into_connection_info(addr)
            .expect("address is always valid")
            .set_redis_settings(redis)
    }
}

/// Opens connections for one profile. One instance per profile; every
/// consumer that must not queue behind another (the scan engine, the value
/// service) asks for its own [`Conn`].
///
/// A profile with an SSH bastion gets one tunnel, shared by every clone of
/// the manager, and every connection goes through it (see [`crate::tunnel`]).
#[derive(Debug, Clone)]
pub struct ConnectionManager {
    profile: Profile,
    connect_timeout: Duration,
    response_timeout: Duration,
    tunnel: Option<std::sync::Arc<crate::tunnel::Tunnel>>,
    /// Shared by every connection this manager (or a clone of it) opens.
    denials: crate::capability::Denials,
    /// Where the sentinels last said the primary is; shared by the clones.
    primary: std::sync::Arc<std::sync::Mutex<Option<NodeAddr>>>,
}

impl ConnectionManager {
    pub fn new(profile: Profile) -> Self {
        let tunnel = profile.ssh.clone().map(crate::tunnel::Tunnel::new);
        ConnectionManager {
            profile,
            connect_timeout: Duration::from_secs(5),
            response_timeout: Duration::from_secs(30),
            tunnel,
            denials: Default::default(),
            primary: Default::default(),
        }
    }

    /// Name whom the tunnel's logins may ask for a passphrase, a password
    /// or the answers of a keyboard-interactive login.
    pub fn with_prompter(self, prompter: std::sync::Arc<dyn crate::prompt::Prompter>) -> Self {
        if let Some(tunnel) = &self.tunnel {
            tunnel.set_prompter(prompter);
        }
        self
    }

    /// Use a tunnel that is already open (one shared by the sessions of a
    /// profile) instead of the manager's own.
    pub fn with_tunnel(mut self, tunnel: std::sync::Arc<crate::tunnel::Tunnel>) -> Self {
        self.tunnel = Some(tunnel);
        self
    }

    /// The SSH tunnel every connection of this manager goes through.
    pub fn tunnel(&self) -> Option<&std::sync::Arc<crate::tunnel::Tunnel>> {
        self.tunnel.as_ref()
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// Commands the ACL refused on any connection this manager opened.
    pub fn denials(&self) -> &crate::capability::Denials {
        &self.denials
    }

    pub fn with_timeouts(mut self, connect: Duration, response: Duration) -> Self {
        self.connect_timeout = connect;
        self.response_timeout = response;
        self
    }

    /// Open a new connection to the profile's address. RESP3 is attempted
    /// first; a server that does not understand `HELLO` gets RESP2.
    ///
    /// A profile with sentinels has no address of its own: they are asked
    /// where the primary is, every time, so a connect after a failover
    /// lands on the new one.
    pub async fn connect(&self) -> Result<Conn> {
        if let Some(sentinel) = &self.profile.sentinel {
            return crate::sentinel::connect_primary(self, sentinel).await;
        }
        self.connect_to(&self.profile.addr()).await
    }

    /// Open a connection to another node of the same deployment (a replica,
    /// a cluster node) with the profile's credentials, TLS setting and db.
    pub async fn connect_to(&self, node: &NodeAddr) -> Result<Conn> {
        match self.connect_with(ProtocolVersion::RESP3, node).await {
            Ok(c) => Ok(c),
            Err(Error::Client(e)) if hello_unsupported(&e) => {
                tracing::debug!("HELLO rejected ({e}); falling back to RESP2");
                self.connect_with(ProtocolVersion::RESP2, node).await
            }
            Err(e) => Err(e),
        }
    }

    async fn connect_with(&self, protocol: ProtocolVersion, node: &NodeAddr) -> Result<Conn> {
        self.connect_inner(protocol, node, Peer::Server, None).await
    }

    /// Subscribe to a channel pattern on `node` over a RESP3 connection
    /// whose push messages arrive on the returned receiver. This is how a
    /// subscription goes through an SSH tunnel: the crate's dedicated
    /// pub/sub client does not take the tunnel's resolver, a multiplexed
    /// connection does. The subscription lasts as long as the `Conn`.
    pub async fn subscribe_pattern(
        &self,
        node: &NodeAddr,
        pattern: &str,
    ) -> Result<(Conn, tokio::sync::mpsc::UnboundedReceiver<redis::PushInfo>)> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut conn = self.connect_inner(ProtocolVersion::RESP3, node, Peer::Server, Some(tx)).await?;
        conn.inner.psubscribe(pattern).await?;
        Ok((conn, rx))
    }

    async fn connect_inner(
        &self,
        protocol: ProtocolVersion,
        node: &NodeAddr,
        peer: Peer,
        push: Option<tokio::sync::mpsc::UnboundedSender<redis::PushInfo>>,
    ) -> Result<Conn> {
        let client = self.client(protocol, node, peer)?;
        let mut config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(self.connect_timeout))
            .set_response_timeout(Some(self.response_timeout));
        if let Some(tunnel) = &self.tunnel {
            // log in first, so a refused host key or a wrong password is
            // reported as what it is and not as a failed connect
            tunnel.ensure().await?;
            config = config
                .set_connection_timeout(Some(self.connect_timeout.max(Duration::from_secs(15))))
                .set_dns_resolver(crate::tunnel::TunnelResolver(std::sync::Arc::clone(tunnel)));
        }
        if let Some(push) = push {
            config = config.set_push_sender(push);
        }
        let inner = client.get_multiplexed_async_connection_with_config(&config).await?;
        Ok(Conn {
            inner,
            protocol,
            label: format!("{node}/{}", self.profile.db),
            addr: node.clone(),
            denials: self.denials.clone(),
        })
    }

    /// A client for a subscription connection to `node` (keyspace
    /// notifications). Subscriptions use the crate's push stream, the one
    /// place a typed client API is used instead of a raw command; the
    /// commands it sends are listed in `docs/commands.md`.
    pub fn pubsub_client(&self, node: &NodeAddr) -> Result<redis::Client> {
        self.client(ProtocolVersion::RESP2, node, Peer::Server)
    }

    /// A connection to one of the profile's sentinels, with the sentinels'
    /// credentials. RESP2: a sentinel's replies need nothing newer, and
    /// not every one answers `HELLO 3`.
    pub async fn connect_sentinel(&self, node: &NodeAddr) -> Result<Conn> {
        self.connect_inner(ProtocolVersion::RESP2, node, Peer::Sentinel, None).await
    }

    /// Where the sentinels last said the primary is.
    pub fn primary(&self) -> Option<NodeAddr> {
        self.primary.lock().expect("no panic while held").clone()
    }

    pub(crate) fn set_primary(&self, addr: NodeAddr) {
        *self.primary.lock().expect("no panic while held") = Some(addr);
    }

    /// The crate's client for `node`: the one place an address, the
    /// credentials and the TLS files of the profile come together.
    fn client(&self, protocol: ProtocolVersion, node: &NodeAddr, peer: Peer) -> Result<redis::Client> {
        if self.profile.socket.is_some() {
            if !cfg!(unix) {
                return Err(Error::Config("Unix sockets need a Unix system".into()));
            }
            // a socket is a file on this machine: there is nothing for TLS
            // to verify, and a tunnel would look for it on the bastion
            if self.profile.tls {
                return Err(Error::Config("a Unix socket takes no TLS".into()));
            }
            if self.tunnel.is_some() {
                return Err(Error::Config("a Unix socket is not reached through an SSH tunnel".into()));
            }
        }
        if self.profile.tls {
            // rustls takes its crypto provider from the process; without
            // one the first handshake panics. An error only says that one
            // is installed already.
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let info = self.profile.connection_info(protocol, node, peer);
        match self.profile.tls_files.read()? {
            Some(_) if !self.profile.tls => Err(Error::Config("a CA file or client certificate needs TLS".into())),
            Some(certs) => Ok(redis::Client::build_with_tls(info, certs)?),
            None => Ok(redis::Client::open(info)?),
        }
    }
}

fn hello_unsupported(e: &redis::RedisError) -> bool {
    if matches!(
        e.kind(),
        ErrorKind::Io | ErrorKind::AuthenticationFailed | ErrorKind::InvalidClientConfig
    ) {
        return false;
    }
    let text = e.to_string().to_ascii_lowercase();
    text.contains("hello") || text.contains("unknown command") || text.contains("resp3")
}

/// One server connection. Every command goes through [`Conn::raw`] or
/// [`Conn::pipeline`], which turn error replies into [`Error`] values.
pub struct Conn {
    inner: MultiplexedConnection,
    protocol: ProtocolVersion,
    label: String,
    addr: NodeAddr,
    denials: crate::capability::Denials,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conn")
            .field("label", &self.label)
            .field("protocol", &self.protocol)
            .finish()
    }
}

impl Conn {
    pub fn protocol(&self) -> u8 {
        match self.protocol {
            ProtocolVersion::RESP3 => 3,
            _ => 2,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// The node this connection talks to.
    pub fn addr(&self) -> &NodeAddr {
        &self.addr
    }

    /// Commands the ACL refused on any connection of this session.
    pub fn denials(&self) -> &crate::capability::Denials {
        &self.denials
    }

    /// Every error passes here: a command the ACL refuses is remembered.
    fn noted(&self, e: Error) -> Error {
        if let Some(name) = e.denied_command() {
            self.denials.mark(&name);
        }
        e
    }

    /// Send one command and return its reply.
    pub async fn raw(&mut self, cmd: &Cmd) -> Result<Value> {
        let name = command_name(cmd);
        match self.inner.send_packed_command(cmd).await {
            Ok(Value::ServerError(e)) => Err(self.noted(Error::from_server(&name, e.code(), e.details()))),
            Ok(v) => Ok(v),
            Err(e) => Err(self.noted(map_client_error(&name, e))),
        }
    }

    /// Send a pipeline and return one reply per command, in order. Error
    /// replies for individual commands are returned in place as `Err`, so
    /// one denied command does not hide the others.
    pub async fn pipeline(&mut self, pipe: &Pipeline) -> Result<Vec<Result<Value>>> {
        let n = pipe.len();
        if n == 0 {
            return Ok(Vec::new());
        }
        let values = match self.inner.send_packed_commands(pipe, 0, n).await {
            Ok(v) => v,
            Err(e) => return Err(self.noted(map_client_error("pipeline", e))),
        };
        Ok(values
            .into_iter()
            .map(|v| match v {
                Value::ServerError(e) => Err(self.noted(Error::from_server("pipeline", e.code(), e.details()))),
                v => Ok(v),
            })
            .collect())
    }
}

fn map_client_error(command: &str, e: redis::RedisError) -> Error {
    match e.kind() {
        ErrorKind::Server(_) | ErrorKind::Extension => {
            let code = e.code().unwrap_or("ERR").to_string();
            Error::from_server(command, &code, e.detail())
        }
        _ => Error::Client(e),
    }
}

/// Uppercase name of the command, for error messages and ACL diagnostics.
pub fn command_name(cmd: &Cmd) -> String {
    match cmd.args_iter().next() {
        Some(redis::Arg::Simple(b)) => String::from_utf8_lossy(b).to_ascii_uppercase(),
        _ => "?".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_from_url() {
        let p = Profile::from_url("redis://user:secret@db.example:6380/3").unwrap();
        assert_eq!(p.host, "db.example");
        assert_eq!(p.port, 6380);
        assert_eq!(p.db, 3);
        assert_eq!(p.username.as_deref(), Some("user"));
        assert_eq!(p.password.as_deref(), Some("secret"));
        assert!(!p.tls);
        assert_eq!(p.id, "db.example_6380_3");
        let other = p.with_db(7);
        assert_eq!(
            (other.db, other.id.as_str(), other.name.as_str()),
            (7, "db.example_6380_7", "db.example:6380/7")
        );
        assert_eq!(other.password, p.password);
        // a stored profile has its own id and name; both survive a switch
        let stored = Profile {
            id: "6f1c0c0e-0000-4000-8000-000000000001".into(),
            name: "orders".into(),
            ..p.clone()
        };
        let switched = stored.with_db(7);
        assert_eq!((switched.db, switched.id, switched.name), (7, stored.id, stored.name));

        let v = Profile::from_url("valkeys://localhost").unwrap();
        assert!(v.tls);
        assert_eq!(v.port, 6379);
        assert_eq!(v.db, 0);

        assert!(Profile::from_url("http://nope").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_url_is_a_profile_with_a_path_for_an_address() {
        let p = Profile::from_url("unix:///run/valkey/valkey.sock?db=2").unwrap();
        assert_eq!(p.socket.as_deref(), Some(std::path::Path::new("/run/valkey/valkey.sock")));
        assert_eq!((p.port, p.db, p.tls), (0, 2, false));
        assert_eq!(p.addr().to_string(), "/run/valkey/valkey.sock");
        assert_eq!(p.name, "/run/valkey/valkey.sock/2");
        // the index folder is one path component
        assert_eq!(p.id, "unix_run_valkey_valkey.sock_2");
        let other = p.with_db(0);
        assert_eq!(
            (other.id.as_str(), other.name.as_str()),
            ("unix_run_valkey_valkey.sock_0", "/run/valkey/valkey.sock/0")
        );
        assert!(Profile::from_url("redis+unix:///tmp/r.sock").unwrap().socket.is_some());

        // only the profile's own node is the socket; an announced node is TCP
        let own = p.connection_info(ProtocolVersion::RESP3, &p.addr(), Peer::Server);
        assert!(matches!(own.addr(), ConnectionAddr::Unix(_)));
        let replica = NodeAddr {
            host: "10.0.0.2".into(),
            port: 6379,
        };
        assert!(matches!(
            p.connection_info(ProtocolVersion::RESP3, &replica, Peer::Server).addr(),
            ConnectionAddr::Tcp(..)
        ));
    }

    #[test]
    fn ephemeral_follows_tag() {
        let mut p = Profile::from_url("redis://localhost").unwrap();
        assert!(!p.ephemeral_index());
        p.tag = Tag::Prod;
        assert!(p.ephemeral_index());
        p.ephemeral_index = Some(false);
        assert!(!p.ephemeral_index());
    }

    #[test]
    fn command_name_reads_first_arg() {
        assert_eq!(command_name(&crate::commands::scan(0, None, 10, None)), "SCAN");
        assert_eq!(command_name(&crate::commands::memory_usage(b"k")), "MEMORY");
    }
}
