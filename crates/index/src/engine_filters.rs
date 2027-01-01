//! The engine's filters on the index (D0052): label releases with their default roles and
//! the local overrides go to the ranking; block releases purge the public index, so
//! pages no running crawler knows of, such as those ingested before a crawler restart, go too.
//! The filters the engine marks `in_index` are held as terms in the public index (D0045).

use std::collections::HashMap;
use std::sync::Arc;

use common::Tier;
use common::subscription::{self, EngineFilters, LocalFilter, LocalPoll};

use crate::blocking::ended;
use crate::own_filters::OwnFilters;
use crate::ranking::Ranking;
use crate::store::Store;
use crate::store::filters::{Memberships, Termed};

/// The index takes both tiers from the engine: label filters to rank, block filters to purge.
pub const TIERS: [Tier; 2] = [Tier::Label, Tier::Block];

/// Polls the engine at once and then every `filters.every`, for ever. The first poll fetches
/// every block release, so a restarted index purges what the releases hold.
pub async fn follow_engine(
    ranking: Arc<Ranking>,
    public: Arc<Store>,
    own: Arc<OwnFilters>,
    http: reqwest::Client,
    filters: EngineFilters,
) {
    let mut held = HashMap::new();
    loop {
        let polled = poll_engine(&ranking, &public, &own, &http, &filters, &held).await;
        match polled {
            Ok(filters) => held = filters,
            Err(err) => tracing::warn!("filters from the engine: {err}"),
        }
        tokio::time::sleep(filters.every).await;
    }
}

/// One poll: the ranking takes the label filters and overrides, each block release whose Bloom
/// filter arrived in this poll purges the public index of the ids that test positive, and the
/// filters held as terms are brought in line with their membership. Returns the filters to hold
/// for the next poll.
pub async fn poll_engine(
    ranking: &Ranking,
    public: &Arc<Store>,
    own: &Arc<OwnFilters>,
    http: &reqwest::Client,
    filters: &EngineFilters,
    held: &HashMap<String, LocalFilter>,
) -> Result<HashMap<String, LocalFilter>, String> {
    let mut polled =
        subscription::poll_local(http, &filters.url, &TIERS, held, filters.label_cap).await?;
    ranking.set_labels(&polled);
    purge(public, &mut polled).await;
    terms(public, own, &polled).await;
    Ok(polled.filters)
}

/// Purges the public index with each block release whose Bloom filter arrived in `polled`. A
/// release whose purge failed is taken out of `polled`, so the next poll fetches it again and
/// retries.
async fn purge(public: &Arc<Store>, polled: &mut LocalPoll) {
    // By the name this node holds each filter under, which differs from the manifest's for a
    // second host's filter of a name already subscribed (D0056).
    let (names, new_blocks): (Vec<String>, Vec<_>) = polled
        .filters
        .iter()
        .filter(|(_, filter)| filter.tier == Tier::Block)
        .filter_map(|(name, filter)| {
            let bloom = filter.bloom.as_ref()?;
            polled
                .new
                .iter()
                .any(|new| Arc::ptr_eq(new, bloom))
                .then(|| (name.clone(), Arc::clone(bloom)))
        })
        .unzip();
    if new_blocks.is_empty() {
        return;
    }
    let store = Arc::clone(public);
    // Commits fsync, so the purge runs off the async workers.
    let purged = tokio::task::spawn_blocking(move || {
        store.purge(|id| new_blocks.iter().any(|bloom| bloom.contains(id)))
    })
    .await;
    let failed = match purged {
        Ok(Ok(0)) => None,
        Ok(Ok(pages)) => {
            tracing::info!(pages, "purged by a new block release");
            None
        }
        Ok(Err(err)) => Some(err.to_string()),
        Err(err) => Some(format!("purge task {}", ended(&err))),
    };
    if let Some(err) = failed {
        tracing::error!("purge after a block release failed: {err}");
        // Not held, so the next poll fetches the release again and retries the purge.
        for name in names {
            polled.filters.remove(&name);
        }
    }
}

/// Holds the filters of `polled` the engine marked `in_index` as terms (D0045): one of the
/// node's own filters by the entries its filters service sent (`own`), any other by its Bloom
/// filter, with its domains among the index's. A filter whose membership changed since the last
/// poll, or that is new, is reconciled; its terms are used by searches once that is done.
async fn terms(public: &Arc<Store>, own: &Arc<OwnFilters>, polled: &LocalPoll) {
    let held: Vec<_> = polled
        .filters
        .values()
        .filter_map(|filter| Some((filter.term.clone()?, filter.bloom.clone())))
        .collect();
    let (store, own) = (Arc::clone(public), Arc::clone(own));
    // Domain scans and rebuilds read and write the index, so they run off the async workers.
    let task = tokio::task::spawn_blocking(move || -> tantivy::Result<()> {
        let earlier = store.memberships();
        let mut termed: Vec<Termed> = Vec::new();
        for (term, bloom) in held {
            if termed.iter().any(|filter| filter.term == term) {
                continue;
            }
            let (key, name) = term.split_once('/').unwrap_or_default();
            let filter = match (own.get(key, name), bloom) {
                (Some(entries), _) => Termed::from_ids(term, &entries),
                (None, Some(bloom)) => {
                    let domains = store.domains_held(&bloom)?;
                    Termed::from_bloom(term, bloom, domains)
                }
                (None, None) => continue,
            };
            let earlier = earlier.get(&filter.term);
            termed.push(filter.after(earlier));
        }
        let pending: Vec<String> = termed
            .iter()
            .filter(|filter| !filter.applied())
            .map(|filter| filter.term.clone())
            .collect();
        store.set_memberships(Memberships::new(termed));
        for term in pending {
            // `None` is logged by `reconcile`; the filter is tried again at the next poll.
            if let Some(rebuilt) = store.reconcile(&term)? {
                if rebuilt > 0 {
                    tracing::info!(filter = term, rebuilt, "pages rebuilt for a filter's terms");
                }
                if let Some(filter) = store.memberships().get(&term) {
                    filter.mark_applied();
                }
            }
        }
        Ok(())
    });
    match task.await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::error!("filter terms not brought in line: {err}"),
        Err(err) => tracing::error!("filter terms task {}", ended(&err)),
    }
}

#[cfg(test)]
mod tests {
    use common::{Role, SearchResponse};

    use common::bloom::{self, Bloom};
    use common::releases::{BLOCK_FP_ONE_IN, LABEL_TIER_MAX_BYTES};
    use common::{IndexStats, OwnFilters as OwnFiltersBody, SubscribedRelease, signing};

    use super::*;
    use crate::testutil::{
        every_50_ms, page, release, spawn_engine, spawn_engine_named, spawn_engine_with,
        spawn_owning, spawn_stores, until,
    };

    /// A block-tier release of `ids`, as the filters service builds it.
    fn block_release(ids: &[&str]) -> Bloom {
        let manifest = common::ReleaseManifest {
            filter: "slop".into(),
            tier: common::Tier::Block,
            version: 1,
            expires_at: u64::MAX,
            n: 100,
            fp_one_in: BLOCK_FP_ONE_IN,
            // Fixed, so that the filter never holds by chance what it was not given.
            seed: "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc".to_owned(),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        };
        bloom::build(manifest, ids, LABEL_TIER_MAX_BYTES).unwrap()
    }

    #[tokio::test]
    async fn a_block_release_purges_public_pages_no_crawler_knew_of() {
        let (node, public, _private, ranking) = spawn_stores(1).await;
        // Ingested before the release, as by a crawler that restarted since and so knows none
        // of them.
        for url in [
            "https://mixed.test/slop",
            "https://mixed.test/fine",
            "https://www.culled.test/a",
            "https://culled.test/b",
            "https://other.test/c",
        ] {
            node.ingest("/documents", &page(url, "word")).await;
            node.ingest("/private/documents", &page(url, "word")).await;
        }
        let blocks = block_release(&["page:mixed.test/slop", "domain:culled.test"]);
        // A favor filter holding the same ids purges nothing.
        let favor = release("useful", 1, &["page:other.test/c", "domain:mixed.test"]);
        let engine = spawn_engine(vec![(None, blocks), (Some(Role::Favor), favor)], vec![]).await;
        tokio::spawn(follow_engine(
            ranking,
            public,
            OwnFilters::none(),
            reqwest::Client::new(),
            every_50_ms(&engine),
        ));
        let urls = async |path: &str| -> Vec<String> {
            let mut urls: Vec<String> = node
                .search(path, "word")
                .await
                .results
                .into_iter()
                .map(|r| r.url)
                .collect();
            urls.sort();
            urls
        };
        let left = ["https://mixed.test/fine", "https://other.test/c"];
        until(async || urls("/search").await == left).await;
        assert_eq!(urls("/private/search").await.len(), 5, "public index only");
    }

    /// A second host's filters of names already subscribed reach the index under the local names
    /// the engine gives them (D0056): their block release purges, and a search chooses
    /// a label by its local name.
    #[tokio::test]
    async fn filters_held_under_a_local_name_purge_and_are_chosen_by_it() {
        let (node, public, _private, ranking) = spawn_stores(1).await;
        for (url, text) in [
            ("https://blocked.test/a", "word"),
            ("https://plain.test/a", "word word"),
            ("https://label.test/a", "word"),
        ] {
            node.ingest("/documents", &page(url, text)).await;
        }
        let engine = spawn_engine_named(
            vec![
                (
                    None,
                    block_release(&["page:blocked.test/a"]),
                    Some("slop-2"),
                ),
                (
                    None,
                    release("friendly", 1, &["page:label.test/a"]),
                    Some("friendly-2"),
                ),
            ],
            vec![],
        )
        .await;
        tokio::spawn(follow_engine(
            ranking,
            public,
            OwnFilters::none(),
            reqwest::Client::new(),
            every_50_ms(&engine),
        ));
        let urls = async || -> Vec<String> {
            let url = format!("{}/search?q=word&favor=friendly-2&disfavor=", node.base);
            let response: SearchResponse = node
                .http
                .get(url)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            response.results.into_iter().map(|r| r.url).collect()
        };
        until(async || urls().await == ["https://label.test/a", "https://plain.test/a"]).await;
    }

    /// A release of `bloom` as the engine serves it, holder `key`, `in_index` as given.
    fn served(
        default_role: Option<Role>,
        bloom: &Bloom,
        key: &str,
        in_index: bool,
    ) -> SubscribedRelease {
        SubscribedRelease {
            default_role,
            manifest: bloom.manifest().clone(),
            local_name: None,
            holder_key: Some(key.to_owned()),
            in_index,
        }
    }

    /// The filters the engine marks `in_index` are held as terms: the node's own filter by the
    /// entries its filters service sent, which win over its Bloom filter, a filter of another
    /// holder by its Bloom filter; a filter not marked is not held. `/stats` shows them once
    /// applied, and a search favors by the terms.
    #[tokio::test]
    async fn filters_marked_in_index_are_held_as_terms_from_entries_or_bloom() {
        let keys = tempfile::TempDir::new().unwrap();
        let key = |name: &str| {
            let key = signing::create(&keys.path().join(name)).unwrap();
            signing::encode_key(&key.verifying_key())
        };
        let (own_key, other_key) = (key("own"), key("other"));
        let dir = tempfile::TempDir::new().unwrap();
        let (node, public, _private, ranking, own) = spawn_owning(dir, 1).await;
        for (url, text) in [
            ("https://a.test/1", "word"),
            ("https://b.test/1", "word word"),
            ("https://c.test/1", "word word word"),
            ("https://d.test/1", "word word word word"),
        ] {
            node.ingest("/documents", &page(url, text)).await;
        }
        let entries = OwnFiltersBody {
            key: own_key.clone(),
            filters: vec![common::OwnFilter {
                filter: "useful".into(),
                version: 9,
                ids: vec!["page:a.test/1".into()],
            }],
        };
        let put = node
            .http
            .put(format!("{}/own-filters", node.base))
            .json(&entries)
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), reqwest::StatusCode::NO_CONTENT);
        let useful = release("useful", 1, &["page:b.test/1"]);
        let friendly = release("friendly", 1, &["page:c.test/1"]);
        let plain = release("plain", 1, &["page:d.test/1"]);
        let engine = spawn_engine_with(
            vec![
                (served(Some(Role::Favor), &useful, &own_key, true), useful),
                (
                    served(Some(Role::Favor), &friendly, &other_key, true),
                    friendly,
                ),
                (served(None, &plain, &other_key, false), plain),
            ],
            vec![],
        )
        .await;
        tokio::spawn(follow_engine(
            ranking,
            public,
            own,
            reqwest::Client::new(),
            every_50_ms(&engine),
        ));
        let stats = async || -> IndexStats {
            let url = format!("{}/stats", node.base);
            node.http
                .get(url)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap()
        };
        until(async || {
            let filters = stats().await.filters;
            // The page counts can follow `applied`, once the index reader sees the rebuilt pages.
            filters.len() == 2 && filters.iter().all(|l| l.applied && l.pages > 0)
        })
        .await;
        let mut filters = stats().await.filters;
        filters.sort_by(|a, b| a.filter.cmp(&b.filter));
        let seen: Vec<_> = filters
            .iter()
            .map(|l| (l.filter.as_str(), l.source.as_str(), l.version, l.pages))
            .collect();
        assert_eq!(
            seen,
            [("friendly", "filter", 1, 1), ("useful", "ids", 9, 1)]
        );
        assert_eq!(filters[1].holder_key, own_key);
        // Both favor filters rank first; `b` is in `useful`'s Bloom filter, not in its entries.
        let urls: Vec<String> = node
            .search("/search", "word")
            .await
            .results
            .into_iter()
            .map(|r| r.url)
            .collect();
        let expected = [
            "https://c.test/1",
            "https://a.test/1",
            "https://d.test/1",
            "https://b.test/1",
        ];
        assert_eq!(urls, expected);
    }

    #[tokio::test]
    async fn own_filters_are_kept_across_a_restart_and_a_bad_key_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().to_owned();
        let (node, _public, _private, _ranking, _own) = spawn_owning(dir, 1).await;
        let put = async |key: &str| {
            let body = OwnFiltersBody {
                key: key.to_owned(),
                filters: vec![common::OwnFilter {
                    filter: "useful".into(),
                    version: 3,
                    ids: vec!["page:a.test/1".into(), "domain:b.test".into()],
                }],
            };
            let url = format!("{}/own-filters", node.base);
            node.http
                .put(url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
        };
        assert_eq!(put("not a key").await, reqwest::StatusCode::BAD_REQUEST);
        let key = signing::encode_key(
            &signing::create(&path.join("filters.key"))
                .unwrap()
                .verifying_key(),
        );
        assert_eq!(put(&key).await, reqwest::StatusCode::NO_CONTENT);
        let again = OwnFilters::load(&path).unwrap();
        let entries = again.get(&key, "useful").unwrap();
        assert_eq!(entries.version, 3);
        assert!(entries.pages.contains("a.test/1") && entries.domains.contains("b.test"));
        assert!(again.get(&key, "other").is_none());
    }
}
