//! Asking the high-trust peers for their offers, every [`ROUND`] while this node has a live offer.

use std::sync::Arc;

use ed25519_dalek::VerifyingKey;
use tokio::task::JoinSet;

use common::shares::{MAX_OFFER_BYTES, OfferAnswer};

use super::{ROUND, own_offer, sharing_peers};
use crate::peers;
use crate::state::Engine;

/// Larger answers are refused: an offer at its bound, plus nonce and key.
const MAX_ANSWER_BYTES: usize = MAX_OFFER_BYTES + 1024;

/// Every [`ROUND`], one [`exchange`] while the crawler's offer is live.
pub async fn run(engine: Arc<Engine>) {
    loop {
        if own_offer(&engine, peers::unix_now()).is_some() {
            exchange(&engine).await;
        }
        tokio::time::sleep(ROUND).await;
    }
}

/// One round: every peer that is high trust now and not suspended, in parallel, each within
/// `MYRIAD_FEDERATION_TIMEOUT_MS`. A verified answer replaces the peer's offer, `null` removes it;
/// a failure keeps the last one until it expires.
pub async fn exchange(engine: &Arc<Engine>) {
    let mut tasks = JoinSet::new();
    for (i, key) in sharing_peers(engine) {
        let engine = engine.clone();
        tasks.spawn(async move {
            let timeout = engine.config.federation_timeout;
            let answer = match tokio::time::timeout(timeout, ask(&engine, i, key)).await {
                Ok(Some(answer)) => answer,
                Ok(None) => return,
                Err(_) => {
                    tracing::debug!("peer {} crawl offer timed out", engine.config.peers[i].url);
                    return;
                }
            };
            let mut held = engine.shares.lock().unwrap();
            match answer.offer {
                Some(offer) => {
                    held.peers.insert(answer.key, (offer, peers::unix_now()));
                }
                None => {
                    held.peers.remove(&answer.key);
                }
            }
        });
    }
    while tasks.join_next().await.is_some() {}
}

/// Peer `i`'s answer: to this request's nonce, signed by `key`, naming `key`, its offer within the
/// bounds. Debug logs only for refusals and failures, which repeat every round.
async fn ask(engine: &Engine, i: usize, key: VerifyingKey) -> Option<OfferAnswer> {
    let url = &engine.config.peers[i].url;
    let asked: Result<(_, OfferAnswer), _> =
        peers::signed_request(engine, i, "crawl-offer", Some(key), |s| s, MAX_ANSWER_BYTES).await;
    match asked {
        Ok((_, answer)) => {
            if let Some(problem) = answer.offer.as_ref().and_then(|o| o.problem()) {
                tracing::warn!("peer {url} crawl offer out of bounds: {problem}");
                return None;
            }
            Some(answer)
        }
        Err(refused) if refused.is_routine() => {
            tracing::debug!("peer {url} crawl offer: {refused}");
            None
        }
        Err(refused) => {
            tracing::warn!("peer {url} crawl offer: {refused}");
            None
        }
    }
}
