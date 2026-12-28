//! The federation exchanges between engines, the crawler's re-fetch check, and the engine's
//! evidence route for its filters service.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::community::{Certificate, RevocationList};
use crate::wire::is_false;

/// The fields every signed federation body carries beside its own; alone, the body of
/// `POST /federation/info` and `POST /federation/crawl-offer`. The recipient parses every
/// signed body as a `Stamp` too, so its checks hold for every route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// Unix seconds.
    pub sent_at: u64,
    /// 16 random bytes, unpadded base64url; the answer echoes it.
    pub nonce: String,
    /// The recipient's key; absent only on a first request to a peer whose key the sender does
    /// not know yet (D0070). A recipient refuses a request naming another key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

/// Body of `POST /federation/revocations`: the stamp, and the caller's node certificate, which
/// must certify the key that signed the request (PQ13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRequest {
    #[serde(flatten)]
    pub stamp: Stamp,
    pub certificate: Certificate,
    /// Asks for a fresh node certificate for the same key with the list: a member's poll sets
    /// it when its certificate nears expiry, `engine join --renew` always.
    #[serde(default, skip_serializing_if = "is_false")]
    pub renew: bool,
    /// With `renew`: the address to certify instead of the certificate's own (a moved node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

/// The root's answer to `POST /federation/revocations`: its signed list, flattened, so a reader
/// of the list alone takes it as before, and the fresh node certificate a `renew` asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationsAnswer {
    #[serde(flatten)]
    pub list: RevocationList,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Certificate>,
}

/// Body of `POST /federation/known`: the stamp and canonical page ids without `page:` (the form
/// of the index's `POST /pages/known`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownRequest {
    #[serde(flatten)]
    pub stamp: Stamp,
    pub ids: Vec<String>,
}

/// Its answer, signed like a search answer: the request's nonce and the ids the public index
/// holds, in request order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownAnswer {
    pub nonce: String,
    pub known: Vec<String>,
}

/// Largest `POST /evidence` body the engine takes: 1 KiB under its peers' 2.5 MiB cap on
/// `POST /federation/known`, room for the stamp the engine adds to the same ids. The filters
/// service splits a batch whose body would pass it.
pub const MAX_EVIDENCE_BODY_BYTES: usize = 5 * 512 * 1024 - 1024;

/// Body of the engine's user API `POST /evidence`, sent by the node's filters service (D0055):
/// page ids without `page:`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRequest {
    pub ids: Vec<String>,
    /// Node keys whose reports do not count: the issuers of the counted votes.
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// `POST /evidence`'s answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// The ids held by the node's index or by at least one asked peer, in request order.
    pub known: Vec<String>,
    /// For each known id, who holds it: `"self"` for the node's index, else the peer's key.
    #[serde(default)]
    pub by: BTreeMap<String, Vec<String>>,
}

/// Body of `POST /federation/search`; signed as sent (D0011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationRequest {
    pub query: String,
    /// Unix seconds.
    pub sent_at: u64,
    /// 16 random bytes, unpadded base64url.
    pub nonce: String,
    /// The recipient's public key, once the sender knows it (pinned, or saved on first use), so a
    /// peer cannot forward the signed request to another node (D0070). A recipient refuses
    /// a request naming another key; only the first request to a not yet known peer is unbound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The filters this search favors and disfavors (D0062), sent to high-trust peers only. The
    /// peer applies exactly these instead of its own selections; absent, it applies its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<SearchFilters>,
}

/// Most filters one federation search names, favor and disfavor together (`MYRIAD_MAX_FILTERS`'s
/// default).
pub const MAX_REQUEST_FILTERS: usize = 32;

/// A filter as a search names it (D0062): its holder's key and its name at the holder.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FilterId {
    /// The key that signs its releases, unpadded base64url.
    pub key: String,
    /// The holder's name of the filter ([`is_filter_name`](crate::filters::is_filter_name)).
    pub filter: String,
}

/// The filters one search favors and disfavors, by identity. Empty vectors mean "apply no filter".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilters {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favor: Vec<FilterId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disfavor: Vec<FilterId>,
}

impl SearchFilters {
    pub fn len(&self) -> usize {
        self.favor.len() + self.disfavor.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every named filter, favor first, in request order.
    pub fn all(&self) -> impl Iterator<Item = &FilterId> {
        self.favor.iter().chain(&self.disfavor)
    }
}

/// Signed answer to a `FederationRequest`; at most 100 results from the public index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationAnswer {
    /// The request's nonce.
    pub nonce: String,
    pub results: Vec<FederationResult>,
    /// The answering index fell back to OR (D0038); the re-fetch check then passes
    /// a page holding any stem (choice 15).
    #[serde(default, skip_serializing_if = "is_false")]
    pub or_fallback: bool,
    /// Which of the request's filters the answer applied; present exactly when the request named
    /// filters. Every named filter is in one of the two, in request order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<FiltersReport>,
}

/// What a peer did with the filters a search named.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiltersReport {
    pub applied: Vec<FilterId>,
    pub skipped: Vec<SkippedFilter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFilter {
    #[serde(flatten)]
    pub id: FilterId,
    pub reason: SkipReason,
}

/// Why a peer did not apply a named filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Over the peer's limit of filter fetches.
    RateLimit,
    /// The fetch started and had not ended for this answer.
    Fetching,
    /// Fetched, and the peer's index has not taken it yet.
    NotInIndex,
    /// The key is not one the peer trusts at an address it knows.
    UnknownHost,
    /// No valid release: not found, a bad signature, expired, over the size cap, block tier.
    FetchFailed,
    /// The peer does not hold the filter and fetches filters only for peers it trusts high.
    NotHeld,
    /// A reason a later build adds.
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// 1-based position in the answering node's own ranking.
    pub rank: u32,
}

/// Body of the crawler's `POST /verify` (D0064).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRequest {
    pub url: String,
    /// The query as the user wrote it; the crawler drops its syntax and stems its terms.
    pub terms: String,
    /// The peer's answer said it fell back to OR, so any stem passes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub or_fallback: bool,
    /// An existence check for a cull's sample (D0055): the page is fetched even when a
    /// block filter holds it, `terms` are ignored, and the answer is `pass` for a page the crawler
    /// would index, `fail` for 404 and 410, `unverifiable` otherwise.
    #[serde(default, skip_serializing_if = "is_false")]
    pub exists: bool,
}

/// Response of `POST /verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifyOutcome {
    Pass,
    Fail,
    Unverifiable,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peers::{PeerOutcome, PeerReport, Trust};
    use crate::search::SearchResponse;

    #[test]
    fn federation_and_verify_wire_format() {
        let response = SearchResponse {
            query: "q".into(),
            results: vec![],
            peers: vec![PeerReport {
                url: "http://engine-2:7004".into(),
                trust: Trust::High,
                outcome: PeerOutcome::BadSignature,
                filters: None,
            }],
            ..SearchResponse::default()
        };
        assert_eq!(
            serde_json::to_value(&response).unwrap()["peers"],
            serde_json::json!([
                { "url": "http://engine-2:7004", "trust": "high", "outcome": "bad_signature" }
            ])
        );
        assert_eq!(
            serde_json::to_value(PeerOutcome::NotAsked).unwrap(),
            "not_asked"
        );

        let request = FederationRequest {
            query: "q".into(),
            sent_at: 1_761_350_400,
            nonce: "AAAAAAAAAAAAAAAAAAAAAA".into(),
            to: None,
            filters: None,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({ "query": "q", "sent_at": 1_761_350_400, "nonce": "AAAAAAAAAAAAAAAAAAAAAA" })
        );
        let answer = FederationAnswer {
            nonce: request.nonce.clone(),
            results: vec![FederationResult {
                title: "T".into(),
                url: "http://blog.test/".into(),
                snippet: "s".into(),
                rank: 1,
            }],
            or_fallback: false,
            filters: None,
        };
        assert_eq!(
            serde_json::to_value(&answer).unwrap(),
            serde_json::json!({
                "nonce": "AAAAAAAAAAAAAAAAAAAAAA",
                "results": [{ "title": "T", "url": "http://blog.test/", "snippet": "s", "rank": 1 }]
            })
        );

        let verify = VerifyRequest {
            url: "http://blog.test/".into(),
            terms: "a b".into(),
            or_fallback: false,
            exists: false,
        };
        assert_eq!(
            serde_json::to_value(&verify).unwrap(),
            serde_json::json!({ "url": "http://blog.test/", "terms": "a b" })
        );
        for (outcome, json) in [
            (VerifyOutcome::Pass, "pass"),
            (VerifyOutcome::Fail, "fail"),
            (VerifyOutcome::Unverifiable, "unverifiable"),
        ] {
            assert_eq!(serde_json::to_value(outcome).unwrap(), json);
        }
    }

    /// A search's filters and the peer's report (D0062): both round-trip, an answer of an earlier
    /// build reads as "not reported", and a reason a later build adds reads as `other`.
    #[test]
    fn search_filters_and_the_report_round_trip() {
        let id = |filter: &str| FilterId {
            key: "K".into(),
            filter: filter.into(),
        };
        let request = FederationRequest {
            query: "q".into(),
            sent_at: 1,
            nonce: "N".into(),
            to: None,
            filters: Some(SearchFilters {
                favor: vec![id("useful")],
                disfavor: Vec::new(),
            }),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json["filters"],
            serde_json::json!({ "favor": [{ "key": "K", "filter":"useful" }] })
        );
        assert_eq!(
            serde_json::from_value::<FederationRequest>(json).unwrap(),
            request
        );
        // Named but empty: "apply no filter", which differs from absent.
        let none = FederationRequest {
            filters: Some(SearchFilters::default()),
            ..request.clone()
        };
        assert_eq!(
            serde_json::to_value(&none).unwrap()["filters"],
            serde_json::json!({})
        );

        let answer = FederationAnswer {
            nonce: "N".into(),
            results: vec![],
            or_fallback: false,
            filters: Some(FiltersReport {
                applied: vec![id("useful")],
                skipped: vec![SkippedFilter {
                    id: id("slop"),
                    reason: SkipReason::RateLimit,
                }],
            }),
        };
        let json = serde_json::to_value(&answer).unwrap();
        assert_eq!(
            json["filters"]["skipped"],
            serde_json::json!([{ "key": "K", "filter":"slop", "reason": "rate_limit" }])
        );
        assert_eq!(
            serde_json::from_value::<FederationAnswer>(json).unwrap(),
            answer
        );
        let earlier: FederationAnswer =
            serde_json::from_value(serde_json::json!({ "nonce": "N", "results": [] })).unwrap();
        assert_eq!(earlier.filters, None);
        let later: SkippedFilter = serde_json::from_value(
            serde_json::json!({ "key": "K", "filter":"x", "reason": "some_new_reason" }),
        )
        .unwrap();
        assert_eq!(later.reason, SkipReason::Other);
    }

    /// The stamp's fields sit beside each body's own, as before the types moved here; a join
    /// without `to` is the JSON an older member sends.
    #[test]
    fn stamped_bodies_keep_their_flat_wire_format() {
        let stamp = |to: Option<&str>| Stamp {
            sent_at: 1_761_350_400,
            nonce: "AAAAAAAAAAAAAAAAAAAAAA".into(),
            to: to.map(str::to_owned),
        };
        let known = KnownRequest {
            stamp: stamp(Some("K")),
            ids: vec!["a.test/1".into()],
        };
        assert_eq!(
            serde_json::to_value(&known).unwrap(),
            serde_json::json!({
                "sent_at": 1_761_350_400, "nonce": "AAAAAAAAAAAAAAAAAAAAAA", "to": "K",
                "ids": ["a.test/1"]
            })
        );

        let old_join = serde_json::json!({
            "node_key": "T", "code": "ABCD-EFGH-JKMN-PQRS",
            "sent_at": 1_761_350_400, "nonce": "AAAAAAAAAAAAAAAAAAAAAA"
        });
        let join: crate::CertificateRequest = serde_json::from_value(old_join.clone()).unwrap();
        assert_eq!(join.stamp, stamp(None));
        assert_eq!(serde_json::to_value(&join).unwrap(), old_join);
        let bound = crate::CertificateRequest {
            stamp: stamp(Some("R")),
            ..join
        };
        assert_eq!(serde_json::to_value(&bound).unwrap()["to"], "R");

        let evidence: Evidence =
            serde_json::from_value(serde_json::json!({ "known": ["a.test/1"] })).unwrap();
        assert_eq!(evidence.known, ["a.test/1"]);
        let asked: EvidenceRequest =
            serde_json::from_value(serde_json::json!({ "ids": ["a.test/1"] })).unwrap();
        assert!(asked.exclude.is_empty());
    }

    /// A member of an earlier build reads the root's answer as the signed list alone, and its
    /// request without `renew` asks for no certificate.
    #[test]
    fn a_renewal_rides_on_the_revocation_list_unseen_by_earlier_members() {
        let root = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let list = crate::signing::sign_revocations(
            &root,
            RevocationList {
                issuer_key: String::new(),
                day: 1,
                version: 2,
                revoked: Vec::new(),
                delegations: Vec::new(),
                signature: String::new(),
            },
        );
        let certificate = crate::signing::certify_role(&root, crate::CertificateRole::Node, "M", 1);
        let answer = RevocationsAnswer {
            list: list.clone(),
            certificate: Some(certificate.clone()),
        };
        let json = serde_json::to_vec(&answer).unwrap();
        let earlier: RevocationList = serde_json::from_slice(&json).unwrap();
        assert_eq!(earlier, list);
        let root_key = crate::signing::encode_key(&root.verifying_key());
        assert!(crate::signing::verify_revocations(&earlier, &root_key));
        let read: RevocationsAnswer = serde_json::from_slice(&json).unwrap();
        assert_eq!(read.certificate, Some(certificate.clone()));
        let without: RevocationsAnswer =
            serde_json::from_value(serde_json::to_value(&list).unwrap()).unwrap();
        assert_eq!(without.certificate, None);

        let request = MemberRequest {
            stamp: Stamp {
                sent_at: 1,
                nonce: "N".into(),
                to: None,
            },
            certificate,
            renew: false,
            address: None,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert!(value.get("renew").is_none(), "{value}");
        let read: MemberRequest = serde_json::from_value(value).unwrap();
        assert!(!read.renew);
    }
}
