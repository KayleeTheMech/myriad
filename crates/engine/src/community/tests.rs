use std::sync::Arc;
use std::time::Duration;

use axum::{Json, Router, body::Bytes, http::StatusCode, response::IntoResponse, routing::post};
use ed25519_dalek::SigningKey;
use serde_json::json;

use common::{
    Certificate, CertificateRequest, CertificateRole, MemberRequest, PeerOutcome, PeerState,
    RevocationList, Stamp, Tag, TagDirection, Trust, signing,
};

use super::member::{NODE_CERTIFICATE, node_certificate};
use super::poll::{SIBLING_INFO_SECS, refresh};
use super::root::revocation;
use super::*;
use crate::config::Config;
use crate::local::Submitted;
use crate::peers::{refresh_info, unix_now};
use crate::testutil::*;
use crate::users::Users;
use crate::{datadir, issuer, keys};

const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");

/// The root, its data directory, and its `MYRIAD_ROOT` value for members.
async fn root() -> (Node, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let key = signing::create(&dir.path().join("node.key")).unwrap();
    let own = format!(
        "http://127.0.0.1:1 {}",
        signing::encode_key(&key.verifying_key())
    );
    let node = Node::start_in(dir.path(), &[NO_INDEX, ("MYRIAD_ROOT", &own)]).await;
    assert!(node.engine.is_root());
    let entry = format!("{} {}", node.federation, node.engine.public_key);
    (node, dir, entry)
}

fn node_invite(node: &Node) -> String {
    let dir = &node.engine.config.data_dir;
    issuer::invites(dir, 1, CertificateRole::Node)
        .unwrap()
        .remove(0)
}

/// A member of the community at `root_entry` with `vars`, joined with a fresh node invite.
async fn member(root: &Node, root_entry: &str, vars: &[(&str, &str)]) -> Node {
    let mut all = vec![NO_INDEX, ("MYRIAD_ROOT", root_entry)];
    all.extend_from_slice(vars);
    let node = Node::start(&all).await;
    let code = issuer::grouped(&node_invite(root));
    let address = address_of(&node);
    join(&node.engine.config, &code, Some(&address))
        .await
        .unwrap();
    node
}

/// The `host:port` siblings dial a node at, as its certificate should name it.
fn address_of(node: &Node) -> String {
    common::community::peer_address(&node.federation.parse().unwrap()).unwrap()
}

/// Status of a `POST /federation/certificates` signed by `signer`.
async fn request(issuer: &Node, signer: &SigningKey, key: &str, code: &str) -> u16 {
    let body = serde_json::to_vec(&CertificateRequest {
        node_key: key.into(),
        code: code.into(),
        address: None,
        stamp: Stamp {
            sent_at: unix_now(),
            nonce: signing::nonce(),
            to: None,
        },
    })
    .unwrap();
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/certificates", issuer.federation))
        .header("content-type", "application/json")
        .body(body.clone());
    for (name, value) in keys::sign(signer, &body) {
        request = request.header(name, value);
    }
    request.send().await.unwrap().status().as_u16()
}

fn public(key: &SigningKey) -> String {
    signing::encode_key(&key.verifying_key())
}

#[tokio::test]
async fn a_node_invite_certifies_the_signing_node_key_once_and_join_stores_it() {
    let (root, _dir, entry) = root().await;
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let code = node_invite(&root);
    let certificate = join(&node.engine.config, &issuer::grouped(&code), None)
        .await
        .unwrap();
    assert_eq!(certificate.role, CertificateRole::Node);
    assert_eq!(certificate.issuer_key, root.engine.public_key);
    assert_eq!(certificate.tagger_key, node.engine.public_key);
    assert_eq!(
        certificate.expires,
        common::today() + signing::NODE_DAYS - 1
    );
    assert!(certificate.permissions.certify_taggers && !certificate.permissions.certify_nodes);
    assert_eq!(node_certificate(&node.engine), Some(certificate.clone()));
    assert_eq!(own_certificate(&node.engine), Some(certificate));

    // The code is used up; a new node invite joins the same key again (as after expiry).
    let err = join(&node.engine.config, &code, None).await.unwrap_err();
    assert!(err.contains("403"), "{err}");
    let fresh = node_invite(&root);
    join(&node.engine.config, &fresh, None).await.unwrap();
    // A node certificate is only for the key that signs the request.
    let other = public(&random_key());
    let status = request(&root, &random_key(), &other, &fresh).await;
    assert_eq!(status, 400);
}

/// `engine join` names `MYRIAD_ROOT`'s key as the recipient, so a node at the root's address
/// with another key refuses it (421) and the invite stays unused.
#[tokio::test]
async fn a_join_is_bound_to_the_roots_key() {
    let (root, _dir, entry) = root().await;
    let url = entry.split_whitespace().next().unwrap();
    let elsewhere = format!("{url} {}", public(&random_key()));
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &elsewhere)]).await;
    let code = node_invite(&root);
    let err = join(&node.engine.config, &code, None).await.unwrap_err();
    assert!(err.contains("421"), "{err}");

    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    join(&node.engine.config, &code, None).await.unwrap();
}

#[tokio::test]
async fn only_the_root_issues_node_certificates() {
    let (_root, _dir, entry) = root().await;
    // A member and a node without any root, each holding a node invite in its own file.
    for vars in [
        vec![NO_INDEX, ("MYRIAD_ROOT", entry.as_str())],
        vec![NO_INDEX],
    ] {
        let node = Node::start(&vars).await;
        let code = node_invite(&node);
        let requester = random_key();
        let status = request(&node, &requester, &public(&requester), &code).await;
        assert_eq!(status, 404, "not the root, as on the member routes");
        // The invite stays unused.
        let invites: issuer::Invites =
            datadir::load(&node.engine.config.data_dir, "invites").unwrap();
        assert!(invites.values().all(|invite| invite.tagger_key.is_none()));
    }
}

#[tokio::test]
async fn invite_roles_do_not_cross_and_a_key_keeps_its_role() {
    let (root, _dir, _) = root().await;
    let dir = &root.engine.config.data_dir;
    let (node_code, tagger_code) = (node_invite(&root), issuer::invite(dir).unwrap());
    let (node_key, other, tagger_key) = (random_key(), random_key(), random_key());
    let (node_public, tagger_public) = (public(&node_key), public(&tagger_key));
    // A node code certifies no user, and a tagger code no node (D0068).
    let body = json!({
        "user": "alice", "login": login_secret(), "code": node_code,
        "tagger_key": tagger_public,
    });
    assert_eq!(root.post("/users/register", body).await.status(), 403);
    let status = request(&root, &node_key, &node_public, &tagger_code).await;
    assert_eq!(status, 403);

    // A node key is never certified as a tagger, and a tagger key never as a node.
    let status = request(&root, &node_key, &node_public, &node_code).await;
    assert_eq!(status, 200);
    let body = json!({
        "user": "alice", "login": login_secret(), "code": tagger_code,
        "tagger_key": node_public,
    });
    assert_eq!(root.post("/users/register", body).await.status(), 409);
    let body = json!({
        "user": "alice", "login": login_secret(), "code": tagger_code,
        "tagger_key": tagger_public,
    });
    assert_eq!(root.post("/users/register", body).await.status(), 200);
    let code = node_invite(&root);
    let status = request(&root, &tagger_key, &tagger_public, &code).await;
    assert_eq!(status, 409);
    assert_eq!(request(&root, &other, &tagger_public, &code).await, 400);
}

/// Registers `user` at `node` and replaces their key once: the active key and certificate,
/// and the replaced key.
async fn user_with_a_replaced_key(node: &Node, user: &str) -> (SigningKey, Certificate, String) {
    let secret = login_secret();
    let (first, _) = register_user(node, user, &secret).await;
    let second = random_key();
    let body = json!({ "user": user, "login": secret, "tagger_key": public(&second) });
    let response = node.post("/users/recertify", body).await;
    assert_eq!(response.status(), 200);
    let answer: serde_json::Value = response.json().await.unwrap();
    let certificate = serde_json::from_value(answer["certificate"].clone()).unwrap();
    (second, certificate, public(&first))
}

#[tokio::test]
async fn the_root_serves_a_signed_list_of_revoked_nodes_and_users_to_members_only() {
    let (root, _dir, entry) = root().await;
    let (_, _, replaced) = user_with_a_replaced_key(&root, "alice").await;
    let first = member(&root, &entry, &[]).await;
    let second = member(&root, &entry, &[]).await;
    let role = revoke(&root.engine.config, &second.engine.public_key).unwrap();
    assert_eq!(role, CertificateRole::Node);
    assert_eq!(
        revoke(&root.engine.config, &replaced).unwrap(),
        CertificateRole::Tagger
    );
    assert!(
        revoke(&root.engine.config, &public(&random_key())).is_err(),
        "unknown key"
    );
    assert!(
        revoke(&first.engine.config, &second.engine.public_key).is_err(),
        "not root"
    );

    refresh(&first.engine).await;
    let list: RevocationList = first.get("/revocations").await;
    assert!(signing::verify_revocations(&list, &root.engine.public_key));
    let keys: Vec<(CertificateRole, &str)> = list
        .revoked
        .iter()
        .map(|r| (r.role, r.key.as_str()))
        .collect();
    let hash = signing::key_hash(&replaced);
    assert_eq!(
        keys,
        [
            (CertificateRole::Node, second.engine.public_key.as_str()),
            (CertificateRole::Tagger, hash.as_str()),
        ]
    );
    assert!(!serde_json::to_string(&list).unwrap().contains(&replaced));
    // The root answers its own list on the user API too.
    let own: RevocationList = root.get("/revocations").await;
    assert_eq!(own.revoked, list.revoked);

    // The revoked member is refused and stops showing its certificate.
    assert!(own_certificate(&second.engine).is_some());
    refresh(&second.engine).await;
    assert!(own_certificate(&second.engine).is_none());
    let response = reqwest::get(format!("{}/revocations", second.user))
        .await
        .unwrap();
    assert_eq!(response.status(), 404);

    // Without a node certificate of the root's, or at another node: no list.
    let stranger = random_key();
    let forged = signing::certify_role(
        &stranger,
        CertificateRole::Node,
        &public(&stranger),
        common::today(),
    );
    for (node, status) in [(&root, 403), (&first, 404)] {
        let body = serde_json::to_vec(&MemberRequest {
            stamp: Stamp {
                sent_at: unix_now(),
                nonce: signing::nonce(),
                to: None,
            },
            certificate: forged.clone(),
            renew: true,
            address: None,
        })
        .unwrap();
        let mut request = reqwest::Client::new()
            .post(format!("{}/federation/revocations", node.federation))
            .header("content-type", "application/json")
            .body(body.clone());
        for (name, value) in keys::sign(&stranger, &body) {
            request = request.header(name, value);
        }
        assert_eq!(request.send().await.unwrap().status(), status);
    }
}

#[tokio::test]
async fn a_forged_revocation_list_is_ignored() {
    let root_key = random_key();
    let root_public = public(&root_key);
    let signer = Arc::new(std::sync::Mutex::new(random_key()));
    let serving = signer.clone();
    let handler = move || async move {
        let list = RevocationList {
            issuer_key: String::new(),
            day: common::today(),
            version: 0,
            revoked: vec![revocation(CertificateRole::Node, "k".into())],
            delegations: Vec::new(),
            signature: String::new(),
        };
        let key = serving.lock().unwrap().clone();
        let mut list = signing::sign_revocations(&key, list);
        // A forger names the root as issuer; only the root's signature holds.
        list.issuer_key = root_public.clone();
        Json(list)
    };
    let url = serve(Router::new().route("/federation/revocations", post(handler))).await;
    let entry = format!("{url} {}", public(&root_key));
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let certificate = signing::certify_role(
        &root_key,
        CertificateRole::Node,
        &node.engine.public_key,
        common::today(),
    );
    let path = node.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&certificate).unwrap()).unwrap();

    refresh(&node.engine).await;
    assert!(node.engine.revocations.lock().unwrap().list.is_none());
    assert!(node.engine.revocations.lock().unwrap().keys.is_empty());
    // The same list signed by the root is taken.
    *signer.lock().unwrap() = root_key.clone();
    refresh(&node.engine).await;
    let held = node.engine.revocations.lock().unwrap();
    assert!(held.list.is_some() && held.keys.contains("k"));
}

#[tokio::test]
async fn a_community_node_attaches_its_certificate_to_forwarded_tags() {
    let (root, _dir, entry) = root().await;
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = member(&root, &entry, &[("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let (key, certificate) = register_user(&node, "alice", &login_secret()).await;
    let submit = async || {
        let body = json!({
            "url": "http://news.test/1", "filter":"slop", "action": "belongs", "user": "alice",
        });
        assert_eq!(node.post("/tags", body).await.status(), 200);
        let today = common::today();
        let tag = browser_signed(
            &key,
            "page:news.test/1",
            "slop",
            TagDirection::Belongs,
            today,
        );
        let body = json!({
            "maintainer": host.url, "user": "alice", "certificate": certificate,
            "signed": [tag],
        });
        let response = node.post("/tags/submit", body).await;
        assert_eq!(response.json::<Submitted>().await.unwrap().accepted, 1);
        host.tags.lock().unwrap().pop().unwrap()
    };
    let sent: Tag = submit().await;
    let chain = sent.certificate.as_ref().unwrap();
    assert_eq!(
        chain.issuer_certificate.as_deref(),
        node_certificate(&node.engine).as_ref()
    );
    assert!(signing::chain_reaches(
        chain,
        &root.engine.public_key,
        common::today()
    ));
    assert!(signing::verify_tag(&sent));

    // Once the root refuses this node, its certificate is no longer attached.
    revoke(&root.engine.config, &node.engine.public_key).unwrap();
    refresh(&node.engine).await;
    let sent = submit().await;
    assert!(sent.certificate.unwrap().issuer_certificate.is_none());
}

#[tokio::test]
async fn an_old_format_or_expired_certificate_is_not_active() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let (_, certificate) = register_user(&node, "alice", &login_secret()).await;
    assert!(
        crate::users::active_user(&node.engine, &certificate)
            .unwrap()
            .is_some()
    );
    let dir = &node.engine.config.data_dir;
    for change in [
        // As stored before roles: no expiry.
        |c: &mut Certificate| c.expires = 0,
        // Issued long ago, past its 90 days.
        |c: &mut Certificate| {
            c.day = common::today() - signing::TAGGER_DAYS - 1;
            c.expires = common::today() - 1;
        },
    ] {
        let issuer_key = signing::load_or_create(&dir.join("node.key")).unwrap();
        let mut old = certificate.clone();
        change(&mut old);
        old.signature = signing::sign(&issuer_key, &old.signed_bytes());
        datadir::update(dir, "users", |users: &mut Users| {
            users.get_mut("alice")?.certificate = old.clone();
            Some(())
        })
        .unwrap();
        assert_eq!(crate::users::active_user(&node.engine, &old).unwrap(), None);
        let body = json!({ "maintainer": host.url, "user": "alice", "certificate": old });
        assert_eq!(node.post("/tags/submit", body).await.status(), 403);
    }
}

#[test]
fn an_address_mismatch_is_warned_once_per_peer_and_again_only_when_it_changes() {
    let mut peer = crate::peers::PeerRuntime::new(1.0);
    let dialled = Some("b.test:29174".to_string());
    let none = None;
    let other = Some("c.test:29174".to_string());
    // No address in the certificate: warned in the first round, not the second.
    assert!(super::poll::warn_address_mismatch(
        &mut peer, false, &none, &dialled
    ));
    assert!(!super::poll::warn_address_mismatch(
        &mut peer, false, &none, &dialled
    ));
    // Another certified address is a change; so is a match followed by the mismatch again.
    assert!(super::poll::warn_address_mismatch(
        &mut peer, false, &other, &dialled
    ));
    assert!(!super::poll::warn_address_mismatch(
        &mut peer, false, &other, &dialled
    ));
    assert!(!super::poll::warn_address_mismatch(
        &mut peer, true, &dialled, &dialled
    ));
    assert!(super::poll::warn_address_mismatch(
        &mut peer, false, &other, &dialled
    ));
}

fn sibling_state(states: &[PeerState]) -> (Trust, Option<&str>) {
    (states[0].trust, states[0].key.as_deref())
}

#[tokio::test]
async fn a_certified_sibling_is_high_trust_without_a_pinned_key_until_revoked() {
    let (root, _dir, entry) = root().await;
    let index = IndexStub::start(vec![page("b.test", 1)]).await;
    let b = member(&root, &entry, &[("MYRIAD_INDEX_URL", &index.url)]).await;
    let siblings = format!("{} community", b.federation);
    let own_index = IndexStub::start(Vec::new()).await;
    let vars = [
        ("MYRIAD_INDEX_URL", own_index.url.as_str()),
        ("MYRIAD_PEERS", &siblings),
    ];
    let a = member(&root, &entry, &vars).await;
    // A node without a node certificate of its own sees the same peer as low.
    let c = Node::start(&[vars[0], vars[1], ("MYRIAD_ROOT", &entry)]).await;

    // The certificate comes with b's info answer, signed by the key it certifies.
    refresh_info(&a.engine).await;
    refresh_info(&c.engine).await;
    let states: Vec<PeerState> = a.get("/peers").await;
    let b_key = b.engine.public_key.as_str();
    assert_eq!(sibling_state(&states), (Trust::High, Some(b_key)));
    assert_eq!(states[0].weight, a.engine.config.weight_high);
    let shown = states[0]
        .info
        .as_ref()
        .and_then(|info| info.certificate.as_ref());
    assert_eq!(shown.map(|c| c.tagger_key.as_str()), Some(b_key));
    let states: Vec<PeerState> = c.get("/peers").await;
    assert_eq!(sibling_state(&states), (Trust::Low, None));
    // The root is no member: its info carries no certificate.
    assert!(own_certificate(&root.engine).is_none());

    // Asked without the low-trust switch, answering under the certified key.
    let response = a.search("q=x").await;
    assert_eq!(response.peers[0].trust, Trust::High);
    assert_eq!(response.peers[0].outcome, PeerOutcome::Answered);
    assert!(response.results.iter().any(|r| r.url.contains("b.test")));
    let response = c.search("q=x").await;
    assert_eq!(response.peers[0].outcome, PeerOutcome::NotAsked);

    // An info answer that stopped coming: low once it is older than two rounds.
    a.engine.runtime.lock().unwrap()[0].info.as_mut().unwrap().1 -= SIBLING_INFO_SECS + 1;
    check_siblings(&a.engine);
    let states: Vec<PeerState> = a.get("/peers").await;
    assert_eq!(states[0].trust, Trust::Low);
    refresh_info(&a.engine).await;
    let states: Vec<PeerState> = a.get("/peers").await;
    assert_eq!(states[0].trust, Trust::High);

    // Revoked at the root: low at the next refresh.
    revoke(&root.engine.config, &b.engine.public_key).unwrap();
    refresh(&a.engine).await;
    check_siblings(&a.engine);
    let states: Vec<PeerState> = a.get("/peers").await;
    assert_eq!(states[0].trust, Trust::Low);
    assert_eq!(states[0].weight, a.engine.config.weight_low);
}

/// A key saved for a sibling while it was low (a low-trust search's first answer) does not keep
/// it from showing its certificate under another key, as after it joined again with a new one:
/// a community peer's key comes from its certificate.
#[tokio::test]
async fn a_key_saved_while_a_sibling_was_low_does_not_hide_its_certificate() {
    let (root, _dir, entry) = root().await;
    let b = member(&root, &entry, &[]).await;
    let siblings = format!("{} community", b.federation);
    let a = member(&root, &entry, &[("MYRIAD_PEERS", &siblings)]).await;
    let url = a.engine.config.peers[0].url.clone();
    let old = public(&random_key());
    a.engine.saved.lock().unwrap().entry(url).or_default().key = Some(old);
    refresh_info(&a.engine).await;
    let states: Vec<PeerState> = a.get("/peers").await;
    let b_key = b.engine.public_key.as_str();
    assert_eq!(sibling_state(&states), (Trust::High, Some(b_key)));
}

/// A peer showing another member's certificate in its info, under its own key or naming the
/// certified one, stays low and is not asked: it cannot sign as the certified key.
#[tokio::test]
async fn a_peer_showing_another_nodes_certificate_stays_low() {
    let (root, _dir, entry) = root().await;
    let b = member(&root, &entry, &[]).await;
    let stolen = node_certificate(&b.engine).unwrap();
    let impostor = random_key();
    for named in [public(&impostor), b.engine.public_key.clone()] {
        let (stolen, impostor) = (stolen.clone(), impostor.clone());
        let info = move |body: Bytes| async move {
            let stamp: Stamp = serde_json::from_slice(&body).unwrap();
            let answer = common::NodeInfo {
                nonce: stamp.nonce,
                key: named,
                certificate: Some(stolen),
                ..Default::default()
            };
            let body = serde_json::to_vec(&answer).unwrap();
            (keys::sign(&impostor, &body), body).into_response()
        };
        let url = serve(Router::new().route("/federation/info", post(info))).await;
        let siblings = format!("{url} community");
        let own_index = IndexStub::start(Vec::new()).await;
        let vars = [
            ("MYRIAD_INDEX_URL", own_index.url.as_str()),
            ("MYRIAD_PEERS", &siblings),
        ];
        let a = member(&root, &entry, &vars).await;
        refresh_info(&a.engine).await;
        let states: Vec<PeerState> = a.get("/peers").await;
        assert_eq!(sibling_state(&states), (Trust::Low, None));
        let response = a.search("q=x").await;
        assert_eq!(response.peers[0].outcome, PeerOutcome::NotAsked);
    }
}

#[test]
fn community_peers_need_a_root() {
    let vars = |name: &str| (name == "MYRIAD_PEERS").then(|| "http://b:29174 community".into());
    let err = Config::from_vars(vars).unwrap_err();
    assert!(err.contains("MYRIAD_ROOT"), "{err}");
}

/// Gives `member` a node certificate from `root` issued `age` days ago.
fn aged_certificate(root: &Node, member: &Node, age: u32) -> Certificate {
    let day = common::today() - age;
    let certificate = signing::certify_role(
        &root.engine.key,
        CertificateRole::Node,
        &member.engine.public_key,
        day,
    );
    let path = member.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&certificate).unwrap()).unwrap();
    certificate
}

#[tokio::test]
async fn a_valid_node_certificate_is_renewed_for_the_same_key_when_due() {
    let (root, _dir, entry) = root().await;
    let member = member(&root, &entry, &[]).await;
    // Fresh: not due, nothing asked; the list comes as always.
    let fresh = node_certificate(&member.engine).unwrap();
    refresh(&member.engine).await;
    assert_eq!(node_certificate(&member.engine), Some(fresh));
    assert!(member.engine.revocations.lock().unwrap().list.is_some());

    // Four days left: renewed with the poll's list, for the same key, a full term from today.
    let old = aged_certificate(&root, &member, signing::NODE_DAYS - 4);
    refresh(&member.engine).await;
    let renewed = node_certificate(&member.engine).unwrap();
    assert!(renewed.expires > old.expires);
    assert_eq!(renewed.expires, common::today() + signing::NODE_DAYS - 1);
    assert_eq!(renewed.tagger_key, member.engine.public_key);
    assert_eq!(
        member.engine.revocations.lock().unwrap().renewal_failed,
        None
    );
    // By hand, any time while valid.
    aged_certificate(&root, &member, 10);
    let by_hand = renew(&member.engine.config, None).await.unwrap();
    assert_eq!(by_hand.day, common::today());
}

#[tokio::test]
async fn an_expired_revoked_or_tagger_certificate_is_not_renewed() {
    let (root, _dir, entry) = root().await;
    let member = member(&root, &entry, &[]).await;

    // Expired: refused; a new node invite joins the same key again.
    aged_certificate(&root, &member, signing::NODE_DAYS + 1);
    let err = renew(&member.engine.config, None).await.unwrap_err();
    assert!(err.contains("403"), "{err}");
    let code = node_invite(&root);
    join(&member.engine.config, &code, None).await.unwrap();

    // Revoked: refused, and no new invite joins it again.
    revoke(&root.engine.config, &member.engine.public_key).unwrap();
    let err = renew(&member.engine.config, None).await.unwrap_err();
    assert!(
        err.contains("410") && err.contains("revoked this node"),
        "{err}"
    );
    let err = join(&member.engine.config, &node_invite(&root), None)
        .await
        .unwrap_err();
    assert!(err.contains("403"), "{err}");
    // The real root's signed 410 stops the member's own poll.
    refresh(&member.engine).await;
    assert!(own_certificate(&member.engine).is_none());

    // A tagger certificate of the root never renews as a node certificate, and a tagger
    // key never joins as a node.
    let other = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let tagger = signing::certify(&root.engine.key, &other.engine.public_key, common::today());
    let path = other.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&tagger).unwrap()).unwrap();
    let err = renew(&other.engine.config, None).await.unwrap_err();
    assert!(err.contains("403"), "{err}");
    let tagger_key = random_key();
    let dir = &root.engine.config.data_dir;
    let code = issuer::invite(dir).unwrap();
    let tagger_public = public(&tagger_key);
    let body = json!({
        "user": "bob", "login": login_secret(), "code": code, "tagger_key": tagger_public,
    });
    assert_eq!(root.post("/users/register", body).await.status(), 200);
    let code = node_invite(&root);
    let status = request(&root, &tagger_key, &tagger_public, &code);
    assert_eq!(status.await, 409);
}

/// The version of `filter`'s held release on `node`.
async fn held_version(node: &Node, filter: &str) -> Option<u64> {
    let set: common::FilterSet = node.get("/filters").await;
    let release = set.releases.iter().find(|r| r.name() == filter);
    release.map(|r| r.manifest.version)
}

fn key_of(host: &FiltersStub) -> String {
    public(&host.key)
}

#[tokio::test]
async fn block_filters_follow_the_roots_delegation() {
    let (configured, holder, next) = (
        FiltersStub::start().await,
        FiltersStub::start().await,
        FiltersStub::start().await,
    );
    configured.publish("slop", common::Tier::Block, 1, &[]);
    holder.publish("slop", common::Tier::Block, 5, &[]);
    next.publish("slop", common::Tier::Block, 8, &[]);
    let block = configured.entry("slop", "block");

    // The root itself, subscribed to `slop` at the configured host.
    let dir = tempfile::tempdir().unwrap();
    let root_key = signing::create(&dir.path().join("node.key")).unwrap();
    let own = format!("http://127.0.0.1:1 {}", public(&root_key));
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", own.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &block),
    ];
    let root = Node::start_in(dir.path(), &vars).await;
    let entry = format!("{} {}", root.federation, root.engine.public_key);
    let member = member(&root, &entry, &[("MYRIAD_SUBSCRIPTIONS", &block)]).await;
    // A node with a root but no delegation, and a pinned-only node: as configured.
    let pinned = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &block)]).await;
    for node in [&root, &member, &pinned] {
        node.poll().await;
        assert_eq!(held_version(node, "slop").await, Some(1));
    }

    // Delegated to a holder whose service serves releases signed by another key: refused,
    // and the configured host's no longer taken either; the release held stays in use
    // until the holder's first.
    let wrong = public(&random_key());
    delegate(&root.engine.config, "slop", &[(&wrong, &holder.url)], &[]).unwrap();
    configured.publish("slop", common::Tier::Block, 2, &[]);
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(1));

    // A later delegation (same day: the later one) to the holder with its key: its release.
    delegate(
        &root.engine.config,
        "slop",
        &[(&key_of(&holder), &holder.url)],
        &[],
    )
    .unwrap();
    configured.publish("slop", common::Tier::Block, 9, &[]);
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(5));
    let subscribed: serde_json::Value = root.get("/filters/subscribed").await;
    assert_eq!(
        subscribed[0]["maintainer"],
        holder.url.as_str(),
        "tags go to the holder"
    );
    assert_eq!(subscribed[0]["host_key"], key_of(&holder));

    // A member takes the delegation with the root's list, then the holder's release.
    refresh(&member.engine).await;
    member.poll().await;
    assert_eq!(held_version(&member, "slop").await, Some(5));
    // Handed over: the next release comes from the new holder.
    delegate(
        &root.engine.config,
        "slop",
        &[(&key_of(&next), &next.url)],
        &[],
    )
    .unwrap();
    refresh(&member.engine).await;
    member.poll().await;
    assert_eq!(held_version(&member, "slop").await, Some(8));

    // The pinned-only node never heard of it.
    pinned.poll().await;
    assert_eq!(held_version(&pinned, "slop").await, Some(9));
    // Only the root delegates, and says why not when there is no root.
    let order = [(key_of(&next), next.url.clone())];
    let order: Vec<(&str, &str)> = order
        .iter()
        .map(|(k, u)| (k.as_str(), u.as_str()))
        .collect();
    let err = delegate(&pinned.engine.config, "slop", &order, &[]).unwrap_err();
    assert!(err.contains("not set"), "{err}");
    let err = delegate(&member.engine.config, "slop", &order, &[]).unwrap_err();
    assert!(err.contains("names"), "{err}");
}

#[tokio::test]
async fn the_root_signs_an_order_of_holders_and_the_compromised_former_ones() {
    let (root, _dir, _entry) = root().await;
    let (strong, pi, former) = (
        public(&random_key()),
        public(&random_key()),
        public(&random_key()),
    );
    let config = &root.engine.config;
    let order = [
        (strong.as_str(), "http://strong:29175/"),
        (pi.as_str(), "https://pi.test:29175"),
    ];
    delegate(config, "slop", &order, &[&former]).unwrap();
    let list: RevocationList = root.get("/revocations").await;
    let held = common::community::holder(&list.delegations, "slop").unwrap();
    assert_eq!(
        held.holders(),
        [
            (strong.as_str(), "http://strong:29175"),
            (pi.as_str(), "https://pi.test:29175")
        ]
    );
    assert!(held.is_compromised(&former));
    assert!(signing::verify_revocations(&list, &root.engine.public_key));

    // Refused: no holder, a bad successor key or URL, a key twice, a holder marked compromised.
    let refused = [
        delegate(config, "slop", &[], &[]),
        delegate(
            config,
            "slop",
            &[order[0], ("nokey", "http://pi:29175")],
            &[],
        ),
        delegate(
            config,
            "slop",
            &[order[0], (pi.as_str(), "ftp://pi:29175")],
            &[],
        ),
        delegate(config, "slop", &[order[0], order[0]], &[]),
        delegate(config, "slop", &order, &[&pi]),
        delegate(config, "slop", &order, &["nokey"]),
    ];
    for result in refused {
        assert!(result.is_err(), "{result:?}");
    }

    // A later order keeps the marks it does not repeat; naming a marked key a holder again
    // clears its mark.
    let later = delegate(config, "slop", &order[..1], &[]).unwrap();
    assert_eq!(later.compromised, std::slice::from_ref(&former));
    let pardoned = delegate(
        config,
        "slop",
        &[(former.as_str(), "http://former:29175")],
        &[],
    );
    assert!(pardoned.unwrap().compromised.is_empty());
}

#[tokio::test]
async fn a_handover_to_a_holder_that_is_down_keeps_the_former_release_past_its_expiry() {
    let (configured, next) = (FiltersStub::start().await, FiltersStub::start().await);
    let soon = unix_now() + 2;
    configured.serve(
        "slop",
        release(&configured.key, "slop", common::Tier::Block, 6, soon, &[]),
    );
    let block = configured.entry("slop", "block");
    let dir = tempfile::tempdir().unwrap();
    let root_key = signing::create(&dir.path().join("node.key")).unwrap();
    let own = format!("http://127.0.0.1:1 {}", public(&root_key));
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", own.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &block),
    ];
    let root = Node::start_in(dir.path(), &vars).await;
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(6));

    // Handed to a holder that does not answer: the release stays, also once expired, and
    // the holder's silence is reported.
    delegate(
        &root.engine.config,
        "slop",
        &[(&key_of(&next), "http://127.0.0.1:1")],
        &[],
    )
    .unwrap();
    root.poll().await;
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(6));
    let holders: Vec<crate::filters::Holder> = root.get("/filters/holders").await;
    let slop = holders.iter().find(|h| h.filter == "slop").unwrap();
    assert_eq!(slop.url, "http://127.0.0.1:1/filters/slop");
    assert!(slop.silent_since.is_some_and(|at| at <= unix_now()));
    assert_eq!(slop.last_answer, None);
    assert!(slop.inherited);
    assert!(slop.expires_at.is_some_and(|at| at <= unix_now()));

    // The new holder answers with a lower version (it never imported the record): taken.
    next.publish("slop", common::Tier::Block, 2, &[]);
    delegate(
        &root.engine.config,
        "slop",
        &[(&key_of(&next), &next.url)],
        &[],
    )
    .unwrap();
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(2));
    let holders: Vec<crate::filters::Holder> = root.get("/filters/holders").await;
    let slop = holders.iter().find(|h| h.filter == "slop").unwrap();
    assert!(!slop.inherited);
    assert!(slop.last_answer.is_some());
    assert_eq!(slop.silent_since, None);
    // From then on its versions count again: an older one is refused.
    next.publish("slop", common::Tier::Block, 1, &[]);
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(2));
}

/// The followed holder's rank and the order's length, from `GET /filters/holders`.
async fn followed_rank(node: &Node, filter: &str) -> (Option<usize>, usize) {
    let holders: Vec<crate::filters::Holder> = node.get("/filters/holders").await;
    let held = holders.iter().find(|h| h.filter == filter).unwrap();
    (held.rank, held.holders)
}

#[tokio::test]
async fn a_block_filter_follows_the_next_holder_after_the_silence_and_returns_when_the_first_answers()
 {
    let (strong, pi) = (FiltersStub::start().await, FiltersStub::start().await);
    strong.publish("slop", common::Tier::Block, 7, &[]);
    pi.publish("slop", common::Tier::Block, 3, &[]);
    let dir = tempfile::tempdir().unwrap();
    let root_key = signing::create(&dir.path().join("node.key")).unwrap();
    let own = format!("http://127.0.0.1:1 {}", public(&root_key));
    let block = strong.entry("slop", "block");
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", own.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &block),
        ("MYRIAD_HOLDER_SILENCE_SECS", "3600"),
    ];
    let root = Node::start_in(dir.path(), &vars).await;
    let config = &root.engine.config;
    let (strong_key, pi_key) = (key_of(&strong), key_of(&pi));
    let order = [
        (strong_key.as_str(), strong.url.as_str()),
        (pi_key.as_str(), pi.url.as_str()),
    ];
    delegate(config, "slop", &order, &[]).unwrap();
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(7));
    assert_eq!(followed_rank(&root, "slop").await, (Some(0), 2));
    // Two callers' tags queued for the first holder, due to be sent; one caller consented to
    // the second holder before.
    let queued = |consented: &[&str]| {
        json!({
            "tags": [{
                "id": "page:news.test/1", "filter":"slop", "direction": "belongs", "day": 1,
                "send_at": 1, "url": format!("{}/filters/slop", strong.url), "key": strong_key,
            }],
            "consented": consented,
        })
    };
    let local = json!({
        "queues": { "visitor:a": queued(&[pi.url.as_str()]), "visitor:b": queued(&[]) }
    });
    *root.engine.local.lock().unwrap() = serde_json::from_value(local).unwrap();

    // The first holder goes silent: its release stays in use, and after the silence the
    // second holder's is taken, though lower.
    strong.filters.lock().unwrap().remove("slop");
    root.poll().await;
    assert_eq!(
        followed_rank(&root, "slop").await,
        (Some(0), 2),
        "within the silence"
    );
    crate::filters::age_silence(&root.engine, 3600);
    // A restart keeps the silence counted so far: its first poll moves on.
    let restarted = Node::start_in(dir.path(), &vars).await;
    restarted.poll().await;
    assert_eq!(followed_rank(&restarted, "slop").await, (Some(1), 2));
    drop(restarted);
    root.poll().await;
    assert_eq!(followed_rank(&root, "slop").await, (Some(1), 2));
    assert_eq!(held_version(&root, "slop").await, Some(7));
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(3));
    // A restart while holder 1 is still down keeps following the second holder, and its kept
    // release stays in use.
    let restarted = Node::start_in(dir.path(), &vars).await;
    restarted.poll().await;
    assert_eq!(followed_rank(&restarted, "slop").await, (Some(1), 2));
    assert_eq!(held_version(&restarted, "slop").await, Some(3));
    drop(restarted);
    // The queued tags go to the second holder; still due only where the caller consented.
    {
        let local = root.engine.local.lock().unwrap();
        for (caller, due) in [("visitor:a", Some(1)), ("visitor:b", None)] {
            let tag = &local.queues[caller].tags[0];
            assert_eq!(
                tag.url,
                Some(format!("{}/filters/slop", pi.url)),
                "{caller}"
            );
            assert_eq!(tag.key.as_deref(), Some(pi_key.as_str()));
            assert_eq!(tag.send_at, due, "{caller}");
        }
    }
    let subscribed: serde_json::Value = root.get("/filters/subscribed").await;
    assert_eq!(
        subscribed[0]["maintainer"],
        pi.url.as_str(),
        "tags go to the second"
    );

    // An old release of the first holder, below the version taken from it before (a replay),
    // does not pull the subscriber back.
    strong.publish("slop", common::Tier::Block, 6, &[]);
    root.poll().await;
    assert_eq!(followed_rank(&root, "slop").await, (Some(1), 2), "6 < 7");
    assert_eq!(held_version(&root, "slop").await, Some(3));
    // The first answers again (a split healed): followed again at the next poll.
    strong.publish("slop", common::Tier::Block, 8, &[]);
    root.poll().await;
    assert_eq!(followed_rank(&root, "slop").await, (Some(0), 2));
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(8));
    // A replayed older release while following it is no answer: after the silence the
    // second holder is followed again, and 6 is never taken.
    strong.publish("slop", common::Tier::Block, 6, &[]);
    root.poll().await;
    crate::filters::age_silence(&root.engine, 3600);
    root.poll().await;
    assert_eq!(followed_rank(&root, "slop").await, (Some(1), 2));
    assert_eq!(held_version(&root, "slop").await, Some(8));

    // Moved to the second, which is down, with the first marked compromised: its release is
    // dropped at once.
    let moved = [(pi_key.as_str(), "http://127.0.0.1:1")];
    delegate(config, "slop", &moved, &[&strong_key]).unwrap();
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, None);
}

#[tokio::test]
async fn a_stranger_at_the_first_holders_address_does_not_hold_subscribers_back() {
    let (squatter, pi) = (FiltersStub::start().await, FiltersStub::start().await);
    squatter.publish("slop", common::Tier::Block, 7, &[]);
    pi.publish("slop", common::Tier::Block, 3, &[]);
    let dir = tempfile::tempdir().unwrap();
    let root_key = signing::create(&dir.path().join("node.key")).unwrap();
    let own = format!("http://127.0.0.1:1 {}", public(&root_key));
    let block = squatter.entry("slop", "block");
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", own.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &block),
        ("MYRIAD_HOLDER_SILENCE_SECS", "1"),
    ];
    let root = Node::start_in(dir.path(), &vars).await;
    // Holder 1's key is not the one that signs what its address serves.
    let first = public(&SigningKey::from_bytes(&[9; 32]));
    let pi_key = key_of(&pi);
    let order = [
        (first.as_str(), squatter.url.as_str()),
        (pi_key.as_str(), pi.url.as_str()),
    ];
    delegate(&root.engine.config, "slop", &order, &[]).unwrap();
    root.poll().await;
    assert_eq!(followed_rank(&root, "slop").await, (Some(0), 2));
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    root.poll().await;
    assert_eq!(followed_rank(&root, "slop").await, (Some(1), 2));
    root.poll().await;
    assert_eq!(held_version(&root, "slop").await, Some(3));
}

#[tokio::test]
async fn the_root_adopts_an_orphaned_block_filter_with_its_own_filters_service_first() {
    let (own, strong, pi) = (
        FiltersStub::start().await,
        FiltersStub::start().await,
        FiltersStub::start().await,
    );
    own.index(&[("slop", common::Tier::Block)]);
    let dir = tempfile::tempdir().unwrap();
    let root_key = signing::create(&dir.path().join("node.key")).unwrap();
    let entry = format!("http://127.0.0.1:1 {}", public(&root_key));
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", entry.as_str()),
        ("MYRIAD_HOSTED_FILTERS_URL", own.url.as_str()),
    ];
    let root = Node::start_in(dir.path(), &vars).await;
    let adopt = |filter: &str| json!({ "filter": filter });
    assert_eq!(
        root.post("/community/adopt", adopt("slop")).await.status(),
        404
    );

    let (own_key, strong_key, pi_key) = (key_of(&own), key_of(&strong), key_of(&pi));
    let order = [
        (strong_key.as_str(), strong.url.as_str()),
        (own_key.as_str(), own.url.as_str()),
        (pi_key.as_str(), pi.url.as_str()),
    ];
    let gone = public(&SigningKey::from_bytes(&[7; 32]));
    delegate(&root.engine.config, "slop", &order, &[gone.as_str()]).unwrap();
    // The hosted index is read at the first poll; before it there is nothing to put first.
    assert_eq!(
        root.post("/community/adopt", adopt("slop")).await.status(),
        409
    );
    root.poll().await;
    assert_eq!(
        root.post("/community/adopt", adopt("slop")).await.status(),
        200
    );
    let list: RevocationList = root.get("/revocations").await;
    let held = common::community::holder(&list.delegations, "slop").unwrap();
    let keys: Vec<&str> = held.holders().iter().map(|(key, _)| *key).collect();
    assert_eq!(
        keys,
        [own_key.as_str(), strong_key.as_str(), pi_key.as_str()]
    );
    assert_eq!(
        held.compromised,
        [gone],
        "the adopted order keeps the marks"
    );

    // A member asks its root's operator instead.
    let member = member(
        &root,
        &format!("{} {}", root.federation, root.engine.public_key),
        &[],
    )
    .await;
    assert_eq!(
        member
            .post("/community/adopt", adopt("slop"))
            .await
            .status(),
        409
    );
}

#[tokio::test]
async fn a_restarted_member_applies_the_kept_list_while_the_root_is_down() {
    let (root, _root_dir, entry) = root().await;
    let (configured, holder) = (FiltersStub::start().await, FiltersStub::start().await);
    configured.publish("slop", common::Tier::Block, 1, &[]);
    holder.publish("slop", common::Tier::Block, 5, &[]);
    let sibling = member(&root, &entry, &[]).await;
    let dir = tempfile::tempdir().unwrap();
    let block = configured.entry("slop", "block");
    let peers = format!("{} community", sibling.federation);
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", entry.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &block),
        ("MYRIAD_PEERS", &peers),
    ];
    let node = Node::start_in(dir.path(), &vars).await;
    join(&node.engine.config, &node_invite(&root), None)
        .await
        .unwrap();
    revoke(&root.engine.config, &sibling.engine.public_key).unwrap();
    delegate(
        &root.engine.config,
        "slop",
        &[(&key_of(&holder), &holder.url)],
        &[],
    )
    .unwrap();
    refresh(&node.engine).await;
    node.stop().await;
    root.stop().await;

    // Restarted with the root gone: the kept list applies before any fetch.
    let node = Node::start_in(dir.path(), &vars).await;
    refresh(&node.engine).await;
    let held: RevocationList = node.get("/revocations").await;
    assert!(
        held.delegations
            .iter()
            .any(|d| d.holder_key == key_of(&holder))
    );
    node.poll().await;
    assert_eq!(
        held_version(&node, "slop").await,
        Some(5),
        "from the holder"
    );
    // The sibling still shows its certificate; the kept list revokes it.
    refresh_info(&node.engine).await;
    let states: Vec<PeerState> = node.get("/peers").await;
    assert!(
        states[0]
            .info
            .as_ref()
            .is_some_and(|info| info.certificate.is_some())
    );
    assert_eq!(states[0].trust, Trust::Low, "the revoked sibling");
    assert!(own_certificate(&node.engine).is_some());

    // A kept file that is not the configured root's is ignored.
    let other = format!("http://127.0.0.1:1 {}", public(&random_key()));
    let mut config = Config::from_vars(|_| None).unwrap();
    config.data_dir = dir.path().to_owned();
    config.root = common::parse_root(Some(&other)).unwrap();
    assert!(load_held(&config).list.is_none());
}

#[tokio::test]
async fn a_user_whose_key_the_root_revoked_neither_logs_in_nor_recertifies() {
    let (root, _dir, _) = root().await;
    let secret = login_secret();
    let (key, _) = register_user(&root, "alice", &secret).await;
    let login = json!({ "user": "alice", "login": secret });
    assert_eq!(root.post("/users/login", login.clone()).await.status(), 200);
    revoke(&root.engine.config, &public(&key)).unwrap();
    let response = root.post("/users/login", login).await;
    assert_eq!(response.status(), 403);
    assert!(response.text().await.unwrap().contains("suspended"));
    let renew = json!({ "user": "alice", "login": secret, "tagger_key": public(&random_key()) });
    assert_eq!(root.post("/users/recertify", renew).await.status(), 403);
    // Another user is not touched.
    register_user(&root, "bob", &login_secret()).await;
}

/// A stand-in root at `GET`/`POST /federation/revocations` answering `answer`'s status and
/// list, and the `MYRIAD_ROOT` value naming it with `root_key`.
async fn fake_root(
    root_key: &SigningKey,
    answer: Arc<std::sync::Mutex<(u16, Option<RevocationList>)>>,
) -> String {
    let handler = move || async move {
        let (status, list) = answer.lock().unwrap().clone();
        let status = StatusCode::from_u16(status).unwrap();
        match list {
            Some(list) => (status, Json(list)).into_response(),
            None => status.into_response(),
        }
    };
    let url = serve(Router::new().route("/federation/revocations", post(handler))).await;
    format!("{url} {}", public(root_key))
}

fn signed_list(root_key: &SigningKey, version: u64, revoked: &[&str]) -> RevocationList {
    let list = RevocationList {
        issuer_key: String::new(),
        day: common::today(),
        version,
        revoked: revoked
            .iter()
            .map(|k| revocation(CertificateRole::Node, (*k).to_owned()))
            .collect(),
        delegations: Vec::new(),
        signature: String::new(),
    };
    signing::sign_revocations(root_key, list)
}

/// A node whose `MYRIAD_ROOT` is `entry`, holding a node certificate of `root_key`.
async fn certified_member(root_key: &SigningKey, entry: &str) -> Node {
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", entry)]).await;
    let today = common::today();
    let key = &node.engine.public_key;
    let certificate = signing::certify_role(root_key, CertificateRole::Node, key, today);
    let path = node.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&certificate).unwrap()).unwrap();
    node
}

/// A root of an earlier build answers the list alone: the member takes the list, and its due
/// renewal shows as failed, by the poll and by hand.
#[tokio::test]
async fn a_root_that_sends_no_certificate_leaves_the_renewal_failed() {
    let root_key = random_key();
    let answer = Arc::new(std::sync::Mutex::new((
        200,
        Some(signed_list(&root_key, 1, &[])),
    )));
    let entry = fake_root(&root_key, answer).await;
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let key = &node.engine.public_key;
    let day = common::today() - (signing::NODE_DAYS - 4);
    let due = signing::certify_role(&root_key, CertificateRole::Node, key, day);
    let path = node.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&due).unwrap()).unwrap();

    refresh(&node.engine).await;
    {
        let held = node.engine.revocations.lock().unwrap();
        assert_eq!(held.list.as_ref().map(|list| list.version), Some(1));
        assert!(held.renewal_failed.is_some());
    }
    assert_eq!(node_certificate(&node.engine), Some(due));
    let err = renew(&node.engine.config, None).await.unwrap_err();
    assert!(err.contains("no certificate"), "{err}");
}

/// A replayed renewal answer brings a root-signed certificate that is still due: the renewal
/// counts as failed on `/community/status`, and the held certificate stays.
#[tokio::test]
async fn a_replayed_renewal_that_brings_a_due_certificate_counts_as_failed() {
    let root_key = random_key();
    let answer = Arc::new(std::sync::Mutex::new(None::<common::RevocationsAnswer>));
    let replay = answer.clone();
    let handler = move || async move { Json(replay.lock().unwrap().clone()) };
    let url = serve(Router::new().route("/federation/revocations", post(handler))).await;
    let entry = format!("{url} {}", public(&root_key));
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let key = &node.engine.public_key;
    // Held: four days left. Replayed: the renewal answer of the day before, one day older.
    let day = common::today() - (signing::NODE_DAYS - 4);
    let held = signing::certify_role(&root_key, CertificateRole::Node, key, day);
    let older = signing::certify_role(&root_key, CertificateRole::Node, key, day - 1);
    let path = node.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&held).unwrap()).unwrap();
    *answer.lock().unwrap() = Some(common::RevocationsAnswer {
        list: signed_list(&root_key, 1, &[]),
        certificate: Some(older),
    });

    refresh(&node.engine).await;
    assert_eq!(node_certificate(&node.engine), Some(held));
    let status: common::community::CommunityStatus = node.get("/community/status").await;
    assert!(status.renewal_failed_last.is_some());
}

#[tokio::test]
async fn only_the_roots_revoked_answer_stops_a_member_and_older_lists_are_refused() {
    let root_key = random_key();
    let answer = Arc::new(std::sync::Mutex::new((403, None)));
    let entry = fake_root(&root_key, answer.clone()).await;
    let node = certified_member(&root_key, &entry).await;

    // 403 for any other reason (limits, `MYRIAD_ANSWER_FROM`): still a member.
    refresh(&node.engine).await;
    assert!(own_certificate(&node.engine).is_some());

    // Lists: a newer one is taken, an older or same-version one is not.
    *answer.lock().unwrap() = (200, Some(signed_list(&root_key, 100, &["a"])));
    refresh(&node.engine).await;
    *answer.lock().unwrap() = (200, Some(signed_list(&root_key, 50, &[])));
    refresh(&node.engine).await;
    *answer.lock().unwrap() = (200, Some(signed_list(&root_key, 100, &["b"])));
    refresh(&node.engine).await;
    let held = |node: &Node| {
        let held = node.engine.revocations.lock().unwrap();
        let list = held.list.as_ref().unwrap();
        (list.version, list.revoked.len(), held.keys.contains("b"))
    };
    assert_eq!(held(&node), (100, 1, false));
    *answer.lock().unwrap() = (200, Some(signed_list(&root_key, 101, &["a", "b"])));
    refresh(&node.engine).await;
    assert_eq!(held(&node), (101, 2, true));
    // After a restart nothing older than the kept list is taken either.
    let kept = load_held(&node.engine.config);
    assert_eq!(kept.list.unwrap().version, 101);

    // A bare 410 is no revocation: the path could have sent it.
    *answer.lock().unwrap() = (410, None);
    refresh(&node.engine).await;
    assert!(own_certificate(&node.engine).is_some());
}

/// How a stand-in root answers a member's poll with 410.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Gone {
    Genuine,
    Unsigned,
    OtherRoot,
    OtherMember,
    Stale,
    Replayed,
}

/// A stand-in root answering every poll with 410 as `how`, for the member whose key is in
/// `member` by the time it polls. `Replayed` answers with a genuine answer to an earlier request.
async fn gone_root(
    root_key: &SigningKey,
    member: Arc<std::sync::Mutex<String>>,
    how: Gone,
) -> String {
    let signer = if matches!(how, Gone::OtherRoot) {
        random_key()
    } else {
        root_key.clone()
    };
    let handler = move |body: Bytes| async move {
        let nonce = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["nonce"]
            .as_str()
            .unwrap()
            .to_owned();
        let member = member.lock().unwrap().clone();
        let now = unix_now();
        let answer = match how {
            Gone::Unsigned => return StatusCode::GONE.into_response(),
            Gone::OtherMember => {
                signing::sign_revoked(&signer, &public(&random_key()), &nonce, now)
            }
            Gone::Stale => signing::sign_revoked(&signer, &member, &nonce, now - 3600),
            Gone::Replayed => signing::sign_revoked(&signer, &member, "an-earlier-nonce", now),
            Gone::Genuine | Gone::OtherRoot => signing::sign_revoked(&signer, &member, &nonce, now),
        };
        (StatusCode::GONE, Json(answer)).into_response()
    };
    let url = serve(Router::new().route("/federation/revocations", post(handler))).await;
    format!("{url} {}", public(root_key))
}

#[tokio::test]
async fn only_a_410_the_root_signed_for_this_member_and_request_revokes() {
    let root_key = random_key();
    for (how, revoked) in [
        (Gone::Genuine, true),
        (Gone::Unsigned, false),
        (Gone::OtherRoot, false),
        (Gone::OtherMember, false),
        (Gone::Stale, false),
        (Gone::Replayed, false),
    ] {
        let member = Arc::new(std::sync::Mutex::new(String::new()));
        let entry = gone_root(&root_key, member.clone(), how).await;
        let node = certified_member(&root_key, &entry).await;
        *member.lock().unwrap() = node.engine.public_key.clone();
        refresh(&node.engine).await;
        assert_eq!(
            node.engine.revocations.lock().unwrap().refused,
            revoked,
            "{}",
            how as u8
        );
        assert_eq!(own_certificate(&node.engine).is_none(), revoked);
        // Only the answers the root did not sign are counted, and shown to the operator.
        let status: common::community::CommunityStatus = node.get("/community/status").await;
        assert_eq!(status.unverified_revocation_answers, u64::from(!revoked));
        assert_eq!(status.unverified_revocation_last.is_some(), !revoked);
    }
}

#[tokio::test]
async fn the_root_counts_signed_410s_to_revoked_members_only() {
    let (root, _dir, entry) = root().await;
    let active = member(&root, &entry, &[]).await;
    let revoked = member(&root, &entry, &[]).await;
    revoke(&root.engine.config, &revoked.engine.public_key).unwrap();

    refresh(&active.engine).await;
    renew(&active.engine.config, None).await.unwrap();
    let status: common::community::CommunityStatus = root.get("/community/status").await;
    assert!(status.revoked_still_polling.is_empty());

    refresh(&revoked.engine).await;
    renew(&revoked.engine.config, None).await.unwrap_err();
    renew(&revoked.engine.config, None).await.unwrap_err();
    let status: common::community::CommunityStatus = root.get("/community/status").await;
    assert_eq!(status.revoked_still_polling.len(), 1);
    let shown = &status.revoked_still_polling[0];
    assert_eq!(shown.fingerprint, revoked.engine.public_key[..8]);
    assert_eq!(shown.count, 3);
    assert!(shown.last > 0);
}

#[test]
fn the_renewal_day_of_a_certificate_that_never_expires_does_not_overflow() {
    assert_eq!(
        super::member::renewal_due_day(u32::MAX),
        u32::MAX - super::member::RENEW_DAYS
    );
    assert_eq!(super::member::renewal_due_day(0), 0);
}

#[tokio::test]
async fn status_shows_the_members_certificate_days_and_a_failed_renewal() {
    let (root, _dir, entry) = root().await;
    let status: common::community::CommunityStatus = root.get("/community/status").await;
    assert_eq!(status.certificate_expires, None);
    assert_eq!(status.renewal_due, None);
    assert_eq!(status.renewal_failed_last, None);

    let node = member(&root, &entry, &[]).await;
    let certificate = node_certificate(&node.engine).unwrap();
    let status: common::community::CommunityStatus = node.get("/community/status").await;
    assert_eq!(status.certificate_expires, Some(certificate.expires));
    // Renewed from the first day fewer than a week remain.
    assert_eq!(status.renewal_due, Some(certificate.expires - 6));
    assert_eq!(status.renewal_failed_last, None);

    // Due, but the root is revoking this member: the attempt fails and is shown.
    aged_certificate(&root, &node, signing::NODE_DAYS - 4);
    revoke(&root.engine.config, &node.engine.public_key).unwrap();
    refresh(&node.engine).await;
    let status: common::community::CommunityStatus = node.get("/community/status").await;
    assert!(status.renewal_failed_last.is_some());
}

#[test]
fn revoked_poll_counts_hold_at_the_cap() {
    let mut held = Held::default();
    for n in 0..common::community::MAX_STILL_POLLING + 10 {
        held.note_revoked_poll(&format!("key{n:04}-padding"), 1000);
    }
    held.note_revoked_poll("key0000-padding", 1005);
    assert_eq!(
        held.still_polling.len(),
        common::community::MAX_STILL_POLLING
    );
    assert_eq!(held.still_polling[0], ("key0000-padding".into(), 2, 1005));
}

#[test]
fn unverified_answers_are_warned_about_once_an_hour_with_the_count_since() {
    let mut held = Held::default();
    assert_eq!(held.note_unverified(1000), Some(1));
    assert_eq!(held.note_unverified(1060), None);
    assert_eq!(held.note_unverified(4599), None);
    assert_eq!(held.note_unverified(4600), Some(3));
    assert_eq!(held.note_unverified(4601), None);
    assert_eq!((held.unverified, held.unverified_last), (5, Some(4601)));
}

/// A node joined with `address` (none: without one).
async fn joined(root: &Node, entry: &str, vars: &[(&str, &str)], address: Option<&str>) -> Node {
    let mut all = vec![NO_INDEX, ("MYRIAD_ROOT", entry)];
    all.extend_from_slice(vars);
    let node = Node::start(&all).await;
    let code = issuer::grouped(&node_invite(root));
    join(&node.engine.config, &code, address).await.unwrap();
    node
}

/// `POST /federation/certificates` with the raw `address`, signed by `signer`.
async fn request_with_address(root: &Node, signer: &SigningKey, code: &str, address: &str) -> u16 {
    let body = serde_json::to_vec(&CertificateRequest {
        node_key: public(signer),
        code: code.into(),
        address: Some(address.into()),
        stamp: Stamp {
            sent_at: unix_now(),
            nonce: signing::nonce(),
            to: None,
        },
    })
    .unwrap();
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/certificates", root.federation))
        .header("content-type", "application/json")
        .body(body.clone());
    for (name, value) in keys::sign(signer, &body) {
        request = request.header(name, value);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn join_certifies_the_address_in_canonical_form_and_the_root_refuses_a_malformed_one() {
    let (root, _dir, entry) = root().await;
    let node = joined(&root, &entry, &[], Some("B.Example:29174")).await;
    let certificate = node_certificate(&node.engine).unwrap();
    assert_eq!(certificate.address.as_deref(), Some("b.example:29174"));
    assert!(signing::verify_role(&certificate, CertificateRole::Node));
    let status: common::community::CommunityStatus = node.get("/community/status").await;
    assert_eq!(
        status.certificate_address.as_deref(),
        Some("b.example:29174")
    );

    // The member refuses a form that is not host:port before asking.
    let fresh = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let err = join(&fresh.engine.config, "CODE", Some("http://b:29174"))
        .await
        .unwrap_err();
    assert!(err.contains("--address"), "{err}");

    // The root refuses one too, with the code left unused.
    let signer = random_key();
    let code = node_invite(&root);
    for bad in ["b.example", "http://b.example:29174", "b.example:29174/x"] {
        assert_eq!(request_with_address(&root, &signer, &code, bad).await, 400);
    }
    assert_eq!(
        request_with_address(&root, &signer, &code, "b.example:29174").await,
        200
    );
}

#[tokio::test]
async fn a_renewal_keeps_the_address_and_a_move_names_a_new_one() {
    let (root, _dir, entry) = root().await;
    let node = joined(&root, &entry, &[], Some("b.example:29174")).await;
    let address = |node: &Node| node_certificate(&node.engine).unwrap().address;

    // By hand without an address: kept.
    let kept = renew(&node.engine.config, None).await.unwrap();
    assert_eq!(kept.address.as_deref(), Some("b.example:29174"));
    // By the poll when due: kept (a certificate near expiry that carries the address).
    let day = common::today() - (signing::NODE_DAYS - 4);
    let due = signing::certify_node(
        &root.engine.key,
        &node.engine.public_key,
        day,
        Some("b.example:29174".into()),
    );
    let path = node.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&due).unwrap()).unwrap();
    refresh(&node.engine).await;
    let renewed = node_certificate(&node.engine).unwrap();
    assert!(renewed.expires > due.expires);
    assert_eq!(renewed.address.as_deref(), Some("b.example:29174"));
    assert_eq!(node.engine.revocations.lock().unwrap().renewal_failed, None);

    // A move: a new address, shown on the status; a malformed one is refused locally.
    let moved = renew(&node.engine.config, Some("C.Example:7014"))
        .await
        .unwrap();
    assert_eq!(moved.address.as_deref(), Some("c.example:7014"));
    assert_eq!(address(&node).as_deref(), Some("c.example:7014"));
    let status: common::community::CommunityStatus = node.get("/community/status").await;
    assert_eq!(
        status.certificate_address.as_deref(),
        Some("c.example:7014")
    );
    assert!(renew(&node.engine.config, Some("c.example")).await.is_err());
}

/// A root whose renewal answer drops or changes the address must not be taken at the poll:
/// the member would turn low at every sibling with no message.
#[tokio::test]
async fn a_renewal_answer_without_the_held_address_is_not_kept() {
    let root_key = random_key();
    let answer = Arc::new(std::sync::Mutex::new(None::<common::RevocationsAnswer>));
    let served = answer.clone();
    let handler = move || async move { Json(served.lock().unwrap().clone()) };
    let url = serve(Router::new().route("/federation/revocations", post(handler))).await;
    let entry = format!("{url} {}", public(&root_key));
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ROOT", &entry)]).await;
    let key = &node.engine.public_key;
    let day = common::today() - (signing::NODE_DAYS - 4);
    let held = signing::certify_node(&root_key, key, day, Some("b.example:29174".into()));
    let path = node.engine.config.data_dir.join(NODE_CERTIFICATE);
    common::store::write(&path, &serde_json::to_vec(&held).unwrap()).unwrap();

    for address in [None, Some("other.example:29174".to_owned())] {
        let fresh = signing::certify_node(&root_key, key, common::today(), address);
        *answer.lock().unwrap() = Some(common::RevocationsAnswer {
            list: signed_list(&root_key, 1, &[]),
            certificate: Some(fresh),
        });
        refresh(&node.engine).await;
        assert_eq!(node_certificate(&node.engine), Some(held.clone()));
        let status: common::community::CommunityStatus = node.get("/community/status").await;
        assert!(status.renewal_failed_last.is_some());
    }
    // The same address is kept.
    let fresh = signing::certify_node(&root_key, key, common::today(), held.address.clone());
    *answer.lock().unwrap() = Some(common::RevocationsAnswer {
        list: signed_list(&root_key, 2, &[]),
        certificate: Some(fresh.clone()),
    });
    refresh(&node.engine).await;
    assert_eq!(node_certificate(&node.engine), Some(fresh));
}

/// Passes every request to `target` with its headers and returns the answer unchanged: a machine
/// at a configured address in front of a real member.
async fn relay_to(target: String) -> String {
    let client = reqwest::Client::new();
    let handler = move |headers: axum::http::HeaderMap, uri: axum::http::Uri, body: Bytes| {
        let (client, target) = (client.clone(), target.clone());
        async move {
            let mut request = client.post(format!("{target}{}", uri.path())).body(body);
            for (name, value) in &headers {
                if !matches!(name.as_str(), "host" | "content-length") {
                    request = request.header(name.as_str(), value.as_bytes());
                }
            }
            let response = request.send().await.unwrap();
            let mut out = axum::http::Response::builder().status(response.status().as_u16());
            for (name, value) in response.headers() {
                if !matches!(name.as_str(), "content-length" | "transfer-encoding") {
                    out = out.header(name.as_str(), value.as_bytes());
                }
            }
            let bytes = response.bytes().await.unwrap();
            out.body(axum::body::Body::from(bytes)).unwrap()
        }
    };
    serve(Router::new().fallback(handler)).await
}

/// A relay in front of a real member passes the info answer, certificate and signature included,
/// but it is not the certified address: the peer at the relay stays low and is not asked, the
/// one at the member's own address is high.
#[tokio::test]
async fn a_relay_in_front_of_a_member_is_not_trusted_as_that_member() {
    let (root, _dir, entry) = root().await;
    let b = member(&root, &entry, &[]).await;
    let relay = relay_to(b.federation.clone()).await;
    let peers = format!("{relay} community, {} community", b.federation);
    let own_index = IndexStub::start(Vec::new()).await;
    let vars = [
        ("MYRIAD_INDEX_URL", own_index.url.as_str()),
        ("MYRIAD_PEERS", &peers),
    ];
    let a = member(&root, &entry, &vars).await;
    refresh_info(&a.engine).await;
    let states: Vec<PeerState> = a.get("/peers").await;
    // The relay did pass B's certificate on, at an address that is not B's (same host, other port).
    let shown = states[0]
        .info
        .as_ref()
        .and_then(|info| info.certificate.as_ref());
    assert_eq!(
        shown.map(|c| c.tagger_key.as_str()),
        Some(b.engine.public_key.as_str())
    );
    assert_eq!(states[0].trust, Trust::Low);
    assert_eq!(states[1].trust, Trust::High);
    let response = a.search("q=x").await;
    assert_eq!(response.peers[0].outcome, PeerOutcome::NotAsked);
}

#[tokio::test]
async fn a_sibling_without_an_address_or_at_another_one_stays_low() {
    let (root, _dir, entry) = root().await;
    for address in [None, Some("127.0.0.1:1"), Some("localhost:29174")] {
        let b = joined(&root, &entry, &[], address).await;
        let peers = format!("{} community", b.federation);
        let a = member(&root, &entry, &[("MYRIAD_PEERS", &peers)]).await;
        refresh_info(&a.engine).await;
        let states: Vec<PeerState> = a.get("/peers").await;
        assert_eq!(states[0].trust, Trust::Low, "{address:?}");
        assert!(states[0].info.is_some());
    }
    // The spelling of the host does not matter for a name in other case.
    let b = member(&root, &entry, &[]).await;
    let upper = b.federation.replace("127.0.0.1", "LOCALHOST");
    let peers = format!("{upper} community");
    let a = member(&root, &entry, &[("MYRIAD_PEERS", &peers)]).await;
    refresh_info(&a.engine).await;
    let states: Vec<PeerState> = a.get("/peers").await;
    // b certified 127.0.0.1:port, a dials localhost:port: another string, low.
    assert_eq!(states[0].trust, Trust::Low);
}
