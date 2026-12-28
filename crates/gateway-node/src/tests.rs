use std::net::SocketAddr;

use axum::Router;
use axum::http::StatusCode;
use ed25519_dalek::SigningKey;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use common::{
    FederationAnswer, FederationRequest, FilterId, Health, NodeInfo, SearchFilters, SkipReason,
    Stamp, signing,
};

use crate::config::Config;
use crate::routes;
use crate::state::Node;

struct TestNode {
    url: String,
    _dir: tempfile::TempDir,
    task: JoinHandle<()>,
}

impl TestNode {
    async fn start(script: &str) -> TestNode {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_string_lossy().into_owned();
        let config_text = format!(
            r#"
data_dir = "{data_dir}"
federation_bind = "127.0.0.1:29180"
rate_per_key = "100,100"
rate_per_ip = "100,100"
rate_unknown_keys = "100,100"

[plugins.mock]
command = ["python3", "{script}"]
enabled = true
timeout_ms = 5000
rate_per_plugin = "100,100"
max_results = 50
rank_weight = 1.0
language_bias = []
"#,
            data_dir = data_dir,
            script = script
        );
        let config = Config::from_vars_and_plugins(
            |name| match name {
                "MYRIAD_DATA_DIR" => Some(data_dir.clone()),
                _ => None,
            },
            Some(&config_text),
        )
        .unwrap();
        let node = Node::start(config).unwrap();
        let (url, task) = serve(routes::router(node)).await;
        TestNode {
            url,
            _dir: dir,
            task,
        }
    }

    async fn post(
        &self,
        route: &str,
        body: Vec<u8>,
        key: Option<&SigningKey>,
    ) -> reqwest::Response {
        let mut request = reqwest::Client::new()
            .post(format!("{}{route}", self.url))
            .header("content-type", "application/json")
            .body(body.clone());
        if let Some(key) = key {
            for (name, value) in signing::request_headers(key, &body) {
                request = request.header(name, value);
            }
        } else {
            request = request.header(signing::PROTOCOL_HEADER, signing::PROTOCOL);
        }
        request.send().await.unwrap()
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(router: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (format!("http://{address}"), task)
}

fn key() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

fn query_body(query: &str) -> Vec<u8> {
    serde_json::to_vec(&FederationRequest {
        query: query.into(),
        sent_at: common::unix_now(),
        nonce: signing::nonce(),
        to: None,
        filters: None,
    })
    .unwrap()
}

#[tokio::test]
async fn signed_search_aggregates_plugin_results() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.py");
    std::fs::write(
        &script,
        r#"
import json, sys
data = json.load(sys.stdin)
print(json.dumps({"results": [
  {"title": "First", "url": "https://example.test/1", "snippet": "s1"},
  {"title": "Second", "url": "https://example.test/2", "snippet": "s2"},
]}))
"#,
    )
    .unwrap();
    let node = TestNode::start(script.to_str().unwrap()).await;
    let response = node
        .post("/federation/search", query_body("rust"), Some(&key()))
        .await;
    assert_eq!(response.status(), 200);
    let bytes = response.bytes().await.unwrap();
    let answer: FederationAnswer = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer.results.len(), 2);
    assert_eq!(answer.results[0].rank, 1);
    assert_eq!(answer.results[0].title, "First");
    assert_eq!(answer.results[1].rank, 2);

    let body = node
        .post(
            "/federation/info",
            serde_json::to_vec(&Stamp {
                sent_at: common::unix_now(),
                nonce: signing::nonce(),
                to: None,
            })
            .unwrap(),
            Some(&key()),
        )
        .await;
    assert_eq!(body.status(), 200);
    let info: NodeInfo = body.json().await.unwrap();
    assert_eq!(info.pages, None);
}

#[tokio::test]
async fn all_plugins_failing_returns_200_with_empty_results() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fail.py");
    std::fs::write(&script, "import sys\nsys.exit(1)\n").unwrap();
    let node = TestNode::start(script.to_str().unwrap()).await;
    let response = node
        .post("/federation/search", query_body("rust"), Some(&key()))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.bytes().await.unwrap();
    let answer: FederationAnswer = serde_json::from_slice(&bytes).unwrap();
    assert!(answer.results.is_empty());
}

#[tokio::test]
async fn filters_reported_as_not_held() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.py");
    std::fs::write(
        &script,
        r#"
import json, sys
json.load(sys.stdin)
print(json.dumps({"results": []}))
"#,
    )
    .unwrap();
    let node = TestNode::start(script.to_str().unwrap()).await;
    let body = serde_json::to_vec(&FederationRequest {
        query: "rust".into(),
        sent_at: common::unix_now(),
        nonce: signing::nonce(),
        to: None,
        filters: Some(SearchFilters {
            favor: vec![FilterId {
                key: "key".into(),
                filter: "useful".into(),
            }],
            disfavor: vec![],
        }),
    })
    .unwrap();
    let response = node.post("/federation/search", body, Some(&key())).await;
    assert_eq!(response.status(), 200);
    let answer: FederationAnswer = response.json().await.unwrap();
    let filters = answer.filters.unwrap();
    assert!(filters.applied.is_empty());
    assert_eq!(filters.skipped.len(), 1);
    assert_eq!(filters.skipped[0].reason, SkipReason::NotHeld);
}

#[tokio::test]
async fn health_reports_service_name() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.py");
    std::fs::write(
        &script,
        "import json,sys\njson.load(sys.stdin)\nprint(json.dumps({'results':[]}))\n",
    )
    .unwrap();
    let node = TestNode::start(script.to_str().unwrap()).await;
    let response = reqwest::get(format!("{}/health", node.url)).await.unwrap();
    let health: Health = response.json().await.unwrap();
    assert_eq!(health.service, "gateway-node");
}
