//! Polling the peers' `/federation/info`.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;

use common::NodeInfo;

use super::http::signed_request;
use super::peer_state::{expected_key, is_suspended, unix_now};
use crate::community;
use crate::state::Engine;

/// How often each peer's `/federation/info` is asked.
pub const INFO_INTERVAL: Duration = Duration::from_secs(60);
/// Larger info answers are refused; a node description with a few dozen filters is a few KB.
const MAX_INFO_BYTES: usize = 64 * 1024;

/// Asks the peers for their `/federation/info` at startup and every minute after.
pub async fn poll_info(engine: Arc<Engine>) {
    loop {
        refresh_info(&engine).await;
        tokio::time::sleep(INFO_INTERVAL).await;
    }
}

/// One round: every peer not suspended, in parallel, each within `MYRIAD_FEDERATION_TIMEOUT_MS`.
/// A verified answer replaces the peer's info; a failure keeps the last one with its time. The
/// community peers' certificates are checked against the answers after the round.
pub async fn refresh_info(engine: &Arc<Engine>) {
    let mut tasks = JoinSet::new();
    for i in 0..engine.config.peers.len() {
        if is_suspended(engine, i) {
            continue;
        }
        let engine = engine.clone();
        tasks.spawn(async move {
            let timeout = engine.config.federation_timeout;
            match tokio::time::timeout(timeout, request_info(&engine, i)).await {
                Ok(Some(info)) => {
                    engine.runtime.lock().unwrap()[i].info = Some((info, unix_now()));
                }
                Ok(None) => {}
                Err(_elapsed) => {
                    tracing::debug!("peer {} info timed out", engine.config.peers[i].url);
                }
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    community::check_siblings(engine);
}

/// Peer `i`'s info: an answer to this request's nonce, signed by the key it names, which must be
/// the peer's pinned or saved key when there is one, for a community peer its certified key. A
/// key is never saved from an info answer: trust on first use stays with the first search answer
/// (D0011), which a poll the user did not ask for should not decide.
async fn request_info(engine: &Engine, i: usize) -> Option<NodeInfo> {
    // A community peer's key comes from the certificate its info carries, so a key saved while
    // it was low must not keep that info out.
    let expected = if engine.config.peers[i].community {
        engine.runtime.lock().unwrap()[i].certified
    } else {
        expected_key(engine, i)
    };
    let asked = signed_request(engine, i, "info", expected, |s| s, MAX_INFO_BYTES).await;
    match asked {
        Ok((_, info)) => Some(info),
        Err(refused) => {
            let url = &engine.config.peers[i].url;
            // Debug only for a peer down or without the route, which would log every minute.
            if refused.is_routine() {
                tracing::debug!("peer {url} info: {refused}");
            } else {
                tracing::warn!("peer {url} info: {refused}");
            }
            None
        }
    }
}
