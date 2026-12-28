//! The community's trust chain: certificates, the root's revocations and delegations, `MYRIAD_ROOT`.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::Vars;
use crate::federation::Stamp;
use crate::signing;
use crate::wire::signed_bytes;

/// `MYRIAD_ROOT_POLL_SECS` (600) and `MYRIAD_HOLDER_SILENCE_SECS` (21600), read alike by the
/// engine and the filters service: holder succession needs both to agree on them.
pub fn timing(v: &Vars) -> Result<(Duration, Duration), String> {
    Ok((
        v.seconds("MYRIAD_ROOT_POLL_SECS", 600, 1)?,
        v.seconds("MYRIAD_HOLDER_SILENCE_SECS", 21_600, 1)?,
    ))
}

/// An issuer node's statement that a key may vote (`tagger`) or certify taggers (`node`)
/// (D0054, D0072, D0073).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certificate {
    /// Unpadded base64url Ed25519 public keys, as on the federation wire. The certified key,
    /// a tagger's or a node's by `role`; the name stays from before roles.
    pub tagger_key: String,
    /// The issuing node's key.
    pub issuer_key: String,
    /// Day of issue, days since the Unix epoch.
    pub day: u32,
    /// Absent in certificates from before roles, which then read as `tagger`.
    #[serde(default)]
    pub role: CertificateRole,
    /// Last valid day, inclusive. 0 in certificates from before roles: never valid (D0072).
    #[serde(default)]
    pub expires: u32,
    /// Levels of nodes the certified node may certify below itself; 0 in M1 (D0073).
    #[serde(default)]
    pub depth: u8,
    #[serde(default)]
    pub permissions: Permissions,
    /// A node certificate's `host:port` of the member's federation port, as its siblings dial
    /// it (see [`normalize_address`]); signed when present, so a certificate without one signs
    /// as before. Siblings count a member high trust only at this address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// By the issuer key over [`Certificate::signed_bytes`], unpadded base64url.
    pub signature: String,
    /// The issuer's own `node` certificate when the issuer is not the root, attached by the
    /// forwarding engine so a maintainer can follow the chain to the root (D0072,
    /// choice A). Not covered by this certificate's signature; verified on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_certificate: Option<Box<Certificate>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CertificateRole {
    #[default]
    Tagger,
    Node,
}

/// What a certified key may certify; follows from the role (a `node` certifies taggers, never
/// nodes, in M1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub certify_taggers: bool,
    #[serde(default)]
    pub certify_nodes: bool,
}

impl Certificate {
    /// The bytes the issuer key signs: everything but the signature and the attached issuer
    /// certificate, behind a line naming the role, so a certificate relabelled to the other
    /// role fails (D0072).
    pub fn signed_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Signed<'a> {
            tagger_key: &'a str,
            issuer_key: &'a str,
            day: u32,
            expires: u32,
            depth: u8,
            permissions: Permissions,
            #[serde(skip_serializing_if = "Option::is_none")]
            address: Option<&'a str>,
        }
        let kind = match self.role {
            CertificateRole::Tagger => "tagger-certificate",
            CertificateRole::Node => "node-certificate",
        };
        signed_bytes(
            kind,
            &Signed {
                tagger_key: &self.tagger_key,
                issuer_key: &self.issuer_key,
                day: self.day,
                expires: self.expires,
                depth: self.depth,
                permissions: self.permissions,
                address: self.address.as_deref(),
            },
        )
    }

    /// Issued no later than tomorrow (clock skew) and not expired on `today`.
    pub fn valid_on(&self, today: u32) -> bool {
        self.day <= today.saturating_add(1) && today <= self.expires
    }
}

/// Body of the root's `POST /federation/certificates`, signed by the requesting node's key
/// like a [`FederationRequest`](crate::FederationRequest); the answer is the node's
/// [`Certificate`].
/// `engine join` sets the stamp's `to` to the root's key, so the request is bound to the root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateRequest {
    /// The signing node's own key, which the root certifies as a node.
    pub node_key: String,
    /// Single-use node invite code from `engine invite node`.
    pub code: String,
    /// The `host:port` the root certifies as this node's federation address (D0075).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(flatten)]
    pub stamp: Stamp,
}

/// Longest certified address.
pub const MAX_ADDRESS_BYTES: usize = 255;

/// The canonical `host:port` of an address typed by an operator: no scheme, path, userinfo, query
/// or fragment, an explicit port, the host as `url` serialises it (lowercase, IDN as punycode,
/// IPv6 compressed in brackets). `None` for anything else. Compared as a string with
/// [`peer_address`]; nothing is resolved.
pub fn normalize_address(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > MAX_ADDRESS_BYTES {
        return None;
    }
    // The port must be typed: `Url::port` hides a default one.
    let (_, port) = value.rsplit_once(':')?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let url = url::Url::parse(&format!("http://{value}/")).ok()?;
    let plain = url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    plain.then(|| peer_address(&url)).flatten()
}

/// The `host:port` an engine dials for the peer at `url`, in the form of [`normalize_address`]
/// (a default port filled in).
pub fn peer_address(url: &url::Url) -> Option<String> {
    Some(format!(
        "{}:{}",
        url.host_str()?,
        url.port_or_known_default()?
    ))
}

/// The root's signed list of revoked keys, the answer to `POST /federation/revocations` (D0073,
/// PQ13): served only to nodes holding a valid node certificate. Append-only; holders keep the union.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationList {
    /// The root's key.
    pub issuer_key: String,
    /// Day the list was signed.
    pub day: u32,
    /// Rises with every list the root signs (unix seconds of signing): a holder keeps the
    /// highest, so an older list replayed on the path cannot replace a newer one.
    #[serde(default)]
    pub version: u64,
    pub revoked: Vec<Revocation>,
    /// Block-list delegations in force (D0061), shipped with the revocations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegations: Vec<Delegation>,
    /// By the root's key over [`RevocationList::signed_bytes`].
    pub signature: String,
}

impl RevocationList {
    /// Everything but the signature.
    pub fn signed_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Signed<'a> {
            issuer_key: &'a str,
            day: u32,
            version: u64,
            revoked: &'a [Revocation],
            #[serde(skip_serializing_if = "<[Delegation]>::is_empty")]
            delegations: &'a [Delegation],
        }
        signed_bytes(
            "revocations",
            &Signed {
                issuer_key: &self.issuer_key,
                day: self.day,
                version: self.version,
                revoked: &self.revoked,
                delegations: &self.delegations,
            },
        )
    }
}

/// The body of the root's 410 to a revoked member, signed by the root so a party on the path
/// cannot fake it. Bound to one request by its nonce and to one member by its key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedAnswer {
    /// The root's key.
    pub issuer_key: String,
    /// The revoked member's key, as in its certificate.
    pub member_key: String,
    /// Unix seconds when the root answered.
    pub at: u64,
    /// The nonce of the request this answers.
    pub nonce: String,
    /// By the root's key over [`RevokedAnswer::signed_bytes`].
    pub signature: String,
}

impl RevokedAnswer {
    /// Everything but the signature.
    pub fn signed_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Signed<'a> {
            issuer_key: &'a str,
            member_key: &'a str,
            at: u64,
            nonce: &'a str,
        }
        signed_bytes(
            "revoked-answer",
            &Signed {
                issuer_key: &self.issuer_key,
                member_key: &self.member_key,
                at: self.at,
                nonce: &self.nonce,
            },
        )
    }
}

/// The root's statement that `holder_key` holds block filter `filter` (D0061): engines of the
/// community take that filter's releases only when signed by the holder. A handover is a new
/// delegation; the newest by `day` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegation {
    pub filter: String,
    pub holder_key: String,
    /// The holder's filters service, public port: engines fetch the filter's releases there
    /// (`<url>/filters/<filter>/...`) and send its tags there.
    pub url: String,
    /// Day of the delegation; the newest per filter is in force.
    pub day: u32,
    /// Holders 2, 3, ... in order (D0061): the next one releases once those before it have
    /// been silent for `MYRIAD_HOLDER_SILENCE_SECS`. Skipped when empty, so a delegation
    /// without them signs as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub successors: Vec<Successor>,
    /// Former holders' keys whose releases subscribers drop at once (decision 12).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compromised: Vec<String>,
}

/// A holder after the first in a [`Delegation`]'s order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Successor {
    pub holder_key: String,
    /// Its filters service, public port, as [`Delegation::url`].
    pub url: String,
}

impl Delegation {
    /// `(key, url)` of every holder in order, holder 1 first; a key named again later is left
    /// out, so a rank is unique.
    pub fn holders(&self) -> Vec<(&str, &str)> {
        let mut holders = vec![(self.holder_key.as_str(), self.url.as_str())];
        for successor in &self.successors {
            if !holders.iter().any(|(key, _)| *key == successor.holder_key) {
                holders.push((&successor.holder_key, &successor.url));
            }
        }
        holders
    }

    /// The rank of `key` in the order, 0 for holder 1.
    pub fn rank(&self, key: &str) -> Option<usize> {
        self.holders().iter().position(|(holder, _)| *holder == key)
    }

    pub fn is_compromised(&self, key: &str) -> bool {
        self.compromised
            .iter()
            .any(|compromised| compromised == key)
    }
}

/// The delegation in force for block filter `filter`: the newest by day, the later of one day.
/// The one rule the engine and the filters service go by.
pub fn holder<'a>(delegations: &'a [Delegation], filter: &str) -> Option<&'a Delegation> {
    delegations
        .iter()
        .filter(|delegation| delegation.filter == filter)
        .max_by_key(|delegation| delegation.day)
}

/// Whether the holder with `key` whose filters service is at `url` (public port, as in a
/// [`Delegation`]) serves a manifest of block filter `filter` signed by that key: the one test of a
/// holder being alive, for the later holders and the subscribers alike (D0061). A stranger at
/// the holder's address does not count, nor a manifest expired at `now` (Unix seconds): a live
/// holder re-signs every release interval, so an expired one is a holder that stopped or a
/// replay of its old answer. The answer is the manifest's version, so a subscriber can also
/// refuse one below what it took from that holder before.
pub async fn holder_answers(
    http: &reqwest::Client,
    url: &str,
    filter: &str,
    key: &str,
    now: u64,
) -> Option<u64> {
    let url = format!("{}/filters/{filter}/manifest", url.trim_end_matches('/'));
    let body = crate::subscription::get_bounded(http, &url, 64 * 1024)
        .await
        .ok()?;
    let signed = serde_json::from_slice::<crate::SignedManifest>(&body).ok()?;
    let answers = signed.manifest.filter == filter
        && signed.manifest.expires_at > now
        && signing::verify(key, &signed.manifest.signed_bytes(), &signed.signature);
    answers.then_some(signed.manifest.version)
}

/// The rank of the holder that releases (D0061): the first one not silent for `silence`
/// seconds or more at `now`. `silent_since[rank]` is the first unanswered ask after that
/// holder's last answer; `None` while it answers or before it was asked. `None` when every
/// holder is silent: callers keep what they follow.
pub fn acting_rank(silent_since: &[Option<u64>], now: u64, silence: u64) -> Option<usize> {
    silent_since
        .iter()
        .position(|since| since.is_none_or(|since| now.saturating_sub(since) < silence))
}

/// One revoked key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub role: CertificateRole,
    /// A node key as it is; a tagger key as [`signing::key_hash`], so the list names no tagger
    /// (PQ13).
    pub key: String,
    /// Reserved (D0074): `suspended` or `compromised`; nothing acts on it before the
    /// congress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RevocationReason>,
    /// Reserved (D0074): for a compromised tagger key, the successor key the issuer
    /// certified to the same user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RevocationReason {
    Suspended,
    Compromised,
}

/// `MYRIAD_ROOT`: the community root's federation URL and key, `url key` (D0073). The root issues
/// node certificates and the revocation list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    pub url: String,
    pub key: String,
}

/// The engine's `GET /community/status`: what the member saw of the root's answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityStatus {
    /// This engine is the community root: it signs holder orders, so the dashboard offers
    /// "Adopt" (D0061).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_root: bool,
    /// 410 answers to the revocation poll that the root's signature did not cover (forged or
    /// unsigned), since the engine started.
    #[serde(default)]
    pub unverified_revocation_answers: u64,
    /// Unix time of the last one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified_revocation_last: Option<u64>,
    /// At the root: revoked members that still poll or renew, by key fingerprint, since the
    /// engine started. At most [`MAX_STILL_POLLING`] entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_still_polling: Vec<RevokedStillPolling>,
    /// At a member: the last day its node certificate is valid. Absent at a root and without a
    /// usable certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_expires: Option<u32>,
    /// At a member: the first day it renews that certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal_due: Option<u32>,
    /// At a member: unix time of the last renewal attempt, when it failed; cleared by a success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal_failed_last: Option<u64>,
    /// At a member: the federation address its node certificate carries, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_address: Option<String>,
}

/// Most revoked members the root tracks and shows.
pub const MAX_STILL_POLLING: usize = 50;

/// A revoked member the root keeps answering with a signed 410.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedStillPolling {
    /// The first 8 characters of the member's key.
    pub fingerprint: String,
    /// Signed 410 answers sent to it.
    pub count: u64,
    /// Unix time of the last one.
    pub last: u64,
}

/// Parses `MYRIAD_ROOT`; blank is no root.
pub fn parse_root(value: Option<&str>) -> Result<Option<Root>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let mut parts = value.split_whitespace();
    let (Some(url), Some(key), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!(
            "MYRIAD_ROOT must be \"<url> <key>\", got {value:?}"
        ));
    };
    if url::Url::parse(url).is_err() {
        return Err(format!("MYRIAD_ROOT: {url:?} is not a URL"));
    }
    if signing::decode_key(key).is_none() {
        return Err(format!("MYRIAD_ROOT: {key:?} is not a public key"));
    }
    Ok(Some(Root {
        url: url.trim_end_matches('/').to_owned(),
        key: key.to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delegation(successors: &[&str]) -> Delegation {
        Delegation {
            filter: "slop".into(),
            holder_key: "H1".into(),
            url: "http://strong:7005".into(),
            day: 20_000,
            successors: successors
                .iter()
                .map(|key| Successor {
                    holder_key: (*key).into(),
                    url: format!("http://{key}:7005"),
                })
                .collect(),
            compromised: Vec::new(),
        }
    }

    #[test]
    fn a_delegation_without_successors_has_the_wire_form_from_before() {
        assert_eq!(
            serde_json::to_value(delegation(&[])).unwrap(),
            serde_json::json!({
                "filter": "slop", "holder_key": "H1", "url": "http://strong:7005", "day": 20_000
            })
        );
        let old: Delegation = serde_json::from_str(
            r#"{"filter":"slop","holder_key":"H1","url":"http://strong:7005","day":20000}"#,
        )
        .unwrap();
        assert_eq!(old, delegation(&[]));
    }

    #[test]
    fn holders_come_in_order_and_a_key_named_twice_keeps_its_first_rank() {
        let order = delegation(&["H2", "H1", "H3", "H2"]);
        let keys: Vec<&str> = order.holders().iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["H1", "H2", "H3"]);
        assert_eq!(order.holders()[1].1, "http://H2:7005");
        assert_eq!(order.rank("H1"), Some(0));
        assert_eq!(order.rank("H3"), Some(2));
        assert_eq!(order.rank("H4"), None);
        let mut moved = delegation(&[]);
        moved.compromised = vec!["H0".into()];
        assert!(moved.is_compromised("H0"));
        assert!(!moved.is_compromised("H1"));
    }

    #[test]
    fn the_first_holder_not_silent_for_the_set_time_acts() {
        let (now, silence) = (100_000, 6 * 3600);
        assert_eq!(acting_rank(&[None, None], now, silence), Some(0));
        let recently = Some(now - silence + 1);
        assert_eq!(acting_rank(&[recently, None], now, silence), Some(0));
        let long = Some(now - silence);
        assert_eq!(acting_rank(&[long, None], now, silence), Some(1));
        assert_eq!(acting_rank(&[long, long, recently], now, silence), Some(2));
        assert_eq!(acting_rank(&[long, long], now, silence), None);
        assert_eq!(acting_rank(&[], now, silence), None);
        // A clock behind the first silence counts as not silent.
        assert_eq!(acting_rank(&[Some(now + 10)], now, silence), Some(0));
    }

    fn node_certificate(address: Option<&str>) -> (Certificate, ed25519_dalek::SigningKey) {
        let root = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let certificate = signing::certify_node(&root, "N", 20_000, address.map(Into::into));
        (certificate, root)
    }

    #[test]
    fn a_certificate_without_an_address_signs_as_before_and_one_with_it_signs_the_address() {
        let (plain, root) = node_certificate(None);
        // The bytes of the struct before the field existed.
        #[derive(Serialize)]
        struct Before<'a> {
            tagger_key: &'a str,
            issuer_key: &'a str,
            day: u32,
            expires: u32,
            depth: u8,
            permissions: Permissions,
        }
        let old = signed_bytes(
            "node-certificate",
            &Before {
                tagger_key: &plain.tagger_key,
                issuer_key: &plain.issuer_key,
                day: plain.day,
                expires: plain.expires,
                depth: plain.depth,
                permissions: plain.permissions,
            },
        );
        assert_eq!(plain.signed_bytes(), old);
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("address").is_none(), "{json}");

        let (named, _) = node_certificate(Some("b.example:7004"));
        assert!(signing::verify_role(&named, CertificateRole::Node));
        let moved = Certificate {
            address: Some("evil.example:7004".into()),
            ..named.clone()
        };
        assert!(!signing::verify_role(&moved, CertificateRole::Node));
        let stripped = Certificate {
            address: None,
            ..named
        };
        assert!(!signing::verify_role(&stripped, CertificateRole::Node));
        let added = Certificate {
            address: Some("b.example:7004".into()),
            ..plain
        };
        assert!(!signing::verify_role(&added, CertificateRole::Node));
        let _ = root;
    }

    #[test]
    fn an_address_is_host_and_explicit_port_in_one_canonical_form() {
        let ok = |value: &str| normalize_address(value);
        assert_eq!(ok("B.Example:7004").as_deref(), Some("b.example:7004"));
        assert_eq!(ok("10.0.0.5:7004").as_deref(), Some("10.0.0.5:7004"));
        assert_eq!(ok("127.1:7004").as_deref(), Some("127.0.0.1:7004"));
        assert_eq!(
            ok("[2001:0db8::1]:7004").as_deref(),
            Some("[2001:db8::1]:7004")
        );
        // A default port typed out stays.
        assert_eq!(ok("b.example:80").as_deref(), Some("b.example:80"));
        // A trailing dot is another name.
        assert_eq!(ok("b.example.:7004").as_deref(), Some("b.example.:7004"));
        assert!(ok("bücher.example:7004").unwrap().starts_with("xn--"));
        for bad in [
            "",
            "b.example",
            "b.example:",
            "http://b.example:7004",
            "b.example:7004/path",
            "u@b.example:7004",
            "b.example:7004?x=1",
            "b.example:7004#f",
            "b.example:port",
            "b.example:99999",
            "::1",
            "a b:7004",
        ] {
            assert_eq!(ok(bad), None, "{bad:?}");
        }
        assert_eq!(
            normalize_address(&format!("{}:7004", "a".repeat(260))),
            None
        );
    }

    #[test]
    fn the_dialled_address_of_a_peer_url_equals_the_certified_form() {
        let dialled = |url: &str| peer_address(&url::Url::parse(url).unwrap());
        assert_eq!(
            dialled("http://B.example:7004/").as_deref(),
            Some("b.example:7004")
        );
        assert_eq!(dialled("http://b.example").as_deref(), Some("b.example:80"));
        assert_eq!(
            dialled("https://b.example").as_deref(),
            Some("b.example:443")
        );
        assert_eq!(
            dialled("http://[2001:0db8::1]:7004").as_deref(),
            normalize_address("[2001:db8::1]:7004").as_deref()
        );
        assert_eq!(
            dialled("http://b.example./").as_deref(),
            Some("b.example.:80")
        );
    }
}
