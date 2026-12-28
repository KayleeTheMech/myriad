//! Tests of the Wikipedia hosts against the `wikipedia` compose profile (`make wikipedia-test`).
//! They need `make testbed-data` and are ignored so `make check` stays free of the download.
//!
//! `MYRIAD_WIKIPEDIA_URL` (default `http://localhost:29901`) is the server; the `Host`
//! header selects the site. `MYRIAD_TESTBED_DATA` (default: the repository's `testbed-data/`)
//! holds the sampler's output, the ground truth for what must be served.
//!
//! D0105 (gate 6) lives here rather than in `federation.rs`, so `make feature-test`, which runs
//! the nodes without Wikipedia, does not count it.

mod support;

use std::sync::Arc;

use scraper::{Html, Selector};
use tokio::task::JoinSet;

use testbed::wiki_sample::{self, ARTICLE_PREFIX, LANGS};

use support::federation::{Found, LOW_TRUST, all_finished, finds_remote};
use support::{Host, node, sample_index};

const CONCURRENCY: usize = 16;
/// Attributes that make a browser or crawler contact another URL.
const URL_ATTRIBUTES: [&str; 6] = ["href", "src", "srcset", "action", "data", "poster"];

fn base_url() -> String {
    std::env::var("MYRIAD_WIKIPEDIA_URL")
        .unwrap_or_else(|_| "http://localhost:29901".to_owned())
        .trim_end_matches('/')
        .to_owned()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn get(client: &reqwest::Client, lang: &str, path: &str) -> (u16, String) {
    let response = client
        .get(format!("{}{path}", base_url()))
        .header(reqwest::header::HOST, format!("{lang}.wikipedia.test"))
        .send()
        .await
        .unwrap_or_else(|err| panic!("{lang} {path}: {}", err.without_url()));
    (response.status().as_u16(), response.text().await.unwrap())
}

fn article_path(path: &str) -> String {
    format!("{ARTICLE_PREFIX}{}", wiki_sample::encode_path(path))
}

/// Fetches every sampled article of `lang`, 16 at a time, and runs `check` on each page.
async fn for_every_page(
    lang: &'static str,
    check: impl Fn(&wiki_sample::SampledArticle, &str) + Send + Sync + 'static,
) {
    let index = sample_index(lang);
    let check = Arc::new(check);
    let client = client();
    let mut tasks = JoinSet::new();
    for article in index.articles {
        while tasks.len() >= CONCURRENCY {
            tasks.join_next().await.unwrap().unwrap();
        }
        let (client, check) = (client.clone(), Arc::clone(&check));
        tasks.spawn(async move {
            let (status, html) = get(&client, lang, &article_path(&article.path)).await;
            assert_eq!(status, 200, "{lang} {}", article.path);
            check(&article, &html);
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap();
    }
}

#[tokio::test]
#[ignore = "needs `make testbed-data` and the wikipedia compose profile"]
async fn all_three_hosts_answer_with_sampled_articles() {
    let client = client();
    for lang in LANGS {
        let index = sample_index(lang);
        let expected = index.target.min(index.available);
        println!(
            "{lang}: target {}, available {}, sampled {}",
            index.target,
            index.available,
            index.articles.len()
        );
        assert_eq!(index.articles.len(), expected, "{lang}: sample size");
        assert!(
            index.articles.len() > 1000,
            "{lang}: a host serves more than 1000 pages"
        );

        let (status, home) = get(&client, lang, "/").await;
        assert_eq!(status, 200, "{lang} /");
        assert!(home.contains("/articles/0"));

        let step = (index.articles.len() / 50).max(1);
        for article in index.articles.iter().step_by(step) {
            let (status, html) = get(&client, lang, &article_path(&article.path)).await;
            assert_eq!(status, 200, "{lang} {}", article.path);
            assert!(
                html.contains(wiki_sample::ATTRIBUTION_CLASS),
                "{lang} {}",
                article.path
            );
        }
        assert_eq!(
            get(&client, lang, "/wiki/Not_A_Sampled_Article_Q9x")
                .await
                .0,
            404
        );

        let (status, manifest) = get(&client, lang, "/manifest.json").await;
        assert_eq!(status, 200);
        let manifest: Vec<serde_json::Value> = serde_json::from_str(&manifest).unwrap();
        assert_eq!(manifest.len(), index.articles.len(), "{lang}: manifest");
        assert!(manifest.iter().all(|e| e["slop"] == false
            && e["bias"] == serde_json::json!([])
            && e["language"] == lang));
    }
}

#[tokio::test]
#[ignore = "needs `make testbed-data` and the wikipedia compose profile"]
async fn served_pages_link_to_no_host_outside_the_testbed() {
    let selectors: Vec<(&str, Selector)> = URL_ATTRIBUTES
        .iter()
        .map(|a| (*a, Selector::parse(&format!("[{a}]")).unwrap()))
        .collect();
    let selectors = Arc::new(selectors);
    for lang in LANGS {
        let selectors = Arc::clone(&selectors);
        for_every_page(lang, move |article, html| {
            let doc = Html::parse_document(html);
            for (attribute, selector) in selectors.iter() {
                for element in doc.select(selector) {
                    let value = element.value().attr(attribute).unwrap();
                    // Site-relative only: no scheme, no host, no protocol-relative URL.
                    assert!(
                        value.starts_with('/') && !value.starts_with("//"),
                        "{lang} {}: {attribute}={value}",
                        article.path
                    );
                    if *attribute == "href" {
                        assert!(
                            value.starts_with(ARTICLE_PREFIX),
                            "{lang} {}: href={value}",
                            article.path
                        );
                    }
                }
            }
        })
        .await;
    }
}

#[tokio::test]
#[ignore = "needs `make testbed-data` and the wikipedia compose profile"]
async fn each_page_carries_the_attribution_text() {
    for lang in LANGS {
        for_every_page(lang, move |article, html| {
            assert!(
                html.contains(wiki_sample::LICENCE),
                "{lang} {}: no licence",
                article.path
            );
            assert!(
                html.contains(&article.original_url),
                "{lang} {}: no original URL {}",
                article.path,
                article.original_url
            );
            // The URL is text, not a link.
            assert!(
                !html.contains(&format!("href=\"{}", article.original_url)),
                "{lang} {}",
                article.path
            );
        })
        .await;
    }
}

/// D0105 (gate 6): each node finds an article of another node's Wikipedia language.
#[tokio::test]
#[ignore = "needs the nodes with Wikipedia: make wikipedia-test"]
async fn each_node_finds_an_article_of_another_nodes_wikipedia() {
    assert!(
        support::wikipedia_on(),
        "MYRIAD_CRAWL_WIKIPEDIA=1 is set by make wikipedia-test"
    );
    all_finished().await;
    for (searcher, holder) in [(1, 2), (2, 3), (3, 1)] {
        let holder = node(holder);
        let host = Host::wikipedia(holder.wiki_lang);
        let (found, responses) = finds_remote(node(searcher), holder, &host, LOW_TRUST).await;
        assert_ne!(
            found,
            Found::Not,
            "node {searcher} via node {}: {responses:#?}",
            holder.number
        );
    }
}
