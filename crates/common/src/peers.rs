//! Peers as `MYRIAD_PEERS` names them and the engine reports them, and a node's description of
//! itself.

use std::collections::BTreeMap;

use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::community::Certificate;
use crate::federation::SkipReason;
use crate::filters::FilterInfo;
use crate::signing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    High,
    Low,
}

/// One `MYRIAD_PEERS` entry; the engine and the filters service read the same value.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfiguredPeer {
    /// As configured; the key in `peers.json` and in the peer list.
    pub url: String,
    /// The peer's `/federation/search`; other federation routes join onto it.
    pub endpoint: Url,
    /// As configured; a `community` peer is configured low and counts as high at the engine
    /// while it holds a node certificate of the root.
    pub trust: Trust,
    pub pinned: Option<VerifyingKey>,
    /// `url community`: a sibling under the same root (D0073, D0004's sibling rule).
    pub community: bool,
}

/// Comma-separated `url trust [key]` entries: `high` needs a key, `low` may have one,
/// `community` takes none. Only http and https, each URL once.
pub fn parse_peers(value: &str) -> Result<Vec<ConfiguredPeer>, String> {
    let mut peers: Vec<ConfiguredPeer> = Vec::new();
    for entry in value.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let fields: Vec<&str> = entry.split_whitespace().collect();
        let (url, trust, key) = match fields.as_slice() {
            [url, trust] => (*url, *trust, None),
            [url, trust, key] => (*url, *trust, Some(*key)),
            _ => return Err(format!("expected `url trust [key]`, got {entry:?}")),
        };
        let base = Url::parse(url).map_err(|err| format!("{url}: {err}"))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(format!("{url}: only http and https"));
        }
        let endpoint = Url::parse(&format!("{}/federation/search", url.trim_end_matches('/')))
            .map_err(|err| format!("{url}: {err}"))?;
        let community = trust == "community";
        let trust = match trust {
            "high" => Trust::High,
            "low" | "community" => Trust::Low,
            other => {
                return Err(format!(
                    "{url}: trust must be high, low or community, got {other:?}"
                ));
            }
        };
        if community && key.is_some() {
            return Err(format!(
                "{url}: a community peer's key comes from its certificate"
            ));
        }
        let pinned = key
            .map(|key| signing::decode_key(key).ok_or_else(|| format!("{url}: invalid key")))
            .transpose()?;
        // High trust means being on the configured list with a known key (D0004).
        if trust == Trust::High && pinned.is_none() {
            return Err(format!("{url}: high trust needs a key"));
        }
        if peers.iter().any(|peer| peer.url == url) {
            return Err(format!("{url}: listed twice"));
        }
        peers.push(ConfiguredPeer {
            url: url.to_owned(),
            endpoint,
            trust,
            pinned,
            community,
        });
    }
    Ok(peers)
}

/// What happened to one peer during a query (D0011).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerOutcome {
    Answered,
    Timeout,
    Error,
    BadSignature,
    KeyMismatch,
    BackingOff,
    Suspended,
    NotAsked,
    /// The peer announces another protocol major, or none (`signing::PROTOCOL`).
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerReport {
    pub url: String,
    pub trust: Trust,
    pub outcome: PeerOutcome,
    /// What the peer did with the search's filters; absent when it was sent none (D0062) or
    /// did not answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<FiltersSummary>,
}

/// A peer's report on a search's filters in counts, never naming a filter (D0062): `GET /peers` is
/// node-wide and may be shown to every visitor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiltersSummary {
    /// Filters the request named.
    pub sent: usize,
    /// Filters the peer applied; absent when its answer did not report (an earlier build).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<usize>,
    /// Filters skipped, by reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skipped: BTreeMap<SkipReason, usize>,
}

/// One entry of the engine's `GET /peers`, in `MYRIAD_PEERS` order (D0069).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerState {
    /// As configured.
    pub url: String,
    pub trust: Trust,
    /// The peer's public key, pinned or saved on first use; absent until the engine knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The current merge weight, which failed re-fetch checks lower from the trust level's.
    pub weight: f64,
    /// Unix seconds; absent when the peer is not suspended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended_until: Option<u64>,
    /// Outcome of the last query sent to the peer; absent before the first since start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<PeerOutcome>,
    /// Unix seconds of `last_outcome`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_outcome_at: Option<u64>,
    /// The peer's report on the filters of the last search that sent it some, in counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_filters: Option<FiltersSummary>,
    /// The peer's last verified `/federation/info` answer; absent before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<NodeInfo>,
    /// Unix seconds `info` was received.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_at: Option<u64>,
    /// What the peer's `Myriad-Protocol` header said at its last answer that was not ours, `none`
    /// for no header; absent while the peer is compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incompatible: Option<String>,
}

/// A node's description of itself on its federation port, signed like a search answer (D0069).
/// Nothing of the private index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    /// The request's nonce, so an answer cannot be replayed to another request.
    #[serde(default)]
    pub nonce: String,
    /// The answering node's public key, unpadded base64url.
    pub key: String,
    /// The protocol major the node speaks (`signing::PROTOCOL`); 0 from a build that predates it.
    #[serde(default)]
    pub protocol: u32,
    /// Committed pages of the public index; absent while the index does not answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u64>,
    /// Filters the node hosts as a maintainer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<FilterInfo>,
    /// The signing key of the filters service that hosts `hosts`, as its signed index names it, so
    /// a peer's users can subscribe to them when the node is high trust (D0059, D0078).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters_key: Option<String>,
    /// That filters service's public URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters_url: Option<String>,
    /// Filters the node subscribes to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribes: Vec<FilterInfo>,
    /// The software version (`CARGO_PKG_VERSION`).
    pub version: String,
    pub uptime_secs: u64,
    /// The node's own node certificate from its community's root (D0073), for its siblings: the
    /// answer's signature shows the node holds the certified key. Absent outside a community.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Certificate>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seed: u8) -> String {
        signing::encode_key(&ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key())
    }

    #[test]
    fn peers_take_every_entry_form() {
        let (a, b) = (key(1), key(2));
        let peers = parse_peers(&format!(
            " http://engine-2:7004 high {a}, http://engine-3:7004/ low,,\
             https://c.test low {b},http://d.test:7004 community "
        ))
        .unwrap();
        let forms: Vec<_> = peers
            .iter()
            .map(|peer| {
                (
                    peer.url.as_str(),
                    peer.endpoint.as_str(),
                    peer.trust,
                    peer.pinned.map(|key| signing::encode_key(&key)),
                    peer.community,
                )
            })
            .collect();
        assert_eq!(
            forms,
            [
                (
                    "http://engine-2:7004",
                    "http://engine-2:7004/federation/search",
                    Trust::High,
                    Some(a),
                    false
                ),
                (
                    "http://engine-3:7004/",
                    "http://engine-3:7004/federation/search",
                    Trust::Low,
                    None,
                    false
                ),
                (
                    "https://c.test",
                    "https://c.test/federation/search",
                    Trust::Low,
                    Some(b),
                    false
                ),
                (
                    "http://d.test:7004",
                    "http://d.test:7004/federation/search",
                    Trust::Low,
                    None,
                    true
                ),
            ]
        );
        assert!(parse_peers("").unwrap().is_empty());
        assert!(parse_peers(" , ").unwrap().is_empty());
    }

    #[test]
    fn peers_refuse_bad_entries() {
        let a = key(1);
        for bad in [
            "http://a:7004 high".to_owned(),
            "http://a:7004 medium".to_owned(),
            "http://a:7004 low notakey".to_owned(),
            format!("http://a:7004 community {a}"),
            format!("http://a:7004 high {a} extra"),
            "ftp://a:7004 low".to_owned(),
            "a:7004 low".to_owned(),
            "not a url".to_owned(),
            "http://a:7004".to_owned(),
            "http://a:7004 low, http://a:7004 community".to_owned(),
        ] {
            assert!(parse_peers(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn peer_state_omits_what_the_engine_does_not_know() {
        let fresh = PeerState {
            url: "http://engine-2:7004".into(),
            trust: Trust::Low,
            key: None,
            weight: 0.5,
            suspended_until: None,
            last_outcome: None,
            last_outcome_at: None,
            last_filters: None,
            info: None,
            info_at: None,
            incompatible: None,
        };
        assert_eq!(
            serde_json::to_value(&fresh).unwrap(),
            serde_json::json!({ "url": "http://engine-2:7004", "trust": "low", "weight": 0.5 })
        );
        let asked = PeerState {
            last_outcome: Some(PeerOutcome::Timeout),
            last_outcome_at: Some(1_761_350_400),
            ..fresh
        };
        let json = serde_json::to_value(&asked).unwrap();
        assert_eq!(json["last_outcome"], "timeout");
        assert_eq!(json["last_outcome_at"], 1_761_350_400);
        assert_eq!(serde_json::from_value::<PeerState>(json).unwrap(), asked);
    }

    #[test]
    fn node_info_without_a_protocol_reads_as_zero_and_unknown_fields_are_ignored() {
        let json =
            serde_json::json!({ "key": "k", "version": "0", "uptime_secs": 1, "future": [1] });
        let info: NodeInfo = serde_json::from_value(json).unwrap();
        assert_eq!(info.protocol, 0);
        assert_eq!(
            serde_json::to_value(PeerOutcome::Incompatible).unwrap(),
            "incompatible"
        );
    }
}
