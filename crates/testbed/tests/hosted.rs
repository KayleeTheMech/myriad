//! Hosted labels (D0056, D0058, backlog items 7 and 21) on the running compose nodes: filters-1
//! signs the index of the filters it hosts with their metadata, and a label created at the host is
//! followed by a subscribed engine. Start them with `make feature-test`.

mod support;

use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Method;
use serde_json::{Value, json};

use common::FilterIndex;

use support::taggers::{FILTERS, maintainer, root};
use support::{client, node};

/// filters-1 as the engines reach it on `federation`.
const FILTERS_ON_FEDERATION: &str = "http://filters-1:29175";

fn filters_key() -> String {
    std::fs::read_to_string(format!("{}/keys/filters.pub", root()))
        .unwrap()
        .trim()
        .to_owned()
}

async fn filter_index() -> FilterIndex {
    support::json(client().get(format!("{FILTERS}/filters"))).await
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn filters_1_signs_its_filter_index_with_the_metadata_of_its_file() {
    let index = filter_index().await;
    assert!(common::signing::verify_filter_index(&index, &filters_key()));
    let transphobic = index
        .filters
        .iter()
        .find(|filter| filter.name == "transphobic")
        .expect("transphobic is hosted");
    assert_eq!(transphobic.tone.as_deref(), Some("red"));
    assert_eq!(transphobic.title.as_deref(), Some("Transphobic"));
    assert!(transphobic.criteria.is_some());
    let slop = index
        .filters
        .iter()
        .find(|filter| filter.name == "slop")
        .unwrap();
    assert_eq!(slop.tier, common::Tier::Block);
}

/// The names engine-2 subscribes to, with each entry's `source`.
async fn engine_2_filters() -> Vec<(String, String)> {
    let filters: Value =
        support::json(client().get(format!("{}/filters/subscribed", node(2).engine()))).await;
    filters
        .as_array()
        .unwrap()
        .iter()
        .map(|filter| {
            let text = |key: &str| filter[key].as_str().unwrap_or_default().to_owned();
            (text("filter"), text("source"))
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_label_created_at_the_host_is_followed_by_a_subscribed_engine() {
    let name = format!("dogs-{}", rand_suffix());
    maintainer(
        Method::POST,
        "/filters",
        json!({
            "name": name,
            "use": "label",
            "title": "Dogs",
            "description": "Pages about dogs.",
            "tone": "blue",
        }),
    )
    .await;
    assert!(
        filter_index()
            .await
            .filters
            .iter()
            .any(|filter| filter.name == name)
    );

    // engine-2 subscribes to filters-1's filters and polls every 5 s.
    let start = Instant::now();
    loop {
        let filters = engine_2_filters().await;
        if filters
            .iter()
            .any(|(filter, source)| *filter == name && source == "host")
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "engine-2 never followed {name}: {filters:?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    // A label without a release goes at once when retired, so wait for engine-2 to take one
    // (filters-1 releases every 30 s in compose).
    let start = Instant::now();
    loop {
        let filters: common::FilterSet =
            support::json(client().get(format!("{}/filters", node(2).engine()))).await;
        if filters.releases.iter().any(|r| r.manifest.filter == name) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "engine-2 took no release of {name}"
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    // Retired at the host: gone from its index, kept by the engine until its release expires.
    maintainer(Method::POST, &format!("/filters/{name}/retire"), json!({})).await;
    assert!(
        !filter_index()
            .await
            .filters
            .iter()
            .any(|filter| filter.name == name)
    );
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(
        engine_2_filters()
            .await
            .iter()
            .any(|(filter, _)| *filter == name),
        "dropped before its release expired"
    );
}

/// Eight lowercase letters, so the label name passes the host's name rule.
fn rand_suffix() -> String {
    common::signing::nonce()
        .bytes()
        .filter(u8::is_ascii_alphabetic)
        .map(|b| (b.to_ascii_lowercase()) as char)
        .take(8)
        .collect()
}

/// A user of node 3 (D0078), registered with an invite of node 3.
async fn user_at_node_3() -> String {
    let output = std::process::Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(["exec", "-T", "engine-3", "engine", "invite"])
        .output()
        .unwrap();
    assert!(output.status.success(), "engine invite on node 3");
    let code = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let name = format!("reader-{}", rand_suffix());
    let key = support::taggers::random_key();
    let login = URL_SAFE_NO_PAD.encode(support::taggers::random_key().to_bytes());
    let response = client()
        .post(format!("{}/users/register", node(3).engine()))
        .json(&json!({
            "user": name,
            "login": login,
            "code": code,
            "tagger_key": common::signing::encode_key(&key.verifying_key()),
        }))
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "{}",
        response.text().await.unwrap()
    );
    name
}

/// The labels node 3's engine puts on `url` for a local search of `token`, as `user` if given.
async fn labels_on_node_3(token: &str, url: &str, user: Option<&str>) -> Vec<String> {
    let mut request = reqwest::Url::parse(&format!("{}/search", node(3).engine())).unwrap();
    request
        .query_pairs_mut()
        .append_pair("q", token)
        .append_pair("local_only", "true");
    if let Some(user) = user {
        request.query_pairs_mut().append_pair("user", user);
    }
    let response: common::SearchResponse = support::json(client().get(request)).await;
    response
        .results
        .into_iter()
        .find(|result| result.url == url)
        .map(|result| result.labels)
        .unwrap_or_default()
}

/// A user's own subscription (D0059, D0078): node 3 excludes filters-1's labels, a user of
/// node 3 subscribes to `transphobic`, and only that user's results carry its badge; node 3's
/// `/filters` (what its index and crawler take) never names it.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_users_own_subscription_labels_only_that_users_results() {
    let held = support::taggers::entries("transphobic").await;
    let id = held
        .keys()
        .find(|id| id.starts_with("page:"))
        .expect("transphobic holds a page after the filters tests")
        .clone();
    let url = format!("http://{}", id.trim_start_matches("page:"));
    let token = format!("subscribedprobe{}", rand_suffix());
    support::hostile::ingest(
        node(3),
        &support::hostile::document(&url, "Subscription probe", &token, None),
    )
    .await;
    support::searchable(node(3), &token, &url).await;

    let user = user_at_node_3().await;
    let response = client()
        .post(format!("{}/users/subscriptions", node(3).engine()))
        .json(&json!({
            "user": user,
            "url": format!("{FILTERS_ON_FEDERATION}/filters/transphobic"),
            "key": filters_key(),
            "use": "label",
        }))
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "{}",
        response.text().await.unwrap()
    );

    let start = Instant::now();
    while !labels_on_node_3(&token, &url, Some(&user))
        .await
        .iter()
        .any(|label| label == "transphobic")
    {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the user's subscription never labelled {url}"
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    assert!(
        !labels_on_node_3(&token, &url, None)
            .await
            .contains(&"transphobic".to_owned()),
        "a visitor without the subscription sees the user's label"
    );
    let filters: common::FilterSet =
        support::json(client().get(format!("{}/filters", node(3).engine()))).await;
    assert!(
        !filters.releases.iter().any(|r| r.name() == "transphobic"),
        "a user's filter reached the node's index and crawler"
    );
}
