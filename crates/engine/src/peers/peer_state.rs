//! What the engine knows of each peer: `peers.json`, the runtime state, keys and suspensions.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use ed25519_dalek::VerifyingKey;
use governor::Quota;
use serde::{Deserialize, Serialize};

use common::peers::ConfiguredPeer;
use common::{FiltersSummary, NodeInfo, PeerOutcome, Trust, signing};

use crate::config::Config;
use crate::state::Engine;

/// One entry of `peers.json`, keyed by the peer's configured URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPeer {
    /// Saved on the first valid answer of a peer configured without a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended_until: Option<u64>,
}

/// In memory only; restarts begin at the trust level's weight.
pub struct PeerRuntime {
    pub weight: f64,
    pub fails_in_row: u32,
    /// Zero when the peer is not backing off.
    pub backoff: Duration,
    pub retry_at: Option<Instant>,
    /// Token bucket pacing searches to this peer: tokens left and when they were last counted.
    pace: Option<(f64, Instant)>,
    /// Outcome of the last query sent to the peer and its unix second. Cached answers and peers
    /// not asked leave it.
    pub last_outcome: Option<(PeerOutcome, u64)>,
    /// The peer's report on the filters of the last answered search that sent it some (D0062).
    pub last_filters: Option<FiltersSummary>,
    /// The peer's last verified `/federation/info` answer and its unix second.
    pub info: Option<(NodeInfo, u64)>,
    /// A community peer's key, while it serves a valid node certificate of the root.
    pub certified: Option<VerifyingKey>,
    /// What the peer's last answer announced as its protocol, while that is not ours.
    pub incompatible: Option<String>,
    /// The (certified, dialled) addresses of the mismatch already warned about; `None` while
    /// they match or none was seen.
    pub address_warned: Option<(Option<String>, Option<String>)>,
}

impl PeerRuntime {
    pub fn new(weight: f64) -> PeerRuntime {
        PeerRuntime {
            weight,
            fails_in_row: 0,
            backoff: Duration::ZERO,
            retry_at: None,
            pace: None,
            last_outcome: None,
            last_filters: None,
            info: None,
            certified: None,
            incompatible: None,
            address_warned: None,
        }
    }

    /// Takes one search token from a bucket that starts full at the quota's burst and refills at
    /// its rate; false when it is empty.
    pub fn take_search_token(&mut self, quota: Quota, now: Instant) -> bool {
        let burst = f64::from(quota.burst_size().get());
        let (tokens, at) = self.pace.unwrap_or((burst, now));
        let refilled = (tokens
            + now.saturating_duration_since(at).as_secs_f64()
                / quota.replenish_interval().as_secs_f64())
        .min(burst);
        let taken = refilled >= 1.0;
        self.pace = Some((if taken { refilled - 1.0 } else { refilled }, now));
        taken
    }
}

/// Records what peer `i`'s answer announced: `Some` text when it is not our protocol, which also
/// shows as the peer's last outcome, `None` when it is, which clears that outcome.
pub(super) fn note_protocol(engine: &Engine, i: usize, announced: Option<String>) {
    let mut runtime = engine.runtime.lock().unwrap();
    let state = &mut runtime[i];
    if announced.is_some() {
        if state.incompatible != announced {
            tracing::warn!(
                "peer {} speaks protocol {}, this node {}",
                engine.config.peers[i].url,
                announced.as_deref().unwrap_or_default(),
                signing::PROTOCOL
            );
        }
        state.last_outcome = Some((PeerOutcome::Incompatible, unix_now()));
    } else if state
        .last_outcome
        .is_some_and(|(outcome, _)| outcome == PeerOutcome::Incompatible)
    {
        state.last_outcome = None;
    }
    state.incompatible = announced;
}

pub use common::unix_now;

pub fn load_saved(path: &Path) -> Result<BTreeMap<String, SavedPeer>, String> {
    let saved: BTreeMap<String, SavedPeer> = common::store::read_json(path)?.unwrap_or_default();
    for (url, peer) in &saved {
        if peer
            .key
            .as_deref()
            .is_some_and(|key| signing::decode_key(key).is_none())
        {
            return Err(format!("{}: invalid key for {url}", path.display()));
        }
    }
    Ok(saved)
}

/// Writes `peers.json` through a temporary file, so a crash never leaves half a file. Expired
/// suspensions are left out.
pub(super) fn persist(engine: &Engine, saved: &BTreeMap<String, SavedPeer>) {
    let now = unix_now();
    let current: BTreeMap<&String, SavedPeer> = saved
        .iter()
        .map(|(url, peer)| {
            let peer = SavedPeer {
                key: peer.key.clone(),
                suspended_until: peer.suspended_until.filter(|&until| until > now),
            };
            (url, peer)
        })
        .filter(|(_, peer)| *peer != SavedPeer::default())
        .collect();
    let json = serde_json::to_vec_pretty(&current).expect("string-keyed map of derived Serialize");
    if let Err(err) = common::store::write(&engine.peers_file, &json) {
        tracing::error!("{err}");
    }
}

/// The weight a peer of this trust level starts at and returns to.
pub fn weight_of(trust: Trust, config: &Config) -> f64 {
    match trust {
        Trust::High => config.weight_high,
        Trust::Low => config.weight_low,
    }
}

/// Peer `i`'s trust now: a community peer is high while its root-issued node certificate holds.
pub fn trust(engine: &Engine, i: usize) -> Trust {
    let peer = &engine.config.peers[i];
    if peer.community && engine.runtime.lock().unwrap()[i].certified.is_some() {
        Trust::High
    } else {
        peer.trust
    }
}

/// The key peer `i` must sign with: a community peer's certified key, else the pinned or saved
/// one.
pub fn expected_key(engine: &Engine, i: usize) -> Option<VerifyingKey> {
    let certified = engine.runtime.lock().unwrap()[i].certified;
    certified.or_else(|| saved_key(&engine.config.peers[i], &engine.saved.lock().unwrap()))
}

/// The key `peer` is pinned to, else the one saved in `peers.json`.
pub(super) fn saved_key(
    peer: &ConfiguredPeer,
    saved: &BTreeMap<String, SavedPeer>,
) -> Option<VerifyingKey> {
    peer.pinned.or_else(|| {
        saved
            .get(&peer.url)
            .and_then(|entry| entry.key.as_deref())
            .and_then(signing::decode_key)
    })
}

/// A key from `MYRIAD_PEERS` or saved in `peers.json`.
pub fn is_known_key(engine: &Engine, key: &VerifyingKey) -> bool {
    engine
        .config
        .peers
        .iter()
        .any(|peer| peer.pinned == Some(*key))
        || engine
            .saved
            .lock()
            .unwrap()
            .values()
            .any(|entry| entry.key.as_deref().and_then(signing::decode_key) == Some(*key))
        || engine
            .runtime
            .lock()
            .unwrap()
            .iter()
            .any(|state| state.certified == Some(*key))
}

/// The peers that are high trust now, with their expected keys: a `high` entry, or a `community`
/// entry while its node certificate holds; with a known key and not suspended. Evidence, crawl
/// offers and users' filter trust all ask this.
pub fn high_trust_now(engine: &Engine) -> Vec<(usize, VerifyingKey)> {
    (0..engine.config.peers.len())
        .filter(|&i| trust(engine, i) == Trust::High && !is_suspended(engine, i))
        .filter_map(|i| Some((i, expected_key(engine, i)?)))
        .collect()
}

/// Sets community peer `i`'s certified key; a change of trust resets its weight to the new
/// level's.
pub fn set_certified(engine: &Engine, i: usize, key: Option<VerifyingKey>) {
    let mut runtime = engine.runtime.lock().unwrap();
    let state = &mut runtime[i];
    if state.certified.is_some() != key.is_some() {
        let trust = if key.is_some() {
            Trust::High
        } else {
            Trust::Low
        };
        state.weight = weight_of(trust, &engine.config);
        tracing::info!(
            "community peer {} is {} trust",
            engine.config.peers[i].url,
            if key.is_some() { "high" } else { "low" }
        );
    }
    state.certified = key;
}

/// Whether `key` belongs to a suspended peer, whose queries are refused.
pub fn is_suspended_key(engine: &Engine, key: &VerifyingKey) -> bool {
    let now = unix_now();
    let saved = engine.saved.lock().unwrap();
    saved
        .iter()
        .filter(|(_, entry)| entry.suspended_until.is_some_and(|until| until > now))
        .any(|(url, entry)| {
            let pinned = engine.config.peers.iter().find(|peer| &peer.url == url);
            pinned
                .and_then(|peer| peer.pinned)
                .or_else(|| entry.key.as_deref().and_then(signing::decode_key))
                == Some(*key)
        })
}

pub fn is_suspended(engine: &Engine, peer: usize) -> bool {
    let now = unix_now();
    engine
        .saved
        .lock()
        .unwrap()
        .get(&engine.config.peers[peer].url)
        .and_then(|entry| entry.suspended_until)
        .is_some_and(|until| until > now)
}
