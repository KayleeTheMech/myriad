//! The issuer side of certificates (D0054, D0007): single-use invite codes from
//! `engine invite` in `$MYRIAD_DATA_DIR/invites.json`; tagger codes are redeemed by this node's
//! users at `POST /users/register` (D0076), node codes by joining nodes at the root's
//! `POST /federation/certificates` (D0068).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::community::normalize_address;
use common::{CertificateRequest, CertificateRole, signing};

use crate::state::Engine;
use crate::users::{self, Users};
use crate::{community, datadir, federation};

/// One invite code. Nothing about the redeeming node or its address is kept.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Invite {
    /// The key the code certified, so the branch it started can be revoked; `None` while the
    /// code is unused. The name stays from before roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagger_key: Option<String>,
    /// Day it was redeemed, days since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<u32>,
    /// What the code certifies; a `node` code only at the root (D0073).
    #[serde(default, skip_serializing_if = "is_tagger")]
    pub role: CertificateRole,
}

fn is_tagger(role: &CertificateRole) -> bool {
    *role == CertificateRole::Tagger
}

pub type Invites = BTreeMap<String, Invite>;

/// Crockford's base32 alphabet: no I, L, O or U, so a printed code reads back unambiguously.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// `engine invite [node] --count N`: `count` new single-use codes for `role`, added to
/// `invites.json` in one write. Each is 80 random bits as 16 Crockford base32 characters,
/// stored ungrouped.
pub fn invites(
    data_dir: &Path,
    count: usize,
    role: CertificateRole,
) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(data_dir).map_err(|err| format!("{}: {err}", data_dir.display()))?;
    let codes = datadir::update(data_dir, "invites", |invites: &mut Invites| {
        let mut codes = Vec::with_capacity(count);
        while codes.len() < count {
            let mut bytes = [0u8; 10];
            getrandom::fill(&mut bytes).expect("operating system random source");
            let bits = bytes
                .iter()
                .fold(0u128, |bits, &b| bits << 8 | u128::from(b));
            let code: String = (0..16)
                .rev()
                .map(|i| char::from(CROCKFORD[(bits >> (i * 5)) as usize & 31]))
                .collect();
            if !invites.contains_key(&code) {
                let invite = Invite {
                    role,
                    ..Invite::default()
                };
                invites.insert(code.clone(), invite);
                codes.push(code);
            }
        }
        Some(codes)
    })?;
    Ok(codes.unwrap_or_default())
}

/// One new code, stored form.
#[cfg(test)]
pub fn invite(data_dir: &Path) -> Result<String, String> {
    Ok(invites(data_dir, 1, CertificateRole::Tagger)?.remove(0))
}

/// A code as printed for typing: groups of four joined by hyphens.
pub fn grouped(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let groups: Vec<String> = chars
        .chunks(4)
        .map(|group| group.iter().collect())
        .collect();
    groups.join("-")
}

/// The key in `invites.json` a typed code names: the code itself if stored so (also the
/// base64url codes minted before printable invites), else read as Crockford base32: without
/// spaces and hyphens, any case, I and L as 1, O as 0.
pub fn stored_code(invites: &Invites, typed: &str) -> String {
    if invites.contains_key(typed) {
        return typed.to_owned();
    }
    typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            c => c,
        })
        .collect()
}

/// `POST /federation/certificates`: a [`CertificateRequest`] admitted like a federation search,
/// the root's route for joining. Anywhere else it is 404 (as on the member routes). An unknown
/// or used code, or a tagger code, is 403; a request for any key but the signing node's is 400;
/// the root's own key or one certified as a tagger 409 with the code left unused; otherwise the
/// code is used up and the answer is the node certificate for the signing key, issued today
/// (D0073). Tagger certificates come only from the user routes (D0068). Every refusal is status
/// only.
pub async fn certificates(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (signer, request): (_, CertificateRequest) =
        match federation::admit(&engine, remote, &headers, &body) {
            Ok(admitted) => admitted,
            Err(refusal) => return refusal.into_response(),
        };
    if !engine.is_root() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let key = request.node_key.as_str();
    if signing::decode_key(key).is_none() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Never this node's own key (D0072).
    if key == engine.public_key {
        return StatusCode::CONFLICT.into_response();
    }
    // Possession: a node is certified only for the key it signs with.
    if signing::decode_key(key) != Some(signer) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // A malformed address is refused before the code is used up.
    let address = match request.address.as_deref().map(normalize_address) {
        None => None,
        Some(Some(address)) => Some(address),
        Some(None) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let dir = &engine.config.data_dir;
    let day = common::today();
    let mut refusal = StatusCode::FORBIDDEN;
    let mut used = Ok(None);
    // Users lock first, then the invites lock, as `users::register` takes them; users.json is
    // only read, so the outer change never writes.
    let read = datadir::update(dir, "users", |users: &mut Users| {
        used = datadir::update(dir, "invites", |invites: &mut Invites| {
            let code = stored_code(invites, &request.code);
            invites.get(&code).filter(|invite| {
                invite.tagger_key.is_none() && invite.role == CertificateRole::Node
            })?;
            // A node whose certificate expired joins again with a new node invite and the same
            // key; a revoked node never does.
            if users::certified_as_tagger(users, invites, key) {
                refusal = StatusCode::CONFLICT;
                return None;
            }
            if community::revoked(dir, key) {
                return None;
            }
            let invite = invites.get_mut(&code)?;
            invite.tagger_key = Some(key.to_owned());
            invite.day = Some(day);
            Some(())
        });
        None::<()>
    });
    match read.and(used) {
        Ok(Some(())) => {
            tracing::info!("certificate issued");
            let certificate = signing::certify_node(&engine.key, key, day, address);
            Json(certificate).into_response()
        }
        Ok(None) => refusal.into_response(),
        Err(err) => {
            tracing::error!("{err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;

    use common::Certificate;

    use super::*;
    use crate::{peers, testutil::*};

    const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");

    /// The root, started in `dir`.
    async fn root_in(dir: &Path) -> Node {
        let key = signing::create(&dir.join("node.key")).unwrap();
        let own = format!(
            "http://127.0.0.1:1 {}",
            signing::encode_key(&key.verifying_key())
        );
        let node = Node::start_in(dir, &[NO_INDEX, ("MYRIAD_ROOT", &own)]).await;
        assert!(node.engine.is_root());
        node
    }

    fn node_invite(dir: &Path) -> String {
        invites(dir, 1, CertificateRole::Node).unwrap().remove(0)
    }

    fn public(key: &SigningKey) -> String {
        signing::encode_key(&key.verifying_key())
    }

    /// `POST /federation/certificates` for `node_key` with `code`, signed by `requester`.
    async fn request_certificate(
        issuer: &Node,
        requester: &SigningKey,
        node_key: &str,
        code: &str,
    ) -> reqwest::Response {
        let body = serde_json::to_vec(&CertificateRequest {
            node_key: node_key.into(),
            code: code.into(),
            address: None,
            stamp: common::Stamp {
                sent_at: peers::unix_now(),
                nonce: signing::nonce(),
                to: None,
            },
        })
        .unwrap();
        let mut request = reqwest::Client::new()
            .post(format!("{}/federation/certificates", issuer.federation))
            .header("content-type", "application/json")
            .body(body.clone());
        for (name, value) in crate::keys::sign(requester, &body) {
            request = request.header(name, value);
        }
        request.send().await.unwrap()
    }

    #[test]
    fn a_batch_mints_distinct_unused_typeable_codes() {
        let dir = tempfile::tempdir().unwrap();
        let first = invites(dir.path(), 50, CertificateRole::Tagger).unwrap();
        let second = invites(dir.path(), 50, CertificateRole::Node).unwrap();
        let all: std::collections::BTreeSet<&String> = first.iter().chain(&second).collect();
        assert_eq!(all.len(), 100);
        let stored: Invites = datadir::load(dir.path(), "invites").unwrap();
        assert_eq!(stored.len(), 100);
        for code in all {
            let role = match second.contains(code) {
                true => CertificateRole::Node,
                false => CertificateRole::Tagger,
            };
            assert_eq!(
                stored[code],
                Invite {
                    role,
                    ..Invite::default()
                }
            );
            assert_eq!(code.len(), 16);
            assert!(code.bytes().all(|b| CROCKFORD.contains(&b)), "{code}");
            let printed = grouped(code);
            assert_eq!(printed.len(), 19);
            assert_eq!(printed.split('-').count(), 4, "{printed}");
            assert_eq!(&stored_code(&stored, &printed.to_lowercase()), code);
        }
        assert_eq!(stored_code(&stored, " ab-cd il oo "), "ABCD1100");
    }

    #[tokio::test]
    async fn a_grouped_code_certifies_over_federation() {
        let dir = tempfile::tempdir().unwrap();
        let issuer = root_in(dir.path()).await;
        let code = node_invite(dir.path());
        let node = random_key();
        let printed = grouped(&code).to_lowercase();
        let response = request_certificate(&issuer, &node, &public(&node), &printed).await;
        assert_eq!(response.status(), 200);
        let invites: Invites = datadir::load(dir.path(), "invites").unwrap();
        assert_eq!(invites[&code].tagger_key, Some(public(&node)));
    }

    #[tokio::test]
    async fn a_node_invite_certifies_the_signing_node_key_once() {
        let issuer_dir = tempfile::tempdir().unwrap();
        let issuer = root_in(issuer_dir.path()).await;
        // Made while the issuer runs, as `engine invite node` would.
        let code = node_invite(issuer_dir.path());
        let unused = node_invite(issuer_dir.path());
        assert_ne!(code, unused);
        let node = random_key();

        let response = request_certificate(&issuer, &node, &public(&node), &code).await;
        assert_eq!(response.status(), 200);
        let certificate: Certificate = response.json().await.unwrap();
        assert_eq!(certificate.tagger_key, public(&node));
        assert_eq!(certificate.role, CertificateRole::Node);
        assert_eq!(certificate.issuer_key, issuer.engine.public_key);
        assert_eq!(certificate.day, common::today());
        assert!(signing::verify_role(&certificate, CertificateRole::Node));

        // Used codes and unknown codes are refused.
        let other = random_key();
        for code in [&code, &"nope".to_owned()] {
            let response = request_certificate(&issuer, &other, &public(&other), code).await;
            assert_eq!(response.status(), 403);
        }

        // Only for the key that signs the request.
        let response = request_certificate(&issuer, &other, &public(&node), &unused).await;
        assert_eq!(response.status(), 400);

        // The issuer keeps which code certified which key, and nothing about the requester's
        // address.
        let bytes = common::store::read(&issuer_dir.path().join("invites.json"))
            .unwrap()
            .unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let invites: Invites = serde_json::from_str(&text).unwrap();
        assert_eq!(
            invites[&code],
            Invite {
                tagger_key: Some(public(&node)),
                day: Some(common::today()),
                role: CertificateRole::Node,
            }
        );
        assert_eq!(
            invites[&unused],
            Invite {
                role: CertificateRole::Node,
                ..Invite::default()
            }
        );
        assert!(!text.contains("127.0.0.1"));
    }

    /// D0068: a tagger invite gets no certificate here, from the root or anyone else.
    #[tokio::test]
    async fn a_tagger_invite_certifies_nothing_over_federation() {
        let dir = tempfile::tempdir().unwrap();
        let issuer = root_in(dir.path()).await;
        let code = invite(dir.path()).unwrap();
        let key = random_key();
        let response = request_certificate(&issuer, &key, &public(&key), &code).await;
        assert_eq!(response.status(), 403);
        // The code is still good for a user at this node.
        let body = serde_json::json!({
            "user": "alice", "login": login_secret(), "code": code,
            "tagger_key": public(&random_key()),
        });
        assert_eq!(issuer.post("/users/register", body).await.status(), 200);

        // A body from before the change, asking for a tagger role, is not a request.
        let old = serde_json::json!({
            "tagger_key": public(&key), "role": "tagger", "code": "X",
            "sent_at": peers::unix_now(), "nonce": signing::nonce(),
        });
        let body = serde_json::to_vec(&old).unwrap();
        assert_eq!(post(&issuer, body, Some(&key)).await, 400);
    }

    /// Members and nodes without a root have no certificate route.
    #[tokio::test]
    async fn a_node_that_is_not_the_root_issues_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let issuer = Node::start_in(dir.path(), &[NO_INDEX]).await;
        let code = node_invite(dir.path());
        let key = random_key();
        let response = request_certificate(&issuer, &key, &public(&key), &code).await;
        assert_eq!(response.status(), 404);
    }

    #[tokio::test]
    async fn the_root_and_users_keys_are_refused_with_the_code_left_unused() {
        let dir = tempfile::tempdir().unwrap();
        let issuer = root_in(dir.path()).await;
        let secret = login_secret();
        let (replaced, _) = register_user(&issuer, "alice", &secret).await;
        let active = random_key();
        let body = serde_json::json!({
            "user": "alice", "login": secret, "tagger_key": public(&active),
        });
        assert_eq!(issuer.post("/users/recertify", body).await.status(), 200);

        let code = node_invite(dir.path());
        let own = issuer.engine.public_key.clone();
        let response = request_certificate(&issuer, &random_key(), &own, &code).await;
        assert_eq!(response.status(), 409, "root key");
        for user_key in [&active, &replaced] {
            let response = request_certificate(&issuer, user_key, &public(user_key), &code).await;
            assert_eq!(response.status(), 409, "{}", public(user_key));
        }
        // The code is checked first, so without a usable one nothing is learnt about a key.
        let response = request_certificate(&issuer, &active, &public(&active), "nope").await;
        assert_eq!(response.status(), 403);
        let invites: Invites = datadir::load(dir.path(), "invites").unwrap();
        assert_eq!(
            invites[&code],
            Invite {
                role: CertificateRole::Node,
                ..Invite::default()
            }
        );
        let fresh = random_key();
        let response = request_certificate(&issuer, &fresh, &public(&fresh), &code).await;
        assert_eq!(response.status(), 200);
        // A node joins again with a new invite and the same key.
        let again = node_invite(dir.path());
        let response = request_certificate(&issuer, &fresh, &public(&fresh), &again).await;
        assert_eq!(response.status(), 200);
    }

    fn certificate_request(code: &str, node: &SigningKey, sent_at: u64, nonce: &str) -> Vec<u8> {
        serde_json::to_vec(&CertificateRequest {
            node_key: public(node),
            code: code.into(),
            address: None,
            stamp: common::Stamp {
                sent_at,
                nonce: nonce.into(),
                to: None,
            },
        })
        .unwrap()
    }

    async fn post(node: &Node, body: Vec<u8>, key: Option<&SigningKey>) -> u16 {
        let mut request = reqwest::Client::new()
            .post(format!("{}/federation/certificates", node.federation))
            .header("content-type", "application/json")
            .header(signing::PROTOCOL_HEADER, signing::PROTOCOL)
            .body(body.clone());
        if let Some(key) = key {
            for (name, value) in crate::keys::sign(key, &body) {
                request = request.header(name, value);
            }
        }
        request.send().await.unwrap().status().as_u16()
    }

    #[tokio::test]
    async fn certificate_requests_pass_the_federation_checks() {
        let dir = tempfile::tempdir().unwrap();
        let root_key = signing::create(&dir.path().join("node.key")).unwrap();
        let own = format!("http://127.0.0.1:1 {}", public(&root_key));
        let node = Node::start_in(
            dir.path(),
            &[
                NO_INDEX,
                ("MYRIAD_ROOT", &own),
                ("MYRIAD_RATE_PER_KEY", "1,1"),
                ("MYRIAD_RATE_PER_IP", "1000,1000"),
            ],
        )
        .await;
        let codes: Vec<String> = (0..3).map(|_| node_invite(dir.path())).collect();
        let key = random_key();
        let now = peers::unix_now();

        assert_eq!(
            post(
                &node,
                certificate_request(&codes[0], &key, now, &signing::nonce()),
                None
            )
            .await,
            401
        );
        let stale = certificate_request(&codes[0], &key, now - 65, &signing::nonce());
        assert_eq!(post(&node, stale, Some(&key)).await, 401);
        let first = certificate_request(&codes[0], &key, now, &signing::nonce());
        assert_eq!(post(&node, first.clone(), Some(&key)).await, 200);
        assert_eq!(post(&node, first, Some(&random_key())).await, 401, "replay");
        let over = certificate_request(&codes[1], &key, now, &signing::nonce());
        assert_eq!(post(&node, over, Some(&key)).await, 429, "per-key limit");
        let search = fresh("a");
        assert_eq!(post(&node, search, Some(&random_key())).await, 400);
        let other = random_key();
        let mut bad_key: CertificateRequest = serde_json::from_slice(&certificate_request(
            &codes[2],
            &other,
            now,
            &signing::nonce(),
        ))
        .unwrap();
        bad_key.node_key = "not a key".into();
        let bad_key = serde_json::to_vec(&bad_key).unwrap();
        assert_eq!(post(&node, bad_key, Some(&other)).await, 400);

        // A valid code from an unknown key, where only peers are answered.
        let peers_dir = tempfile::tempdir().unwrap();
        let peers_only = Node::start_in(
            peers_dir.path(),
            &[NO_INDEX, ("MYRIAD_ANSWER_FROM", "peers")],
        )
        .await;
        let valid = node_invite(peers_dir.path());
        let body = certificate_request(&valid, &other, now, &signing::nonce());
        assert_eq!(post(&peers_only, body, Some(&other)).await, 403);
        let third = random_key();
        let body = certificate_request(&valid, &third, now, &signing::nonce());
        assert_eq!(
            post(&node, body, Some(&third)).await,
            403,
            "other node's code"
        );
        let invites: Invites = common::store::read_json(&dir.path().join("invites.json"))
            .unwrap()
            .unwrap();
        let used = invites.values().filter(|i| i.tagger_key.is_some()).count();
        assert_eq!(used, 1);
    }
}
