//! What an SSH tunnel needs from `~/.ssh/config` (CONCEPT 11, "Connection
//! reach"): for a host as the user names it, the real name, the user, the
//! port, the identity files, a certificate and the hosts to jump through.
//!
//! The rules are OpenSSH's. The file is read top to bottom and the first
//! value found for a parameter is the one that counts, so specific `Host`
//! blocks come before general ones; `IdentityFile` adds up instead.
//! `Include` is followed where it stands. A `Match` block is skipped,
//! except `Match all`: its conditions would need the whole of OpenSSH to
//! evaluate. `ProxyCommand` is remembered only to refuse it, because
//! honouring it means running a program.
//!
//! [`resolve`] turns what a connection says about its tunnel into the
//! chain of logins the tunnel walks; a value set on the connection wins
//! over the file.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::tunnel::{SshAuth, SshConfig, SshHop};

/// How deep `Include` and `ProxyJump` may nest before it is called a loop.
const MAX_DEPTH: usize = 8;

/// What the file says about one host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostConfig {
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<PathBuf>,
    pub certificate_file: Option<PathBuf>,
    /// As written: a comma separated list, or `none`.
    pub proxy_jump: Option<String>,
    /// A `ProxyCommand` other than `none` applies to the host.
    pub proxy_command: bool,
}

/// Where relative paths and `~` lead.
struct Places<'a> {
    home: &'a Path,
    /// The directory `Include` paths are relative to (`~/.ssh`).
    dir: &'a Path,
}

/// Read `file` for `alias`. A file that does not exist says nothing.
pub fn lookup(alias: &str, file: &Path, home: &Path) -> Result<HostConfig> {
    let mut config = HostConfig::default();
    let Some(text) = read(file)? else { return Ok(config) };
    let dir = file.parent().unwrap_or(Path::new("."));
    apply(&text, alias, &Places { home, dir }, true, &mut config, 0)?;
    Ok(config)
}

fn read(file: &Path) -> Result<Option<String>> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Config(format!("the SSH configuration {}: {e}", file.display()))),
    }
}

/// Apply the lines of one file. `active` says whether the block the file
/// was included from applies to the host; a `Host` or `Match` line inside
/// changes it for the rest of this file only.
fn apply(text: &str, alias: &str, places: &Places, mut active: bool, out: &mut HostConfig, depth: usize) -> Result<()> {
    for line in text.lines() {
        let Some((key, value)) = split(line) else { continue };
        match key.as_str() {
            "host" => active = host_matches(&words(&value), alias),
            // only the condition that needs nothing evaluated
            "match" => active = value.trim().eq_ignore_ascii_case("all"),
            _ if !active => {}
            "include" => {
                if depth >= MAX_DEPTH {
                    return Err(Error::Config("the SSH configuration includes itself".into()));
                }
                for pattern in words(&value) {
                    for file in included(&pattern, places) {
                        if let Some(text) = read(&file)? {
                            apply(&text, alias, places, active, out, depth + 1)?;
                        }
                    }
                }
            }
            "hostname" => first(&mut out.host_name, value.replace("%h", alias).replace("%%", "%")),
            "user" => first(&mut out.user, value),
            "port" => {
                if out.port.is_none() {
                    out.port = value.parse().ok().filter(|p| *p > 0);
                }
            }
            "identityfile" => {
                let path = path(&value, places.home);
                if !value.eq_ignore_ascii_case("none") && !out.identity_files.contains(&path) {
                    out.identity_files.push(path);
                }
            }
            "certificatefile" => {
                if out.certificate_file.is_none() && !value.eq_ignore_ascii_case("none") {
                    out.certificate_file = Some(path(&value, places.home));
                }
            }
            // ProxyJump and ProxyCommand are two spellings of one setting:
            // whichever comes first decides, and `none` decides "direct"
            "proxyjump" if !out.proxy_command => first(&mut out.proxy_jump, value),
            "proxycommand" if out.proxy_jump.is_none() && !out.proxy_command => {
                if value.eq_ignore_ascii_case("none") {
                    out.proxy_jump = Some("none".into());
                } else {
                    out.proxy_command = true;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn first(slot: &mut Option<String>, value: String) {
    if slot.is_none() && !value.is_empty() {
        *slot = Some(value);
    }
}

/// A line as keyword (lower case) and value: `Key value`, `Key=value` or
/// `Key = value`, the value possibly quoted. Comments and blank lines are
/// `None`.
fn split(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let key = line[..end].to_ascii_lowercase();
    let rest = line[end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    let value = match rest.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => inner,
        None => rest,
    };
    Some((key, value.to_string()))
}

/// The words of a value, quoted ones kept whole.
fn words(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// A `Host` line applies when one pattern matches and no negated one does.
fn host_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for p in patterns {
        match p.strip_prefix('!') {
            Some(negated) if wildcard(negated, alias) => return false,
            Some(_) => {}
            None => matched |= wildcard(p, alias),
        }
    }
    matched
}

/// `*` is any run of characters, `?` exactly one.
fn wildcard(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some(('*', rest)) => (0..=t.len()).any(|i| go(rest, &t[i..])),
            Some(('?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    go(&pattern.chars().collect::<Vec<_>>(), &text.chars().collect::<Vec<_>>())
}

/// A path as the file writes it: `~` and `%d` are the home directory.
fn path(value: &str, home: &Path) -> PathBuf {
    let home_text = home.to_string_lossy();
    let value = value.replace("%d", &home_text).replace("%%", "%");
    match value.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if value == "~" => home.to_path_buf(),
        None => PathBuf::from(value),
    }
}

/// The files an `Include` names: relative to the configuration's
/// directory, with `*` and `?` in the file name, in name order.
fn included(pattern: &str, places: &Places) -> Vec<PathBuf> {
    let full = path(pattern, places.home);
    let full = if full.is_absolute() { full } else { places.dir.join(full) };
    let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![full];
    }
    let Some(dir) = full.parent() else { return Vec::new() };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| wildcard(&name, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

/// What a connection says about its tunnel, before the configuration file
/// is asked. `None` and an empty list mean "not said".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// A host name, or an alias of the configuration file.
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub auth: SshAuth,
    /// Hosts to go through first, as `ssh -J` takes them:
    /// `[user@]host[:port]`, comma separated.
    pub jump: Option<String>,
}

impl Spec {
    /// `[user@]host[:port]`, as on a command line.
    pub fn parse(text: &str, auth: SshAuth) -> Result<Spec> {
        let (user, host, port) = parse_host(text)?;
        Ok(Spec {
            host,
            port,
            user,
            auth,
            jump: None,
        })
    }
}

/// `[user@]host[:port]`; an IPv6 address with a port is written in brackets.
fn parse_host(text: &str) -> Result<(Option<String>, String, Option<u16>)> {
    let bad = || Error::Config(format!("not [user@]host[:port]: {text:?}"));
    let text = text.trim();
    let (user, rest) = match text.rsplit_once('@') {
        Some((user, rest)) => (Some(user.to_string()), rest),
        None => (None, text),
    };
    let (host, port) = match rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        Some((host, after)) => (host, after.strip_prefix(':')),
        None => match rest.rsplit_once(':') {
            // more than one colon and no brackets: a bare IPv6 address
            Some((h, _)) if h.contains(':') => (rest, None),
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        },
    };
    let port = match port {
        Some(p) => Some(p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(bad)?),
        None => None,
    };
    if host.is_empty() || host.contains(char::is_whitespace) || user.as_deref() == Some("") {
        return Err(bad());
    }
    Ok((user, host.to_string(), port))
}

/// Where the configuration is and who the user is on this machine.
#[derive(Debug, Clone)]
pub struct Local {
    /// `~/.ssh/config`, or `None` to read no file.
    pub file: Option<PathBuf>,
    pub home: PathBuf,
    /// The login name here: the SSH user when nothing else names one.
    pub user: String,
}

impl Local {
    /// This machine's user, home directory and `~/.ssh/config`.
    pub fn of_this_user(read_file: bool) -> Local {
        let home = std::env::home_dir().unwrap_or_default();
        let user = ["USER", "LOGNAME", "USERNAME"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|u| !u.is_empty()))
            .unwrap_or_default();
        Local {
            file: read_file.then(|| home.join(".ssh").join("config")),
            home,
            user,
        }
    }

    fn lookup(&self, alias: &str) -> Result<HostConfig> {
        match &self.file {
            Some(file) => lookup(alias, file, &self.home),
            None => Ok(HostConfig::default()),
        }
    }

    /// The keys OpenSSH tries when none is named.
    fn default_identities(&self) -> Vec<PathBuf> {
        ["id_ed25519", "id_ecdsa", "id_rsa"]
            .iter()
            .map(|name| self.home.join(".ssh").join(name))
            .filter(|p| p.is_file())
            .collect()
    }
}

/// The tunnel of a connection: its bastion and the hosts before it, with
/// everything the configuration file adds. What `spec` says wins.
pub fn resolve(spec: &Spec, local: &Local) -> Result<SshConfig> {
    let found = local.lookup(&spec.host)?;
    let target = hop(&spec.host, spec.user.clone(), spec.port, Some(spec.auth.clone()), &found, local)?;
    let jump = spec.jump.as_deref().map(str::trim).filter(|j| !j.is_empty());
    let jumps = match jump.or(found.proxy_jump.as_deref()) {
        Some(list) => jump_hops(list, local, 0)?,
        None => {
            refuse_proxy_command(&spec.host, &found)?;
            Vec::new()
        }
    };
    Ok(SshConfig {
        host: target.host,
        port: target.port,
        user: target.user,
        auth: target.auth,
        known_hosts: None,
        jumps,
    })
}

fn refuse_proxy_command(alias: &str, found: &HostConfig) -> Result<()> {
    if found.proxy_command {
        return Err(Error::Config(format!(
            "the SSH configuration reaches {alias} with a ProxyCommand, which is not supported; name its jump hosts in the connection"
        )));
    }
    Ok(())
}

/// One login, from what is said about it and what the file adds.
fn hop(alias: &str, user: Option<String>, port: Option<u16>, auth: Option<SshAuth>, found: &HostConfig, local: &Local) -> Result<SshHop> {
    let user = user.or_else(|| found.user.clone()).unwrap_or_else(|| local.user.clone());
    if user.is_empty() {
        return Err(Error::Config(format!("no user name for the SSH host {alias}")));
    }
    let identities = || {
        if found.identity_files.is_empty() {
            local.default_identities()
        } else {
            found.identity_files.clone()
        }
    };
    let auth = match auth {
        // "the agent" is what a connection says when it names no key; with
        // a configuration file that means "as ssh would": the agent, then
        // the keys the file names
        Some(SshAuth::Agent) if local.file.is_some() => SshAuth::Default {
            identities: identities(),
            certificate: found.certificate_file.clone(),
        },
        Some(SshAuth::KeyFile {
            path,
            passphrase,
            certificate,
        }) => SshAuth::KeyFile {
            path,
            passphrase,
            certificate: certificate.or_else(|| found.certificate_file.clone()),
        },
        Some(auth) => auth,
        None => SshAuth::Default {
            identities: identities(),
            certificate: found.certificate_file.clone(),
        },
    };
    Ok(SshHop {
        host: found.host_name.clone().unwrap_or_else(|| alias.to_string()),
        port: port.or(found.port).unwrap_or(22),
        user,
        auth,
    })
}

/// The hops of a `ProxyJump` list, each preceded by its own jump hosts.
fn jump_hops(list: &str, local: &Local, depth: usize) -> Result<Vec<SshHop>> {
    if list.trim().eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    if depth >= MAX_DEPTH {
        return Err(Error::Config("the jump hosts of the SSH configuration lead in a circle".into()));
    }
    let mut hops = Vec::new();
    for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let (user, alias, port) = parse_host(entry)?;
        let found = local.lookup(&alias)?;
        match found.proxy_jump.as_deref() {
            Some(inner) => hops.extend(jump_hops(inner, local, depth + 1)?),
            None => refuse_proxy_command(&alias, &found)?,
        }
        hops.push(hop(&alias, user, port, None, &found, local)?);
    }
    Ok(hops)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
# comments and blank lines are skipped
Include config.d/*.conf

Host bastion bastion-*
    HostName=bastion.example.com
    User ops
    Port 2222
    IdentityFile ~/.ssh/id_bastion
    IdentityFile "%d/keys/second key"

Host inner
  hostname 10.0.0.5
  ProxyJump  ops@bastion, relay:2200
  CertificateFile ~/.ssh/inner-cert.pub

Host relay
  ProxyJump none
  User hopper

Host legacy
  ProxyCommand ssh -W %h:%p gateway

Host direct
  ProxyCommand none

Match host bastion exec "true"
  User never

Match all
  User fallback

Host * !inner
  Port 2022
  User everyone
"#;

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config"), CONFIG).unwrap();
        std::fs::write(
            ssh.join("config.d").join("10-work.conf"),
            "Host work-*\n  User worker\n  HostName %h.work.example\n",
        )
        .unwrap();
        std::fs::write(
            ssh.join("config.d").join("20-late.conf"),
            "Host work-*\n  User too-late\n  Port 2400\n",
        )
        .unwrap();
        std::fs::write(ssh.join("config.d").join("ignored.txt"), "Host *\n  User wrong\n").unwrap();
        home
    }

    fn local(home: &tempfile::TempDir) -> Local {
        Local {
            file: Some(home.path().join(".ssh").join("config")),
            home: home.path().to_path_buf(),
            user: "me".into(),
        }
    }

    #[test]
    fn the_first_value_counts_and_identity_files_add_up() {
        let home = home();
        let l = local(&home);
        let b = l.lookup("bastion").unwrap();
        assert_eq!(b.host_name.as_deref(), Some("bastion.example.com"));
        assert_eq!((b.user.as_deref(), b.port), (Some("ops"), Some(2222)));
        assert_eq!(
            b.identity_files,
            [home.path().join(".ssh/id_bastion"), home.path().join("keys/second key")]
        );
        assert_eq!(l.lookup("bastion-eu").unwrap().port, Some(2222));

        // an included file is read where the Include stands, files in name order
        let w = l.lookup("work-1").unwrap();
        assert_eq!((w.user.as_deref(), w.port), (Some("worker"), Some(2400)));
        assert_eq!(w.host_name.as_deref(), Some("work-1.work.example"));

        // `Match all` applies, any other Match block is skipped; `Host *` last
        let other = l.lookup("somewhere").unwrap();
        assert_eq!((other.user.as_deref(), other.port), (Some("fallback"), Some(2022)));
        // a negated pattern takes the host out of the block
        assert_eq!(l.lookup("inner").unwrap().port, None);
        assert!(l.lookup("legacy").unwrap().proxy_command);
        assert!(!l.lookup("direct").unwrap().proxy_command);

        // no file says nothing
        let none = lookup("bastion", &home.path().join("no-such-file"), home.path()).unwrap();
        assert_eq!(none, HostConfig::default());
    }

    #[test]
    fn lines_are_split_as_openssh_splits_them() {
        assert_eq!(split("  Port 22  "), Some(("port".into(), "22".into())));
        assert_eq!(split("HostName = a.example"), Some(("hostname".into(), "a.example".into())));
        assert_eq!(split("IdentityFile \"/a b/key\""), Some(("identityfile".into(), "/a b/key".into())));
        assert_eq!(split("# Host x"), None);
        assert_eq!(words("a \"b c\"  !d"), ["a", "b c", "!d"]);
        assert!(wildcard("*.example.com", "db.example.com") && wildcard("db-?", "db-1"));
        assert!(!wildcard("db-?", "db-10") && !wildcard("*.example.com", "example.com"));
        assert!(host_matches(&words("* !db"), "web") && !host_matches(&words("* !db"), "db"));
        assert!(!host_matches(&words("!db"), "web"), "a negation alone matches nothing");
    }

    #[test]
    fn a_connection_overrides_the_file_and_the_file_fills_the_rest() {
        let home = home();
        let l = local(&home);
        // an alias alone: everything from the file, keys as ssh would try them
        let c = resolve(&Spec::parse("bastion", SshAuth::Agent).unwrap(), &l).unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str()), ("bastion.example.com", 2222, "ops"));
        assert_eq!(
            c.auth,
            SshAuth::Default {
                identities: vec![home.path().join(".ssh/id_bastion"), home.path().join("keys/second key")],
                certificate: None,
            }
        );
        assert!(c.jumps.is_empty());

        // what the connection says wins
        let mut spec = Spec::parse("root@bastion:22", SshAuth::Password(None)).unwrap();
        let c = resolve(&spec, &l).unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str()), ("bastion.example.com", 22, "root"));
        assert_eq!(c.auth, SshAuth::Password(None));

        // the jump hosts of the file, each resolved like a host of its own
        spec = Spec::parse(
            "inner",
            SshAuth::KeyFile {
                path: "/k".into(),
                passphrase: None,
                certificate: None,
            },
        )
        .unwrap();
        let c = resolve(&spec, &l).unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str()), ("10.0.0.5", 22, "fallback"));
        assert!(
            matches!(&c.auth, SshAuth::KeyFile { certificate: Some(cert), .. } if cert.ends_with(".ssh/inner-cert.pub")),
            "{:?}",
            c.auth
        );
        let jumps: Vec<String> = c.jumps.iter().map(|h| format!("{}@{}:{}", h.user, h.host, h.port)).collect();
        assert_eq!(jumps, ["ops@bastion.example.com:2222", "hopper@relay:2200"]);
        assert!(matches!(&c.jumps[0].auth, SshAuth::Default { identities, .. } if identities.len() == 2));

        // the connection's own jump list replaces the file's
        spec.jump = Some(" relay ".into());
        let c = resolve(&spec, &l).unwrap();
        assert_eq!(c.jumps.len(), 1);
        assert_eq!((c.jumps[0].user.as_str(), c.jumps[0].port), ("hopper", 2022));

        // a ProxyCommand is refused, unless the connection names the way itself
        let e = resolve(&Spec::parse("legacy", SshAuth::Agent).unwrap(), &l)
            .unwrap_err()
            .to_string();
        assert!(e.contains("ProxyCommand"), "{e}");
        let mut named = Spec::parse("legacy", SshAuth::Agent).unwrap();
        named.jump = Some("bastion".into());
        assert_eq!(resolve(&named, &l).unwrap().jumps.len(), 1);
        resolve(&Spec::parse("direct", SshAuth::Agent).unwrap(), &l).unwrap();
    }

    #[test]
    fn without_a_file_the_connection_is_all_there_is() {
        let home = home();
        let l = Local {
            file: None,
            ..local(&home)
        };
        let mut spec = Spec::parse("bastion", SshAuth::Agent).unwrap();
        spec.jump = Some("j1,admin@[2001:db8::1]:2222".into());
        let c = resolve(&spec, &l).unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str()), ("bastion", 22, "me"));
        assert_eq!(c.auth, SshAuth::Agent, "the agent alone, as the connection says");
        let jumps: Vec<String> = c.jumps.iter().map(|h| format!("{}@{}:{}", h.user, h.host, h.port)).collect();
        assert_eq!(jumps, ["me@j1:22", "admin@2001:db8::1:2222"]);

        for bad in ["", "user@", "@host", "host:0", "host:port", "a b"] {
            assert!(Spec::parse(bad, SshAuth::Agent).is_err(), "{bad:?}");
        }
        assert_eq!(Spec::parse("2001:db8::1", SshAuth::Agent).unwrap().host, "2001:db8::1");
        let nobody = Local { user: String::new(), ..l };
        assert!(resolve(&Spec::parse("bastion", SshAuth::Agent).unwrap(), &nobody).is_err());
    }

    #[test]
    fn loops_end_in_an_error() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Host a\n  ProxyJump b\nHost b\n  ProxyJump a\n").unwrap();
        let e = resolve(&Spec::parse("a", SshAuth::Agent).unwrap(), &local(&home))
            .unwrap_err()
            .to_string();
        assert!(e.contains("circle"), "{e}");
        std::fs::write(ssh.join("config"), "Include config\n").unwrap();
        let e = resolve(&Spec::parse("a", SshAuth::Agent).unwrap(), &local(&home))
            .unwrap_err()
            .to_string();
        assert!(e.contains("includes itself"), "{e}");
    }
}
