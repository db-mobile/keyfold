//! Finding a primary through its sentinels (CONCEPT 11, "Connection reach").
//!
//! A profile with a [`SentinelConfig`] names sentinels and the name they
//! know the primary by, not a server. Each connect asks the sentinels in
//! turn with `SENTINEL GET-MASTER-ADDR-BY-NAME` and believes the first
//! answer that holds up: the node it names must accept the connection and
//! must not call itself a replica. A sentinel that is down, does not know
//! the name or points at a node that was just demoted is skipped.
//!
//! Replicas are not asked from the sentinels; the primary lists them in
//! `INFO replication`, where the capability probe already reads them.

use std::time::Duration;

use redis::Value;

use crate::capability::{parse_info, value_text};
use crate::cluster::NodeAddr;
use crate::commands;
use crate::connection::{Conn, ConnectionManager, SentinelConfig};
use crate::error::{Error, Result};

/// A sentinel answers from memory; one that takes longer is not there.
const SENTINEL_TIMEOUT: Duration = Duration::from_secs(2);

/// Connect to the primary the profile's sentinels name, and remember its
/// address on the manager.
pub(crate) async fn connect_primary(manager: &ConnectionManager, config: &SentinelConfig) -> Result<Conn> {
    if config.nodes.is_empty() {
        return Err(Error::Config("the connection lists no sentinel".into()));
    }
    let mut last = None;
    for sentinel in &config.nodes {
        let failed = match attempt(manager, sentinel, &config.master).await {
            Ok(conn) => {
                manager.set_primary(conn.addr().clone());
                return Ok(conn);
            }
            Err(e) => e,
        };
        tracing::debug!(%sentinel, "sentinel skipped: {failed}");
        last = Some(failed);
    }
    Err(last.expect("at least one sentinel was tried"))
}

async fn attempt(manager: &ConnectionManager, sentinel: &NodeAddr, master: &str) -> Result<Conn> {
    let said = |detail: String| Error::Sentinel {
        sentinel: sentinel.to_string(),
        detail,
    };
    let addr = ask(manager, sentinel, master).await.map_err(|e| said(e.to_string()))?;
    let Some(addr) = addr else {
        return Err(said(format!("it knows no primary named {master:?}")));
    };
    let mut conn = manager.connect_to(&addr).await.map_err(|e| match e {
        // the server's own refusal (a wrong password) is not the sentinel's fault
        e @ (Error::Server { .. } | Error::Denied { .. } | Error::Config(_) | Error::HostKey(_) | Error::Tunnel(_)) => e,
        e => said(format!(
            "it names {addr} as the primary of {master:?}, which cannot be reached: {e}"
        )),
    })?;
    // a denied INFO says nothing about the role, and is no reason to stay out
    if let Ok(v) = conn.raw(&commands::info("replication")).await {
        let role = parse_info(&value_text(&v)).remove("role").unwrap_or_default();
        if role == "slave" || role == "replica" {
            return Err(said(format!(
                "it names {addr} as the primary of {master:?}, which says it is a replica; a failover may be under way"
            )));
        }
    }
    Ok(conn)
}

/// Where the first sentinel that answers says the primary is, without
/// connecting to it. For a subscription that lost its node and wants to
/// know where to go next.
pub async fn locate(manager: &ConnectionManager, config: &SentinelConfig) -> Option<NodeAddr> {
    for sentinel in &config.nodes {
        if let Ok(Some(addr)) = ask(manager, sentinel, &config.master).await {
            return Some(addr);
        }
    }
    None
}

/// Where one sentinel says the primary named `master` is; `None` when it
/// does not know the name.
pub async fn ask(manager: &ConnectionManager, sentinel: &NodeAddr, master: &str) -> Result<Option<NodeAddr>> {
    let quick = manager.clone().with_timeouts(SENTINEL_TIMEOUT, SENTINEL_TIMEOUT);
    let mut conn = quick.connect_sentinel(sentinel).await?;
    parse_addr(&conn.raw(&commands::sentinel_primary_addr(master)).await?)
}

/// The reply is `[ip, port]`, or nil for an unknown name.
fn parse_addr(v: &Value) -> Result<Option<NodeAddr>> {
    match v {
        Value::Nil => Ok(None),
        Value::Array(parts) if parts.len() == 2 => {
            let host = value_text(&parts[0]);
            let port = value_text(&parts[1]).parse::<u16>().ok().filter(|p| *p > 0);
            match (host.is_empty(), port) {
                (false, Some(port)) => Ok(Some(NodeAddr { host, port })),
                _ => Err(Error::reply("SENTINEL GET-MASTER-ADDR-BY-NAME", format!("not an address: {v:?}"))),
            }
        }
        other => Err(Error::reply(
            "SENTINEL GET-MASTER-ADDR-BY-NAME",
            format!("expected two elements, got {other:?}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reply_is_an_address_or_nothing() {
        let bulk = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let addr = parse_addr(&Value::Array(vec![bulk("10.0.0.5"), bulk("6379")])).unwrap();
        assert_eq!(addr.unwrap().to_string(), "10.0.0.5:6379");
        assert_eq!(parse_addr(&Value::Nil).unwrap(), None);
        assert!(parse_addr(&Value::Array(vec![bulk("10.0.0.5"), bulk("zero")])).is_err());
        assert!(parse_addr(&Value::Array(vec![bulk("10.0.0.5")])).is_err());
        assert!(parse_addr(&Value::Int(1)).is_err());
    }
}
