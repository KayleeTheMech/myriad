use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};

use common::TagDirection;

use super::account::free_invite;
use super::checks::{MAX_STORED_KEY_BYTES, MAX_USER_CHARS, logged_in, login_mac};
use super::*;
use crate::datadir;
use crate::issuer::{self, Invite};
use crate::local::Submitted;
use crate::testutil::*;

const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");
const STORAGE_ON: (&str, &str) = ("MYRIAD_KEY_STORAGE", "true");
const STORED: &str = "v2.aXYxMjM0NTY3ODkw.Y2lwaGVydGV4dA";

/// The stored `users.json` document as text.
fn users_text(dir: &std::path::Path) -> String {
    let bytes = common::store::read(&dir.join("users.json"))
        .unwrap()
        .unwrap();
    String::from_utf8(bytes).unwrap()
}

fn public(key: &SigningKey) -> String {
    signing::encode_key(&key.verifying_key())
}

fn new_key() -> String {
    public(&random_key())
}

fn invite(node: &Node) -> String {
    issuer::invite(&node.engine.config.data_dir).unwrap()
}

fn users_file(node: &Node) -> Users {
    datadir::load(&node.engine.config.data_dir, "users").unwrap()
}

fn invite_unused(node: &Node, code: &str) -> bool {
    let invites: Invites = datadir::load(&node.engine.config.data_dir, "invites").unwrap();
    invites[code].tagger_key.is_none()
}

/// Status and JSON answer (`null` when the answer is not JSON) of a `POST` to the user API.
async fn post(node: &Node, path: &str, body: Value) -> (u16, Value) {
    let response = node.post(path, body).await;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn registration(user: &str, login: &str, code: &str, tagger_key: &str) -> Value {
    json!({ "user": user, "login": login, "code": code, "tagger_key": tagger_key })
}

fn recertification(login: &str, tagger_key: &str, stored_key: Option<&str>) -> Value {
    json!({ "user": "alice", "login": login, "tagger_key": tagger_key, "stored_key": stored_key })
}

async fn login(node: &Node, user: &str, login: &str) -> (u16, Value) {
    let body = json!({ "user": user, "login": login });
    post(node, "/users/login", body).await
}

/// `POST /users/storage` for alice, naming her active key: its status.
async fn store(node: &Node, login: &str, stored_key: Value) -> u16 {
    let tagger_key = users_file(node)["alice"].certificate.tagger_key.clone();
    let body = json!({
        "user": "alice", "login": login, "stored_key": stored_key, "tagger_key": tagger_key,
    });
    post(node, "/users/storage", body).await.0
}

/// `POST /users/password` for `user`; `stored_key` is left out when `None`, and comes with
/// the user's active key.
async fn change_password(
    node: &Node,
    user: &str,
    login: &str,
    new_login: &str,
    stored_key: Option<&str>,
) -> (u16, Value) {
    let mut body = json!({ "user": user, "login": login, "new_login": new_login });
    if let Some(stored_key) = stored_key {
        body["stored_key"] = json!(stored_key);
        let users = users_file(node);
        body["tagger_key"] = json!(users[user].certificate.tagger_key);
    }
    post(node, "/users/password", body).await
}

fn certificate(answer: &Value) -> Certificate {
    serde_json::from_value(answer["certificate"].clone()).unwrap()
}

/// The storage pepper of `name` as the browser will see it, computed here independently.
fn pepper(node: &Node, name: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(&node.engine.pepper_key).unwrap();
    mac.update(name.as_bytes());
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

/// Moves `user`'s last recertification to yesterday, so a test may recertify again.
fn recertified_yesterday(node: &Node, user: &str) {
    let dir = &node.engine.config.data_dir;
    datadir::update(dir, "users", |users: &mut Users| {
        users.get_mut(user)?.recertified = Some(common::today() - 1);
        Some(())
    })
    .unwrap()
    .unwrap();
}

/// A `POST /users/login` for `user` with a wrong secret, sent as from `forwarded_for`.
async fn login_from(node: &Node, user: &str, forwarded_for: &str) -> u16 {
    reqwest::Client::new()
        .post(format!("{}/users/login", node.user))
        .header("x-forwarded-for", forwarded_for)
        .json(&json!({ "user": user, "login": login_secret() }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn a_printed_invite_registers_grouped_or_not_in_any_case() {
    let node = Node::start(&[NO_INDEX]).await;
    let dir = &node.engine.config.data_dir;
    let codes = issuer::invites(dir, 3, CertificateRole::Tagger).unwrap();
    let secret = login_secret();
    let typed = [
        issuer::grouped(&codes[0]),
        format!(
            " {} ",
            issuer::grouped(&codes[1]).to_lowercase().replace('-', " ")
        ),
        // Crockford's misreadings: O for 0 and L for 1.
        codes[2].replace('0', "O").replace('1', "l"),
    ];
    for (n, code) in typed.iter().enumerate() {
        let body = registration(&format!("u{n}"), &secret, code, &new_key());
        assert_eq!(post(&node, "/users/register", body).await.0, 200, "{code}");
        assert!(!invite_unused(&node, &codes[n]), "{code}");
    }
    // A code minted before printable invites, base64url, still counts as stored.
    let old = signing::nonce();
    let dir = &node.engine.config.data_dir;
    datadir::update(dir, "invites", |invites: &mut Invites| {
        invites.insert(old.clone(), Invite::default());
        Some(())
    })
    .unwrap();
    let body = registration("old", &secret, &old, &new_key());
    assert_eq!(post(&node, "/users/register", body).await.0, 200);
    assert!(!invite_unused(&node, &old));
}

#[tokio::test]
async fn register_certifies_the_browser_key_once_per_invite_and_user_name() {
    let node = Node::start(&[NO_INDEX]).await;
    let (code, spare) = (invite(&node), invite(&node));
    let secret = login_secret();
    let body = |user: &str, code: &str, key: &str| registration(user, &secret, code, key);
    let key = new_key();
    let (status, answer) = post(&node, "/users/register", body(" alice ", &code, &key)).await;
    assert_eq!(status, 200);
    assert_eq!(answer.as_object().unwrap().len(), 2, "{answer}");
    let issued = certificate(&answer);
    assert_eq!(issued.tagger_key, key);
    assert_eq!(issued.issuer_key, node.engine.public_key);
    assert_eq!(issued.day, common::today());
    assert!(signing::verify_certificate(&issued));

    let register = async |body: Value| post(&node, "/users/register", body).await.0;
    assert_eq!(register(body("bob", &code, &new_key())).await, 403, "used");
    // Without a valid invite a taken name is not revealed.
    assert_eq!(register(body("alice", "nope", &new_key())).await, 403);
    // With one, a taken name or a certified key conflicts and leaves the invite unused.
    assert_eq!(register(body("alice", &spare, &new_key())).await, 409);
    assert_eq!(register(body("Alice", &spare, &key)).await, 409);
    assert!(invite_unused(&node, &spare));
    assert_eq!(register(body("Alice", &spare, &new_key())).await, 200);
    let users = users_file(&node);
    assert_eq!(users.keys().collect::<Vec<_>>(), ["Alice", "alice"]);
    assert_eq!(users["alice"].certificate, issued);

    let fresh = invite(&node);
    let good = || body("carol", &fresh, &new_key());
    for (field, value) in [
        ("user", json!("")),
        ("user", json!("   ")),
        ("user", json!("a".repeat(MAX_USER_CHARS + 1))),
        ("user", json!("a\u{0}b")),
        ("user", json!("a\nb")),
        ("login", json!("short")),
        ("login", json!(signing::nonce())),
        ("login", json!(format!("{secret}="))),
        ("tagger_key", json!("not a key")),
        ("code", json!(7)),
    ] {
        let mut bad = good();
        bad[field] = value.clone();
        assert_eq!(register(bad).await, 400, "{field} {value}");
    }
    let mut missing = good();
    missing.as_object_mut().unwrap().remove("tagger_key");
    assert_eq!(register(missing).await, 400);
    let not_json = reqwest::Client::new()
        .post(format!("{}/users/register", node.user))
        .body("user=carol")
        .send()
        .await
        .unwrap();
    assert_eq!(not_json.status(), 400);
    assert!(invite_unused(&node, &fresh));
    let longest = "é".repeat(MAX_USER_CHARS);
    assert_eq!(register(body(&longest, &fresh, &new_key())).await, 200);
}

#[tokio::test]
async fn the_issuer_never_certifies_its_own_node_key() {
    let node = Node::start(&[NO_INDEX]).await;
    let code = invite(&node);
    let secret = login_secret();
    let own = node.engine.public_key.clone();
    let body = json!({ "user": "op", "login": secret, "code": code, "tagger_key": own });
    assert_eq!(post(&node, "/users/register", body).await.0, 409);
    assert!(invite_unused(&node, &code));
    assert!(users_file(&node).is_empty());

    register_user(&node, "op", &secret).await;
    let body = json!({ "user": "op", "login": secret, "tagger_key": own });
    assert_eq!(post(&node, "/users/recertify", body).await.0, 409);
    assert!(users_file(&node)["op"].revoked.is_empty());
}

#[tokio::test]
async fn login_answers_the_certificate_and_the_stored_key_only_with_both_switches_on() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX, STORAGE_ON]).await;
    let info: Value = node.get("/users").await;
    assert_eq!(
        info,
        json!({ "issuer_key": node.engine.public_key, "key_storage": true })
    );
    let (keeper, decliner) = (login_secret(), login_secret());
    let body = json!({
        "user": "keeper", "login": keeper, "code": invite(&node),
        "tagger_key": new_key(), "stored_key": STORED,
    });
    let (status, registered) = post(&node, "/users/register", body).await;
    assert_eq!(status, 200);
    let (_, declined) = register_user(&node, "decliner", &decliner).await;

    let (status, answer) = login(&node, "keeper", &keeper).await;
    assert_eq!(status, 200);
    let keeper_pepper = pepper(&node, "keeper");
    assert_eq!(
        answer,
        json!({
            "certificate": registered["certificate"], "stored_key": STORED,
            "storage_pepper": keeper_pepper,
        })
    );
    let (_, answer) = login(&node, "decliner", &decliner).await;
    let expected = json!({ "certificate": declined, "storage_pepper": pepper(&node, "decliner") });
    assert_eq!(answer, expected);
    node.stop().await;

    // The operator switches storage off: the key is kept but no longer handed out.
    let node = Node::start_in(dir.path(), &[NO_INDEX]).await;
    let info: Value = node.get("/users").await;
    assert_eq!(info["key_storage"], false);
    let (status, answer) = login(&node, "keeper", &keeper).await;
    assert_eq!(status, 200);
    let expected =
        json!({ "certificate": registered["certificate"], "storage_pepper": keeper_pepper });
    assert_eq!(answer, expected);
    assert_eq!(
        users_file(&node)["keeper"].stored_key.as_deref(),
        Some(STORED)
    );
}

#[tokio::test]
async fn a_second_login_returns_the_same_key_and_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX, STORAGE_ON]).await;
    let secret = login_secret();
    let body = json!({
        "user": "alice", "login": secret, "code": invite(&node),
        "tagger_key": new_key(), "stored_key": STORED,
    });
    let (_, registered) = post(&node, "/users/register", body).await;
    let first = login(&node, "alice", &secret).await;
    let second = login(&node, "alice", &secret).await;
    assert_eq!(first.0, 200);
    assert_eq!(first, second);
    assert_eq!(first.1["certificate"], registered["certificate"]);
    assert_eq!(first.1["stored_key"], STORED);
    node.stop().await;
    // `login.secret` is kept, so the login outlives a restart.
    let node = Node::start_in(dir.path(), &[NO_INDEX, STORAGE_ON]).await;
    assert_eq!(login(&node, "alice", &secret).await, first);
}

#[tokio::test]
async fn a_wrong_login_secret_and_an_unknown_user_get_the_same_refusal() {
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    let secret = login_secret();
    register_user(&node, "alice", &secret).await;
    let refusal = |user: &str, login: &str| {
        let (user, login) = (user.to_owned(), login.to_owned());
        let node = &node;
        async move {
            let response = node
                .post("/users/login", json!({ "user": user, "login": login }))
                .await;
            (response.status().as_u16(), response.text().await.unwrap())
        }
    };
    let wrong = refusal("alice", &login_secret()).await;
    let unknown = refusal("mallory", &secret).await;
    assert_eq!(wrong.0, 403);
    assert_eq!(wrong, unknown);
    let other_case = refusal("Alice", &secret).await;
    assert_eq!(other_case, wrong, "names are case-sensitive");
    assert_eq!(login(&node, " alice ", &secret).await.0, 200);
    assert_eq!(login(&node, "alice", "short").await.0, 400);
    for (path, extra) in [
        (
            "/users/storage",
            json!({ "stored_key": STORED, "tagger_key": new_key() }),
        ),
        ("/users/recertify", json!({ "tagger_key": new_key() })),
    ] {
        for (user, login) in [("alice", login_secret()), ("mallory", secret.clone())] {
            let mut body = json!({ "user": user, "login": login });
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert_eq!(post(&node, path, body).await.0, 403, "{path} {user}");
        }
    }
    assert!(users_file(&node)["alice"].stored_key.is_none());
}

#[tokio::test]
async fn the_user_store_holds_no_login_secret() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX]).await;
    let secret = login_secret();
    register_user(&node, "alice", &secret).await;
    let text = users_text(dir.path());
    assert!(!text.contains(&secret), "{text}");
    let server = signing::load_or_create(&dir.path().join("login.secret")).unwrap();
    let mut label = Hmac::<Sha256>::new_from_slice(&server.to_bytes()).unwrap();
    label.update(b"myriad login mac v1");
    let login_key = label.finalize().into_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(&login_key).unwrap();
    mac.update(&URL_SAFE_NO_PAD.decode(&secret).unwrap());
    let expected = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    assert_eq!(users_file(&node)["alice"].login, expected);
}

#[tokio::test]
async fn no_chosen_login_is_stored_as_a_users_storage_pepper() {
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    // A 32-byte secret spelling the 21-byte domain prefix and an 11-byte name: under one key for
    // both, its stored MAC would be the pepper of "alexandrine".
    let crafted = URL_SAFE_NO_PAD.encode(b"myriad stored key v1\nalexandrine");
    register_user(&node, "alexandrine", &login_secret()).await;
    register_user(&node, "mallory", &crafted).await;
    let stored = &users_file(&node)["mallory"].login;
    assert_ne!(*stored, pepper(&node, "alexandrine"));
    assert_ne!(node.engine.login_key, node.engine.pepper_key);
}

#[tokio::test]
async fn stored_key_is_refused_when_the_operator_switch_is_off() {
    let node = Node::start(&[NO_INDEX]).await;
    let info: Value = node.get("/users").await;
    assert_eq!(info["key_storage"], false);
    let secret = login_secret();
    let code = invite(&node);
    let body = json!({
        "user": "alice", "login": secret, "code": code,
        "tagger_key": new_key(), "stored_key": STORED,
    });
    assert_eq!(post(&node, "/users/register", body).await.0, 400);
    assert!(invite_unused(&node, &code));
    assert!(users_file(&node).is_empty());

    register_user(&node, "alice", &secret).await;
    assert_eq!(store(&node, &secret, json!(STORED)).await, 400);
    let deleted = store(&node, &secret, Value::Null).await;
    assert_eq!(deleted, 204, "deleting is always allowed");
    assert!(users_file(&node)["alice"].stored_key.is_none());

    // Where storage is offered, a stored key is at most 1024 bytes in format v2.
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    register_user(&node, "alice", &secret).await;
    let v2 = |bytes: usize| format!("v2.{}", "a".repeat(bytes - 3));
    for (stored_key, status) in [
        (String::new(), 400),
        (v2(MAX_STORED_KEY_BYTES + 1), 400),
        (v2(MAX_STORED_KEY_BYTES), 204),
    ] {
        let got = store(&node, &secret, json!(stored_key)).await;
        assert_eq!(got, status, "{} bytes", stored_key.len());
    }
}

#[tokio::test]
async fn switching_storage_off_deletes_the_stored_key() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX, STORAGE_ON]).await;
    let secret = login_secret();
    let body = json!({
        "user": "alice", "login": secret, "code": invite(&node),
        "tagger_key": new_key(), "stored_key": STORED,
    });
    assert_eq!(post(&node, "/users/register", body).await.0, 200);

    assert_eq!(store(&node, &secret, Value::Null).await, 204);
    let (_, answer) = login(&node, "alice", &secret).await;
    assert!(answer.get("stored_key").is_none(), "{answer}");
    let text = users_text(dir.path());
    assert!(!text.contains(STORED), "{text}");

    assert_eq!(store(&node, &secret, json!("v2.on.again")).await, 204);
    let (_, answer) = login(&node, "alice", &secret).await;
    assert_eq!(answer["stored_key"], "v2.on.again");
}

#[tokio::test]
async fn recertification_revokes_the_previous_certificate() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[
        NO_INDEX,
        STORAGE_ON,
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
    ])
    .await;
    let secret = login_secret();
    let first_key = random_key();
    let body = json!({
        "user": "alice", "login": secret, "code": invite(&node),
        "tagger_key": public(&first_key), "stored_key": STORED,
    });
    let (_, registered) = post(&node, "/users/register", body).await;
    let first = certificate(&registered);

    let second_key = random_key();
    let wrong = recertification(&login_secret(), &public(&second_key), None);
    assert_eq!(post(&node, "/users/recertify", wrong).await.0, 403);
    let same = recertification(&secret, &public(&first_key), None);
    assert_eq!(post(&node, "/users/recertify", same).await.0, 409);
    let renew = recertification(&secret, &public(&second_key), Some("v2.second"));
    let (status, renewed) = post(&node, "/users/recertify", renew).await;
    assert_eq!(status, 200);
    let second = certificate(&renewed);
    assert_eq!(second.tagger_key, public(&second_key));
    assert_eq!(second.issuer_key, node.engine.public_key);
    assert!(signing::verify_certificate(&second));
    let (_, answer) = login(&node, "alice", &secret).await;
    let expected = json!({
        "certificate": second, "stored_key": "v2.second", "storage_pepper": pepper(&node, "alice"),
    });
    assert_eq!(answer, expected);
    assert_eq!(users_file(&node)["alice"].revoked, [public(&first_key)]);

    // A revoked key is never certified again.
    let code = invite(&node);
    let body = json!({
        "user": "eve", "login": login_secret(), "code": code, "tagger_key": public(&first_key),
    });
    assert_eq!(post(&node, "/users/register", body).await.0, 409);
    assert!(invite_unused(&node, &code));

    // The forwarding node refuses tags under the previous certificate.
    let body = json!({
        "url": "http://news.test/1", "filter":"slop", "action": "belongs", "user": "alice",
    });
    assert_eq!(node.post("/tags", body).await.status(), 200);
    let day = common::today();
    let submit = async |key: &SigningKey, certificate: &Certificate| {
        let tag = browser_signed(key, "page:news.test/1", "slop", TagDirection::Belongs, day);
        let body = json!({
            "maintainer": host.url, "user": "alice", "certificate": certificate,
            "signed": [tag],
        });
        node.post("/tags/submit", body).await
    };
    assert_eq!(submit(&first_key, &first).await.status(), 403);
    assert!(host.tags.lock().unwrap().is_empty());
    let response = submit(&second_key, &second).await;
    assert_eq!(response.json::<Submitted>().await.unwrap().accepted, 1);

    // A new certificate without a stored key drops the stored one, which held the old key.
    recertified_yesterday(&node, "alice");
    let third = recertification(&secret, &new_key(), None);
    assert_eq!(post(&node, "/users/recertify", third).await.0, 200);
    let user = &users_file(&node)["alice"];
    assert!(user.stored_key.is_none());
    assert_eq!(user.revoked, [public(&first_key), public(&second_key)]);
}

#[tokio::test]
async fn only_stored_keys_in_format_v2_are_taken() {
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    let secret = login_secret();
    let code = invite(&node);
    for old in ["v1.aXYxMjM0NTY3ODkw.Y2lwaGVydGV4dA", "v2", "V2.abc", "x"] {
        let mut body = registration("alice", &secret, &code, &new_key());
        body["stored_key"] = json!(old);
        let response = node.post("/users/register", body).await;
        assert_eq!(response.status(), 400, "{old}");
        assert!(response.text().await.unwrap().contains("v2"));
    }
    assert!(invite_unused(&node, &code));
    assert!(users_file(&node).is_empty());

    register_user(&node, "alice", &secret).await;
    assert_eq!(store(&node, &secret, json!("v1.old")).await, 400);
    let old = recertification(&secret, &new_key(), Some("v1.old"));
    assert_eq!(post(&node, "/users/recertify", old).await.0, 400);
    let user = &users_file(&node)["alice"];
    assert!(user.stored_key.is_none() && user.revoked.is_empty());
    assert_eq!(store(&node, &secret, json!("v2.new")).await, 204);
    let new = recertification(&secret, &new_key(), Some("v2.newer"));
    assert_eq!(post(&node, "/users/recertify", new).await.0, 200);
    let (_, answer) = login(&node, "alice", &secret).await;
    assert_eq!(answer["stored_key"], "v2.newer");
}

#[tokio::test]
async fn a_password_change_replaces_the_login_and_keeps_the_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX, STORAGE_ON]).await;
    let old = login_secret();
    let body = json!({
        "user": "alice", "login": old, "code": invite(&node),
        "tagger_key": new_key(), "stored_key": STORED,
    });
    let (_, registered) = post(&node, "/users/register", body).await;
    let issued = certificate(&registered);

    let new = login_secret();
    let (status, answer) = change_password(&node, "alice", &old, &new, Some("v2.re")).await;
    assert_eq!(status, 200);
    assert_eq!(answer, json!({ "storage_pepper": pepper(&node, "alice") }));
    assert_eq!(login(&node, "alice", &old).await.0, 403);
    let (status, answer) = login(&node, "alice", &new).await;
    assert_eq!(status, 200);
    assert_eq!(certificate(&answer), issued);
    assert_eq!(answer["stored_key"], "v2.re");
    let user = &users_file(&node)["alice"];
    assert!(user.revoked.is_empty() && user.recertified.is_none());
    let active = active_user(&node.engine, &issued).unwrap();
    assert_eq!(active.as_deref(), Some("alice"));
    let text = users_text(dir.path());
    assert!(!text.contains(&old) && !text.contains(&new), "{text}");

    // Without a re-encrypted copy the old one goes, as the new password cannot open it.
    let newer = login_secret();
    let (status, _) = change_password(&node, "alice", &new, &newer, None).await;
    assert_eq!(status, 200);
    let (status, answer) = login(&node, "alice", &newer).await;
    assert_eq!(status, 200);
    assert!(answer.get("stored_key").is_none(), "{answer}");
    assert_eq!(certificate(&answer), issued);
    let text = users_text(dir.path());
    assert!(!text.contains("v2.re") && !text.contains(&newer), "{text}");
}

#[tokio::test]
async fn a_refused_password_change_changes_nothing() {
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    let (alice, bob) = (login_secret(), login_secret());
    let body = json!({
        "user": "alice", "login": alice, "code": invite(&node),
        "tagger_key": new_key(), "stored_key": STORED,
    });
    assert_eq!(post(&node, "/users/register", body).await.0, 200);
    register_user(&node, "bob", &bob).await;
    let before = users_file(&node);

    // A wrong current login and an unknown user get the login route's refusal.
    let refusal = async |path: &str, body: Value| {
        let response = node.post(path, body).await;
        (response.status().as_u16(), response.text().await.unwrap())
    };
    let wrong = json!({ "user": "alice", "login": login_secret() });
    let expected = refusal("/users/login", wrong.clone()).await;
    assert_eq!(expected.0, 403);
    let mut change = wrong;
    change["new_login"] = json!(login_secret());
    assert_eq!(refusal("/users/password", change).await, expected);
    let unknown = json!({ "user": "mallory", "login": alice, "new_login": login_secret() });
    assert_eq!(refusal("/users/password", unknown).await, expected);
    let same = change_password(&node, "alice", &alice, &alice, None).await;
    assert_eq!(same.0, 400);

    let good = || json!({ "user": "bob", "login": bob, "new_login": login_secret() });
    let too_long = format!("v2.{}", "a".repeat(MAX_STORED_KEY_BYTES));
    for (field, value) in [
        ("new_login", json!("short")),
        ("new_login", json!(format!("{}=", login_secret()))),
        ("new_login", json!(7)),
        ("stored_key", json!("v1.old")),
        ("stored_key", json!(too_long)),
    ] {
        let mut bad = good();
        bad[field] = value.clone();
        let status = post(&node, "/users/password", bad).await.0;
        assert_eq!(status, 400, "{field} {value}");
    }
    let mut missing = good();
    missing.as_object_mut().unwrap().remove("new_login");
    assert_eq!(post(&node, "/users/password", missing).await.0, 400);
    assert_eq!(users_file(&node), before);
    assert_eq!(login(&node, "alice", &alice).await.1["stored_key"], STORED);

    // Without the operator's storage switch a new stored copy is refused; dropping it is not.
    let node = Node::start(&[NO_INDEX]).await;
    register_user(&node, "carol", &bob).await;
    let before = users_file(&node);
    let new = login_secret();
    let (status, _) = change_password(&node, "carol", &bob, &new, Some(STORED)).await;
    assert_eq!(status, 400);
    assert_eq!(users_file(&node), before);
    let (status, _) = change_password(&node, "carol", &bob, &new, None).await;
    assert_eq!(status, 200);
    assert_eq!(login(&node, "carol", &new).await.0, 200);
}

#[tokio::test]
async fn the_storage_pepper_comes_only_after_a_checked_login_or_invite() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX]).await;
    let secret = login_secret();
    let code = invite(&node);
    let body = registration(" alice ", &secret, &code, &new_key());
    let (status, registered) = post(&node, "/users/register", body).await;
    assert_eq!(status, 200);
    let alice = pepper(&node, "alice");
    assert_eq!(registered["storage_pepper"], alice);
    let (_, answer) = login(&node, "alice", &secret).await;
    assert_eq!(answer["storage_pepper"], alice);
    let renew = recertification(&secret, &new_key(), None);
    let (status, renewed) = post(&node, "/users/recertify", renew).await;
    assert_eq!(status, 200);
    assert_eq!(renewed["storage_pepper"], alice);

    let body = registration("bob", &login_secret(), &invite(&node), &new_key());
    let (_, bob) = post(&node, "/users/register", body).await;
    let bob = bob["storage_pepper"].as_str().unwrap().to_owned();
    assert_eq!(bob, pepper(&node, "bob"));
    assert_ne!(bob, alice);

    let wrong_login = json!({ "user": "alice", "login": login_secret() });
    for (path, body) in [
        ("/users/login", wrong_login),
        (
            "/users/register",
            registration("carol", &secret, &code, &new_key()),
        ),
        (
            "/users/recertify",
            recertification(&login_secret(), &new_key(), None),
        ),
    ] {
        let response = node.post(path, body).await;
        assert_eq!(response.status(), 403, "{path}");
        let text = response.text().await.unwrap();
        assert!(!text.contains("pepper") && !text.contains(&alice), "{text}");
    }
    let text = users_text(dir.path());
    assert!(!text.contains(&alice) && !text.contains(&bob), "{text}");
    node.stop().await;
    // It derives from the kept `login.secret`, so it outlives a restart.
    let node = Node::start_in(dir.path(), &[NO_INDEX]).await;
    let (_, answer) = login(&node, "alice", &secret).await;
    assert_eq!(answer["storage_pepper"], alice);
}

#[tokio::test]
async fn account_requests_are_limited_per_user_name() {
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    let secret = login_secret();
    register_user(&node, "alice", &secret).await;
    for _ in 1..10 {
        assert_eq!(login(&node, "alice", &login_secret()).await.0, 403);
    }
    // The eleventh request for the name, right secret or not and on any route, is refused.
    assert_eq!(login(&node, " alice ", &secret).await.0, 429);
    assert_eq!(store(&node, &secret, json!(STORED)).await, 429);
    let renew = recertification(&secret, &new_key(), None);
    assert_eq!(post(&node, "/users/recertify", renew).await.0, 429);
    let new = login_secret();
    let changed = change_password(&node, "alice", &secret, &new, None).await;
    assert_eq!(changed.0, 429);
    let code = invite(&node);
    let body = registration("alice", &secret, &code, &new_key());
    assert_eq!(post(&node, "/users/register", body).await.0, 429);
    assert!(invite_unused(&node, &code));
    let users = users_file(&node);
    assert!(users["alice"].revoked.is_empty());
    let mac = login_mac(&node.engine, &secret).unwrap();
    assert!(logged_in(&users, "alice", mac), "the password is unchanged");
    // Other names keep their own budget.
    assert_eq!(login(&node, "bob", &login_secret()).await.0, 403);
    register_user(&node, "bob", &login_secret()).await;
}

#[tokio::test]
async fn a_name_limited_from_one_address_still_logs_in_from_another() {
    let node = Node::start(&[NO_INDEX, ("MYRIAD_TRUSTED_PROXIES", "127.0.0.1")]).await;
    let secret = login_secret();
    register_user(&node, "alice", &secret).await;
    let login_as = async |login: &str, from: &str| {
        reqwest::Client::new()
            .post(format!("{}/users/login", node.user))
            .header("x-forwarded-for", from)
            .json(&json!({ "user": "alice", "login": login }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    // Someone at 10.0.0.66 tries to lock alice out.
    for _ in 0..10 {
        assert_eq!(login_as(&login_secret(), "10.0.0.66").await, 403);
    }
    assert_eq!(login_as(&secret, "10.0.0.66").await, 429);
    // Alice, elsewhere, is not locked out.
    assert_eq!(login_as(&secret, "10.0.0.7").await, 200);
}

#[tokio::test]
async fn account_requests_are_limited_per_client_address() {
    // Without trusted proxies `X-Forwarded-For` is the client's own claim and ignored.
    let node = Node::start(&[NO_INDEX]).await;
    for n in 0..30 {
        let status = login_from(&node, &format!("u{n}"), &format!("10.0.0.{n}")).await;
        assert_eq!(status, 403, "request {n}");
    }
    assert_eq!(login_from(&node, "fresh", "10.0.1.1").await, 429);
    let code = invite(&node);
    let body = registration("fresh", &login_secret(), &code, &new_key());
    assert_eq!(post(&node, "/users/register", body).await.0, 429);
    assert!(invite_unused(&node, &code));

    // Behind a trusted proxy each forwarded client has its own budget.
    let node = Node::start(&[NO_INDEX, ("MYRIAD_TRUSTED_PROXIES", "127.0.0.1")]).await;
    for n in 0..30 {
        assert_eq!(login_from(&node, &format!("u{n}"), "10.0.0.1").await, 403);
    }
    assert_eq!(login_from(&node, "fresh", "10.0.0.1").await, 429);
    assert_eq!(login_from(&node, "fresh", "10.0.0.2").await, 403);

    // A sender that is not one of the trusted proxies is counted by its own address.
    let node = Node::start(&[NO_INDEX, ("MYRIAD_TRUSTED_PROXIES", "192.0.2.1")]).await;
    for n in 0..30 {
        let status = login_from(&node, &format!("u{n}"), &format!("10.0.0.{n}")).await;
        assert_eq!(status, 403, "request {n}");
    }
    assert_eq!(login_from(&node, "fresh", "10.0.1.1").await, 429);
}

#[tokio::test]
async fn the_account_address_limit_trips_at_the_configured_rate() {
    let node = Node::start(&[NO_INDEX, ("MYRIAD_ACCOUNT_PER_MINUTE", "3")]).await;
    for n in 0..3 {
        assert_eq!(login_from(&node, &format!("u{n}"), "10.0.0.1").await, 403);
    }
    assert_eq!(login_from(&node, "fresh", "10.0.0.1").await, 429);
}

#[tokio::test]
async fn a_user_gets_one_new_certificate_a_day() {
    let node = Node::start(&[NO_INDEX]).await;
    let secret = login_secret();
    let (first, _) = register_user(&node, "alice", &secret).await;
    // Registering is no recertification: a key lost on the first day can be replaced.
    let second = new_key();
    let renew = recertification(&secret, &second, None);
    assert_eq!(post(&node, "/users/recertify", renew).await.0, 200);
    let again = recertification(&secret, &new_key(), None);
    let response = node.post("/users/recertify", again).await;
    assert_eq!(response.status(), 429);
    assert!(response.text().await.unwrap().contains("tomorrow"));
    let user = &users_file(&node)["alice"];
    assert_eq!(user.revoked, [public(&first)]);
    assert_eq!(user.certificate.tagger_key, second);
    assert_eq!(user.recertified, Some(common::today()));

    let bob = login_secret();
    register_user(&node, "bob", &bob).await;
    let body = json!({ "user": "bob", "login": bob, "tagger_key": new_key() });
    assert_eq!(post(&node, "/users/recertify", body).await.0, 200);

    recertified_yesterday(&node, "alice");
    let next_day = recertification(&secret, &new_key(), None);
    assert_eq!(post(&node, "/users/recertify", next_day).await.0, 200);
    assert_eq!(users_file(&node)["alice"].revoked.len(), 2);
}

#[tokio::test]
async fn only_a_copy_of_the_active_key_is_stored() {
    let node = Node::start(&[NO_INDEX, STORAGE_ON]).await;
    let secret = login_secret();
    let (first, _) = register_user(&node, "alice", &secret).await;
    // A recertification lands after the browser encrypted its copy of the first key.
    let renew = recertification(&secret, &new_key(), None);
    assert_eq!(post(&node, "/users/recertify", renew).await.0, 200);
    let before = users_file(&node);
    let stale = json!({
        "user": "alice", "login": secret, "stored_key": STORED, "tagger_key": public(&first),
    });
    let mut change = stale.clone();
    change["new_login"] = json!(login_secret());
    for (path, body) in [("/users/storage", stale), ("/users/password", change)] {
        assert_eq!(post(&node, path, body.clone()).await.0, 409, "{path}");
        let mut keyless = body;
        keyless.as_object_mut().unwrap().remove("tagger_key");
        assert_eq!(post(&node, path, keyless).await.0, 400, "{path}");
    }
    assert_eq!(users_file(&node), before);
    assert_eq!(login(&node, "alice", &secret).await.0, 200);

    // Deleting needs no key; the active one stores a copy.
    let delete = json!({ "user": "alice", "login": secret, "stored_key": null });
    assert_eq!(post(&node, "/users/storage", delete).await.0, 204);
    assert_eq!(store(&node, &secret, json!(STORED)).await, 204);
    assert_eq!(
        users_file(&node)["alice"].stored_key.as_deref(),
        Some(STORED)
    );
}

#[test]
fn a_failed_user_write_frees_the_invite_only_while_the_user_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (code, key) = (issuer::invite(dir).unwrap(), new_key());
    let claim = || {
        datadir::update(dir, "invites", |invites: &mut Invites| {
            invites.get_mut(&code)?.tagger_key = Some(key.clone());
            Some(())
        })
        .unwrap();
    };
    let unused = || datadir::load::<Invites>(dir, "invites").unwrap()[&code] == Invite::default();
    claim();
    // Saved after all, as when only the sync after the rename failed.
    let user = User {
        login: login_secret(),
        certificate: signing::certify(&random_key(), &key, common::today()),
        stored_key: None,
        revoked: Vec::new(),
        recertified: None,
    };
    datadir::update(dir, "users", |users: &mut Users| {
        users.insert("alice".to_owned(), user);
        Some(())
    })
    .unwrap();
    free_invite(dir, &code, &key, "alice").unwrap();
    assert!(!unused());
    // Not saved: under another name, or nowhere since the file is gone.
    free_invite(dir, &code, &key, "bob").unwrap();
    assert!(unused());
    claim();
    common::store::remove(&dir.join("users.json")).unwrap();
    free_invite(dir, &code, &key, "alice").unwrap();
    assert!(unused());
}

// Multi-threaded, since the test waits with thread sleeps, which block its worker, while
// the server answers; tokio's timer stalls meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_user_write_leaves_the_invite_unused() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(dir.path(), &[NO_INDEX]).await;
    let code = invite(&node);
    let lock_file = |stem: &str| {
        let path = dir.path().join(format!("{stem}.lock"));
        let mut options = std::fs::File::options();
        options.create(true).truncate(false).write(true);
        options.open(path).unwrap()
    };
    // Holding the invites lock stops the registration after it read `users.json` and
    // before it uses the invite.
    let invites_lock = lock_file("invites");
    invites_lock.lock().unwrap();
    let url = format!("{}/users/register", node.user);
    let body = registration("alice", &login_secret(), &code, &new_key());
    let request = tokio::spawn(async move {
        let response = reqwest::Client::new().post(url).json(&body).send().await;
        response.unwrap().status().as_u16()
    });
    let users_lock = lock_file("users");
    let mut waited = 0;
    while users_lock.try_lock().is_ok() {
        users_lock.unlock().unwrap();
        waited += 1;
        assert!(waited < 500, "the registration never took the users lock");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(200));
    // The store refuses the document, so the write fails.
    common::test_support::refuse_document(dir.path(), "users.json");
    invites_lock.unlock().unwrap();
    assert_eq!(request.await.unwrap(), 500);
    assert!(invite_unused(&node, &code));

    common::test_support::allow_document(dir.path(), "users.json");
    let body = registration("alice", &login_secret(), &code, &new_key());
    assert_eq!(post(&node, "/users/register", body).await.0, 200);
}
