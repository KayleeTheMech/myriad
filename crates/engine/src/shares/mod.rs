//! Shared crawl responsibility among high-trust nodes (D0033, `docs/design-crawl-shares.md`):
//! the crawler's offer, the offers of the high-trust peers, and the split every node computes
//! alike. Memory only.

mod endpoints;
mod exchange;
mod split;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ed25519_dalek::VerifyingKey;

use common::shares::{CrawlOffer, CrawlShare, MAX_SHARE_BYTES};
use common::signing;

use crate::state::Engine;
use crate::{community, peers};

pub use endpoints::{offer, share};
#[cfg(test)]
pub use exchange::exchange;
pub use exchange::run;

/// How often the engine asks its high-trust peers for their offers; the crawler posts its own as
/// often.
pub const ROUND: Duration = Duration::from_secs(common::shares::ROUND_SECS);
/// Seconds an offer counts without renewal: three rounds.
pub const OFFER_TTL_SECS: u64 = 3 * ROUND.as_secs();

/// The offers this engine holds.
#[derive(Default)]
pub struct Held {
    /// The crawler's last offer and the unix second it came.
    pub own: Option<(CrawlOffer, u64)>,
    /// High-trust peers' last offers by key, each with the unix second it came.
    pub peers: HashMap<String, (CrawlOffer, u64)>,
    /// The last split with the live offers (key, offer; this node first) it was computed from.
    split: Option<(Vec<(String, CrawlOffer)>, CrawlShare)>,
    /// When a split was last started, for [`MIN_RECOMPUTE`].
    split_started: Option<Instant>,
    /// Whether the last split's seeds alone were over [`MAX_SHARE_BYTES`], so this node leaves
    /// its offer out of the peers' answers and they do not count it as an owner.
    withheld: bool,
    /// Keys of revoked pinned peers already logged.
    revoked_logged: HashSet<String>,
}

/// Least time between two computations of the split; the crawler asks once per round.
pub const MIN_RECOMPUTE: Duration = Duration::from_secs(1);

fn live(at: u64, now: u64) -> bool {
    now.saturating_sub(at) < OFFER_TTL_SECS
}

/// The crawler's offer while it is live.
pub fn own_offer(engine: &Engine, now: u64) -> Option<CrawlOffer> {
    let held = engine.shares.lock().unwrap();
    let own = held.own.as_ref().filter(|(_, at)| live(*at, now));
    own.map(|(offer, _)| offer.clone())
}

/// What this node tells its peers it offers: its live offer, unless the sites it would own are
/// more than its crawler can be given.
pub fn offered(engine: &Engine, now: u64) -> Option<CrawlOffer> {
    let withheld = engine.shares.lock().unwrap().withheld;
    own_offer(engine, now).filter(|_| !withheld)
}

/// This node's share at `now`: its live offer split with the live offers of the peers that are
/// high trust now. Empty while it has no live offer. The split runs off the async threads and
/// is kept while the live offers stay the same; a changed set is split at most once per
/// [`MIN_RECOMPUTE`], and `None` means too soon. The share is kept within [`MAX_SHARE_BYTES`], the
/// most the crawler reads (see [`fit`]).
pub async fn current_share(engine: &Engine, now: u64) -> Option<CrawlShare> {
    share_within(engine, now, MAX_SHARE_BYTES).await
}

/// [`current_share`] with the answer's size bound as given.
async fn share_within(engine: &Engine, now: u64, cap: usize) -> Option<CrawlShare> {
    let trusted = high_trust_keys(engine);
    let inputs = {
        let mut held = engine.shares.lock().unwrap();
        let Some((own, _)) = held.own.as_ref().filter(|(_, at)| live(*at, now)) else {
            return Some(CrawlShare::default());
        };
        let mut inputs = vec![(engine.public_key.clone(), own.clone())];
        let mut others: Vec<_> = held
            .peers
            .iter()
            .filter(|(key, (_, at))| {
                live(*at, now) && trusted.contains(*key) && **key != engine.public_key
            })
            .map(|(key, (offer, _))| (key.clone(), offer.clone()))
            .collect();
        others.sort_by(|a, b| a.0.cmp(&b.0));
        inputs.extend(others);
        match &held.split {
            Some((from, share)) if *from == inputs => return Some(share.clone()),
            _ => {}
        }
        if held
            .split_started
            .is_some_and(|at| at.elapsed() < MIN_RECOMPUTE)
        {
            return None;
        }
        held.split_started = Some(Instant::now());
        inputs
    };
    let own_key = engine.public_key.clone();
    let (inputs, fitted) = tokio::task::spawn_blocking(move || {
        let claimants: Vec<_> = inputs
            .iter()
            .map(|(key, offer)| split::Claimant { key, offer })
            .collect();
        let share = split::share_of(&own_key, &claimants);
        (inputs, fit(share, cap))
    })
    .await
    .expect("the split does not panic");
    if fitted.withheld {
        tracing::warn!(
            "crawl share: the seeds of the sites this node would own alone are over {cap} bytes; its offer is left out of its peers' answers and its crawler takes no shared seeds until the offers change"
        );
    } else if fitted.trimmed > 0 {
        tracing::warn!(
            "crawl share over {cap} bytes: {} sites crawled elsewhere left out of the answer, so this node's crawler may crawl them too",
            fitted.trimmed
        );
    }
    let mut held = engine.shares.lock().unwrap();
    held.withheld = fitted.withheld;
    held.split = Some((inputs, fitted.share.clone()));
    Some(fitted.share)
}

/// A share cut to fit its answer.
struct Fitted {
    share: CrawlShare,
    /// Sites dropped from `elsewhere`.
    trimmed: usize,
    /// The seeds alone did not fit: nothing is delivered and the offer must be withheld.
    withheld: bool,
}

/// `share` within `cap` bytes of JSON. The sites crawled elsewhere go first, from the end of the
/// sorted list: the crawler may then crawl some twice, never none. If the seeds alone are over
/// `cap`, this node cannot crawl what it would own, so it delivers nothing and the caller leaves
/// its offer out, and the peers take those sites.
fn fit(mut share: CrawlShare, cap: usize) -> Fitted {
    let size = |share: &CrawlShare| serde_json::to_vec(share).map_or(usize::MAX, |json| json.len());
    if size(&share) <= cap {
        return Fitted {
            share,
            trimmed: 0,
            withheld: false,
        };
    }
    let elsewhere = std::mem::take(&mut share.elsewhere);
    let base = size(&share);
    if base > cap {
        return Fitted {
            share: CrawlShare::default(),
            trimmed: elsewhere.len(),
            withheld: true,
        };
    }
    // Each entry costs its quoted text and a comma.
    let mut room = cap - base;
    let mut kept = 0;
    for site in &elsewhere {
        let cost = serde_json::to_string(site).map_or(usize::MAX, |json| json.len()) + 1;
        if cost > room {
            break;
        }
        room -= cost;
        kept += 1;
    }
    let trimmed = elsewhere.len() - kept;
    share.elsewhere = elsewhere.into_iter().take(kept).collect();
    Fitted {
        share,
        trimmed,
        withheld: false,
    }
}

/// The peers that are high trust now and whose key the community root has not revoked: a pinned
/// `high` peer stays trusted for searches after a revocation but takes no part in the split, since
/// a revoked key should not steer what others crawl. Each such peer is logged once.
fn sharing_peers(engine: &Engine) -> Vec<(usize, VerifyingKey)> {
    let mut sharing = peers::high_trust_now(engine);
    sharing.retain(|(i, key)| {
        let encoded = signing::encode_key(key);
        if !community::node_revoked(engine, &encoded) {
            return true;
        }
        let first = engine
            .shares
            .lock()
            .unwrap()
            .revoked_logged
            .insert(encoded);
        if first {
            tracing::warn!(
                "crawl share: peer {} is pinned high but its key was revoked by the community root; it takes no part in the split",
                engine.config.peers[*i].url
            );
        }
        false
    });
    sharing
}

/// The expected keys of the peers that take part in the split.
fn high_trust_keys(engine: &Engine) -> HashSet<String> {
    let sharing = sharing_peers(engine).into_iter();
    sharing.map(|(_, key)| signing::encode_key(&key)).collect()
}

#[cfg(test)]
mod tests;
