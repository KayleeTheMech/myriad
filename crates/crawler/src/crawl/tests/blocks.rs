//! Block filters, purges and slop shares (D0053, D0043).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::Path;
use axum::routing::{get, put};

use common::bloom::{self, Bloom};
use common::releases::{LABEL_TIER_MAX_BYTES, fp_one_in};
use common::subscription::EngineFilters;
use common::{
    DeleteRequest, FilterEventKind, FilterSet, HostCounts, ReleaseManifest, Role, SlopCount,
    SubscribedRelease, Tier, VerifyOutcome,
};

use super::*;

fn block_release(filter: &str, version: u64, ids: &[String]) -> Bloom {
    release(filter, Tier::Block, version, ids)
}

/// A release of `ids`, built as the filters service builds it.
fn release(filter: &str, tier: Tier, version: u64, ids: &[String]) -> Bloom {
    let manifest = ReleaseManifest {
        filter: filter.into(),
        tier,
        version,
        expires_at: u64::MAX,
        n: 100,
        fp_one_in: fp_one_in(tier),
        // Fixed, so that a test filter never holds by chance what it was not given.
        seed: "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc".to_owned(),
        bloom_sha256: String::new(),
        levels: Vec::new(),
    };
    bloom::build(manifest, ids, LABEL_TIER_MAX_BYTES).unwrap()
}

/// What the engine stand-in serves: releases with their default role. Replaced to publish a new
/// release.
type Served = Arc<Mutex<Vec<(Option<Role>, Bloom)>>>;

/// An engine stand-in on 127.0.0.1:0 serving `GET /filters` and the files.
async fn spawn_engine(served: Served) -> String {
    let ready = Arc::new(AtomicBool::new(true));
    spawn_engine_gated(served, Arc::clone(&ready), ready).await
}

/// [`spawn_engine`] answering 503 to everything while `ready` is false, as an engine that has
/// not started its user API yet, and 503 to the files while `files` is false, as an engine
/// that has not fetched them from the filters service yet.
async fn spawn_engine_gated(
    served: Served,
    ready: Arc<AtomicBool>,
    files: Arc<AtomicBool>,
) -> String {
    let state = (served, ready, files);
    type Gated = (Served, Arc<AtomicBool>, Arc<AtomicBool>);
    let set = |State((served, ready, _)): State<Gated>| async move {
        if !ready.load(Ordering::SeqCst) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let releases = served
            .lock()
            .unwrap()
            .iter()
            .map(|(default_role, filter)| SubscribedRelease {
                default_role: *default_role,
                manifest: filter.manifest().clone(),
                local_name: None,
                holder_key: None,
                in_index: false,
            })
            .collect();
        Ok(axum::Json(FilterSet {
            releases,
            overrides: Vec::new(),
            events: Vec::new(),
        }))
    };
    let file = |State((served, ready, files)): State<Gated>,
                Path((name, kind)): Path<(String, String)>| async move {
        if !ready.load(Ordering::SeqCst) || !files.load(Ordering::SeqCst) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let served = served.lock().unwrap();
        let bloom = served
            .iter()
            .map(|(_, bloom)| bloom)
            .find(|bloom| bloom.manifest().filter == name);
        match (bloom, kind.as_str()) {
            (Some(bloom), "bloom") => Ok(bloom.bloom_bytes().to_vec()),
            _ => Err(StatusCode::NOT_FOUND),
        }
    };
    let router = Router::new()
        .route("/filters", get(set))
        .route("/filters/{filter}/{kind}", get(file))
        .with_state(state);
    format!("http://{}", serve(router).await)
}

/// The index as the crawler sees it: canonical ids of the public pages it holds, every delete
/// request, the slop counts it keeps and every `PUT /slop-counts` body.
#[derive(Default)]
pub(super) struct LiveIndex {
    pub(super) public: BTreeSet<String>,
    private: BTreeSet<String>,
    pub(super) deletes: Vec<DeleteRequest>,
    counts: BTreeMap<String, SlopCount>,
    puts: Vec<BTreeMap<String, SlopCount>>,
    /// `GET /slop-counts` answered.
    gets: usize,
    /// Answer 503 to deletes and slop counts.
    pub(super) down: bool,
    /// Answer 503 to `PUT /slop-counts` once this many were taken.
    puts_until: Option<usize>,
    /// Holds each public ingest after storing the page: notifies `.0`, answers once `.1` is
    /// notified.
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
}

pub(super) type Live = Arc<Mutex<LiveIndex>>;

/// An index stand-in on 127.0.0.1:0 that applies ingests and deletes like the real one.
pub(super) async fn spawn_live_index() -> (String, Live) {
    let live = Live::default();
    let id = |doc: &IngestDocument| common::canonical_page_id(&doc.url).unwrap();
    let router = Router::new()
        .route(
            "/documents",
            post(move |State(live): State<Live>, axum::Json(doc): axum::Json<IngestDocument>| async move {
                let hold = {
                    let mut live = live.lock().unwrap();
                    live.public.insert(id(&doc));
                    live.hold.clone()
                };
                if let Some((arrived, answer)) = hold {
                    arrived.notify_one();
                    answer.notified().await;
                }
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/private/documents",
            post(move |State(live): State<Live>, axum::Json(doc): axum::Json<IngestDocument>| async move {
                live.lock().unwrap().private.insert(id(&doc));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/delete",
            post(|State(live): State<Live>, axum::Json(request): axum::Json<DeleteRequest>| async move {
                let mut live = live.lock().unwrap();
                if live.down {
                    return StatusCode::SERVICE_UNAVAILABLE;
                }
                live.public.retain(|page| {
                    let domain = common::domain_of(&format!("page:{page}")).unwrap_or_default();
                    !request.pages.contains(page)
                        && !request.domains.iter().any(|d| domain == format!("domain:{d}"))
                });
                live.deletes.push(request);
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/slop-counts",
            put(|State(live): State<Live>, axum::Json(counts): axum::Json<BTreeMap<String, SlopCount>>| async move {
                let mut live = live.lock().unwrap();
                if live.down || live.puts_until.is_some_and(|max| live.puts.len() >= max) {
                    return StatusCode::SERVICE_UNAVAILABLE;
                }
                // The index's merge: named hosts replaced, a host with both counts 0 removed.
                for (host, count) in &counts {
                    if *count == SlopCount::default() {
                        live.counts.remove(host);
                    } else {
                        live.counts.insert(host.clone(), *count);
                    }
                }
                live.puts.push(counts);
                StatusCode::NO_CONTENT
            })
            .get(|State(live): State<Live>| async move {
                let mut live = live.lock().unwrap();
                if live.down {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                live.gets += 1;
                Ok(axum::Json(live.counts.clone()))
            }),
        )
        .with_state(Arc::clone(&live));
    (format!("http://{}", serve(router).await), live)
}

/// The shares the index derives from its counts.
fn shares(live: &LiveIndex) -> HashMap<String, f64> {
    live.counts
        .iter()
        .map(|(host, count)| (host.clone(), crate::crawl::blocks::share(*count)))
        .collect()
}

/// Waits up to 10 s for the sync task to bring the index to `done`.
pub(super) async fn until(live: &Live, done: impl Fn(&LiveIndex) -> bool) {
    for _ in 0..200 {
        if done(&live.lock().unwrap()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        done(&live.lock().unwrap()),
        "index never reached the expected state"
    );
}

fn deleted(live: &LiveIndex) -> (BTreeSet<String>, BTreeSet<String>) {
    let pages = live.deletes.iter().flat_map(|d| d.pages.clone()).collect();
    let domains = live
        .deletes
        .iter()
        .flat_map(|d| d.domains.clone())
        .collect();
    (pages, domains)
}

fn host_port(base: &str) -> String {
    base.trim_start_matches("http://").to_owned()
}

fn set<const N: usize>(items: [String; N]) -> BTreeSet<String> {
    items.into_iter().collect()
}

#[tokio::test]
async fn blocked_pages_and_culled_domains_are_never_requested() {
    let (index_url, live) = spawn_live_index().await;
    let (culled, culled_hits) = spawn_site(vec![
        ("/seed", html("culled")),
        ("/linked", html("culled")),
        ("/target", html("culled")),
    ])
    .await;
    let culled = public_base("culled.test", culled);
    let (open, open_hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"/blocked\">b</a><a href=\"/ok\">o</a><a href=\"/to-culled\">r</a>\
                 <a href=\"{culled}/linked\">l</a>"
            )),
        ),
        ("/ok", html("ok")),
        ("/blocked", html("blocked")),
        ("/to-culled", Reply::Redirect(format!("{culled}/target"))),
    ])
    .await;
    let open = public_base("open.test", open);
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release(
            "slop",
            1,
            &[
                format!("page:{}/blocked", host_port(&open)),
                "domain:culled.test".into(),
            ],
        ),
    ));
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    tokio::spawn(Arc::clone(&crawler).sync_index());

    let seeds = vec![url(&format!("{open}/")), url(&format!("{culled}/seed"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 2);
    // Not even robots.txt of the culled domain, nor the blocked page or the redirect target.
    assert_eq!(paths(&culled_hits), Vec::<String>::new());
    assert_eq!(paths(&open_hits), ["/", "/ok", "/robots.txt", "/to-culled"]);

    let open_id = host_port(&open);
    until(&live, |live| {
        shares(live).get("open.test") == Some(&(1.0 / 3.0)) && !deleted(live).1.is_empty()
    })
    .await;
    let live = live.lock().unwrap();
    assert_eq!(
        live.public,
        set([format!("{open_id}/"), format!("{open_id}/ok")])
    );
    // The culled domain's pages go with the domain; a host first met after its cull has no
    // share, as it never has a page in the index.
    let (pages, domains) = deleted(&live);
    assert_eq!(pages, set([format!("{open_id}/blocked")]));
    assert_eq!(domains, set(["culled.test".into()]));
    assert_eq!(
        crawler.slop_shares(),
        HashMap::from([("open.test".into(), 1.0 / 3.0)])
    );
}

#[tokio::test]
async fn a_cascade_release_clears_the_known_pages_a_single_filter_would_block() {
    let (index_url, _live) = spawn_live_index().await;
    let (open, open_hits) = spawn_site(vec![
        ("/", html("<a href=\"/blocked\">b</a><a href=\"/ok\">o</a>")),
        ("/ok", html("ok")),
        ("/blocked", html("blocked")),
    ])
    .await;
    let open = public_base("open.test", open);
    let host = host_port(&open);
    let listed = vec![format!("page:{host}/blocked")];
    let known = vec![
        format!("page:{host}/"),
        format!("page:{host}/ok"),
        "domain:open.test".to_owned(),
    ];
    // A high rate (one in 2) makes level 1 hit a known page now and then: take a seed where it
    // does.
    // The seeds are numbered rather than random, so that every run takes the same one.
    let build = |number: u32, known: &[String]| {
        let manifest = ReleaseManifest {
            filter: "slop".into(),
            tier: Tier::Block,
            version: 1,
            expires_at: u64::MAX,
            n: 10,
            fp_one_in: 2,
            seed: format!("{number:0>42}A"),
            bloom_sha256: String::new(),
            levels: Vec::new(),
        };
        bloom::build_cascade(manifest, &listed, known, 0).unwrap()
    };
    let cascade = (0..500)
        .map(|number| build(number, &known))
        .find(|filter| filter.level_count() > 1)
        .expect("a seed whose level 1 holds a known page");
    let level_1_only = Bloom::new(
        {
            let mut manifest = cascade.manifest().clone();
            manifest.levels.clear();
            manifest
        },
        {
            let bytes = cascade.bloom_bytes();
            let (m, _) = bloom::size(10, 2);
            bytes[..m.div_ceil(8) as usize].to_vec()
        },
        0,
    )
    .unwrap();
    assert!(known.iter().any(|id| level_1_only.contains(id)));
    assert!(known.iter().all(|id| !cascade.contains(id)));

    let served = Served::default();
    served.lock().unwrap().push((None, cascade));
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    tokio::spawn(Arc::clone(&crawler).sync_index());
    let seeds = vec![url(&format!("{open}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 2);
    assert_eq!(paths(&open_hits), ["/", "/ok", "/robots.txt"]);
}

#[tokio::test]
async fn the_useful_label_is_held_for_the_crawl_order_and_blocks_nothing() {
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        release("useful", Tier::Label, 1, &["domain:good.test".into()]),
    ));
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler("http://index.test");
    assert!(crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await);
    let useful = crawler.useful.read().unwrap().clone().expect("held");
    assert!(useful.contains("domain:good.test"));
    assert!(crawler.blocks.read().unwrap().is_empty());
}

#[tokio::test]
async fn links_into_a_culled_domain_add_no_hosts_pages_or_deletes() {
    let (index_url, live) = spawn_live_index().await;
    // One page links to as many made-up hosts of a culled domain as fit; each is refused
    // without a request.
    let links: String = (0..2_000)
        .map(|n| format!("<a href=\"http://h{n}.culled.test/p{n}\">x</a>"))
        .collect();
    let (site, _) = spawn_site(vec![("/", html(&links))]).await;
    let base = public_base("linker.test", site);
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &["domain:culled.test".into()]),
    ));
    let engine = spawn_engine(served).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&format!("{base}/"))], Scope::Public)
            .await,
        1
    );
    assert!(crawler.slop_shares().is_empty());
    // The linking page alone is recorded.
    assert_eq!(crawler.slop_held(), (1, 1));
    assert!(crawler.flush().await);
    let live = live.lock().unwrap();
    assert_eq!(
        deleted(&live),
        (BTreeSet::new(), set(["culled.test".into()]))
    );
}

#[tokio::test]
async fn a_new_release_purges_indexed_pages_and_later_crawls_skip_them() {
    let (index_url, live) = spawn_live_index().await;
    let (keep, keep_hits) = spawn_site(vec![
        ("/", html("<a href=\"/a\">a</a><a href=\"/b\">b</a>")),
        ("/a", html("a")),
        ("/b", html("b")),
    ])
    .await;
    let keep = public_base("keep.test", keep);
    let (gone, gone_hits) =
        spawn_site(vec![("/", html("<a href=\"/x\">x</a>")), ("/x", html("x"))]).await;
    let gone = public_base("gone.test", gone);
    let served = Served::default();
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    tokio::spawn(Arc::clone(&crawler).sync_index());
    let seeds = || vec![url(&format!("{keep}/")), url(&format!("{gone}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds(), Scope::Public).await, 5);
    let keep_id = host_port(&keep);
    assert_eq!(live.lock().unwrap().public.len(), 5);

    // The first crawl ends before any tag exists; the release then purges what it holds.
    served.lock().unwrap().push((
        None,
        block_release(
            "slop",
            1,
            &[format!("page:{keep_id}/a"), "domain:gone.test".into()],
        ),
    ));
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    until(&live, |live| {
        live.public == set([format!("{keep_id}/"), format!("{keep_id}/b")])
            && shares(live).len() == 2
    })
    .await;
    {
        let live = live.lock().unwrap();
        let (pages, domains) = deleted(&live);
        assert_eq!(pages, set([format!("{keep_id}/a")]));
        assert_eq!(domains, set(["gone.test".into()]));
        assert_eq!(
            shares(&live),
            HashMap::from([("keep.test".into(), 1.0 / 3.0), ("gone.test".into(), 1.0)])
        );
    }

    // After the release: no request to the blocked page or the culled domain, re-fetch included.
    let (keep_before, gone_before) = (paths(&keep_hits).len(), paths(&gone_hits).len());
    Arc::clone(&crawler).crawl(seeds(), Scope::Public).await;
    let page_a = format!("{keep}/a");
    let gone_page = format!("{gone}/x");
    assert_eq!(
        crawler.verify(&page_a, "a", false).await,
        VerifyOutcome::Unverifiable
    );
    assert_eq!(
        crawler.verify(&gone_page, "x", false).await,
        VerifyOutcome::Unverifiable
    );
    let keep_after = paths(&keep_hits);
    assert_eq!(keep_after.len(), keep_before + 2, "{keep_after:?}");
    assert_eq!(keep_after.iter().filter(|path| *path == "/a").count(), 1);
    assert_eq!(paths(&gone_hits).len(), gone_before);

    // A newer version of the filter is fetched and purges again; the old entries stay blocked.
    served.lock().unwrap()[0].1 = block_release(
        "slop",
        2,
        &[
            format!("page:{keep_id}/a"),
            format!("page:{keep_id}/b"),
            "domain:gone.test".into(),
        ],
    );
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    until(&live, |live| live.public == set([format!("{keep_id}/")])).await;
    until(&live, |live| {
        shares(live).get("keep.test") == Some(&(2.0 / 3.0))
    })
    .await;
}

#[tokio::test]
async fn block_filters_apply_to_the_public_scope_only() {
    let (index_url, live) = spawn_live_index().await;
    let (site, hits) =
        spawn_site(vec![("/", html("<a href=\"/a\">a</a>")), ("/a", html("a"))]).await;
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release(
            "slop",
            1,
            &["domain:127.0.0.1".into(), format!("page:{site}/a")],
        ),
    ));
    // Label filters are the index's and the engine's, never the crawler's.
    let favor = release("useful", Tier::Label, 1, &[format!("page:{site}/")]);
    served.lock().unwrap().push((Some(Role::Favor), favor));
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 2);
    assert_eq!(paths(&hits), ["/", "/a", "/robots.txt"]);
    assert_eq!(live.lock().unwrap().private.len(), 2);
    assert!(crawler.slop_shares().is_empty());

    let (open, open_hits) = spawn_site(vec![("/", html("x"))]).await;
    let open = public_base("favored.test", open);
    served.lock().unwrap()[1].1 = release(
        "useful",
        Tier::Label,
        2,
        &[format!("page:{}/", host_port(&open))],
    );
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    let seeds = vec![url(&format!("{open}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 1);
    assert_eq!(paths(&open_hits), ["/", "/robots.txt"]);
}

#[tokio::test]
async fn deletes_and_slop_counts_wait_while_the_index_refuses_them() {
    let (index_url, live) = spawn_live_index().await;
    let (site, _) = spawn_site(vec![("/", html("<a href=\"/x\">x</a>")), ("/x", html("x"))]).await;
    let base = public_base("later.test", site);
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &[format!("page:{}/x", host_port(&base))]),
    ));
    let engine = spawn_engine(served).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    live.lock().unwrap().down = true;
    Arc::clone(&crawler)
        .crawl(vec![url(&format!("{base}/"))], Scope::Public)
        .await;
    assert!(!crawler.flush().await);
    assert!(live.lock().unwrap().deletes.is_empty());
    // Still pending, so the next round sends them.
    live.lock().unwrap().down = false;
    assert!(crawler.flush().await);
    let live = live.lock().unwrap();
    assert_eq!(deleted(&live).0, set([format!("{}/x", host_port(&base))]));
    let counts = BTreeMap::from([(
        "later.test".to_owned(),
        SlopCount {
            blocked: 1,
            ingested: 1,
        },
    )]);
    assert_eq!(live.puts, [counts]);
    assert_eq!(live.gets, 1);
}

#[tokio::test]
async fn a_release_taken_while_the_ingest_runs_deletes_the_page() {
    let (index_url, live) = spawn_live_index().await;
    let (arrived, answer) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    live.lock().unwrap().hold = Some((Arc::clone(&arrived), Arc::clone(&answer)));
    let (site, _) = spawn_site(vec![("/", html("late"))]).await;
    let base = public_base("late.test", site);
    let served = Served::default();
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    let crawl =
        tokio::spawn(Arc::clone(&crawler).crawl(vec![url(&format!("{base}/"))], Scope::Public));

    // The release arrives after the check before the POST and before the index answers, so the
    // purge cannot find the page among the ingested ones; the check after the POST must.
    arrived.notified().await;
    let page = format!("{}/", host_port(&base));
    served
        .lock()
        .unwrap()
        .push((None, block_release("slop", 1, &[format!("page:{page}")])));
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    answer.notify_one();
    assert_eq!(crawl.await.unwrap(), 0);
    assert!(crawler.flush().await);
    let live = live.lock().unwrap();
    assert!(live.public.is_empty(), "{:?}", live.public);
    assert_eq!(deleted(&live).0, set([page]));
    assert_eq!(
        crawler.slop_shares(),
        HashMap::from([("late.test".into(), 1.0)])
    );
}

#[tokio::test]
async fn a_peer_result_held_while_its_enrichment_runs_is_deleted_without_an_event_or_a_count() {
    let (index_url, live) = spawn_live_index().await;
    let (arrived, answer) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    live.lock().unwrap().hold = Some((Arc::clone(&arrived), Arc::clone(&answer)));
    let (site, _) = spawn_site(vec![("/", html("late"))]).await;
    let base = public_base("peer-late.test", site);
    let served = Served::default();
    let engine = spawn_engine(Arc::clone(&served)).await;
    let config = Config {
        enrich_from_peers: true,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    let verify = tokio::spawn({
        let crawler = Arc::clone(&crawler);
        let page = format!("{base}/");
        async move { crawler.verify(&page, "late", false).await }
    });

    // As for a crawled page, the release lands between the checks before and after the POST.
    arrived.notified().await;
    let page = format!("{}/", host_port(&base));
    served
        .lock()
        .unwrap()
        .push((None, block_release("slop", 1, &[format!("page:{page}")])));
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    answer.notify_one();
    assert_eq!(verify.await.unwrap(), common::VerifyOutcome::Pass);
    assert!(crawler.flush().await);
    {
        let live = live.lock().unwrap();
        assert!(live.public.is_empty(), "{:?}", live.public);
        assert_eq!(deleted(&live).0, set([page]));
    }
    // The URL came from a user's query: no event, no host in the status table, no share.
    assert_eq!(events(&crawler), Vec::new());
    assert!(crawler.status().public.hosts.is_empty());
    assert!(crawler.slop_shares().is_empty());
}

#[tokio::test]
async fn a_restarted_crawler_continues_from_the_index_counts_and_counts_no_page_twice() {
    let (index_url, live) = spawn_live_index().await;
    let (site, _) = spawn_site(vec![
        ("/", html("<a href=\"/x\">x</a><a href=\"/y\">y</a>")),
        ("/x", html("x")),
        ("/y", html("y")),
    ])
    .await;
    let base = public_base("restart.test", site);
    let count = |blocked, ingested| SlopCount { blocked, ingested };
    // Counts of an earlier run, of a host this run does not meet.
    live.lock()
        .unwrap()
        .counts
        .insert("earlier.test".into(), count(4, 4));
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &[format!("page:{}/x", host_port(&base))]),
    ));
    let engine = spawn_engine(served).await;
    let run = || async {
        let crawler = crawler(&index_url);
        crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
        Arc::clone(&crawler)
            .crawl(vec![url(&format!("{base}/"))], Scope::Public)
            .await;
        crawler
    };
    let first = run().await;
    assert!(first.flush().await);
    let expected = BTreeMap::from([
        ("earlier.test".to_owned(), count(4, 4)),
        ("restart.test".to_owned(), count(1, 2)),
    ]);
    assert_eq!(live.lock().unwrap().counts, expected);
    assert_eq!(live.lock().unwrap().gets, 1);

    // A new crawler, as after a restart, meets the same pages again: the index keeps 1 and 2,
    // not 2 and 4. Its first send waits for the index's counts.
    let second = run().await;
    live.lock().unwrap().down = true;
    assert!(!second.flush().await);
    live.lock().unwrap().down = false;
    assert!(second.flush().await);
    assert_eq!(live.lock().unwrap().counts, expected);
    assert_eq!(live.lock().unwrap().gets, 2);
    assert_eq!(
        second.slop_shares(),
        HashMap::from([
            ("earlier.test".to_owned(), 0.5),
            ("restart.test".to_owned(), 1.0 / 3.0)
        ])
    );
    // A page beyond the earlier count counts on; only the touched host is sent, and the counts
    // are not asked for again.
    second.count_page(&url(&format!("{base}/new")), false);
    assert!(second.flush().await);
    let live = live.lock().unwrap();
    assert_eq!(
        live.puts.last().unwrap(),
        &BTreeMap::from([("restart.test".to_owned(), count(1, 3))])
    );
    assert_eq!(live.counts["earlier.test"], count(4, 4));
    assert_eq!(live.gets, 2);
}

#[tokio::test]
async fn slop_counts_go_in_batches_of_5000_hosts_and_a_failed_batch_is_sent_again() {
    let (index_url, live) = spawn_live_index().await;
    let crawler = crawler(&index_url);
    for n in 0..12_000 {
        crawler.count_page(&url(&format!("http://h{n}.batch.test/")), true);
    }
    // A host without a blocked page is not sent: its share is 0 and the index holds nothing.
    crawler.count_page(&url("http://clean.test/"), false);
    live.lock().unwrap().puts_until = Some(1);
    assert!(!crawler.flush().await);
    assert_eq!(live.lock().unwrap().counts.len(), 5_000);
    live.lock().unwrap().puts_until = None;
    assert!(crawler.flush().await);
    let live = live.lock().unwrap();
    let sizes: Vec<usize> = live.puts.iter().map(BTreeMap::len).collect();
    assert_eq!(sizes, [5_000, 5_000, 2_000]);
    assert_eq!(live.counts.len(), 12_000);
    assert!(live.counts.values().all(|c| *c
        == SlopCount {
            blocked: 1,
            ingested: 0
        }));
    assert_eq!(live.gets, 1);
}

#[tokio::test]
async fn slop_counts_remember_at_most_max_seen_links_pages_and_keep_counting_the_rest() {
    let (index_url, live) = spawn_live_index().await;
    let (site, _) = spawn_site(vec![
        (
            "/",
            html(
                "<a href=\"/1\">1</a><a href=\"/2\">2</a><a href=\"/3\">3</a><a href=\"/4\">4</a>",
            ),
        ),
        ("/1", html("1")),
        ("/2", html("2")),
        ("/3", html("3")),
        ("/4", html("4")),
    ])
    .await;
    let base = public_base("bounded.test", site);
    let id = host_port(&base);
    let served = Served::default();
    let engine = spawn_engine(Arc::clone(&served)).await;
    // One worker ingests in queue order, so `/` and `/1` are the pages forgotten.
    let config = Config {
        max_seen_links: NonZeroUsize::new(3).unwrap(),
        public_workers: NonZeroUsize::MIN,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = || vec![url(&format!("{base}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds(), Scope::Public).await, 5);
    assert_eq!(crawler.slop_held(), (3, 5));

    // A release holding a remembered and a forgotten page: the remembered one moves to blocked
    // and is deleted; the forgotten one stays counted as ingested, left to the index's purge.
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &[format!("page:{id}/1"), format!("page:{id}/4")]),
    ));
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    assert!(crawler.flush().await);
    assert_eq!(deleted(&live.lock().unwrap()).0, set([format!("{id}/4")]));
    assert_eq!(
        crawler.slop_shares(),
        HashMap::from([("bounded.test".into(), 1.0 / 5.0)])
    );

    // Ingested again, remembered pages are not counted twice.
    for page in ["/2", "/3"] {
        assert!(crawler.ingested(&url(&format!("{base}{page}")), false));
    }
    assert_eq!(
        crawler.slop_shares(),
        HashMap::from([("bounded.test".into(), 1.0 / 5.0)])
    );

    // Both records stay bounded however many pages are ingested.
    let recent = crate::crawl::blocks::RECENT_IDS;
    for n in 0..recent {
        assert!(crawler.ingested(&url(&format!("http://many.test/{n}")), false));
    }
    assert_eq!(crawler.slop_held(), (3, recent));
}

fn engine_filters(url: &str, wait: Duration) -> EngineFilters {
    EngineFilters {
        url: url.to_owned(),
        every: Duration::from_secs(60),
        wait,
        label_cap: LABEL_TIER_MAX_BYTES,
    }
}

#[tokio::test]
async fn the_first_poll_waits_for_an_engine_that_is_not_ready_yet() {
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &["page:early.test/x".into()]),
    ));
    let ready = Arc::new(AtomicBool::new(false));
    let engine = spawn_engine_gated(served, Arc::clone(&ready), Arc::clone(&ready)).await;
    let crawler = crawler("http://127.0.0.1:9");
    let start = Instant::now();
    let waiting = {
        let crawler = Arc::clone(&crawler);
        tokio::spawn(async move {
            let filters = engine_filters(&engine, Duration::from_secs(30));
            crawler.wait_for_engine(&filters).await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !waiting.is_finished(),
        "returned before the engine answered"
    );
    ready.store(true, Ordering::SeqCst);
    waiting.await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));
    // The crawls that start now refuse the page from their first request.
    assert!(crawler.blocked(&url("http://early.test/x")).is_some());
}

#[tokio::test]
async fn the_first_poll_gives_up_after_the_wait_and_a_later_poll_catches_up() {
    let served = Served::default();
    served
        .lock()
        .unwrap()
        .push((None, block_release("slop", 1, &["page:late.test/x".into()])));
    let ready = Arc::new(AtomicBool::new(false));
    let engine = spawn_engine_gated(served, Arc::clone(&ready), Arc::clone(&ready)).await;
    let crawler = crawler("http://127.0.0.1:9");
    let start = Instant::now();
    crawler
        .wait_for_engine(&engine_filters(&engine, Duration::from_secs(2)))
        .await;
    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(900), "{waited:?}");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    assert!(crawler.blocked(&url("http://late.test/x")).is_none());
    // A wait of 0 tries once.
    let start = Instant::now();
    crawler
        .wait_for_engine(&engine_filters(&engine, Duration::ZERO))
        .await;
    assert!(start.elapsed() < Duration::from_millis(900));
    ready.store(true, Ordering::SeqCst);
    assert!(crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await);
    assert!(crawler.blocked(&url("http://late.test/x")).is_some());
}

#[tokio::test]
async fn the_first_poll_waits_for_the_files_of_the_block_releases_the_engine_names() {
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &["page:files.test/x".into()]),
    ));
    let files = Arc::new(AtomicBool::new(false));
    let engine =
        spawn_engine_gated(served, Arc::new(AtomicBool::new(true)), Arc::clone(&files)).await;
    let crawler = crawler("http://127.0.0.1:9");
    let page = url("http://files.test/x");
    // `/filters` answers with a block release whose files are 503: not an answer (decision I1),
    // so the wait goes on until it ends.
    let start = Instant::now();
    crawler
        .wait_for_engine(&engine_filters(&engine, Duration::from_secs(2)))
        .await;
    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(900), "{waited:?}");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    assert!(crawler.blocked(&page).is_none());
    // Or until the files arrive.
    let start = Instant::now();
    let waiting = {
        let crawler = Arc::clone(&crawler);
        tokio::spawn(async move {
            let filters = engine_filters(&engine, Duration::from_secs(30));
            crawler.wait_for_engine(&filters).await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!waiting.is_finished(), "returned without the files");
    files.store(true, Ordering::SeqCst);
    waiting.await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(crawler.blocked(&page).is_some());
}

#[tokio::test]
async fn a_block_filter_missing_from_one_engine_answer_stays_in_force() {
    let served = Served::default();
    let slop = block_release("slop", 1, &["page:kept.test/x".into()]);
    served.lock().unwrap().push((None, slop.clone()));
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler("http://127.0.0.1:9");
    let page = url("http://kept.test/x");
    let poll = || crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES);
    assert!(poll().await);
    served.lock().unwrap().clear();
    poll().await;
    assert!(crawler.blocked(&page).is_some(), "kept over one answer");
    served.lock().unwrap().push((None, slop));
    poll().await;
    served.lock().unwrap().clear();
    poll().await;
    assert!(crawler.blocked(&page).is_some(), "the count started again");
    poll().await;
    assert!(
        crawler.blocked(&page).is_none(),
        "dropped after two answers in a row"
    );
}

/// Kind, filter and subject of each event in `/status`, oldest first.
fn events(crawler: &Crawler) -> Vec<(FilterEventKind, String, String)> {
    crawler
        .status()
        .events
        .into_iter()
        .map(|event| (event.kind, event.filter, event.subject))
        .collect()
}

#[tokio::test]
async fn status_counts_blocked_pages_per_host_and_lists_culls_and_refused_pages() {
    let (index_url, _) = spawn_live_index().await;
    let (gone, _) = spawn_site(vec![("/", html("<a href=\"/x\">x</a>")), ("/x", html("x"))]).await;
    let gone = public_base("gone-status.test", gone);
    let (open, _) = spawn_site(vec![
        ("/", html("<a href=\"/blocked\">b</a><a href=\"/ok\">o</a>")),
        ("/ok", html("ok")),
        ("/blocked", html("blocked")),
    ])
    .await;
    let open = public_base("open-status.test", open);
    let served = Served::default();
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&format!("{gone}/"))], Scope::Public)
            .await,
        2
    );
    assert!(crawler.status().events.is_empty());
    served.lock().unwrap().push((
        None,
        block_release(
            "slop",
            1,
            &[
                format!("page:{}/blocked", host_port(&open)),
                "domain:gone-status.test".into(),
            ],
        ),
    ));
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    Arc::clone(&crawler)
        .crawl(vec![url(&format!("{open}/"))], Scope::Public)
        .await;

    assert_eq!(
        events(&crawler),
        [
            (
                FilterEventKind::DomainCulled,
                "slop".into(),
                "gone-status.test".into()
            ),
            (
                FilterEventKind::PageBlocked,
                "slop".into(),
                format!("{open}/blocked")
            ),
        ]
    );
    assert!(crawler.status().events.iter().all(|e| e.at >= started));
    let hosts = crawler.status().public.hosts;
    let counts = |fetched, ingested, blocked| HostCounts {
        fetched,
        ingested,
        blocked,
        queued: 0,
    };
    assert_eq!(hosts["gone-status.test"], counts(2, 2, 2));
    assert_eq!(hosts["open-status.test"], counts(2, 2, 1));
}

#[tokio::test]
async fn status_keeps_the_latest_100_block_events() {
    let (index_url, _) = spawn_live_index().await;
    let links = |prefix: &str, n: usize| -> String {
        (0..n)
            .map(|i| format!("<a href=\"http://{prefix}{i}.culled-ring.test/\">x</a>"))
            .collect()
    };
    let (site, _) = spawn_site(vec![
        ("/first", html(&links("a", 100))),
        ("/second", html(&links("b", 50))),
    ])
    .await;
    let base = public_base("ring.test", site);
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("cull", 1, &["domain:culled-ring.test".into()]),
    ));
    let engine = spawn_engine(served).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    for page in ["/first", "/second"] {
        Arc::clone(&crawler)
            .crawl(vec![url(&format!("{base}{page}"))], Scope::Public)
            .await;
    }
    let events = events(&crawler);
    assert_eq!(events.len(), common::FILTER_EVENTS);
    assert!(
        events
            .iter()
            .all(|(kind, filter, _)| *kind == FilterEventKind::PageBlocked && filter == "cull")
    );
    // The oldest 50 of the first crawl went; the second crawl's 50 come last.
    let subjects: Vec<&str> = events.iter().map(|(_, _, s)| s.as_str()).collect();
    assert!(subjects[..50].iter().all(|s| s.starts_with("http://a")));
    let mut second: Vec<&str> = subjects[50..].to_vec();
    second.sort();
    let mut expected: Vec<String> = (0..50)
        .map(|i| format!("http://b{i}.culled-ring.test/"))
        .collect();
    expected.sort();
    assert_eq!(second, expected);
}

#[tokio::test]
async fn a_host_whose_pages_are_no_longer_blocked_gets_a_share_of_zero() {
    let (index_url, live) = spawn_live_index().await;
    let (site, _) = spawn_site(vec![("/", html("<a href=\"/x\">x</a>")), ("/x", html("x"))]).await;
    let base = public_base("unblocked.test", site);
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release("slop", 1, &[format!("page:{}/x", host_port(&base))]),
    ));
    let engine = spawn_engine(Arc::clone(&served)).await;
    let crawler = crawler(&index_url);
    let crawl = || Arc::clone(&crawler).crawl(vec![url(&format!("{base}/"))], Scope::Public);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    assert_eq!(crawl().await, 1);
    assert!(crawler.flush().await);
    assert_eq!(
        shares(&live.lock().unwrap()),
        HashMap::from([("unblocked.test".into(), 0.5)])
    );

    // The next release no longer holds the page, which is ingested on the next crawl.
    served.lock().unwrap()[0].1 = block_release("slop", 2, &["page:other.test/".into()]);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    assert_eq!(crawl().await, 2);
    let zero = HashMap::from([("unblocked.test".into(), 0.0)]);
    assert_eq!(crawler.slop_shares(), zero);
    assert!(crawler.flush().await);
    assert_eq!(shares(&live.lock().unwrap()), zero);
    assert_eq!(crawler.status().public.hosts["unblocked.test"].blocked, 0);
    // A host that never had a blocked page gets no share.
    assert!(crawler.ingested(&url("http://clean.test/"), false));
    assert_eq!(crawler.slop_shares(), zero);
}

/// D0056: a second host's filter of a name already subscribed is held under a local name;
/// it blocks and purges like any, and its events name it as this node holds it.
#[tokio::test]
async fn a_block_release_held_under_a_local_name_blocks_purges_and_names_its_events_so() {
    let (index_url, live) = spawn_live_index().await;
    let (culled, _) = spawn_site(vec![("/", html("culled"))]).await;
    let culled = public_base("local-culled.test", culled);
    let (site, hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"/a\">a</a><a href=\"/b\">b</a><a href=\"{culled}/\">c</a>"
            )),
        ),
        ("/a", html("a")),
        ("/b", html("b")),
    ])
    .await;
    let base = public_base("local.test", site);
    let id = host_port(&base);
    let release = block_release(
        "slop",
        1,
        &[format!("page:{id}/a"), "domain:local-culled.test".into()],
    );
    // An engine serving the host's filter "slop" as this node's "slop-2", files under that name.
    let bloom_bytes = release.bloom_bytes().to_vec();
    let manifest = release.manifest().clone();
    let router = Router::new()
        .route(
            "/filters",
            get(move || {
                let manifest = manifest.clone();
                async move {
                    axum::Json(FilterSet {
                        releases: vec![SubscribedRelease {
                            default_role: None,
                            manifest,
                            local_name: Some("slop-2".into()),
                            holder_key: None,
                            in_index: false,
                        }],
                        overrides: Vec::new(),
                        events: Vec::new(),
                    })
                }
            }),
        )
        .route(
            "/filters/{filter}/{kind}",
            get(
                move |Path((name, kind)): Path<(String, String)>| async move {
                    match (name.as_str(), kind.as_str()) {
                        ("slop-2", "bloom") => Ok(bloom_bytes),
                        _ => Err(StatusCode::NOT_FOUND),
                    }
                },
            ),
        );
    let engine = format!("http://{}", serve(router).await);

    let crawler = crawler(&index_url);
    let seeds = || vec![url(&format!("{base}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds(), Scope::Public).await, 4);
    assert!(crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await);
    // The purge: the held page and the culled domain go to the index's delete.
    assert!(crawler.flush().await);
    assert_eq!(
        deleted(&live.lock().unwrap()),
        (set([format!("{id}/a")]), set(["local-culled.test".into()]))
    );
    // Blocked from now on.
    let before = paths(&hits).len();
    Arc::clone(&crawler).crawl(seeds(), Scope::Public).await;
    let after = paths(&hits);
    assert_eq!(after.len(), before + 2, "{after:?}");
    assert_eq!(after.iter().filter(|path| *path == "/a").count(), 1);
    let names: BTreeSet<String> = events(&crawler)
        .into_iter()
        .map(|(_, filter, _)| filter)
        .collect();
    assert_eq!(names, set(["slop-2".into()]));
    let kinds: BTreeSet<String> = events(&crawler)
        .into_iter()
        .map(|(kind, _, _)| format!("{kind:?}"))
        .collect();
    assert_eq!(kinds, set(["DomainCulled".into(), "PageBlocked".into()]));
}

/// A page or domain a block release names later leaves `/status`' recent pages, the others stay.
#[tokio::test]
async fn a_block_release_arriving_later_drops_its_pages_from_the_recent_list() {
    let (index_url, _live) = spawn_live_index().await;
    let (kept, _) = spawn_site(vec![("/", html("kept")), ("/bad", html("bad"))]).await;
    let (culled, _) = spawn_site(vec![("/", html("culled"))]).await;
    let kept = public_base("kept.test", kept);
    let culled = public_base("culled-later.test", culled);
    let crawler = crawler(&index_url);
    let seeds = vec![
        url(&format!("{kept}/")),
        url(&format!("{kept}/bad")),
        url(&format!("{culled}/")),
    ];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 3);
    let urls = |crawler: &Crawler| -> BTreeSet<String> {
        crawler
            .status()
            .public
            .recent
            .into_iter()
            .map(|page| page.url)
            .collect()
    };
    assert_eq!(urls(&crawler).len(), 3);

    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release(
            "slop",
            1,
            &[
                format!("page:{}/bad", host_port(&kept)),
                "domain:culled-later.test".into(),
            ],
        ),
    ));
    let engine = spawn_engine(served).await;
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    assert_eq!(urls(&crawler), set([format!("{kept}/")]));
}

/// D0055: a cull's sample is of held pages, so the existence check fetches them; the
/// re-fetch check of a peer result still does not.
#[tokio::test]
async fn an_existence_check_fetches_held_pages_and_passes_fails_or_is_unverifiable() {
    let (index_url, live) = spawn_live_index().await;
    let robots = "User-agent: *\nDisallow: /private\n";
    let (site, hits) = spawn_site(vec![
        ("/robots.txt", Reply::Text(robots)),
        ("/held", html("slop")),
        ("/private", html("slop")),
        ("/text", Reply::Text("not html")),
        ("/moved", Reply::Redirect("/held".into())),
    ])
    .await;
    let base = public_base("exists.test", site);
    let (culled, culled_hits) = spawn_site(vec![("/page", html("culled slop"))]).await;
    let culled = public_base("exists-culled.test", culled);
    let served = Served::default();
    served.lock().unwrap().push((
        None,
        block_release(
            "slop",
            1,
            &[
                format!("page:{}/held", host_port(&base)),
                format!("page:{}/gone", host_port(&base)),
                "domain:exists-culled.test".into(),
            ],
        ),
    ));
    let engine = spawn_engine(served).await;
    let crawler = crawler(&index_url);
    crawler.poll_engine(&engine, LABEL_TIER_MAX_BYTES).await;
    let held = format!("{base}/held");
    // The re-fetch check of a peer result refuses a held page without a request, as before.
    assert_eq!(
        crawler.verify(&held, "slop", false).await,
        VerifyOutcome::Unverifiable
    );
    assert_eq!(paths(&hits), Vec::<String>::new());
    for (page, outcome) in [
        (held.clone(), VerifyOutcome::Pass),
        (format!("{base}/moved"), VerifyOutcome::Pass),
        (format!("{culled}/page"), VerifyOutcome::Pass),
        (format!("{base}/gone"), VerifyOutcome::Fail),
        (format!("{base}/private"), VerifyOutcome::Unverifiable),
        (format!("{base}/text"), VerifyOutcome::Unverifiable),
        // A refused address, unlike in the re-fetch check, is not a fail.
        ("http://10.1.2.3/".to_owned(), VerifyOutcome::Unverifiable),
    ] {
        assert_eq!(crawler.exists(&page).await, outcome, "{page}");
    }
    assert_eq!(paths(&culled_hits), ["/page", "/robots.txt"]);
    // `/private` is refused by robots.txt without a request.
    assert!(!paths(&hits).contains(&"/private".to_owned()));

    // Through the route, as the filters service's cull asks; `terms` are ignored.
    let api = spawn_crawler_server(&crawler).await;
    let request = common::VerifyRequest {
        url: held,
        terms: "words not on the page".into(),
        or_fallback: false,
        exists: true,
    };
    let response = reqwest::Client::new()
        .post(format!("{api}/verify"))
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "\"pass\"");
    // Nothing ingested, deleted or counted but the refused address, which the refusals count
    // for every check as for re-fetch checks.
    assert!(live.lock().unwrap().public.is_empty());
    assert!(live.lock().unwrap().deletes.is_empty());
    let mut status = crawler.status();
    assert_eq!(status.public.refused.private, 1);
    status.public.refused = common::Refusals::default();
    assert_eq!(status, CrawlStatus::default());
}
