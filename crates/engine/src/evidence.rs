//! Crawled-id evidence for page verdicts (D0055): which page ids this node's public index
//! holds, asked by peers on `POST /federation/known`, and gathered from this node and its
//! high-trust peers for the node's filters service on `POST /evidence`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::task::JoinSet;

use common::{Evidence, EvidenceRequest, KnownAnswer, KnownRequest, MAX_ID_BYTES, signing};

use crate::state::Engine;
use crate::{federation, peers};

/// Most ids one request asks about, as the index's `POST /pages/known`.
pub const MAX_IDS: usize = 1_000;
/// Bodies of `POST /federation/known`: 1,000 ids of up to 2,048 bytes, JSON-escaped, and the
/// stamp; `POST /evidence` takes 1 KiB less (`common::federation::MAX_EVIDENCE_BODY_BYTES`).
pub const MAX_BODY_BYTES: usize = 5 * 512 * 1024;
/// A peer's answer names at most the ids asked.
const MAX_ANSWER_BYTES: usize = MAX_BODY_BYTES;

fn acceptable(ids: &[String]) -> bool {
    ids.len() <= MAX_IDS
        && ids
            .iter()
            .all(|id| !id.is_empty() && id.len() <= MAX_ID_BYTES)
}

/// The ids of `ids` this node's public index holds; `None` when the index does not answer.
async fn own_index(engine: &Engine, ids: &[String]) -> Option<Vec<String>> {
    let url = engine.config.index_url.join("pages/known").ok()?;
    let answer = engine
        .http
        .post(url)
        .timeout(engine.config.federation_timeout)
        .json(ids)
        .send()
        .await;
    match answer {
        Ok(response) => peers::read_json(response, MAX_ANSWER_BYTES).await,
        Err(err) => {
            tracing::warn!("index known pages: {}", err.without_url());
            None
        }
    }
}

/// `POST /federation/known`: admitted like a search; at most [`MAX_IDS`] ids of at most 2,048
/// bytes (else 400); 502 when the index does not answer.
pub async fn known(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request: KnownRequest = match federation::admit(&engine, remote, &headers, &body) {
        Ok((_, request)) => request,
        Err(refusal) => return refusal.into_response(),
    };
    if !acceptable(&request.ids) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(known) = own_index(&engine, &request.ids).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let answer = KnownAnswer {
        nonce: request.stamp.nonce,
        known,
    };
    federation::signed(&engine, &answer)
}

/// `POST /evidence` `{ids, exclude}` for the node's filters service: asks this node's index and
/// every peer that is high trust now (configured high or certified sibling, not suspended) whose
/// key is not in `exclude`, in parallel within `MYRIAD_FEDERATION_TIMEOUT_MS`. A peer that does not answer, or answers
/// unsigned or for another request, adds nothing. 400 for more than [`MAX_IDS`] ids.
pub async fn gather(
    State(engine): State<Arc<Engine>>,
    Json(request): Json<EvidenceRequest>,
) -> Response {
    if !acceptable(&request.ids) {
        return (
            StatusCode::BAD_REQUEST,
            "ids: at most 1000 of at most 2048 bytes",
        )
            .into_response();
    }
    let ids = Arc::new(request.ids);
    let mut tasks = JoinSet::new();
    for (i, key) in peers::high_trust_now(&engine) {
        let reporter = signing::encode_key(&key);
        if request.exclude.contains(&reporter) {
            continue;
        }
        let (engine, ids) = (Arc::clone(&engine), Arc::clone(&ids));
        tasks.spawn(async move {
            let timeout = engine.config.federation_timeout;
            let asked = tokio::time::timeout(timeout, ask_peer(&engine, i, key, &ids)).await;
            (reporter, asked.ok().flatten().unwrap_or_default())
        });
    }
    let own = own_index(&engine, &ids).await.unwrap_or_default();
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in own {
        by.entry(id).or_default().push("self".to_owned());
    }
    while let Some(joined) = tasks.join_next().await {
        let Ok((reporter, known)) = joined else {
            continue;
        };
        for id in known {
            by.entry(id).or_default().push(reporter.clone());
        }
    }
    // Only ids asked count, whatever an answer adds.
    by.retain(|id, _| ids.contains(id));
    let known = ids
        .iter()
        .filter(|id| by.contains_key(*id))
        .cloned()
        .collect();
    Json(Evidence { known, by }).into_response()
}

/// The ids peer `i` reports holding, from an answer signed by its `key` for this request.
async fn ask_peer(
    engine: &Engine,
    i: usize,
    key: ed25519_dalek::VerifyingKey,
    ids: &[String],
) -> Option<Vec<String>> {
    let request = |stamp| KnownRequest {
        stamp,
        ids: ids.to_vec(),
    };
    let asked: Result<(_, KnownAnswer), _> =
        peers::signed_request(engine, i, "known", Some(key), request, MAX_ANSWER_BYTES).await;
    match asked {
        Ok((_, answer)) => Some(answer.known),
        Err(refused) => {
            let url = &engine.config.peers[i].url;
            if refused.is_routine() {
                tracing::debug!("peer {url} known pages: {refused}");
            } else {
                tracing::warn!("peer {url} known pages: {refused}");
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{Router, routing::post};
    use serde_json::json;

    use common::Stamp;
    use common::federation::MAX_EVIDENCE_BODY_BYTES;

    use super::*;
    use crate::keys;
    use crate::testutil::*;

    /// An index whose `POST /pages/known` holds `held`, taking bodies up to 4 MiB as the index.
    async fn index_holding(held: &[&str]) -> String {
        let held: Vec<String> = held.iter().map(|id| (*id).to_owned()).collect();
        let known = move |Json(ids): Json<Vec<String>>| async move {
            Json(
                ids.into_iter()
                    .filter(|id| held.contains(id))
                    .collect::<Vec<_>>(),
            )
        };
        let limit = axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024);
        serve(Router::new().route("/pages/known", post(known).layer(limit))).await
    }

    async fn node_holding(held: &[&str], vars: &[(&str, &str)]) -> Node {
        let index = index_holding(held).await;
        let mut all = vec![
            ("MYRIAD_INDEX_URL", index.as_str()),
            ("MYRIAD_FEDERATION_TIMEOUT_MS", "15000"),
        ];
        all.extend_from_slice(vars);
        Node::start(&all).await
    }

    #[tokio::test]
    async fn evidence_counts_this_node_and_high_peers_not_the_excluded_issuers() {
        let reporter = node_holding(&["b.test/1"], &[]).await;
        let issuer = node_holding(&["c.test/1"], &[]).await;
        let low = node_holding(&["d.test/1"], &[]).await;
        let suspended = node_holding(&["e.test/1"], &[]).await;
        let peers = [
            reporter.entry("high", true),
            issuer.entry("high", true),
            low.entry("low", true),
            suspended.entry("high", true),
        ]
        .join(",");
        let node = node_holding(&["a.test/1"], &[("MYRIAD_PEERS", &peers)]).await;
        // A suspended peer is not high trust now and is not asked.
        let url = node.engine.config.peers[3].url.clone();
        let until = peers::unix_now() + 600;
        node.engine
            .saved
            .lock()
            .unwrap()
            .entry(url)
            .or_default()
            .suspended_until = Some(until);
        let ids = ["a.test/1", "b.test/1", "c.test/1", "d.test/1", "e.test/1"];
        let body = json!({ "ids": ids, "exclude": [issuer.engine.public_key] });
        let response = node.post("/evidence", body).await;
        assert_eq!(response.status(), 200);
        let evidence: Evidence = response.json().await.unwrap();
        assert_eq!(evidence.known, ["a.test/1", "b.test/1"]);
        let by = |id: &str| evidence.by[id].clone();
        assert_eq!(by("a.test/1"), ["self"]);
        assert_eq!(
            by("b.test/1"),
            std::slice::from_ref(&reporter.engine.public_key)
        );
        // This node's own index counts even when its own key is excluded.
        let body = json!({ "ids": ["a.test/1"], "exclude": [node.engine.public_key] });
        let evidence: Evidence = node.post("/evidence", body).await.json().await.unwrap();
        assert_eq!(evidence.known, ["a.test/1"]);
        // Without the exclusion the issuer's node reports its page too.
        let body = json!({ "ids": ids });
        let evidence: Evidence = node.post("/evidence", body).await.json().await.unwrap();
        assert_eq!(evidence.known, ["a.test/1", "b.test/1", "c.test/1"]);
        // Bounded.
        let many: Vec<String> = (0..=MAX_IDS).map(|n| format!("x.test/{n}")).collect();
        let response = node.post("/evidence", json!({ "ids": many })).await;
        assert_eq!(response.status(), 400);
    }

    /// An `/evidence` body of exactly `len` bytes whose first id is `first`, the others padded
    /// with quotes, which JSON doubles, so the body nears its cap within 1,000 ids.
    fn body_of(len: usize, first: &str) -> Vec<u8> {
        let json_len = |id: &str| serde_json::to_string(id).unwrap().len();
        let mut ids = vec![first.to_owned()];
        // `{"ids":[` and `]}`, the ids and their commas.
        let mut size = 10 + json_len(first);
        let id_of = |n: usize, json: usize| {
            let prefix = format!("q.test/{n}/");
            let quotes = (json - 2 - prefix.len()) / 2;
            let plain = (json - 2 - prefix.len()) % 2;
            format!("{prefix}{}{}", "\"".repeat(quotes), "a".repeat(plain))
        };
        while len - size > 6_000 {
            let id = id_of(ids.len(), 4_000);
            size += 1 + json_len(&id);
            ids.push(id);
        }
        let room = len - size - 2;
        for json in [room / 2, room - room / 2] {
            ids.push(id_of(ids.len(), json));
        }
        let body = serde_json::to_vec(&json!({ "ids": ids })).unwrap();
        assert_eq!(body.len(), len);
        assert!(acceptable(&ids));
        body
    }

    /// Every `/evidence` body the engine takes reaches its peers' `/federation/known` with the
    /// stamp added: one just under the extractor's default 2 MiB, and the largest taken.
    #[tokio::test]
    async fn an_evidence_body_the_engine_takes_reaches_its_peers() {
        let reporter = node_holding(&["held.test/1"], &[]).await;
        let peers = reporter.entry("high", true);
        let node = node_holding(&[], &[("MYRIAD_PEERS", &peers)]).await;
        let post = |body: Vec<u8>| {
            reqwest::Client::new()
                .post(format!("{}/evidence", node.user))
                .header("content-type", "application/json")
                .body(body)
                .send()
        };
        for len in [2 * 1024 * 1024 - 50, MAX_EVIDENCE_BODY_BYTES] {
            let response = post(body_of(len, "held.test/1")).await.unwrap();
            assert_eq!(response.status(), 200, "{len} bytes");
            let evidence: Evidence = response.json().await.unwrap();
            assert_eq!(evidence.known, ["held.test/1"], "{len} bytes");
        }
        // Over it: 413, or the connection closed while the body is still being sent.
        let response = post(body_of(MAX_EVIDENCE_BODY_BYTES + 1, "held.test/1")).await;
        match response {
            Ok(response) => assert_eq!(response.status(), 413),
            Err(err) => assert!(err.is_request(), "{err}"),
        }
    }

    #[tokio::test]
    async fn the_federation_route_answers_signed_for_the_request_and_admits_like_a_search() {
        let node = node_holding(&["a.test/1"], &[]).await;
        let requester = random_key();
        let post_known = async |ids: Vec<String>, signer: Option<&ed25519_dalek::SigningKey>| {
            let body = serde_json::to_vec(&KnownRequest {
                stamp: Stamp {
                    sent_at: peers::unix_now(),
                    nonce: signing::nonce(),
                    to: None,
                },
                ids,
            })
            .unwrap();
            let mut request = reqwest::Client::new()
                .post(format!("{}/federation/known", node.federation))
                .header("content-type", "application/json")
                .header(signing::PROTOCOL_HEADER, signing::PROTOCOL)
                .body(body.clone());
            if let Some(key) = signer {
                for (name, value) in keys::sign(key, &body) {
                    request = request.header(name, value);
                }
            }
            (request.send().await.unwrap(), body)
        };
        let ids = vec!["a.test/1".to_owned(), "b.test/1".to_owned()];
        let (response, sent) = post_known(ids.clone(), Some(&requester)).await;
        assert_eq!(response.status(), 200);
        let headers = response.headers().clone();
        let body = response.bytes().await.unwrap();
        assert_eq!(
            keys::signed_by(&headers, &body),
            Some(node.engine.key.verifying_key())
        );
        let answer: KnownAnswer = serde_json::from_slice(&body).unwrap();
        let request: KnownRequest = serde_json::from_slice(&sent).unwrap();
        assert_eq!(answer.nonce, request.stamp.nonce);
        assert_eq!(answer.known, ["a.test/1"]);
        assert_eq!(post_known(ids, None).await.0.status(), 401);
        let many: Vec<String> = (0..=MAX_IDS).map(|n| format!("x.test/{n}")).collect();
        assert_eq!(post_known(many, Some(&requester)).await.0.status(), 400);
    }
}
