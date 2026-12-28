//! Signed federation requests and answers for the gateway.

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::VerifyingKey;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::JoinSet;

use common::limits::address_key;
use common::{
    FederationAnswer, FederationRequest, FilterId, FiltersReport, NodeInfo, SearchFilters,
    SkipReason, SkippedFilter, Stamp, federation::MAX_REQUEST_FILTERS, signing,
};

use crate::config::PluginConfig;
use crate::plugin;
use crate::rank::{self, PluginOutput};
use crate::state::Node;

pub const MAX_QUERY_BYTES: usize = 8_192;
pub const MAX_BODY_BYTES: usize = 6 * MAX_QUERY_BYTES + 1024 + MAX_REQUEST_FILTERS * 160;
const MAX_CLOCK_SKEW_SECS: u64 = 60;
const NONCE_WINDOW: Duration = Duration::from_secs(2 * MAX_CLOCK_SKEW_SECS + 2);
const MAX_NONCES: usize = 100_000;

pub struct Nonces {
    current: HashSet<String>,
    previous: HashSet<String>,
    rotated_at: Instant,
}

impl Default for Nonces {
    fn default() -> Nonces {
        Nonces {
            current: HashSet::new(),
            previous: HashSet::new(),
            rotated_at: Instant::now(),
        }
    }
}

#[derive(Debug, PartialEq)]
enum NonceCheck {
    First,
    Replayed,
    Full,
}

impl Nonces {
    fn check(&mut self, nonce: &str, now: Instant) -> NonceCheck {
        if self.holds(nonce, now) {
            NonceCheck::Replayed
        } else if self.current.len() + self.previous.len() >= MAX_NONCES {
            NonceCheck::Full
        } else {
            self.current.insert(nonce.to_owned());
            NonceCheck::First
        }
    }

    fn holds(&mut self, nonce: &str, now: Instant) -> bool {
        self.rotate(now);
        self.current.contains(nonce) || self.previous.contains(nonce)
    }

    fn rotate(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.rotated_at);
        if elapsed >= NONCE_WINDOW {
            self.previous = std::mem::take(&mut self.current);
            if elapsed >= 2 * NONCE_WINDOW {
                self.previous.clear();
            }
            self.rotated_at = now;
        }
    }
}

pub async fn search(
    State(node): State<Arc<Node>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (_, request): (_, FederationRequest) = match admit(&node, remote, &headers, &body) {
        Ok(admitted) => admitted,
        Err(status) => return status.into_response(),
    };
    if request.query.len() > MAX_QUERY_BYTES {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let enabled: Vec<(usize, PluginConfig)> = node
        .config
        .plugins
        .iter()
        .enumerate()
        .filter(|(_, p)| p.enabled)
        .map(|(i, p)| (i, p.clone()))
        .collect();

    let mut collected: Vec<(usize, PluginConfig, Result<Vec<plugin::PluginResult>, ()>)> =
        Vec::new();
    if !enabled.is_empty() {
        let mut joinset: JoinSet<(usize, PluginConfig, Result<Vec<plugin::PluginResult>, ()>)> =
            JoinSet::new();
        let mut pending: BTreeMap<usize, String> = BTreeMap::new();
        for (order, (global_idx, plugin)) in enabled.clone().into_iter().enumerate() {
            pending.insert(order, plugin.name.clone());
            let node = node.clone();
            let plugin = plugin.clone();
            let query = request.query.clone();
            joinset.spawn(async move {
                if node.plugin_limiters[global_idx].check().is_err() {
                    tracing::warn!(plugin = %plugin.name, "plugin rate limited");
                    return (order, plugin, Err(()));
                }
                let res = plugin::execute(&plugin, node.config.plugin_dir.as_deref(), &query).await;
                (order, plugin, res)
            });
        }
        let deadline = tokio::time::Instant::now() + node.config.hard_limit;
        let mut timed_out = false;
        loop {
            if joinset.is_empty() {
                break;
            }
            tokio::select! {
                Some(joined) = joinset.join_next() => {
                    match joined {
                        Ok((order, plugin, res)) => {
                            pending.remove(&order);
                            collected.push((order, plugin, res));
                        }
                        Err(err) => tracing::warn!("plugin task join failed: {err}"),
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    timed_out = true;
                    break;
                }
            }
        }
        if timed_out {
            let cut: Vec<String> = pending.values().cloned().collect();
            if !cut.is_empty() {
                tracing::warn!(plugins = ?cut, "plugins cut by global hard limit");
            }
            joinset.abort_all();
            while let Some(joined) = joinset.join_next().await {
                match joined {
                    Ok((order, plugin, res)) => {
                        pending.remove(&order);
                        collected.push((order, plugin, res));
                    }
                    Err(err) => tracing::warn!("plugin task join failed: {err}"),
                }
            }
        }
    }
    collected.sort_by_key(|t| t.0);

    let mut plugin_outputs: Vec<PluginOutput> = Vec::new();
    for (_, plugin, res) in collected {
        match res {
            Ok(results) => {
                plugin_outputs.push(PluginOutput::from_config(&plugin, results));
            }
            Err(()) => {
                tracing::warn!(plugin = %plugin.name, "plugin failed for this query");
            }
        }
    }

    let ranked = rank::rank(&plugin_outputs);

    signed(
        &node,
        &FederationAnswer {
            nonce: request.nonce,
            results: ranked,
            or_fallback: false,
            filters: report(request.filters.as_ref()),
        },
    )
}

pub async fn info(
    State(node): State<Arc<Node>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (_, stamp): (_, Stamp) = match admit(&node, remote, &headers, &body) {
        Ok(admitted) => admitted,
        Err(status) => return status.into_response(),
    };
    signed(
        &node,
        &NodeInfo {
            nonce: stamp.nonce,
            key: node.public_key.clone(),
            protocol: signing::PROTOCOL,
            pages: None,
            hosts: Vec::new(),
            filters_key: None,
            filters_url: None,
            subscribes: Vec::new(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            uptime_secs: node.started.elapsed().as_secs(),
            certificate: None,
        },
    )
}

fn report(filters: Option<&SearchFilters>) -> Option<FiltersReport> {
    filters.map(|filters| FiltersReport {
        applied: Vec::new(),
        skipped: filters
            .favor
            .iter()
            .chain(&filters.disfavor)
            .cloned()
            .map(|id: FilterId| SkippedFilter {
                id,
                reason: SkipReason::NotHeld,
            })
            .collect(),
    })
}

fn admit<T: DeserializeOwned>(
    node: &Node,
    remote: SocketAddr,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(VerifyingKey, T), StatusCode> {
    if node.per_ip.check_key(&address_key(remote.ip())).is_err() {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    if !signing::same_protocol(headers) {
        return Err(StatusCode::UPGRADE_REQUIRED);
    }
    let Some(key) = signing::signed_by(headers, body) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let (Ok(request), Ok(stamp)) = (
        serde_json::from_slice::<T>(body),
        serde_json::from_slice::<Stamp>(body),
    ) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if URL_SAFE_NO_PAD
        .decode(&stamp.nonce)
        .map_or(true, |nonce| nonce.len() != 16)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if common::unix_now().abs_diff(stamp.sent_at) > MAX_CLOCK_SKEW_SECS {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if stamp
        .to
        .is_some_and(|to| signing::decode_key(&to) != Some(node.key.verifying_key()))
    {
        return Err(StatusCode::MISDIRECTED_REQUEST);
    }
    if node
        .nonces
        .lock()
        .unwrap()
        .holds(&stamp.nonce, Instant::now())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if node.per_key.check_key(key.as_bytes()).is_err() || node.unknown_keys.check().is_err() {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    match node
        .nonces
        .lock()
        .unwrap()
        .check(&stamp.nonce, Instant::now())
    {
        NonceCheck::First => Ok((key, request)),
        NonceCheck::Replayed => Err(StatusCode::UNAUTHORIZED),
        NonceCheck::Full => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn signed(node: &Node, value: &impl Serialize) -> Response {
    let body = serde_json::to_vec(value).expect("derived Serialize of wire values");
    let [signed_key, signature, _] = signing::request_headers(&node.key, &body);
    (
        [
            (header::CONTENT_TYPE.as_str(), "application/json".to_owned()),
            signed_key,
            signature,
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonces_expire_only_after_the_freshness_window() {
        let start = Instant::now();
        let mut nonces = Nonces {
            rotated_at: start,
            ..Nonces::default()
        };
        assert_eq!(nonces.check("once", start), NonceCheck::First);
        assert_eq!(
            nonces.check("once", start + Duration::from_secs(121)),
            NonceCheck::Replayed
        );
        assert_eq!(
            nonces.check("once", start + 2 * NONCE_WINDOW),
            NonceCheck::First
        );
    }
}
