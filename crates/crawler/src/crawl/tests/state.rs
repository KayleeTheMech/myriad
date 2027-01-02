//! The crawl's saved state (D0036): a restart continues from the frontier, fetch times, counts,
//! robots cache and waiting host seeds of the data directory.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use common::test_support::until;

use super::*;
use crate::crawl::state::{
    Fetched, MAX_STATE_BYTES, PendingSeed, SavedHost, SavedLink, SavedRobots, SavedRules,
    SavedState, VERSION, file_name, read_state, write_state,
};

/// A data directory of its own, not yet created.
fn data_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "myriad-state-{name}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// One public worker, so a held fetch holds the crawl, and a save every 20 ms.
fn state_config(dir: &Path) -> Config {
    Config {
        data_dir: Some(dir.to_path_buf()),
        public_workers: NonZeroUsize::new(1).unwrap(),
        state_save_interval: Duration::from_millis(20),
        ..test_config()
    }
}

fn public_file(dir: &Path) -> PathBuf {
    dir.join(file_name(Scope::Public))
}

/// Paths requested, robots.txt left out.
fn pages_requested(hits: &Hits) -> Vec<String> {
    paths(hits)
        .into_iter()
        .filter(|path| path != "/robots.txt")
        .collect()
}

/// A site whose every page links to `/` and `/p1` to `/p6`; while `hold` is set `/p3` never
/// answers.
async fn spawn_gated_site(hold: Arc<AtomicBool>) -> (SocketAddr, Hits) {
    let hits = Hits::default();
    let body = html(
        r#"<a href="/">top</a><a href="/p1">1</a><a href="/p2">2</a><a href="/p3">3</a>
           <a href="/p4">4</a><a href="/p5">5</a><a href="/p6">6</a>"#,
    );
    let state = (Arc::clone(&hits), body, hold);
    let router = Router::new()
        .fallback(
            |State((hits, body, hold)): State<(Hits, Reply, Arc<AtomicBool>)>, uri: Uri| async move {
                hits.lock()
                    .unwrap()
                    .push((uri.path().to_owned(), Instant::now()));
                if uri.path() == "/robots.txt" {
                    return reply(None);
                }
                if uri.path() == "/p3" && hold.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_secs(3_600)).await;
                }
                reply(Some(body))
            },
        )
        .with_state(state);
    (serve(router).await, hits)
}

/// A crawl of the gated site stopped while `/p3` is in flight, `/p4` to `/p6` wait, and its
/// state is written: `/`, `/p1` and `/p2` are fetched.
struct Stopped {
    dir: PathBuf,
    base: String,
    hits: Hits,
    index_url: String,
    posts: Posts,
}

async fn stopped_mid_crawl(name: &str) -> Stopped {
    let hold = Arc::new(AtomicBool::new(true));
    let (addr, hits) = spawn_gated_site(Arc::clone(&hold)).await;
    let base = public_base(&format!("{name}.test"), addr);
    let (index_url, posts) = spawn_index().await;
    let dir = data_dir(name);
    let first = crawler_with(&index_url, state_config(&dir));
    let seeds = vec![url(&format!("{base}/"))];
    let run = tokio::spawn(Arc::clone(&first).crawl(seeds, Scope::Public));
    until("the saved queue and fetch times", || {
        let saved = first.saved(Scope::Public);
        // The held page's fetch is counted before it is asked for, so the saved counts must show it too.
        let counted: u32 = saved.domains.iter().map(|(_, fetches)| fetches).sum();
        saved.queue.len() == 4 && saved.fetched.len() == 3 && counted == 4
    })
    .await;
    run.abort();
    first.flush_state().await;
    hold.store(false, Ordering::Relaxed);
    hits.lock().unwrap().clear();
    Stopped {
        dir,
        base,
        hits,
        index_url,
        posts,
    }
}

#[tokio::test]
async fn a_restarted_crawl_continues_without_fetching_again() {
    let stopped = stopped_mid_crawl("state-restart").await;
    assert!(
        common::store::read(&public_file(&stopped.dir))
            .unwrap()
            .is_some()
    );
    let second = crawler_with(&stopped.index_url, state_config(&stopped.dir));
    // The same seed as the first run: `make live-demo` again.
    let seeds = vec![url(&format!("{}/", stopped.base))];
    assert_eq!(Arc::clone(&second).crawl(seeds, Scope::Public).await, 4);
    // Only what waited, the held page included; the pages every one of them links back to are
    // not asked for again, and robots.txt came from the saved cache.
    assert_eq!(paths(&stopped.hits), ["/p3", "/p4", "/p5", "/p6"]);
    // The index got each of the seven pages once over both runs.
    let posted: Vec<String> = posted(&stopped.posts)
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    assert_eq!(posted, ["/", "/p1", "/p2", "/p3", "/p4", "/p5", "/p6"]);
    // The counts continue: four fetches before the stop, the held one among them, and four
    // after.
    let counts = second.status().public.hosts;
    assert_eq!(counts.values().map(|host| host.fetched).sum::<u32>(), 8);
}

#[tokio::test]
async fn new_seeds_join_the_saved_queue_and_a_queued_one_is_not_queued_twice() {
    let stopped = stopped_mid_crawl("state-seeds").await;
    let (other, other_hits) = spawn_site(vec![("/new", html("new"))]).await;
    let other_base = public_base("state-seeds-new.test", other);
    let second = crawler_with(&stopped.index_url, state_config(&stopped.dir));
    let seeds = vec![
        url(&format!("{other_base}/new")),
        // Queued by the first run.
        url(&format!("{}/p4", stopped.base)),
        // Fetched by the first run.
        url(&format!("{}/p1", stopped.base)),
    ];
    assert_eq!(Arc::clone(&second).crawl(seeds, Scope::Public).await, 5);
    assert_eq!(
        paths(&stopped.hits),
        ["/p3", "/p4", "/p5", "/p6"],
        "each saved link once, no fetched one"
    );
    assert_eq!(pages_requested(&other_hits), ["/new"]);
}

#[tokio::test]
async fn a_crawl_with_no_seeds_continues_from_the_saved_queue() {
    let stopped = stopped_mid_crawl("state-noseeds").await;
    let second = crawler_with(&stopped.index_url, state_config(&stopped.dir));
    assert!(second.has_saved(Scope::Public));
    assert_eq!(
        Arc::clone(&second).crawl(Vec::new(), Scope::Public).await,
        4
    );
    assert_eq!(paths(&stopped.hits), ["/p3", "/p4", "/p5", "/p6"]);
}

#[tokio::test]
async fn an_unusable_saved_file_is_set_aside_with_a_warning_and_the_crawl_starts_empty() {
    let garbage = [
        ("corrupt", "{\"version\": 1, \"queue\": [".to_owned()),
        ("newer", "{\"version\": 99, \"queue\": []}".to_owned()),
        ("wrong-shape", "{\"version\": 1, \"queue\": 7}".to_owned()),
    ];
    for (name, content) in garbage {
        let (index_url, posts) = spawn_index().await;
        let (addr, hits) = spawn_site(vec![("/", html("fresh"))]).await;
        let base = public_base(&format!("state-{name}.test"), addr);
        let dir = data_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(public_file(&dir), &content).unwrap();
        let warnings = Captured::up_to(tracing::Level::WARN);
        let capture = tracing::subscriber::set_default(warnings.clone());
        let crawler = crawler_with(&index_url, state_config(&dir));
        drop(capture);
        let lines: Vec<String> = warnings
            .lines()
            .into_iter()
            .filter(|line| line.contains("set aside"))
            .collect();
        assert_eq!(lines.len(), 1, "{name}: {lines:?}");
        assert!(lines[0].contains("crawl-state-public.json"), "{name}");
        assert!(lines[0].contains("why="), "{name}: {}", lines[0]);
        let aside = dir.join("crawl-state-public.json.corrupt");
        let aside = common::store::read(&aside).unwrap().unwrap();
        assert_eq!(String::from_utf8(aside).unwrap(), content, "{name}");
        assert!(common::store::read(&public_file(&dir)).unwrap().is_none());
        assert!(!crawler.has_saved(Scope::Public), "{name}");
        let seeds = vec![url(&format!("{base}/"))];
        assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 1);
        assert_eq!(pages_requested(&hits), ["/"], "{name}");
        assert_eq!(posted(&posts).len(), 1);
        // The next save replaces the file with a valid one.
        crawler.flush_state().await;
        assert!(read_state(&public_file(&dir)).is_some(), "{name}");
    }
}

#[tokio::test]
async fn an_unreadable_saved_file_is_not_fatal() {
    let dir = data_dir("unreadable");
    // A directory where the file belongs cannot be read as one.
    std::fs::create_dir_all(public_file(&dir)).unwrap();
    let crawler = crawler_with("http://127.0.0.1:9", state_config(&dir));
    assert!(!crawler.has_saved(Scope::Public));
}

#[tokio::test]
async fn a_file_over_the_size_bound_is_set_aside_unread() {
    let dir = data_dir("oversized");
    std::fs::create_dir_all(&dir).unwrap();
    let file = std::fs::File::create(public_file(&dir)).unwrap();
    file.set_len(MAX_STATE_BYTES as u64 + 1).unwrap();
    let crawler = crawler_with("http://127.0.0.1:9", state_config(&dir));
    assert!(!crawler.has_saved(Scope::Public));
    let aside = dir.join("crawl-state-public.json.corrupt");
    assert!(common::store::read(&aside).unwrap().is_some());
}

fn links(count: usize, base: &str) -> Vec<SavedLink> {
    (0..count)
        .map(|n| SavedLink {
            url: format!("{base}/q{n}"),
            depth: 1,
            hops: 0,
            followed: false,
        })
        .collect()
}

#[tokio::test]
async fn only_as_many_saved_links_as_the_queue_holds_are_loaded() {
    let pages: Vec<(&'static str, Reply)> = ["/q0", "/q1", "/q2", "/q3", "/q4", "/q5", "/q6"]
        .into_iter()
        .map(|path| (path, html("q")))
        .collect();
    let (addr, hits) = spawn_site(pages).await;
    let base = public_base("state-cap.test", addr);
    let (index_url, _) = spawn_index().await;
    let dir = data_dir("cap");
    let state = SavedState {
        version: VERSION,
        queue: links(7, &base),
        ..SavedState::default()
    };
    write_state(&public_file(&dir), &state, MAX_STATE_BYTES).unwrap();
    let config = Config {
        max_queued_links: NonZeroUsize::new(3).unwrap(),
        ..state_config(&dir)
    };
    let crawler = crawler_with(&index_url, config);
    assert_eq!(
        Arc::clone(&crawler).crawl(Vec::new(), Scope::Public).await,
        3
    );
    assert_eq!(pages_requested(&hits), ["/q0", "/q1", "/q2"]);
}

#[test]
fn a_snapshot_keeps_at_most_the_queue_and_fetch_time_caps() {
    let config = Config {
        max_queued_links: NonZeroUsize::new(3).unwrap(),
        max_saved_fetched: 2,
        ..test_config()
    };
    let crawler = Crawler::new("http://127.0.0.1:9", config.clone());
    let mut frontier = Frontier::new(&config, 1);
    for n in 0..10 {
        frontier.push(url(&format!("http://cap.test/{n}")), 1);
    }
    let flying: Vec<Url> = (0..5)
        .map(|n| url(&format!("http://fly.test/{n}")))
        .collect();
    let mut fetched = Fetched::new(2);
    for n in 0..10_u64 {
        fetched.record(format!("http://cap.test/{n}"), 100 + n);
    }
    let state = crawler.snapshot(
        Scope::Public,
        &frontier,
        flying.iter().map(|url| (url, 0)),
        &fetched,
    );
    // The fetches in flight come first, and the cap is the frontier's own.
    assert_eq!(state.queue.len(), 3);
    assert!(
        state
            .queue
            .iter()
            .all(|link| link.url.starts_with("http://fly.test/"))
    );
    assert_eq!(
        state.fetched,
        [
            ("http://cap.test/9".to_owned(), 109),
            ("http://cap.test/8".to_owned(), 108)
        ]
    );
}

#[test]
fn fetch_times_drop_the_oldest_once_past_twice_the_cap() {
    let mut fetched = Fetched::new(3);
    for n in 0..100_u64 {
        fetched.record(format!("id{n}"), n);
    }
    assert!(fetched.ids().count() <= 6);
    let newest: Vec<u64> = fetched.newest().into_iter().map(|(_, at)| at).collect();
    assert_eq!(newest, [99, 98, 97]);
    assert!(fetched.recent("id99", 100, Some(10)));
    assert!(!fetched.recent("id99", 200, Some(10)));
    assert!(fetched.recent("id99", 200, None));
}

fn full_state() -> SavedState {
    SavedState {
        version: VERSION,
        saved_at: 1_700_000_000,
        queue: vec![SavedLink {
            url: "http://a.test/x".into(),
            depth: 2,
            hops: 1,
            followed: true,
        }],
        pending_seeds: vec![PendingSeed {
            bases: ["https://h.test/".into(), "http://h.test/".into()],
            stage: 2,
            answered: Some("http://h.test/".into()),
        }],
        fetched: vec![("http://a.test/".into(), 1_699_999_999)],
        hosts: vec![SavedHost {
            host: "a.test".into(),
            fetched: 5,
            ingested: 4,
        }],
        domains: vec![("a.test".into(), 5)],
        followed: vec![("a.test".into(), 1)],
        followed_pages: vec!["a.test/".into()],
        moved: vec![("http://old.test/".into(), "new.test".into())],
        robots: vec![
            SavedRobots {
                origin: "http://a.test".into(),
                fetched_at: 1_699_999_000,
                rules: SavedRules::Rules("User-agent: *\nDisallow: /no\n".into()),
            },
            SavedRobots {
                origin: "http://b.test".into(),
                fetched_at: 1_699_999_001,
                rules: SavedRules::AllowAll,
            },
        ],
    }
}

#[test]
fn a_state_file_round_trips() {
    let dir = data_dir("roundtrip");
    let path = public_file(&dir);
    write_state(&path, &full_state(), MAX_STATE_BYTES).unwrap();
    assert_eq!(read_state(&path), Some(full_state()));
    // Read by the owner only: the private file holds URLs of the operator's network.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(common::store::FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }
    assert_eq!(read_state(&dir.join("missing.json")), None);
}

#[test]
fn a_state_over_the_size_bound_is_cut_down_before_it_is_written() {
    let dir = data_dir("shrink");
    let path = public_file(&dir);
    let state = SavedState {
        version: VERSION,
        queue: links(1_000, "http://shrink.test"),
        ..SavedState::default()
    };
    write_state(&path, &state, 4_000).unwrap();
    assert!(common::store::read(&path).unwrap().unwrap().len() <= 4_000);
    let saved = read_state(&path).unwrap();
    assert!(!saved.queue.is_empty() && saved.queue.len() < 1_000);
    // The first links stay: they are the next to be fetched.
    assert_eq!(saved.queue[0].url, "http://shrink.test/q0");
}

#[tokio::test]
async fn the_robots_cache_survives_a_restart_within_its_day() {
    let dir = data_dir("robots");
    let state = full_state();
    write_state(&public_file(&dir), &state, MAX_STATE_BYTES).unwrap();
    let crawler = crawler_with("http://127.0.0.1:9", state_config(&dir));
    crawler.restore_counts(Scope::Public, &crawler.saved(Scope::Public));
    // 1_700_000_000 is long past: the entries are expired, nothing is restored.
    assert_eq!(crawler.robots.lock().unwrap().len(), 0);
    let now = counts::unix_now();
    let fresh = SavedState {
        robots: vec![
            SavedRobots {
                origin: "http://a.test".into(),
                fetched_at: now - 60,
                rules: SavedRules::Rules("User-agent: *\nDisallow: /no\nCrawl-delay: 3\n".into()),
            },
            SavedRobots {
                origin: "http://old.test".into(),
                fetched_at: now - 2 * 24 * 60 * 60,
                rules: SavedRules::AllowAll,
            },
        ],
        hosts: state.hosts.clone(),
        domains: state.domains.clone(),
        ..SavedState::default()
    };
    crawler.restore_counts(Scope::Public, &fresh);
    assert_eq!(crawler.robots.lock().unwrap().len(), 1);
    let delay = crawler.host_interval(&url("http://a.test/x"), Scope::Public);
    assert_eq!(delay, Duration::from_secs(3));
    let host = crawler.status().public.hosts["a.test"];
    assert_eq!((host.fetched, host.ingested), (5, 4));
    // What is saved again is the live cache.
    let frontier = Frontier::new(&crawler.config, 1);
    let again = crawler.snapshot(
        Scope::Public,
        &frontier,
        std::iter::empty(),
        &Fetched::new(10),
    );
    assert_eq!(again.robots.len(), 1);
    assert_eq!(again.robots[0].origin, "http://a.test");
}

#[tokio::test]
async fn writes_are_coalesced_to_one_per_interval() {
    let dir = data_dir("coalesce");
    let config = Config {
        state_save_interval: Duration::from_millis(300),
        ..state_config(&dir)
    };
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let writer = tokio::spawn(Arc::clone(&crawler).persist_state());
    let started = Instant::now();
    for n in 0..40 {
        let state = SavedState {
            queue: links(1, &format!("http://coalesce.test/{n}")),
            ..SavedState::default()
        };
        crawler.publish_state(Scope::Public, state);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let publishing = started.elapsed();
    // The last state is on disk once the interval after the first write is over.
    until("the last publish on disk", || {
        let written = crawler.state.lock().unwrap().writes;
        written >= 2
            && read_state(&public_file(&dir))
                .is_some_and(|state| state.queue[0].url.contains("/39/"))
    })
    .await;
    writer.abort();
    let writes = crawler.state.lock().unwrap().writes;
    assert!(writes >= 2, "the first and the last state: {writes}");
    // 40 publishes in `publishing`, a write at most every 300 ms after the first.
    let most = 2 + publishing.as_millis() / 300;
    assert!(writes as u128 <= most, "{writes} writes in {publishing:?}");
}

#[tokio::test]
async fn nothing_is_written_without_a_change_or_a_data_directory() {
    let dir = data_dir("unchanged");
    let crawler = crawler_with("http://127.0.0.1:9", state_config(&dir));
    crawler.flush_state().await;
    assert!(!dir.exists());
    let mut config = state_config(&dir);
    config.data_dir = None;
    let crawler = crawler_with("http://127.0.0.1:9", config);
    crawler.publish_state(Scope::Public, SavedState::default());
    crawler.flush_state().await;
    assert!(!dir.exists());
}

#[tokio::test]
async fn a_host_seed_still_probing_survives_a_restart() {
    let dir = data_dir("pending");
    test_seam::add_public_host("state-pending.test", localhost());
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let pair = [
        url(&format!("https://state-pending.test:{port}/")),
        url(&format!("http://state-pending.test:{port}/")),
    ];
    let (index_url, posts) = spawn_index().await;
    let config = Config {
        seed_retry_delays: vec![Duration::from_millis(400); 6],
        ..state_config(&dir)
    };
    let first = crawler_with(&index_url, config.clone());
    let writer = tokio::spawn(Arc::clone(&first).persist_state());
    let probing = tokio::spawn({
        let first = Arc::clone(&first);
        let pair = pair.clone();
        async move { first.answering_hosts(vec![pair], Scope::Public).await }
    });
    // The host is down for the first rounds: the stage reached is saved.
    until("a retry stage on disk", || {
        read_state(&public_file(&dir)).is_some_and(|state| {
            state
                .pending_seeds
                .first()
                .is_some_and(|seed| seed.stage >= 1)
        })
    })
    .await;
    probing.abort();
    writer.abort();
    let saved = read_state(&public_file(&dir)).unwrap();
    assert_eq!(saved.pending_seeds.len(), 1);
    assert_eq!(saved.pending_seeds[0].bases[0], pair[0].as_str());
    assert_eq!(saved.pending_seeds[0].answered, None);
    // The host comes up; the restarted crawler is given no seeds and finds it from the file.
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let router = Router::new().fallback(|| async {
            (
                [(header::CONTENT_TYPE, "text/html")],
                "<html><title>up</title></html>",
            )
        });
        axum::serve(listener, router).await.unwrap();
    });
    let second = crawler_with(&index_url, config);
    assert!(second.has_saved(Scope::Public));
    let kept = Arc::clone(&second)
        .answering_hosts(Vec::new(), Scope::Public)
        .await;
    assert_eq!(kept, [pair[1].clone()]);
    // The answered base stays saved until the crawl has it in its frontier.
    second.flush_state().await;
    let saved = read_state(&public_file(&dir)).unwrap();
    assert_eq!(
        saved.pending_seeds[0].answered.as_deref(),
        Some(pair[1].as_str())
    );
    assert_eq!(Arc::clone(&second).crawl(kept, Scope::Public).await, 1);
    second.flush_state().await;
    let saved = read_state(&public_file(&dir)).unwrap();
    assert!(saved.pending_seeds.is_empty());
    assert_eq!(posted(&posts).len(), 1);
}

#[tokio::test]
async fn a_seed_fetched_within_the_revisit_interval_is_not_fetched_again() {
    let (addr, hits) = spawn_site(vec![("/", html("seed"))]).await;
    let base = public_base("state-interval.test", addr);
    let seed = format!("{base}/");
    let (index_url, posts) = spawn_index().await;
    let dir = data_dir("interval");
    let config = Config {
        revisit_interval: Some(Duration::from_secs(3_600)),
        ..state_config(&dir)
    };
    let first = crawler_with(&index_url, config.clone());
    let run = tokio::spawn(Arc::clone(&first).crawl(vec![url(&seed)], Scope::Public));
    until("the seed fetched and saved", || {
        first.saved(Scope::Public).fetched.len() == 1
    })
    .await;
    run.abort();
    first.flush_state().await;
    assert_eq!(pages_requested(&hits), ["/"]);
    hits.lock().unwrap().clear();
    // A restart within the interval leaves the seed alone.
    let second = crawler_with(&index_url, config.clone());
    let run = tokio::spawn(Arc::clone(&second).crawl(vec![url(&seed)], Scope::Public));
    tokio::time::sleep(Duration::from_millis(500)).await;
    run.abort();
    assert!(pages_requested(&hits).is_empty(), "{:?}", paths(&hits));
    assert_eq!(posted(&posts).len(), 1);
    // Fetched before the interval, it is due again.
    let id = common::canonical_page_id(&seed).unwrap();
    let old = SavedState {
        version: VERSION,
        fetched: vec![(id, counts::unix_now() - 7_200)],
        ..SavedState::default()
    };
    write_state(&public_file(&dir), &old, MAX_STATE_BYTES).unwrap();
    let third = crawler_with(&index_url, config);
    let run = tokio::spawn(Arc::clone(&third).crawl(vec![url(&seed)], Scope::Public));
    until("the due seed fetched", || {
        !pages_requested(&hits).is_empty()
    })
    .await;
    run.abort();
    assert_eq!(pages_requested(&hits), ["/"]);
}

#[tokio::test]
async fn the_scopes_are_saved_in_files_of_their_own() {
    let (index_url, _) = spawn_index().await;
    let (public, _) = spawn_site(vec![("/", html("public"))]).await;
    let (private, _) = spawn_site(vec![("/", html("private"))]).await;
    let public_url = format!("{}/", public_base("state-scope.test", public));
    let private_url = format!("http://{private}/");
    let dir = data_dir("scopes");
    let crawler = crawler_with(&index_url, state_config(&dir));
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&public_url)], Scope::Public)
            .await,
        1
    );
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&private_url)], Scope::Private)
            .await,
        1
    );
    crawler.flush_state().await;
    let stored =
        |path: &Path| String::from_utf8(common::store::read(path).unwrap().unwrap()).unwrap();
    let public_json = stored(&public_file(&dir));
    let private_json = stored(&dir.join(file_name(Scope::Private)));
    let private_host = private.to_string();
    assert!(public_json.contains(&public.port().to_string()));
    assert!(!public_json.contains(&private_host), "{public_json}");
    assert!(private_json.contains(&private_host));
    assert!(!private_json.contains("state-scope.test"), "{private_json}");
    // A private crawl given no seeds continues from nothing and saves nothing of the old.
    let restarted = crawler_with(&index_url, state_config(&dir));
    assert!(!restarted.has_saved(Scope::Private));
    assert_eq!(
        Arc::clone(&restarted)
            .crawl(Vec::new(), Scope::Private)
            .await,
        0
    );
    assert!(restarted.status().private.hosts.is_empty());
    restarted.flush_state().await;
    let private_state = read_state(&dir.join(file_name(Scope::Private))).unwrap();
    assert!(private_state.fetched.is_empty() && private_state.hosts.is_empty());
}
