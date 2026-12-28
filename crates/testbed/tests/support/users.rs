//! Users of node 1 as the browser makes them: a login secret, a tagger key and the certificate the
//! engine issues for it, shared by `tagger.rs` and `vote_path.rs`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use reqwest::StatusCode;
use serde_json::{Value, json};

use common::{Certificate, signing};

use super::taggers::{random_key, root};
use super::{client, node};

/// A user name and login secret that appear nowhere but in this test's requests.
pub struct User {
    pub name: String,
    pub login: String,
    pub key: SigningKey,
}

impl User {
    pub fn new(role: &str) -> User {
        let mut login = [0u8; 32];
        login.copy_from_slice(&random_key().to_bytes());
        User {
            name: format!("{role}-{}", signing::nonce()),
            login: URL_SAFE_NO_PAD.encode(login),
            key: random_key(),
        }
    }

    pub fn tagger_key(&self) -> String {
        signing::encode_key(&self.key.verifying_key())
    }
}

pub fn compose(args: &[&str]) -> String {
    let output = std::process::Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "docker compose {args:?} failed");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A new single-use invite code of node `n`, as its operator makes one.
pub fn invite_at(n: u16) -> String {
    compose(&["exec", "-T", &format!("engine-{n}"), "engine", "invite"])
        .trim()
        .to_owned()
}

/// A new single-use invite code of node 1.
pub fn invite() -> String {
    invite_at(1)
}

/// `POST` of `body` to node `n`'s engine.
pub async fn post_to(n: u16, path: &str, body: Value) -> (StatusCode, String) {
    let response = client()
        .post(format!("{}{path}", node(n).engine()))
        .json(&body)
        .send()
        .await
        .unwrap();
    (response.status(), response.text().await.unwrap())
}

/// `POST` of `body` to node 1's engine.
pub async fn post(path: &str, body: Value) -> (StatusCode, String) {
    post_to(1, path, body).await
}

/// Registers `user` on node 1 with a fresh invite and returns the certificate for its tagger key.
pub async fn register(user: &User) -> Certificate {
    register_at(1, user).await
}

/// Registers `user` on node `n` and returns the certificate its issuer key signed.
pub async fn register_at(n: u16, user: &User) -> Certificate {
    let body = json!({
        "user": user.name,
        "login": user.login,
        "code": invite_at(n),
        "tagger_key": user.tagger_key(),
    });
    let (status, text) = post_to(n, "/users/register", body).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    serde_json::from_value(answer["certificate"].clone()).unwrap()
}
