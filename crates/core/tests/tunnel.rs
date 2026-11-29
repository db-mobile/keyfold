//! Integration tests of the SSH tunnel (CONCEPT 8 and 11). They need the
//! bastion and the server behind it that `scripts/servers.sh` starts:
//! `KEYFOLD_TEST_SSH` (`user@host:port`), `KEYFOLD_TEST_SSH_KEY` (a private
//! key the bastion accepts; a second one with the passphrase
//! `keyfold-pass` sits beside it as `<key>_pass`), `KEYFOLD_TEST_SSH_PASSWORD`
//! and `KEYFOLD_TEST_SSH_URL`, a server whose name only the bastion can
//! resolve. Its database is flushed. A third key (`<key>_cert`) gets in by
//! the certificate beside it. `KEYFOLD_TEST_SSH_INTERACTIVE` is an sshd
//! that only offers keyboard-interactive, `KEYFOLD_TEST_SSH_HOP` one that
//! only the bastion can resolve, for a jump chain.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use keyfold_core::commands::{self, testing};
use keyfold_core::index::{Index, IndexOptions, Location};
use keyfold_core::prompt::{Answer, Prompter, Question};
use keyfold_core::route::Hop;
use keyfold_core::scan::{self, ScanConfig, ScanPhase, ScanProfile, targets};
use keyfold_core::tunnel::{HostKey, SshAuth, SshConfig, Tunnel, trust_host_key};
use keyfold_core::{ConnectionManager, Error, Profile, Router, ScanTarget, capability, routed};
use redis::Value;

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A user who answers from a script and remembers what was asked.
#[derive(Default)]
struct Script {
    answers: Mutex<VecDeque<Option<Vec<String>>>>,
    asked: Mutex<Vec<Question>>,
}

impl Script {
    fn of(answers: &[Option<&[&str]>]) -> Arc<Script> {
        let answers = answers
            .iter()
            .map(|a| a.map(|a| a.iter().map(|s| s.to_string()).collect()))
            .collect();
        Arc::new(Script {
            answers: Mutex::new(answers),
            asked: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<Question> {
        self.asked.lock().unwrap().clone()
    }
}

impl Prompter for Script {
    fn ask(&self, question: Question) -> Answer<'_> {
        self.asked.lock().unwrap().push(question);
        let answer = self.answers.lock().unwrap().pop_front().flatten();
        Box::pin(async move { answer })
    }
}

struct Bastion {
    at: String,
    key: PathBuf,
    password: String,
    url: String,
    /// A known-hosts file of this test alone.
    dir: tempfile::TempDir,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl Bastion {
    fn known_hosts(&self) -> PathBuf {
        self.dir.path().join("known_hosts")
    }

    fn config(&self, auth: SshAuth) -> SshConfig {
        let mut c = SshConfig::parse(&self.at, auth).unwrap();
        c.known_hosts = Some(self.known_hosts());
        c
    }

    fn key_auth(&self) -> SshAuth {
        SshAuth::KeyFile {
            path: self.key.clone(),
            passphrase: None,
            certificate: None,
        }
    }

    /// A key beside the plain one: `id_ed25519_pass`, `id_ed25519_cert`.
    fn key_named(&self, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}{suffix}", self.key.display()))
    }

    /// Accept whatever host keys a login runs into, one per hop, and
    /// return the tunnel once it is open.
    async fn open_trusting(&self, config: SshConfig, prompter: Option<Arc<Script>>) -> keyfold_core::Result<Arc<Tunnel>> {
        loop {
            let tunnel = Tunnel::new(config.clone());
            if let Some(p) = &prompter {
                tunnel.set_prompter(p.clone());
            }
            match tunnel.ensure().await {
                Ok(()) => return Ok(tunnel),
                Err(Error::HostKey(key)) if !key.changed => trust_host_key(&self.known_hosts(), &key).unwrap(),
                Err(e) => return Err(e),
            }
        }
    }

    fn profile(&self, url: &str, auth: SshAuth) -> Profile {
        let mut p = Profile::from_url(url).unwrap();
        p.ssh = Some(self.config(auth));
        p
    }

    /// Accept the bastion's host key, as the user would after reading it.
    async fn trust(&self) -> HostKey {
        match Tunnel::open(self.config(self.key_auth())).await {
            Err(Error::HostKey(key)) => {
                assert!(!key.changed, "{key:?}");
                trust_host_key(&self.known_hosts(), &key).unwrap();
                *key
            }
            Ok(_) => panic!("the host key of the test bastion is already in ~/.ssh/known_hosts; the test cannot show the first contact"),
            Err(e) => panic!("{e}"),
        }
    }
}

async fn bastion() -> Option<Bastion> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(at), Some(key), Some(password), Some(url)) = (
        var("KEYFOLD_TEST_SSH"),
        var("KEYFOLD_TEST_SSH_KEY"),
        var("KEYFOLD_TEST_SSH_PASSWORD"),
        var("KEYFOLD_TEST_SSH_URL"),
    ) else {
        testing::skip("KEYFOLD_TEST_SSH and its companions are not set");
        return None;
    };
    Some(Bastion {
        at,
        key: key.into(),
        password,
        url,
        dir: tempfile::tempdir().unwrap(),
        _guard: LOCK.lock().await,
    })
}

async fn fill(conn: &mut keyfold_core::Conn, n: usize) {
    conn.raw(&testing::flushdb()).await.unwrap();
    let mut pipe = commands::pipeline();
    for i in 0..n {
        pipe.add_command(testing::set(format!("tun:{}:{i}", i % 7).as_bytes(), b"v"));
    }
    for r in conn.pipeline(&pipe).await.unwrap() {
        r.unwrap();
    }
}

/// A server whose name the test process cannot even resolve is browsed
/// through the bastion: host key first, then scan, read and write, all on
/// one SSH login.
#[tokio::test]
async fn a_server_behind_a_bastion_is_reached_through_the_tunnel() {
    let Some(b) = bastion().await else { return };

    // without the tunnel there is no way to it
    let direct = ConnectionManager::new(Profile::from_url(&b.url).unwrap()).with_timeouts(Duration::from_secs(3), Duration::from_secs(3));
    assert!(direct.connect().await.is_err());

    // first contact: the connect stops at the host key and shows it
    let manager = ConnectionManager::new(b.profile(&b.url, b.key_auth()));
    let key = match manager.connect().await {
        Err(Error::HostKey(key)) => key,
        other => panic!("expected the host key question, got {:?}", other.map(|c| c.label().to_string())),
    };
    assert!(key.fingerprint.starts_with("SHA256:") && !key.changed, "{key:?}");
    assert!(Error::HostKey(key.clone()).to_string().contains(&key.fingerprint));
    trust_host_key(&b.known_hosts(), &key).unwrap();

    // accepted: connect, probe, fill, scan into an index, read and write
    let mut conn = manager.connect().await.unwrap();
    assert_eq!(conn.label(), "inner:6379/0", "the address stays the server's own");
    let caps = capability::probe(&mut conn, 0).await.unwrap();
    assert!(!caps.version.is_empty());
    fill(&mut conn, 3000).await;
    let index = Index::open(Location::Memory, &IndexOptions { cache_mb: 16, shards: 2 }).unwrap();
    let out = scan::start(manager.connect().await.unwrap(), index, ScanConfig::default())
        .wait()
        .await
        .unwrap();
    assert_eq!(out.progress.phase, ScanPhase::Complete, "{:?}", out.progress);
    assert_eq!((out.progress.scanned, out.index.key_count()), (3000, 3000));
    let mut router = Router::new(manager.clone(), manager.connect().await.unwrap(), &caps).await;
    let got = routed!(router, Hop::key(b"tun:1:1"), |c| c.raw(&commands::exists(&[b"tun:1:1"])).await).unwrap();
    assert_eq!(got, Value::Int(1));

    // every connection was a forward of its own, on one login
    let tunnel = manager.tunnel().expect("a tunnelled manager");
    assert_eq!(tunnel.logins(), 1);
    assert!(tunnel.forwards() >= 3, "{tunnel:?}");
    // a clone shares it
    let clone = manager.clone();
    clone.connect().await.unwrap();
    assert_eq!(tunnel.logins(), 1);

    // an address the bastion cannot reach either is said so, quickly
    let nowhere = ConnectionManager::new(b.profile("redis://nowhere.invalid:6379/0", b.key_auth()));
    let err = match nowhere.connect().await {
        Err(e) => e.to_string(),
        Ok(c) => panic!("connected to {}", c.label()),
    };
    assert!(
        err.contains("nowhere.invalid:6379") && err.contains("could not be reached through"),
        "{err}"
    );
    conn.raw(&testing::flushdb()).await.unwrap();
}

/// The ways to log in, and the ways it fails.
#[tokio::test]
async fn the_bastion_checks_who_logs_in_and_the_tunnel_checks_the_bastion() {
    let Some(b) = bastion().await else { return };
    let key = b.trust().await;

    // a password, a key, a key with a passphrase
    let pass_key = PathBuf::from(format!("{}_pass", b.key.display()));
    for auth in [
        SshAuth::Password(Some(b.password.clone())),
        b.key_auth(),
        SshAuth::KeyFile {
            path: pass_key.clone(),
            passphrase: Some("keyfold-pass".into()),
            certificate: None,
        },
    ] {
        let manager = ConnectionManager::new(b.profile(&b.url, auth.clone()));
        let mut conn = manager.connect().await.unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(conn.raw(&commands::dbsize()).await.unwrap(), Value::Int(_)));
    }

    // refused logins are errors of the tunnel, with the reason
    let refused = |auth: SshAuth| {
        let config = b.config(auth);
        async move { Tunnel::open(config).await.expect_err("refused").to_string() }
    };
    let e = refused(SshAuth::Password(Some("not the password".into()))).await;
    assert!(e.contains("was not accepted"), "{e}");
    let e = refused(SshAuth::KeyFile {
        path: pass_key.clone(),
        passphrase: Some("wrong".into()),
        certificate: None,
    })
    .await;
    assert!(e.contains("key file"), "{e}");
    let e = refused(SshAuth::KeyFile {
        path: b.dir.path().join("no-such-key"),
        passphrase: None,
        certificate: None,
    })
    .await;
    assert!(e.contains("no-such-key"), "{e}");
    let mut wrong_port = b.config(b.key_auth());
    wrong_port.port = 1;
    let e = Tunnel::open(wrong_port).await.expect_err("nothing listens there").to_string();
    assert!(e.contains("SSH to"), "{e}");

    // another key on record for this host: refused, and never offered for trust
    let other = tempfile::tempdir().unwrap();
    let file = other.path().join("known_hosts");
    let impostor = HostKey {
        openssh: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti".into(),
        ..key.clone()
    };
    trust_host_key(&file, &impostor).unwrap();
    let mut config = b.config(b.key_auth());
    config.known_hosts = Some(file.clone());
    match Tunnel::open(config).await {
        Err(Error::HostKey(k)) => {
            assert!(k.changed, "{k:?}");
            assert_eq!(k.fingerprint, key.fingerprint, "the key shown is the one the server presented");
            assert!(Error::HostKey(k.clone()).to_string().contains("has changed"));
            assert!(trust_host_key(&file, &k).is_err());
        }
        other => panic!("a changed host key must stop the login: {:?}", other.map(|t| t.logins())),
    }
}

/// Live updates through the tunnel: the subscription is a RESP3
/// connection with push messages, because the dedicated pub/sub client
/// cannot be sent through the tunnel.
#[tokio::test]
async fn keyspace_notifications_arrive_through_the_tunnel() {
    use keyfold_core::notify::{self, LiveConfig, LivePhase};
    let Some(b) = bastion().await else { return };
    b.trust().await;
    let manager = ConnectionManager::new(b.profile(&b.url, b.key_auth()));
    let mut conn = manager.connect().await.unwrap();
    conn.raw(&testing::flushdb()).await.unwrap();
    let before = notify::setting(&mut conn).await.unwrap();
    if before.keyevents_enabled() != Some(true) {
        notify::enable(&mut conn).await.unwrap();
    }

    let (handle, mut events) = notify::start(
        manager.clone(),
        vec![manager.profile().addr()],
        0,
        LiveConfig {
            flush_every: Duration::from_millis(50),
            ..LiveConfig::default()
        },
    );
    let mut status = handle.status();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            status.changed().await.unwrap();
            if status.borrow().phase == LivePhase::Live {
                break;
            }
        }
    })
    .await
    .expect("the subscription went live through the tunnel");

    conn.raw(&testing::set(b"live:\xff:new", b"1")).await.unwrap();
    conn.raw(&testing::set(b"live:gone", b"1")).await.unwrap();
    conn.raw(&testing::del(&[b"live:gone"])).await.unwrap();
    let mut seen: Vec<notify::Event> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && seen.len() < 3 {
        if let Ok(Some(batch)) = tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
            seen.extend(batch);
        }
    }
    let of = |key: &[u8]| {
        seen.iter()
            .filter(|e| e.key == key)
            .map(|e| (e.event.as_str(), e.gone))
            .collect::<Vec<_>>()
    };
    assert_eq!(of(b"live:\xff:new"), [("set", false)], "{seen:?}");
    assert_eq!(of(b"live:gone"), [("set", false), ("del", true)], "{seen:?}");
    handle.stop();
    assert_eq!(manager.tunnel().unwrap().logins(), 1);
    conn.raw(&testing::flushdb()).await.unwrap();
}

/// A cluster through the tunnel: every node the server announces, the
/// replicas a scan prefers included, is reached by a forward of its own.
#[tokio::test]
async fn a_cluster_is_reached_node_by_node_through_the_tunnel() {
    let Some(b) = bastion().await else { return };
    let Ok(url) = std::env::var("KEYFOLD_TEST_CLUSTER_URL") else {
        testing::skip("KEYFOLD_TEST_CLUSTER_URL is not set");
        return;
    };
    b.trust().await;
    let manager = ConnectionManager::new(b.profile(&url, b.key_auth()));
    let tunnel = std::sync::Arc::clone(manager.tunnel().unwrap());
    let mut conn = manager.connect().await.unwrap();
    let caps = capability::probe(&mut conn, 0).await.unwrap();
    assert!(caps.is_cluster());
    let mut router = Router::new(manager.clone(), conn, &caps).await;
    assert!(router.is_cluster(), "{:?}", router.note());
    let before = tunnel.forwards();

    // one key per shard at least: each owner is an address the server announced
    let mut owners = std::collections::BTreeSet::new();
    for i in 0..40 {
        let key = format!("tunnel:{i}");
        let cmd = testing::set(key.as_bytes(), b"v");
        routed!(router, Hop::key(key.as_bytes()), |c| c.raw(&cmd).await).unwrap();
        owners.insert(router.addr_for_key(key.as_bytes()).unwrap());
    }
    assert_eq!(owners.len(), 3, "{owners:?}");
    assert!(
        tunnel.forwards() >= before + 2,
        "the other primaries were reached through the tunnel: {tunnel:?}"
    );

    // a scan reads one node per shard, replicas when they are there
    let t = router.topology().unwrap().clone();
    let plan = targets(&manager, &caps, Some(&t), ScanTarget::Auto, ScanProfile::Fast)
        .await
        .unwrap();
    assert_eq!(plan.nodes.len(), 3, "{:?}", plan.notes);
    let index = Index::open(Location::Memory, &IndexOptions { cache_mb: 16, shards: 2 }).unwrap();
    let out = scan::start_nodes(plan.nodes, index, ScanConfig::default()).wait().await.unwrap();
    assert_eq!(out.progress.phase, ScanPhase::Complete, "{:?}", out.progress);
    assert!(out.index.key_count() >= 1, "replicas may lag behind the writes of a moment ago");
    assert!(tunnel.forwards() >= before + 5, "{tunnel:?}");
    assert_eq!(tunnel.logins(), 1);
    router.flush(false).await.unwrap();
}

/// What the connection does not hold is asked for: the passphrase of an
/// encrypted key and a password, with a second chance after a wrong one.
/// With no one to ask, the login says what it would have needed.
#[tokio::test]
async fn a_missing_passphrase_or_password_is_asked_for() {
    let Some(b) = bastion().await else { return };
    b.trust().await;
    let encrypted = SshAuth::KeyFile {
        path: b.key_named("_pass"),
        passphrase: None,
        certificate: None,
    };

    let e = Tunnel::open(b.config(encrypted.clone()))
        .await
        .expect_err("no one to ask")
        .to_string();
    assert!(e.contains("the passphrase is not stored") && e.contains("no one to ask"), "{e}");

    let user = Script::of(&[Some(&["not it"]), Some(&["keyfold-pass"])]);
    let tunnel = b.open_trusting(b.config(encrypted.clone()), Some(user.clone())).await.unwrap();
    let asked = user.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[0].title.contains("id_ed25519_pass") && asked[0].instructions.is_empty(),
        "{asked:?}"
    );
    assert!(!asked[0].fields[0].echo);
    assert!(asked[1].instructions.contains("did not open"), "{asked:?}");
    assert_eq!(tunnel.logins(), 1);

    // declined: the login is over, and says so
    let user = Script::of(&[None]);
    let e = b
        .open_trusting(b.config(encrypted), Some(user))
        .await
        .expect_err("cancelled")
        .to_string();
    assert!(e.contains("cancelled"), "{e}");

    // a password that is not stored
    let user = Script::of(&[Some(&["wrong"]), Some(&[b.password.as_str()])]);
    b.open_trusting(b.config(SshAuth::Password(None)), Some(user.clone()))
        .await
        .unwrap();
    let asked = user.asked();
    assert_eq!(asked.len(), 2);
    assert!(asked[0].title.starts_with("Password for tunnel@"), "{asked:?}");
    assert!(asked[1].instructions.contains("not accepted"), "{asked:?}");
    // three wrong ones and the server's no is final
    let user = Script::of(&[Some(&["a"]), Some(&["b"]), Some(&["c"]), Some(&[b.password.as_str()])]);
    let e = b
        .open_trusting(b.config(SshAuth::Password(None)), Some(user.clone()))
        .await
        .expect_err("refused")
        .to_string();
    assert!(e.contains("was not accepted"), "{e}");
    assert_eq!(user.asked().len(), 3);
}

/// A key that is in no `authorized_keys` gets in with the certificate a
/// trusted CA signed for it, found beside the key as OpenSSH finds it.
#[tokio::test]
async fn a_certificate_beside_the_key_is_presented() {
    let Some(b) = bastion().await else { return };
    b.trust().await;
    let key = b.key_named("_cert");
    let with = |path: PathBuf, certificate: Option<PathBuf>| SshAuth::KeyFile {
        path,
        passphrase: None,
        certificate,
    };
    let manager = ConnectionManager::new(b.profile(&b.url, with(key.clone(), None)));
    let mut conn = manager.connect().await.unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(conn.raw(&commands::dbsize()).await.unwrap(), Value::Int(_)));

    // the same key alone is a stranger
    let alone = b.dir.path().join("id_alone");
    std::fs::copy(&key, &alone).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&alone, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let e = Tunnel::open(b.config(with(alone.clone(), None)))
        .await
        .expect_err("no certificate")
        .to_string();
    assert!(e.contains("was not accepted"), "{e}");
    // and is let in again when the certificate is named
    let named = PathBuf::from(format!("{}-cert.pub", key.display()));
    Tunnel::open(b.config(with(alone.clone(), Some(named)))).await.unwrap();
    let e = Tunnel::open(b.config(with(alone, Some(b.dir.path().join("no-cert.pub")))))
        .await
        .expect_err("no such file")
        .to_string();
    assert!(e.contains("no-cert.pub"), "{e}");
}

/// A server that offers nothing but keyboard-interactive asks through the
/// prompter, and what it asks is shown as it asked it.
#[tokio::test]
async fn a_keyboard_interactive_login_asks_what_the_server_asks() {
    let Some(b) = bastion().await else { return };
    let Some(at) = std::env::var("KEYFOLD_TEST_SSH_INTERACTIVE").ok().filter(|v| !v.is_empty()) else {
        testing::skip("KEYFOLD_TEST_SSH_INTERACTIVE is not set");
        return;
    };
    let config = |auth: SshAuth| {
        let mut c = SshConfig::parse(&at, auth).unwrap();
        c.known_hosts = Some(b.known_hosts());
        c
    };
    let user = Script::of(&[Some(&[b.password.as_str()])]);
    let tunnel = b.open_trusting(config(SshAuth::Interactive), Some(user.clone())).await.unwrap();
    let asked = user.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].fields.len(), 1);
    assert!(
        asked[0].fields[0].label.to_lowercase().contains("password") && !asked[0].fields[0].echo,
        "{asked:?}"
    );
    // the tunnel works like any other
    let mut profile = Profile::from_url(&b.url).unwrap();
    profile.ssh = Some(config(SshAuth::Interactive));
    let mut conn = ConnectionManager::new(profile).with_tunnel(tunnel).connect().await.unwrap();
    assert!(matches!(conn.raw(&commands::dbsize()).await.unwrap(), Value::Int(_)));

    // this server takes no plain password and no key
    let e = b
        .open_trusting(config(SshAuth::Password(Some(b.password.clone()))), None)
        .await
        .expect_err("refused")
        .to_string();
    assert!(e.contains("was not accepted"), "{e}");
    let user = Script::of(&[Some(&["wrong"]), None]);
    assert!(b.open_trusting(config(SshAuth::Interactive), Some(user)).await.is_err());
}

/// A bastion behind a bastion: the second is known only to the first, by
/// a name this process cannot resolve. Each hop shows its own host key
/// and takes its own login.
#[tokio::test]
async fn a_jump_host_leads_to_the_bastion() {
    use keyfold_core::tunnel::SshHop;
    let Some(b) = bastion().await else { return };
    let Some(hop) = std::env::var("KEYFOLD_TEST_SSH_HOP").ok().filter(|v| !v.is_empty()) else {
        testing::skip("KEYFOLD_TEST_SSH_HOP is not set");
        return;
    };
    let first = b.config(b.key_auth());
    let mut config = SshConfig::parse(&hop, SshAuth::Password(Some(b.password.clone()))).unwrap();
    config.known_hosts = Some(b.known_hosts());
    config.jumps = vec![SshHop {
        host: first.host.clone(),
        port: first.port,
        user: first.user.clone(),
        auth: first.auth.clone(),
    }];
    assert!(format!("{config:?}").contains(" via tunnel@127.0.0.1:"), "{config:?}");

    // without the jump the name leads nowhere
    let mut direct = config.clone();
    direct.jumps.clear();
    assert!(Tunnel::open(direct).await.is_err());

    // two unknown host keys, one after the other
    let mut seen = Vec::new();
    let tunnel = loop {
        match Tunnel::open(config.clone()).await {
            Ok(t) => break t,
            Err(Error::HostKey(key)) => {
                trust_host_key(&b.known_hosts(), &key).unwrap();
                seen.push(format!("{}:{}", key.host, key.port));
            }
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].starts_with("127.0.0.1:") && seen[1].starts_with("inner-ssh:"), "{seen:?}");
    assert_eq!(tunnel.logins(), 1, "one chain, however many hops");

    let mut profile = Profile::from_url(&b.url).unwrap();
    profile.ssh = Some(config.clone());
    let manager = ConnectionManager::new(profile).with_tunnel(tunnel.clone());
    let mut conn = manager.connect().await.unwrap();
    let caps = capability::probe(&mut conn, 0).await.unwrap();
    assert!(!caps.version.is_empty());
    manager.connect().await.unwrap();
    assert_eq!((tunnel.logins(), tunnel.forwards()), (1, 2));

    // a wrong login on the far hop is named with that hop
    config.auth = SshAuth::Password(Some("wrong".into()));
    let e = Tunnel::open(config).await.expect_err("refused").to_string();
    assert!(e.contains("inner-ssh") && e.contains("was not accepted"), "{e}");
}

/// An alias of an SSH configuration file names everything: the real host,
/// the port, the user, the key and the host to jump through. The file is
/// one written for this test; the user's own is not read.
#[tokio::test]
async fn an_alias_of_the_ssh_configuration_is_enough() {
    use keyfold_core::ssh_config::{Local, Spec, resolve};
    let Some(b) = bastion().await else { return };
    let Some(hop) = std::env::var("KEYFOLD_TEST_SSH_HOP").ok().filter(|v| !v.is_empty()) else {
        testing::skip("KEYFOLD_TEST_SSH_HOP is not set");
        return;
    };
    let first = b.config(b.key_auth());
    let far = SshConfig::parse(&hop, SshAuth::Agent).unwrap();
    let ssh = b.dir.path().join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::write(
        ssh.join("config"),
        format!(
            "Host kf-far\n  HostName {}\n  Port {}\n  ProxyJump kf-near\n\nHost kf-*\n  User {}\n  IdentityFile {}\n\nHost kf-near\n  HostName {}\n  Port {}\n",
            far.host,
            far.port,
            first.user,
            b.key.display(),
            first.host,
            first.port
        ),
    )
    .unwrap();
    let local = Local {
        file: Some(ssh.join("config")),
        home: b.dir.path().to_path_buf(),
        user: "nobody-here".into(),
    };

    // the near host alone, then the far one through it
    for (alias, hops) in [("kf-near", 0), ("kf-far", 1)] {
        let mut config = resolve(&Spec::parse(alias, SshAuth::Agent).unwrap(), &local).unwrap();
        config.known_hosts = Some(b.known_hosts());
        assert_eq!(config.jumps.len(), hops, "{config:?}");
        assert_eq!(config.user, first.user);
        let tunnel = b
            .open_trusting(config.clone(), None)
            .await
            .unwrap_or_else(|e| panic!("{alias}: {e}"));
        let mut profile = Profile::from_url(&b.url).unwrap();
        profile.ssh = Some(config);
        let mut conn = ConnectionManager::new(profile).with_tunnel(tunnel).connect().await.unwrap();
        assert!(matches!(conn.raw(&commands::dbsize()).await.unwrap(), Value::Int(_)));
    }

    // no key the server takes and no one to ask: the login is refused, not hung
    std::fs::write(
        ssh.join("config"),
        format!(
            "Host kf-near\n  HostName {}\n  Port {}\n  User {}\n",
            first.host, first.port, first.user
        ),
    )
    .unwrap();
    let mut config = resolve(&Spec::parse("kf-near", SshAuth::Agent).unwrap(), &local).unwrap();
    config.known_hosts = Some(b.known_hosts());
    let e = b.open_trusting(config.clone(), None).await.expect_err("no key").to_string();
    assert!(e.contains("was not accepted"), "{e}");
    // with someone to ask, the password is the last resort
    let user = Script::of(&[Some(&[b.password.as_str()])]);
    b.open_trusting(config, Some(user.clone())).await.unwrap();
    assert_eq!(user.asked().len(), 1, "{:?}", user.asked());
}
