//! The one-level trust pyramid (D0073, backlog item 6) on the running compose nodes: node 1 is the
//! root (`MYRIAD_ROOT`), node 3 joins with a node invite, a signed vote through node 3 reaches
//! filters-1, and after node 1 revokes node 3 the next one is refused. Revoking node 3 changes what
//! filters-1 takes from node 3's issuer key, so this file runs after `filters` (test targets run in
//! name order). Start them with `make feature-test`.

mod support;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use reqwest::StatusCode;
use serde_json::{Value, json};

use common::{Certificate, signing, today};

use support::taggers::{random_key, root};
use support::{client, node};

fn compose(args: &[&str]) -> std::process::Output {
    std::process::Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(args)
        .output()
        .unwrap()
}

/// Output of a command in the running engine of node `n`; fails the test if it fails.
fn engine(n: u16, command: &[&str]) -> String {
    let service = format!("engine-{n}");
    let mut args = vec!["exec", "-T", service.as_str(), "engine"];
    args.extend(command);
    let output = compose(&args);
    assert!(
        output.status.success(),
        "engine {command:?} on node {n}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

async fn post(n: u16, path: &str, body: Value) -> (StatusCode, String) {
    let response = client()
        .post(format!("{}{path}", node(n).engine()))
        .json(&body)
        .send()
        .await
        .unwrap();
    (response.status(), response.text().await.unwrap())
}

/// A user of node 3 with a browser key node 3 certified.
struct User {
    name: String,
    key: SigningKey,
    certificate: Certificate,
}

async fn register_at_node_3() -> User {
    let key = random_key();
    let name = format!("pyramid-{}", signing::nonce());
    let login = URL_SAFE_NO_PAD.encode(random_key().to_bytes());
    let (status, text) = post(
        3,
        "/users/register",
        json!({
            "user": name,
            "login": login,
            "code": engine(3, &["invite"]),
            "tagger_key": signing::encode_key(&key.verifying_key()),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    let certificate = serde_json::from_value(answer["certificate"].clone()).unwrap();
    User {
        name,
        key,
        certificate,
    }
}

/// Queues a vote on `slop` for a page of this run at node 3 and submits it signed; the answer's
/// accepted and rejected counts.
async fn signed_vote(user: &User) -> (u64, u64) {
    let url = format!("http://blog.test:29900/pyramid-{}", signing::nonce());
    let (status, text) = post(
        3,
        "/tags",
        json!({ "url": url, "filter": "slop", "action": "belongs", "user": user.name }),
    )
    .await;
    assert!(status.is_success(), "{status} {text}");
    let groups: Value = support::json(client().get(format!(
        "{}/tags/pending?user={}",
        node(3).engine(),
        user.name
    )))
    .await;
    let group = &groups[0];
    let maintainer = group["maintainer"].as_str().unwrap();
    let queued = &group["tags"][0];
    let mut tag = common::Tag {
        id: queued["id"].as_str().unwrap().to_owned(),
        filter: queued["filter"].as_str().unwrap().to_owned(),
        direction: serde_json::from_value(queued["direction"].clone()).unwrap(),
        day: today(),
        certificate: None,
        signature: None,
    };
    tag.signature = Some(signing::sign(&user.key, &tag.signed_bytes()));
    let (status, text) = post(
        3,
        "/tags/submit",
        json!({
            "maintainer": maintainer,
            "user": user.name,
            "certificate": user.certificate,
            "signed": [serde_json::to_value(&tag).unwrap()],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    let count = |field: &str| answer[field].as_u64().unwrap();
    (count("accepted"), count("rejected"))
}

/// Polls node 3's user API `GET /revocations` until it answers 200: node 3 took the root's list,
/// so it is a member.
async fn holds_the_revocation_list(n: u16) -> bool {
    let url = format!("{}/revocations", node(n).engine());
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(30) {
        let status = client().get(&url).send().await.unwrap().status();
        if status == StatusCode::OK {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    false
}

/// The federation address node `n`'s node certificate carries, from its community status.
async fn certified_address(n: u16) -> Option<String> {
    let status: common::community::CommunityStatus =
        support::json(client().get(format!("{}/community/status", node(n).engine()))).await;
    status.certificate_address
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_node_joins_with_a_node_invite_and_its_votes_stop_when_the_root_revokes_it() {
    let code = engine(1, &["invite", "node"]);
    engine(3, &["join", &code, "--address", "engine-3:29174"]);
    let again = compose(&["exec", "-T", "engine-3", "engine", "join", &code]);
    assert!(!again.status.success(), "a node invite worked twice");
    assert!(holds_the_revocation_list(3).await, "node 3 is no member");
    assert_eq!(
        certified_address(3).await.as_deref(),
        Some("engine-3:29174")
    );
    // A valid node certificate renews without an invite (ageing one is not possible here) and
    // keeps its address; a move names a new one, and the test moves it back.
    engine(3, &["join", "--renew"]);
    assert_eq!(
        certified_address(3).await.as_deref(),
        Some("engine-3:29174")
    );
    engine(3, &["join", "--renew", "--address", "engine-3:29184"]);
    assert_eq!(
        certified_address(3).await.as_deref(),
        Some("engine-3:29184")
    );
    engine(3, &["join", "--renew", "--address", "engine-3:29174"]);
    assert_eq!(
        certified_address(3).await.as_deref(),
        Some("engine-3:29174")
    );

    let user = register_at_node_3().await;
    assert_eq!(
        signed_vote(&user).await,
        (1, 0),
        "filters-1 refused the vote"
    );

    let node_3 = std::fs::read_to_string(format!("{}/keys/node-3.pub", root())).unwrap();
    engine(1, &["revoke", node_3.trim()]);
    // filters-1 and node 3 poll every 5 s (`MYRIAD_ROOT_POLL_SECS`).
    let start = std::time::Instant::now();
    loop {
        let counts = signed_vote(&user).await;
        if counts == (0, 1) {
            break;
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "a vote through the revoked node still counts: {counts:?}"
        );
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

/// Whether engine-1's `/filters` holds a release of `slop`.
async fn engine_1_holds_slop() -> bool {
    let filters: common::FilterSet =
        support::json(client().get(format!("{}/filters", node(1).engine()))).await;
    filters
        .releases
        .iter()
        .any(|release| release.name() == "slop")
}

/// Block filters follow the root's delegation (D0061, item 7 slice E): delegated to filters-1
/// itself nothing changes; delegated to a key filters-1 does not sign with, the root's engine keeps
/// filters-1's release of `slop` until the new holder's first release, which never
/// comes here. Replacement by the new holder's release needs a second filters service in compose
/// and is covered by the engine's tests. Runs after the join test by name.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn block_releases_follow_the_roots_delegation() {
    let filters_key = std::fs::read_to_string(format!("{}/keys/filters.pub", root())).unwrap();
    engine(
        1,
        &[
            "delegate",
            "slop",
            filters_key.trim(),
            "http://filters-1:29175",
        ],
    );
    tokio::time::sleep(std::time::Duration::from_secs(12)).await;
    assert!(
        engine_1_holds_slop().await,
        "a delegation to the same holder dropped slop"
    );

    let stranger = signing::encode_key(&random_key().verifying_key());
    engine(
        1,
        &["delegate", "slop", &stranger, "http://filters-1:29175"],
    );
    // Several root and subscription polls (5 s each in compose) after the delegation.
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    assert!(
        engine_1_holds_slop().await,
        "the former holder's release was dropped before the new holder released"
    );
}
