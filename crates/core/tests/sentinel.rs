//! A primary found through its sentinels, and followed through a failover.
//! `scripts/servers.sh` starts a primary, a replica and three sentinels;
//! the tests read `KEYFOLD_TEST_SENTINELS` (comma separated, the first one
//! dead on purpose), `KEYFOLD_TEST_SENTINEL_MASTER` and
//! `KEYFOLD_TEST_SENTINEL_PASSWORD`.

use std::time::Duration;

use keyfold_core::commands::{self, testing};
use keyfold_core::route::Hop;
use keyfold_core::{ConnectionManager, Error, NodeAddr, Profile, Router, SentinelConfig, capability, routed, sentinel};

/// One pair of servers, and a failover changes it: one test at a time.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn profile() -> Option<(Profile, tokio::sync::MutexGuard<'static, ()>)> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(nodes), Some(master), Some(password)) = (
        var("KEYFOLD_TEST_SENTINELS"),
        var("KEYFOLD_TEST_SENTINEL_MASTER"),
        var("KEYFOLD_TEST_SENTINEL_PASSWORD"),
    ) else {
        testing::skip("KEYFOLD_TEST_SENTINELS and its companions are not set");
        return None;
    };
    let nodes = nodes
        .split(',')
        .map(|n| {
            let (host, port) = n.rsplit_once(':').unwrap();
            NodeAddr {
                host: host.into(),
                port: port.parse().unwrap(),
            }
        })
        .collect();
    // host and port of the profile are not an address; the sentinels have it
    let mut p = Profile::from_url(&format!("redis://{master}/0")).unwrap();
    p.sentinel = Some(SentinelConfig {
        master,
        nodes,
        username: None,
        password: Some(password),
    });
    Some((p, LOCK.lock().await))
}

#[tokio::test]
async fn the_primary_is_found_past_a_dead_sentinel() {
    let Some((profile, _guard)) = profile().await else { return };
    let manager = ConnectionManager::new(profile.clone());
    assert_eq!(manager.primary(), None);
    let mut conn = manager.connect().await.unwrap();
    assert_eq!(manager.primary().as_ref(), Some(conn.addr()));
    let caps = capability::probe(&mut conn, 0).await.unwrap();
    assert_eq!(caps.role, "master");
    // the replica is where every standalone primary lists it
    assert_eq!(caps.replicas.len(), 1, "{:?}", caps.replicas);
    assert_ne!(&caps.replicas[0].addr, conn.addr());
}

#[tokio::test]
async fn what_the_sentinels_cannot_answer_is_said_plainly() {
    let Some((profile, _guard)) = profile().await else { return };
    let config = profile.sentinel.clone().unwrap();

    let mut unknown = profile.clone();
    unknown.sentinel.as_mut().unwrap().master = "no-such-primary".into();
    let e = ConnectionManager::new(unknown).connect().await.unwrap_err();
    assert!(
        matches!(&e, Error::Sentinel { detail, .. } if detail.contains("no-such-primary")),
        "{e}"
    );

    let mut locked_out = profile.clone();
    locked_out.sentinel.as_mut().unwrap().password = Some("wrong".into());
    let e = ConnectionManager::new(locked_out).connect().await.unwrap_err();
    assert!(matches!(e, Error::Sentinel { .. }), "{e}");

    let mut none = profile.clone();
    none.sentinel.as_mut().unwrap().nodes.clear();
    assert!(matches!(ConnectionManager::new(none).connect().await, Err(Error::Config(_))));

    // a sentinel entered as if it were the server
    let live = &config.nodes[1];
    let mut direct = Profile::from_url(&format!("redis://{}:{}/0", live.host, live.port)).unwrap();
    direct.password = config.password.clone();
    let mut conn = ConnectionManager::new(direct).connect().await.unwrap();
    let e = capability::probe(&mut conn, 0).await.unwrap_err();
    assert!(e.to_string().contains("this is a sentinel"), "{e}");
}

#[tokio::test]
async fn a_write_after_a_failover_lands_on_the_new_primary() {
    let Some((profile, _guard)) = profile().await else { return };
    let config = profile.sentinel.clone().unwrap();
    let manager = ConnectionManager::new(profile.clone());
    let mut conn = manager.connect().await.unwrap();
    let caps = capability::probe(&mut conn, 0).await.unwrap();
    let old = conn.addr().clone();
    let mut router = Router::new(manager.clone(), conn, &caps).await;
    assert_eq!(router.seed(), &old);
    let set = |value: &'static [u8]| testing::set(b"sentinel:test", value);
    routed!(router, Hop::key(b"sentinel:test"), |c| c.raw(&set(b"before")).await).unwrap();

    let live = &config.nodes[1];
    let mut sentinel_conn = manager.connect_sentinel(live).await.unwrap();
    sentinel_conn.raw(&testing::sentinel_failover(&config.master)).await.unwrap();
    // wait until the sentinels name the other node and the old primary has
    // been told to follow it; until then it would still take the write
    let mut demoted = false;
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = sentinel::ask(&manager, live, &config.master).await.unwrap();
        if now.as_ref() == Some(&old) {
            continue;
        }
        let Ok(mut c) = manager.connect_to(&old).await else { continue };
        if capability::probe(&mut c, 0).await.is_ok_and(|caps| caps.is_replica()) {
            demoted = true;
            break;
        }
    }
    assert!(demoted, "the failover did not complete");

    // the router still holds a connection to the demoted node: its READONLY
    // answer makes it ask the sentinels and retry there
    routed!(router, Hop::key(b"sentinel:test"), |c| c.raw(&set(b"after")).await).unwrap();
    assert_ne!(router.seed(), &old);
    assert_eq!(manager.primary().as_ref(), Some(router.seed()));
    // and a fresh connect goes straight to the new primary
    let mut fresh = manager.connect().await.unwrap();
    assert_eq!(fresh.addr(), router.seed());
    assert_eq!(fresh.raw(&commands::dbsize()).await.unwrap(), redis::Value::Int(1));
    fresh.raw(&testing::flushdb()).await.unwrap();
}
