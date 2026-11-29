//! TLS against live servers: a private CA, a client certificate, and the
//! switch that skips verification. `scripts/servers.sh` starts two servers
//! and writes the certificates; the tests read `KEYFOLD_TEST_TLS_URL` (a
//! server that takes any client), `KEYFOLD_TEST_MTLS_URL` (one that wants
//! a client certificate) and `KEYFOLD_TEST_TLS_DIR` (`ca.crt`,
//! `client.crt`, `client.key`).

use std::path::PathBuf;

use keyfold_core::commands::{self, testing};
use keyfold_core::{ConnectionManager, Error, Profile, capability};

struct Servers {
    any_client: String,
    client_cert: String,
    dir: PathBuf,
}

fn servers() -> Option<Servers> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (Some(any_client), Some(client_cert), Some(dir)) = (
        var("KEYFOLD_TEST_TLS_URL"),
        var("KEYFOLD_TEST_MTLS_URL"),
        var("KEYFOLD_TEST_TLS_DIR"),
    ) else {
        testing::skip("KEYFOLD_TEST_TLS_URL and its companions are not set");
        return None;
    };
    Some(Servers {
        any_client,
        client_cert,
        dir: dir.into(),
    })
}

async fn ping(profile: Profile) -> Result<(), Error> {
    let mut conn = ConnectionManager::new(profile).connect().await?;
    conn.raw(&commands::ping()).await?;
    Ok(())
}

#[tokio::test]
async fn a_private_ca_is_trusted_only_when_it_is_named() {
    let Some(s) = servers() else { return };
    let plain = Profile::from_url(&s.any_client).unwrap();
    assert!(ping(plain.clone()).await.is_err(), "the test CA is not in the system's trust store");

    let mut trusted = plain;
    trusted.tls_files.ca = Some(s.dir.join("ca.crt"));
    ping(trusted.clone()).await.unwrap();

    // the probe and everything after it run on the same kind of connection
    let manager = ConnectionManager::new(trusted);
    let mut conn = manager.connect().await.unwrap();
    let caps = capability::probe(&mut conn, 15).await.unwrap();
    assert!(!caps.is_cluster());
}

#[tokio::test]
async fn skipping_verification_connects_without_the_ca() {
    let Some(s) = servers() else { return };
    let mut profile = Profile::from_url(&s.any_client).unwrap();
    profile.tls_insecure = true;
    ping(profile).await.unwrap();
    // the URL spelling of the same switch
    ping(Profile::from_url(&format!("{}#insecure", s.any_client)).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_client_certificate_is_presented() {
    let Some(s) = servers() else { return };
    let mut profile = Profile::from_url(&s.client_cert).unwrap();
    profile.tls_files.ca = Some(s.dir.join("ca.crt"));
    assert!(
        ping(profile.clone()).await.is_err(),
        "this server refuses a client without a certificate"
    );

    profile.tls_files.cert = Some(s.dir.join("client.crt"));
    profile.tls_files.key = Some(s.dir.join("client.key"));
    ping(profile.clone()).await.unwrap();

    // a subscription connection is built the same way
    let manager = ConnectionManager::new(profile.clone());
    let client = manager.pubsub_client(&profile.addr()).unwrap();
    let mut pubsub = client.get_async_pubsub().await.unwrap();
    pubsub.psubscribe("__keyfold_test__*").await.unwrap();
}

#[tokio::test]
async fn unusable_files_are_named_in_the_error() {
    let Some(s) = servers() else { return };
    let mut profile = Profile::from_url(&s.any_client).unwrap();
    profile.tls_files.ca = Some(s.dir.join("no-such-file.crt"));
    let e = ping(profile.clone()).await.unwrap_err().to_string();
    assert!(e.contains("no-such-file.crt"), "{e}");

    // a certificate without its key is a configuration error, not a
    // handshake the server refuses later
    profile.tls_files.ca = Some(s.dir.join("ca.crt"));
    profile.tls_files.cert = Some(s.dir.join("client.crt"));
    let e = ping(profile).await.unwrap_err();
    assert!(matches!(e, Error::Config(_)), "{e}");
}
