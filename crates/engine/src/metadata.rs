//! Filters as their hosts describe them (D0056, D0059, D0085 `tone`, D0057): each host's
//! signed `GET /filters` index, fetched with the subscription poll and kept in memory.

use common::limits::read_bounded;
use common::{FILTER_TEXT_CHARS, FILTER_TITLE_CHARS, FilterIndex, FilterInfo, TONES, signing};

use crate::filters::Subscribed;
use crate::local;
use crate::state::Engine;

/// A larger index is refused; a hundred filters with full texts are well under it.
const MAX_INDEX_BYTES: u64 = 1 << 20;

/// Fetches the index of every subscribed host once, and of this node's own filters service when
/// `MYRIAD_HOSTED_FILTERS_URL` is set. An index replaces the held one only when it verifies; a
/// failure keeps what is held, and a host never verified leaves its filters by name only.
pub async fn refresh(engine: &Engine, http: &reqwest::Client) {
    let mut hosts: Vec<(String, String)> = Vec::new();
    for subscription in &engine.config.subscriptions {
        let host = (
            local::maintainer(subscription),
            signing::encode_key(&subscription.key),
        );
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    for (origin, key) in hosts {
        match fetch(http, &format!("{origin}/filters")).await {
            Some(index) if signing::verify_filter_index(&index, &key) => {
                engine.indexes.lock().unwrap().insert(key, bounded(index));
                common::outage_recovered!(
                    &format!("{origin}/filters signature"),
                    format!("filter index of {origin}")
                );
            }
            Some(_) => common::outage_failed!(
                &format!("{origin}/filters signature"),
                &format!("filter index of {origin}"),
                "not signed by the subscribed key",
            ),
            None => {}
        }
    }
    if let Some(url) = &engine.config.hosted_filters_url {
        let url = format!("{}/filters", url.as_str().trim_end_matches('/'));
        match fetch(http, &url).await {
            // The node's own service on its own network: its index is taken as this node's word,
            // checked only to be signed by the key it states.
            Some(index) if signing::verify_filter_index(&index, &index.host_key) => {
                *engine.hosted.lock().unwrap() = Some(bounded(index));
                common::outage_recovered!("hosted filter index signature", "hosted filter index");
            }
            Some(_) => common::outage_failed!(
                "hosted filter index signature",
                "hosted filter index",
                "signature does not verify",
            ),
            None => {}
        }
    }
}

/// The index at `url`, `None` (logged) if it does not answer, is too large or is no index.
pub async fn fetch(http: &reqwest::Client, url: &str) -> Option<FilterIndex> {
    let what = format!("filter index {url}");
    match get(http, url).await {
        Ok(Some(index)) => {
            common::outage_recovered!(url, what);
            Some(index)
        }
        // 404 until the host's filters service serves an index.
        Ok(None) => {
            tracing::debug!("{what}: no index served");
            None
        }
        Err(err) => {
            common::outage_failed!(url, what, err);
            None
        }
    }
}

/// The index at `url`, `Ok(None)` for an answer other than 2xx; `Err` if the host does not
/// answer, the index is too large or is no index. Logs nothing and keeps no state, so the
/// URLs users name leave no outage records behind.
pub async fn get(http: &reqwest::Client, url: &str) -> Result<Option<FilterIndex>, String> {
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let body = read_bounded(response, MAX_INDEX_BYTES)
        .await
        .map_err(|err| err.to_string())?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|err| err.to_string())
}

/// The index with its texts cut to the bounds and tones outside [`TONES`] dropped.
pub fn bounded(mut index: FilterIndex) -> FilterIndex {
    let cut = |text: &mut Option<String>, chars: usize| {
        if let Some(text) = text {
            *text = text.chars().take(chars).collect();
        }
    };
    for filter in &mut index.filters {
        cut(&mut filter.title, FILTER_TITLE_CHARS);
        cut(&mut filter.description, FILTER_TEXT_CHARS);
        cut(&mut filter.criteria, FILTER_TEXT_CHARS);
        filter.tone = filter
            .tone
            .take()
            .filter(|tone| TONES.contains(&tone.as_str()));
    }
    index
}

/// The subscribed filter as this node uses it, with its host's metadata where the host's
/// verified index names it; else by name only.
pub fn described(engine: &Engine, subscribed: &Subscribed) -> FilterInfo {
    let subscription = &subscribed.subscription;
    let key = signing::encode_key(&subscription.key);
    let indexes = engine.indexes.lock().unwrap();
    let hosted = indexes
        .get(&key)
        .and_then(|index| index.filters.iter().find(|f| f.name == subscription.filter));
    FilterInfo {
        name: subscribed.name.clone(),
        tier: subscription.tier,
        tone: hosted.and_then(|f| f.tone.clone()),
        title: hosted.and_then(|f| f.title.clone()),
        description: hosted.and_then(|f| f.description.clone()),
        criteria: hosted.and_then(|f| f.criteria.clone()),
    }
}

#[cfg(test)]
mod tests {
    use axum::{Json, Router, routing::get};
    use ed25519_dalek::SigningKey;
    use serde_json::Value;

    use common::{NodeInfo, Stamp, Tier};

    use super::*;
    use crate::keys;
    use crate::peers::unix_now;
    use crate::testutil::*;

    const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");

    fn info(name: &str, tier: Tier) -> FilterInfo {
        FilterInfo {
            name: name.into(),
            tier,
            tone: None,
            title: None,
            description: None,
            criteria: None,
        }
    }

    /// A filters host serving `index` at `GET /filters`, signed by `signer`.
    async fn host(signer: &SigningKey, filters: Vec<FilterInfo>) -> String {
        let index = FilterIndex {
            host_key: String::new(),
            day: common::today(),
            filters,
            signature: String::new(),
        };
        let index = signing::sign_filter_index(signer, index);
        serve(Router::new().route("/filters", get(move || async move { Json(index) }))).await
    }

    fn entry(url: &str, key: &SigningKey, name: &str, usage: &str) -> String {
        let key = signing::encode_key(&key.verifying_key());
        format!("{url}/filters/{name} {key} {usage}")
    }

    #[tokio::test]
    async fn a_hosts_signed_index_describes_its_filters_within_bounds() {
        let key = random_key();
        let slop = FilterInfo {
            tone: Some("red".into()),
            title: Some("t".repeat(FILTER_TITLE_CHARS + 20)),
            description: Some("d".repeat(FILTER_TEXT_CHARS + 1000)),
            criteria: Some("Pages made by machines for search engines.".into()),
            ..info("slop", Tier::Block)
        };
        let useful = FilterInfo {
            tone: Some("pink; background: url(x)".into()),
            title: Some("Useful".into()),
            ..info("useful", Tier::Label)
        };
        let url = host(&key, vec![slop, useful, info("other", Tier::Label)]).await;
        let subscriptions = [
            entry(&url, &key, "slop", "block"),
            entry(&url, &key, "useful", "favor"),
            entry(&url, &key, "missing", "label"),
        ]
        .join(",");
        let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
        let before: Value = node.get("/filters/subscribed").await;
        assert!(
            before[0].get("title").is_none(),
            "names only before the first poll"
        );

        node.poll().await;
        let subscribed: Value = node.get("/filters/subscribed").await;
        let slop = &subscribed[0];
        assert_eq!(slop["tone"], "red");
        assert_eq!(
            slop["title"].as_str().unwrap().chars().count(),
            FILTER_TITLE_CHARS
        );
        let description = slop["description"].as_str().unwrap();
        assert_eq!(description.chars().count(), FILTER_TEXT_CHARS);
        assert_eq!(
            slop["criteria"],
            "Pages made by machines for search engines."
        );
        assert_eq!(slop["host_key"], signing::encode_key(&key.verifying_key()));
        assert_eq!(subscribed[1]["title"], "Useful");
        assert!(
            subscribed[1].get("tone").is_none(),
            "a tone outside TONES is dropped"
        );
        let missing = subscribed[2].as_object().unwrap();
        let fields: Vec<&str> = missing.keys().map(String::as_str).collect();
        assert_eq!(
            fields,
            [
                "filter",
                "host_filter",
                "host_key",
                "maintainer",
                "source",
                "url",
                "use"
            ],
            "name only"
        );
    }

    #[tokio::test]
    async fn an_index_not_signed_by_the_subscribed_key_leaves_names_only() {
        let (key, other) = (random_key(), random_key());
        let titled = FilterInfo {
            title: Some("Slop".into()),
            ..info("slop", Tier::Block)
        };
        // Signed by another key that it names, and the same with the subscribed key's name.
        let foreign = host(&other, vec![titled.clone()]).await;
        let relabelled = {
            let mut index = signing::sign_filter_index(
                &other,
                FilterIndex {
                    host_key: String::new(),
                    day: common::today(),
                    filters: vec![titled],
                    signature: String::new(),
                },
            );
            index.host_key = signing::encode_key(&key.verifying_key());
            serve(Router::new().route("/filters", get(move || async move { Json(index) }))).await
        };
        for url in [foreign, relabelled] {
            let subscriptions = entry(&url, &key, "slop", "block");
            let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
            node.poll().await;
            let subscribed: Value = node.get("/filters/subscribed").await;
            assert!(subscribed[0].get("title").is_none(), "{url}");
            assert!(node.engine.indexes.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn federation_info_names_the_hosted_and_described_subscribed_filters() {
        let key = random_key();
        let slop = FilterInfo {
            tone: Some("purple".into()),
            title: Some("Slop".into()),
            ..info("slop", Tier::Block)
        };
        let url = host(&key, vec![slop.clone()]).await;
        let subscriptions = entry(&url, &key, "slop", "block");
        let node = Node::start(&[
            NO_INDEX,
            ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
            ("MYRIAD_HOSTED_FILTERS_URL", &url),
        ])
        .await;
        node.poll().await;

        let info = info_of(&node).await;
        assert_eq!(info.hosts, info.subscribes);
        assert_eq!(info.subscribes, [slop]);
        // Its filters service, so a peer's users may subscribe there.
        assert_eq!(
            info.filters_key,
            Some(signing::encode_key(&key.verifying_key()))
        );
        assert_eq!(info.filters_url.as_deref(), Some(url.as_str()));
    }

    #[tokio::test]
    async fn federation_info_announces_the_public_filters_url_over_the_hosted_one() {
        let key = random_key();
        let url = host(&key, vec![info("slop", Tier::Block)]).await;
        let public = "https://node.example.org:29175/";
        let node = Node::start(&[
            NO_INDEX,
            ("MYRIAD_HOSTED_FILTERS_URL", &url),
            ("MYRIAD_PUBLIC_FILTERS_URL", public),
        ])
        .await;
        node.poll().await;
        let node_info = info_of(&node).await;
        assert_eq!(node_info.hosts, [info("slop", Tier::Block)], "fetched");
        assert_eq!(
            node_info.filters_url.as_deref(),
            Some("https://node.example.org:29175")
        );
    }

    /// `node`'s `/federation/info`, asked by a stranger.
    async fn info_of(node: &Node) -> NodeInfo {
        let body = serde_json::to_vec(&Stamp {
            sent_at: unix_now(),
            nonce: signing::nonce(),
            to: None,
        })
        .unwrap();
        let mut request = reqwest::Client::new()
            .post(format!("{}/federation/info", node.federation))
            .header("content-type", "application/json")
            .body(body.clone());
        for (name, value) in keys::sign(&random_key(), &body) {
            request = request.header(name, value);
        }
        request.send().await.unwrap().json().await.unwrap()
    }
}
