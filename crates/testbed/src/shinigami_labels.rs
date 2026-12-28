//! Shinigami Eyes labels for a live node's real pages (`make live-demo`): reads the node's
//! index page list, tests every page that has an extension id (`shinigami_id`) against the two
//! filters and replaces the `transphobic` and `trans-friendly` reference sets on the filters
//! service's maintainer API, whose next release signs them. Reference entries bypass the votes
//! (D0055), which a one-node demo could never bring together.
//!
//! The filter files carry no licence: they are read at runtime from a mounted directory and
//! nothing derived from them leaves the filters service's volume. Logs hold counts only, never an
//! id or a URL.

use std::collections::BTreeSet;
use std::path::Path;

use common::PageRecord;

use crate::shinigami::{self, Filter};
use crate::shinigami_id;

/// Records one `GET /pages` answers at most (the index's `MAX_PAGES`).
const PAGE_BATCH: usize = 1_000;

/// The label filters the two Shinigami files feed, in the order of `shinigami::load_filters`.
pub const FILTERS: [&str; 2] = ["transphobic", "trans-friendly"];

/// The reference entry for a page whose Shinigami id the filters hold: the `page:` id for a
/// Wikipedia article or an id below a site (a profile), the `domain:` id when the id is the
/// registrable domain itself. `None` for unlabelable ids and ids over the filters service's limit.
fn entry_for(record: &PageRecord, id: &str, wikipedia: bool) -> Option<String> {
    let page = format!("page:{}", record.id);
    let entry = match common::domain_of(&page) {
        Some(domain) if !wikipedia && domain.strip_prefix("domain:") == Some(id) => domain,
        _ => page,
    };
    (entry.len() <= common::MAX_ID_BYTES && !common::is_unlabelable(&entry)).then_some(entry)
}

pub struct Import {
    http: reqwest::Client,
    index_url: String,
    filters_url: String,
    token: String,
    filters: [Filter; 2],
    /// The sets last sent, so an unchanged set is not sent again.
    sent: [Option<BTreeSet<String>>; 2],
}

/// What one round found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub pages: usize,
    /// Pages with a Shinigami id, all of which were tested.
    pub tested: usize,
    /// Of those, Wikipedia pages.
    pub articles: usize,
    /// Pages per filter, in the order of `FILTERS`.
    pub labelled: [usize; 2],
    /// Filters whose reference set was sent this round.
    pub sent: usize,
}

impl Import {
    /// The filters from `shinigami_dir`, the token from `token_file`.
    pub fn new(
        index_url: &str,
        filters_url: &str,
        token_file: &Path,
        shinigami_dir: &Path,
    ) -> Result<Import, String> {
        let token = std::fs::read_to_string(token_file)
            .map_err(|err| format!("{}: {err}", token_file.display()))?
            .trim()
            .to_owned();
        let (transphobic, friendly) = shinigami::load_filters(shinigami_dir)?;
        Ok(Import::with_filters(
            index_url,
            filters_url,
            token,
            [transphobic, friendly],
        ))
    }

    pub fn with_filters(
        index_url: &str,
        filters_url: &str,
        token: String,
        filters: [Filter; 2],
    ) -> Import {
        Import {
            http: reqwest::Client::new(),
            index_url: index_url.trim_end_matches('/').to_owned(),
            filters_url: filters_url.trim_end_matches('/').to_owned(),
            token,
            filters,
            sent: [None, None],
        }
    }

    /// Reads every page of the index, labels the articles and sends each filter's set if it
    /// changed. An empty set is sent only to clear one sent before.
    pub async fn round(&mut self) -> Result<Round, String> {
        let mut round = Round::default();
        let mut sets: [BTreeSet<String>; 2] = Default::default();
        let mut after: Option<(u64, String)> = None;
        loop {
            let records = self.pages(after.as_ref()).await?;
            round.pages += records.len();
            for record in &records {
                let Some(id) = shinigami_id::identifier(&record.url) else {
                    continue;
                };
                round.tested += 1;
                let wikipedia = shinigami::wikipedia_id(&record.url).is_some();
                round.articles += usize::from(wikipedia);
                let hits: Vec<usize> = (0..2).filter(|&i| self.filters[i].contains(&id)).collect();
                if hits.is_empty() {
                    continue;
                }
                let Some(entry) = entry_for(record, &id, wikipedia) else {
                    continue;
                };
                for i in hits {
                    sets[i].insert(entry.clone());
                }
            }
            match records.last() {
                Some(last) if records.len() >= PAGE_BATCH => {
                    after = Some((last.crawled_at, last.id.clone()));
                }
                _ => break,
            }
        }
        for (i, set) in sets.into_iter().enumerate() {
            round.labelled[i] = set.len();
            let unchanged = self.sent[i].as_ref() == Some(&set);
            if unchanged || (set.is_empty() && self.sent[i].is_none()) {
                continue;
            }
            self.put(FILTERS[i], &set).await?;
            self.sent[i] = Some(set);
            round.sent += 1;
        }
        Ok(round)
    }

    async fn pages(&self, after: Option<&(u64, String)>) -> Result<Vec<PageRecord>, String> {
        let mut url = reqwest::Url::parse(&format!("{}/pages", self.index_url))
            .map_err(|err| format!("index URL: {err}"))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &PAGE_BATCH.to_string());
            if let Some((at, id)) = after {
                query
                    .append_pair("after_crawled_at", &at.to_string())
                    .append_pair("after_id", id);
            }
        }
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|err| format!("index page list: {err}"))?;
        if !response.status().is_success() {
            return Err(format!("index page list: {}", response.status()));
        }
        response
            .json()
            .await
            .map_err(|err| format!("index page list: {err}"))
    }

    async fn put(&self, filter: &str, ids: &BTreeSet<String>) -> Result<(), String> {
        let response = self
            .http
            .put(format!("{}/filters/{filter}/reference", self.filters_url))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({ "ids": ids }))
            .send()
            .await
            .map_err(|err| format!("{filter} reference set: {err}"))?;
        if !response.status().is_success() {
            return Err(format!("{filter} reference set: {}", response.status()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Json;
    use axum::extract::{Path as UrlPath, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, put};
    use serde::Deserialize;

    use super::*;

    const TOKEN: &str = "maintainer-token-of-at-least-32-characters";

    /// Each `PUT` the maintainer API took: filter and ids.
    type Puts = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    fn record(i: usize, url: &str) -> PageRecord {
        PageRecord {
            id: common::canonical_page_id(url).unwrap(),
            url: url.to_owned(),
            crawled_at: i as u64,
            etag: None,
            last_modified: None,
        }
    }

    #[derive(Deserialize)]
    struct Params {
        limit: usize,
        after_crawled_at: Option<u64>,
    }

    /// An index answering `GET /pages` from `records` (sorted by `crawled_at`, ids unique) as
    /// the real one pages them, and a maintainer API keeping each `PUT` with its token.
    async fn servers(records: Vec<PageRecord>) -> (String, String, Puts) {
        let records = Arc::new(records);
        let index = axum::Router::new()
            .route(
                "/pages",
                get(|State(records): State<Arc<Vec<PageRecord>>>, Query(p): Query<Params>| async move {
                    let start = p.after_crawled_at.map_or(0, |at| at as usize + 1);
                    let end = (start + p.limit).min(records.len());
                    Json(records[start.min(end)..end].to_vec())
                }),
            )
            .with_state(records);
        let puts = Arc::new(Mutex::new(Vec::new()));
        let maintainer = axum::Router::new()
            .route(
                "/filters/{filter}/reference",
                put(
                    |State(puts): State<Puts>,
                     UrlPath(filter): UrlPath<String>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        if headers.get("authorization").and_then(|v| v.to_str().ok())
                            != Some(&format!("Bearer {TOKEN}"))
                        {
                            return StatusCode::UNAUTHORIZED;
                        }
                        let ids = serde_json::from_value(body["ids"].clone()).unwrap();
                        puts.lock().unwrap().push((filter, ids));
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(Arc::clone(&puts));
        let serve = |router: axum::Router| async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            url
        };
        (serve(index).await, serve(maintainer).await, puts)
    }

    #[tokio::test]
    async fn articles_the_filters_hold_become_reference_sets_and_unchanged_sets_are_not_resent() {
        let held = "https://en.wikipedia.org/wiki/Held_article";
        let friendly = "https://de.wikipedia.org/wiki/Freundlich";
        // Over one batch of pages, so the round has to page through the list.
        let mut records: Vec<PageRecord> = (0..PAGE_BATCH + 5)
            .map(|i| record(i, &format!("https://example.org/page/{i}")))
            .collect();
        let n = records.len();
        records.push(record(n, held));
        records.push(record(n + 1, friendly));
        // Same Shinigami id as `held`, but not an article: another namespace, and another site.
        records.push(record(
            n + 2,
            "https://en.wikipedia.org/wiki/Talk:Held_article",
        ));
        records.push(record(n + 3, "https://example.org/wiki/Held_article"));
        records.push(record(n + 4, "https://en.wikipedia.org/wiki/Unlisted"));
        // A whole site (the registrable domain), a profile, and a subdomain whose id is not
        // the registrable domain.
        records.push(record(n + 5, "https://www.example.net/a/b"));
        records.push(record(n + 6, "https://twitter.com/SomeOne/status/1"));
        records.push(record(n + 7, "https://blog.example.net/x"));
        let (index, maintainer, puts) = servers(records).await;
        let filters = [
            Filter::holding(
                &[
                    "wikipedia.org/wiki/held_article",
                    "example.net",
                    "twitter.com/someone",
                    "blog.example.net",
                ],
                4096,
            ),
            Filter::holding(&["wikipedia.org/wiki/freundlich"], 4096),
        ];
        let mut import = Import::with_filters(&index, &maintainer, TOKEN.into(), filters);

        let round = import.round().await.unwrap();
        assert_eq!(round.pages, n + 8);
        assert_eq!(round.tested, n + 8 - 1, "all but the Talk page have an id");
        assert_eq!(round.articles, 3);
        assert_eq!(round.labelled, [4, 1]);
        assert_eq!(round.sent, 2);
        let sent = puts.lock().unwrap().clone();
        assert_eq!(
            sent,
            [
                (
                    "transphobic".to_owned(),
                    vec![
                        "domain:example.net".to_owned(),
                        "page:blog.example.net/x".to_owned(),
                        "page:en.wikipedia.org/wiki/Held_article".to_owned(),
                        "page:twitter.com/SomeOne/status/1".to_owned(),
                    ]
                ),
                (
                    "trans-friendly".to_owned(),
                    vec!["page:de.wikipedia.org/wiki/Freundlich".to_owned()]
                ),
            ]
        );

        let again = import.round().await.unwrap();
        assert_eq!((again.labelled, again.sent), ([4, 1], 0));
        assert_eq!(puts.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_wrong_token_fails_the_round_and_an_index_without_articles_sends_nothing() {
        let records = vec![record(0, "https://en.wikipedia.org/wiki/Held_article")];
        let (index, maintainer, puts) = servers(records).await;
        let filters = || {
            [
                Filter::holding(&["wikipedia.org/wiki/held_article"], 4096),
                Filter::holding(&[], 4096),
            ]
        };
        let mut wrong = Import::with_filters(&index, &maintainer, "wrong".into(), filters());
        let err = wrong.round().await.unwrap_err();
        assert!(err.contains("401"), "{err}");

        let (index, maintainer, _) = servers(vec![record(0, "https://example.org/")]).await;
        let mut empty = Import::with_filters(&index, &maintainer, TOKEN.into(), filters());
        let round = empty.round().await.unwrap();
        assert_eq!((round.articles, round.sent), (0, 0));
        assert!(puts.lock().unwrap().is_empty());
    }
}
