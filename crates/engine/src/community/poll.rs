//! A member's polling of the root's revocation list, and the check of its community peers'
//! certificates from their info answers.

use std::collections::HashSet;
use std::sync::Arc;

use axum::http::{StatusCode, header};

use common::limits::read_bounded;
use common::store;
use common::{
    Certificate, CertificateRole, MemberRequest, RevocationList, RevocationsAnswer, RevokedAnswer,
    Stamp, signing,
};

use super::Held;
use super::member::{MAX_LIST_BYTES, ROOT_TIMEOUT, due, keep, node_certificate, own_certificate};
use super::root::root_list;
use crate::config::Config;
use crate::keys;
use crate::peers::{self, unix_now};
use crate::state::Engine;

/// A member's copy of the root's latest list, `$MYRIAD_DATA_DIR/revocations.json`.
const HELD_LIST: &str = "revocations.json";
/// Keys and names of the failures that are logged once per outage (`common::outage`).
const ROOT_LIST: &str = "root revocation list";
const RENEWAL: &str = "node certificate renewal";
/// Oldest info answer whose certificate keeps a sibling high: two rounds and their timeouts.
pub(super) const SIBLING_INFO_SECS: u64 = 2 * peers::INFO_INTERVAL.as_secs() + 30;

/// Fetches the root's list now and then every `MYRIAD_ROOT_POLL_SECS`, while this node is a
/// member with a node certificate, renewing that certificate with it when due, and checks the
/// community peers' certificates against it after each.
pub async fn poll(engine: Arc<Engine>) {
    loop {
        refresh(&engine).await;
        check_siblings(&engine);
        tokio::time::sleep(engine.config.root_poll).await;
    }
}

/// What a member held before a restart: the kept list, if it is still the configured root's
/// (checked again, as the root may have changed). The root and nodes without one hold nothing.
pub fn load_held(config: &Config) -> Held {
    let Some(root) = &config.root else {
        return Held::default();
    };
    let path = config.data_dir.join(HELD_LIST);
    let Ok(Some(list)) = store::read_json::<RevocationList>(&path) else {
        return Held::default();
    };
    let list = Some(list).filter(|list| signing::verify_revocations(list, &root.key));
    let Some(list) = list else {
        tracing::warn!(
            "{}: not a list signed by MYRIAD_ROOT; ignored",
            path.display()
        );
        return Held::default();
    };
    Held {
        keys: list.revoked.iter().map(|r| r.key.clone()).collect(),
        list: Some(list),
        refused: false,
        ..Held::default()
    }
}

/// How far the root's answer time may be from ours, either way.
pub const REVOKED_MAX_AGE: u64 = 300;
/// A [`RevokedAnswer`] is under 500 bytes.
const MAX_REVOKED_BYTES: u64 = 4096;

/// Whether the body of a 410 is the root's signed answer to this member's request `nonce`.
pub async fn revoked_body(
    response: reqwest::Response,
    root: &str,
    member: &str,
    nonce: &str,
) -> bool {
    read_bounded(response, MAX_REVOKED_BYTES)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RevokedAnswer>(&bytes).ok())
        .is_some_and(|answer| {
            signing::verify_revoked(&answer, root, member, nonce, unix_now(), REVOKED_MAX_AGE)
        })
}

/// One fetch of the root's list: kept if the root signed it, its keys added to the union. A
/// failure keeps what is held (fails open, bounded by the certificates' expiry, plan choice D).
/// While this member's certificate is still usable and fewer than `RENEW_DAYS` remain, the
/// request asks for a fresh one, which the answer brings; a renewal that brings none is shown on
/// `/community/status` (an expired certificate needs a new node invite).
pub async fn refresh(engine: &Engine) {
    let Some(root) = &engine.config.root else {
        return;
    };
    if engine.is_root() {
        return;
    }
    let Some(certificate) = node_certificate(engine) else {
        return;
    };
    let renew = own_certificate(engine).is_some_and(|own| due(&own));
    let held_address = certificate.address.clone();
    let mut answer = fetch(engine, root, certificate, renew).await;
    if renew {
        let fresh = answer.as_mut().and_then(|answer| answer.certificate.take());
        renewed(engine, fresh, held_address.as_deref());
    }
    let Some(RevocationsAnswer { list, .. }) = answer else {
        return;
    };
    let mut held = engine.revocations.lock().unwrap();
    held.refused = false;
    // Only a newer list replaces the held one, so a replayed older one changes nothing.
    if held
        .list
        .as_ref()
        .is_some_and(|old| old.version >= list.version)
    {
        return;
    }
    held.keys.extend(list.revoked.iter().map(|r| r.key.clone()));
    // Kept, so a restart applies revocations and delegations before the first fetch.
    let path = engine.config.data_dir.join(HELD_LIST);
    let json = serde_json::to_vec(&list).expect("derived Serialize");
    if let Err(err) = store::write(&path, &json) {
        tracing::error!("{err}");
    }
    held.list = Some(list);
}

/// Keeps the fresh certificate a renewal brought, and notes on the held state whether it did.
/// One that is still due is no renewal: the answer is not bound to the request, so it may be an
/// earlier answer replayed on the path to the root.
fn renewed(engine: &Engine, fresh: Option<Certificate>, address: Option<&str>) {
    let result = fresh
        .ok_or_else(|| "no certificate came with the revocation list".to_owned())
        .and_then(|fresh| {
            if due(&fresh) {
                Err("the certificate that came is due for renewal itself (replayed?)".into())
            } else {
                Ok(fresh)
            }
        })
        .and_then(|fresh| keep(&engine.config, &engine.public_key, fresh, address));
    let mut held = engine.revocations.lock().unwrap();
    match result {
        Ok(fresh) => {
            held.renewal_failed = None;
            tracing::info!("node certificate renewed until day {}", fresh.expires);
            common::outage_recovered!(RENEWAL, RENEWAL);
        }
        Err(err) => {
            held.renewal_failed = Some(unix_now());
            common::outage_failed!(RENEWAL, RENEWAL, err);
        }
    }
}

/// The root's answer to this member's request, once the root signed its list; `None` after a
/// refusal or a failure, a signed 410 noted as the root's revocation of this node.
async fn fetch(
    engine: &Engine,
    root: &common::Root,
    certificate: Certificate,
    renew: bool,
) -> Option<RevocationsAnswer> {
    let nonce = signing::nonce();
    let body = serde_json::to_vec(&MemberRequest {
        stamp: Stamp {
            sent_at: unix_now(),
            nonce: nonce.clone(),
            to: Some(root.key.clone()),
        },
        certificate,
        renew,
        address: None,
    })
    .expect("derived Serialize");
    let mut request = engine
        .http
        .post(format!("{}/federation/revocations", root.url))
        .header(header::CONTENT_TYPE, "application/json")
        .timeout(ROOT_TIMEOUT);
    for (name, value) in keys::sign(&engine.key, &body) {
        request = request.header(name, value);
    }
    let response = match request.body(body).send().await {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            common::outage_failed!(
                ROOT_LIST,
                ROOT_LIST,
                format!("answered {}", response.status())
            );
            // A 410 whose body the root signed for this request is the root's word that this
            // node is revoked: such a node never sees itself on the list, so the refusal is what
            // stops the chain. An unsigned or mismatched 410 may come from the path and is
            // retried; other refusals (limits, `MYRIAD_ANSWER_FROM`) say nothing about the node.
            if response.status() == StatusCode::GONE {
                if revoked_body(response, &root.key, &engine.public_key, &nonce).await {
                    engine.revocations.lock().unwrap().refused = true;
                } else if let Some(count) = engine
                    .revocations
                    .lock()
                    .unwrap()
                    .note_unverified(unix_now())
                {
                    tracing::warn!(
                        "{count} 410 answer(s) from the root's address without its signature for the request since the last warning; retrying"
                    );
                }
            }
            return None;
        }
        Err(err) => {
            common::outage_failed!(ROOT_LIST, ROOT_LIST, err.without_url());
            return None;
        }
    };
    let answer = read_bounded(response, MAX_LIST_BYTES as u64)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RevocationsAnswer>(&bytes).ok());
    let answer = answer.filter(|answer| signing::verify_revocations(&answer.list, &root.key));
    if answer.is_none() {
        common::outage_failed!(
            ROOT_LIST,
            ROOT_LIST,
            "not signed by the root, or too large; ignored"
        );
    } else {
        common::outage_recovered!(ROOT_LIST, ROOT_LIST);
    }
    answer
}

/// Whether a mismatch of the certified and dialled address is new for the peer, so it is warned
/// about once and again only when either address changes. A match clears the state.
pub(super) fn warn_address_mismatch(
    state: &mut peers::PeerRuntime,
    same: bool,
    certified: &Option<String>,
    dialled: &Option<String>,
) -> bool {
    if same {
        state.address_warned = None;
        return false;
    }
    let seen = Some((certified.clone(), dialled.clone()));
    if state.address_warned == seen {
        return false;
    }
    state.address_warned = seen;
    true
}

/// Each `community` peer is high trust while its last `/federation/info` answer, at most
/// [`SIBLING_INFO_SECS`] old, carries a node certificate of the root for the key that signed the
/// answer, valid today, without a chain, and not revoked, and this node is the root or a member
/// itself (D0004's sibling rule); that key is then the one its answers must be signed with.
/// Anything else, a peer whose info stopped coming included, makes it low until the next check.
/// Run after each info round and each fetch of the root's list.
pub fn check_siblings(engine: &Engine) {
    let Some(root) = &engine.config.root else {
        return;
    };
    let revoked: HashSet<String> = if engine.is_root() {
        match root_list(engine) {
            Ok(list) => list.revoked.into_iter().map(|r| r.key).collect(),
            Err(err) => {
                tracing::error!("{err}");
                return;
            }
        }
    } else {
        engine.revocations.lock().unwrap().keys.clone()
    };
    let eligible = engine.is_root() || own_certificate(engine).is_some();
    let (today, now) = (common::today(), unix_now());
    for (i, peer) in engine.config.peers.iter().enumerate() {
        if !peer.community {
            continue;
        }
        // An info answer is stored only once its signer is the key it names (`signed_request`),
        // so a certificate for that key proves the peer holds it.
        let shown = engine.runtime.lock().unwrap()[i]
            .info
            .as_ref()
            .filter(|(_, at)| eligible && now.saturating_sub(*at) <= SIBLING_INFO_SECS)
            .and_then(|(info, _)| Some((info.key.clone(), info.certificate.clone()?)));
        // The certificate must name the address this node dials for the peer, so a machine at
        // another address cannot pass on the peer's answers as its own.
        let dialled = common::community::peer_address(&peer.endpoint);
        let certified = shown
            .filter(|(signer, c)| {
                c.tagger_key == *signer
                    && c.issuer_key == root.key
                    && c.issuer_certificate.is_none()
                    && c.depth == 0
                    && c.valid_on(today)
                    && !revoked.contains(&c.tagger_key)
                    && signing::verify_role(c, CertificateRole::Node)
            })
            .filter(|(_, c)| {
                let same = c.address.is_some() && c.address == dialled;
                let mut runtime = engine.runtime.lock().unwrap();
                if warn_address_mismatch(&mut runtime[i], same, &c.address, &dialled) {
                    tracing::warn!(
                        "community peer {} stays low trust: its certificate names address {:?}, \
                         this node dials {:?} (the peer needs `--address` at join)",
                        peer.url,
                        c.address,
                        dialled
                    );
                }
                same
            })
            .and_then(|(signer, _)| signing::decode_key(&signer));
        peers::set_certified(engine, i, certified);
    }
}
