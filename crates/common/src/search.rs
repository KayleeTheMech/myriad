//! The search answer of the engine and the index, and the engine's per-query switches.

use serde::{Deserialize, Serialize};

use crate::peers::{PeerOutcome, PeerReport};
use crate::wire::is_false;

/// Response of the engine's `GET /search?q=...`, and of the index's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub results: Vec<SearchResult>,
    /// Every configured peer with its outcome; set by the engine only (D0011).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<PeerReport>,
    /// Pages only low-trust peers returned and the merged results lack, shown in their own
    /// section; set by the engine only, with `low_trust` on (D0041).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub low_trust: Vec<SearchResult>,
    /// AND matched nothing, so the query ran as OR (D0038). The index sets it; the
    /// engine passes on its local index's flag.
    #[serde(default, skip_serializing_if = "is_false")]
    pub or_fallback: bool,
    /// A spelling suggestion for a query that found little ("did you mean", D0042). The index sets
    /// it; the engine passes on its local index's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    /// This node's own index gave no answer (`timeout`, or `error` for a failure or a busy
    /// index's 503) while peers did: the results are the peers' alone. Absent when the index
    /// answered; set by the engine only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_index: Option<PeerOutcome>,
    /// The chosen filters (`favor=`, `disfavor=`) the index holds no release of, sorted; set by the
    /// index only, for a peer's search that names filters (D0062).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unheld: Vec<String>,
    /// The page served, from 1 (D0047); set by the engine only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    /// Another page of this search holds results, within the deepest page; set by the engine
    /// only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_next: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub url: String,
    pub title: String,
    pub snippet: String,
    /// Filters subscribed with any use but `block` that hold the page, after local
    /// overrides and the unlabelable denylist; set by the engine only (D0039).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// A high-trust peer's result that a local block filter holds, shown with a "locally
    /// blocked" badge and an allowlist action; set by the engine only (D0003).
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocked: bool,
    /// The index sets it on a result whose host the adjacency penalty lowers; the engine keeps it
    /// only where that penalty cancelled a favor, for the "penalized locally for slop" note.
    #[serde(default, skip_serializing_if = "is_false")]
    pub slop_host: bool,
}

/// The engine's `GET /defaults`: the node defaults of the per-query switches
/// (`MYRIAD_LOCAL_ONLY`, `MYRIAD_QUERY_LOW_TRUST`), so the web renders them without its own copy
/// of the setting (D0012).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchDefaults {
    pub local_only: bool,
    pub low_trust: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::{FederationAnswer, VerifyRequest};

    #[test]
    fn search_response_round_trips_through_json() {
        let response = SearchResponse {
            query: "rust".into(),
            results: vec![SearchResult {
                url: "https://example.org/".into(),
                title: "Example".into(),
                snippet: "An example page".into(),
                ..SearchResult::default()
            }],
            ..SearchResponse::default()
        };
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(
            serde_json::from_str::<SearchResponse>(&json).unwrap(),
            response
        );
    }

    #[test]
    fn a_local_index_outcome_is_written_only_when_set() {
        let response = SearchResponse {
            local_index: Some(PeerOutcome::Timeout),
            ..SearchResponse::default()
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["local_index"], "timeout");
        let read: SearchResponse = serde_json::from_value(json).unwrap();
        assert_eq!(read, response);
        let unset = serde_json::to_value(SearchResponse::default()).unwrap();
        assert!(unset.get("local_index").is_none());
    }

    #[test]
    fn search_response_without_peers_omits_the_field() {
        let json = serde_json::json!({ "query": "q", "results": [] });
        let response: SearchResponse = serde_json::from_value(json.clone()).unwrap();
        assert!(response.peers.is_empty());
        assert_eq!(serde_json::to_value(&response).unwrap(), json);
    }

    #[test]
    fn c3_fields_are_left_out_when_unset() {
        let response = SearchResponse {
            query: "q".into(),
            results: vec![SearchResult {
                url: "http://blog.test/".into(),
                ..SearchResult::default()
            }],
            ..SearchResponse::default()
        };
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            serde_json::json!({
                "query": "q",
                "results": [{ "url": "http://blog.test/", "title": "", "snippet": "" }]
            })
        );
        let answer = FederationAnswer {
            nonce: "n".into(),
            results: vec![],
            or_fallback: false,
            filters: None,
        };
        assert_eq!(
            serde_json::to_value(&answer).unwrap(),
            serde_json::json!({ "nonce": "n", "results": [] })
        );
    }

    #[test]
    fn c3_search_fields_wire_format() {
        let response = SearchResponse {
            query: "q".into(),
            results: vec![SearchResult {
                url: "http://news-a.test/page/1".into(),
                title: "T".into(),
                snippet: "s".into(),
                labels: vec!["transphobic".into()],
                blocked: true,
                slop_host: true,
            }],
            low_trust: vec![SearchResult::default()],
            or_fallback: true,
            ..SearchResponse::default()
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json["results"][0]["labels"],
            serde_json::json!(["transphobic"])
        );
        assert_eq!(json["results"][0]["blocked"], true);
        assert_eq!(json["results"][0]["slop_host"], true);
        assert_eq!(json["low_trust"].as_array().unwrap().len(), 1);
        assert_eq!(json["or_fallback"], true);
        assert_eq!(
            serde_json::from_value::<SearchResponse>(json).unwrap(),
            response
        );
        let verify = VerifyRequest {
            url: "u".into(),
            terms: "a OR b".into(),
            or_fallback: true,
            exists: false,
        };
        assert_eq!(
            serde_json::to_value(&verify).unwrap(),
            serde_json::json!({ "url": "u", "terms": "a OR b", "or_fallback": true })
        );
    }
}
