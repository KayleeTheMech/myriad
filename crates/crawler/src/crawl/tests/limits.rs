//! Limits (D0009).

use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;

use super::*;

/// Host without port and path of every request but robots.txt.
type HostHits = Arc<Mutex<Vec<(String, String)>>>;

#[derive(Clone)]
struct Trap {
    port: u16,
    hits: HostHits,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    others: &'static [&'static str],
    delay: Duration,
}

/// An endless site on 127.0.0.1:0: `/t/{depth}/{i}` links to `/t/{depth + 1}/{2i}` and
/// `/t/{depth + 1}/{2i + 1}`, relative and on each host of `others`. Every reply, robots.txt
/// (404) included, waits `delay`.
async fn spawn_trap(others: &'static [&'static str], delay: Duration) -> Trap {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap = Trap {
        port: listener.local_addr().unwrap().port(),
        hits: HostHits::default(),
        in_flight: Arc::default(),
        max_in_flight: Arc::default(),
        others,
        delay,
    };
    let router = Router::new().fallback(trap_page).with_state(trap.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    trap
}

async fn trap_page(State(trap): State<Trap>, headers: axum::http::HeaderMap, uri: Uri) -> Response {
    let now = trap.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    trap.max_in_flight.fetch_max(now, Ordering::SeqCst);
    tokio::time::sleep(trap.delay).await;
    trap.in_flight.fetch_sub(1, Ordering::SeqCst);
    if uri.path() == "/robots.txt" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split(':').next())
        .unwrap_or_default()
        .to_owned();
    trap.hits
        .lock()
        .unwrap()
        .push((host, uri.path().to_owned()));
    let Some((depth, i)) = trap_position(uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut links = String::new();
    for child in [i.wrapping_mul(2), i.wrapping_mul(2).wrapping_add(1)] {
        let path = format!("/t/{}/{child}", depth + 1);
        links.push_str(&format!("<a href=\"{path}\">c</a>"));
        for other in trap.others {
            links.push_str(&format!(
                "<a href=\"http://{other}:{}{path}\">o</a>",
                trap.port
            ));
        }
    }
    reply(Some(html(&links)))
}

fn trap_position(path: &str) -> Option<(u32, u64)> {
    let (depth, i) = path.strip_prefix("/t/")?.split_once('/')?;
    Some((depth.parse().ok()?, i.parse().ok()?))
}

fn trap_hits(trap: &Trap) -> Vec<(String, String)> {
    trap.hits.lock().unwrap().clone()
}

fn fetches_by_host(trap: &Trap) -> BTreeMap<String, usize> {
    let mut by_host = BTreeMap::new();
    for (host, _) in trap_hits(trap) {
        *by_host.entry(host).or_default() += 1;
    }
    by_host
}

fn limits_config() -> Config {
    Config {
        host_interval: Duration::ZERO,
        ..test_config()
    }
}

#[tokio::test]
async fn page_limit_caps_fetches_per_host() {
    let (index_url, _) = spawn_index().await;
    const HOSTS: &[&str] = &["p1.pages.test", "p2.pages.test"];
    let trap = spawn_trap(HOSTS, Duration::ZERO).await;
    for host in HOSTS {
        test_seam::add_public_host(host, localhost());
    }
    let config = Config {
        max_pages_per_host: Some(7),
        ..limits_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://p1.pages.test:{}/t/0/0", trap.port))];
    Arc::clone(&crawler).crawl(seeds, Scope::Public).await;
    assert_eq!(
        fetches_by_host(&trap),
        BTreeMap::from([("p1.pages.test".into(), 7), ("p2.pages.test".into(), 7)])
    );
    let status = crawler.status().public;
    assert!(status.finished);
    assert_eq!(status.hosts["p1.pages.test"].fetched, 7);
    assert_eq!(status.hosts["p2.pages.test"].fetched, 7);
}

#[tokio::test]
async fn domain_limit_caps_fetches_over_the_hosts_of_one_domain() {
    let (index_url, _) = spawn_index().await;
    const HOSTS: &[&str] = &["a.dom.test", "b.dom.test", "c.dom.test"];
    let trap = spawn_trap(HOSTS, Duration::ZERO).await;
    for host in HOSTS {
        test_seam::add_public_host(host, localhost());
    }
    assert_eq!(common::domain_id("a.dom.test").unwrap(), "dom.test");
    let config = Config {
        max_pages_per_domain: Some(10),
        ..limits_config()
    };
    let seeds = vec![url(&format!("http://a.dom.test:{}/t/0/0", trap.port))];
    crawler_with(&index_url, config)
        .crawl(seeds, Scope::Public)
        .await;
    let by_host = fetches_by_host(&trap);
    assert_eq!(by_host.values().sum::<usize>(), 10, "{by_host:?}");
    assert!(by_host.len() > 1, "{by_host:?}");
}

#[tokio::test]
async fn depth_limit_stops_fetches_beyond_it() {
    let (index_url, _) = spawn_index().await;
    let trap = spawn_trap(&[], Duration::ZERO).await;
    let config = Config {
        max_depth: Some(3),
        ..limits_config()
    };
    let seeds = vec![url(&format!("http://127.0.0.1:{}/t/0/0", trap.port))];
    let ingested = crawler_with(&index_url, config)
        .crawl(seeds, Scope::Private)
        .await;
    let depths: Vec<u32> = trap_hits(&trap)
        .iter()
        .map(|(_, path)| trap_position(path).unwrap().0)
        .collect();
    // A binary tree to depth 3.
    assert_eq!(ingested, 15);
    assert_eq!(depths.len(), 15);
    assert_eq!(depths.iter().max(), Some(&3));
}

#[tokio::test]
async fn crawl_into_an_endless_trap_finishes() {
    let (index_url, _) = spawn_index().await;
    let trap = spawn_trap(&[], Duration::ZERO).await;
    test_seam::add_public_host("endless.test", localhost());
    // The compose values.
    let config = Config {
        max_pages_per_host: Some(200),
        max_depth: Some(10),
        ..limits_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://endless.test:{}/t/0/0", trap.port))];
    let crawl = Arc::clone(&crawler).crawl(seeds, Scope::Public);
    tokio::time::timeout(Duration::from_secs(60), crawl)
        .await
        .expect("crawl finishes");
    assert_eq!(trap_hits(&trap).len(), 200);
    assert!(crawler.status().public.finished);
}

#[tokio::test]
async fn slow_server_is_cut_off_at_the_server_time_limit() {
    let (index_url, posts) = spawn_index().await;
    let addr = spawn_dripping_site(100);
    let config = Config {
        server_timeout: Duration::from_secs(2),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{addr}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 0);
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(1900), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(crawler.status().private.hosts["127.0.0.1"].fetched, 1);
}

/// A 64 KiB page whose last word is `lastword`; at 16 KiB/s the limiter holds it about 3 s.
async fn spawn_large_page() -> SocketAddr {
    let mut body = String::from("<p>");
    while body.len() < 64 * KIB {
        body.push_str("filler ");
    }
    body.push_str("lastword</p>");
    spawn_site(vec![("/", html(&body))]).await.0
}

fn slow_bandwidth(server_timeout: Duration, fetch_timeout: Duration) -> Config {
    Config {
        bandwidth_kib_per_sec: NonZeroU32::new(16).unwrap(),
        server_timeout,
        fetch_timeout,
        ..test_config()
    }
}

#[tokio::test]
async fn bandwidth_wait_beyond_server_time_but_within_fetch_time_completes() {
    let (index_url, posts) = spawn_index().await;
    let addr = spawn_large_page().await;
    let config = slow_bandwidth(Duration::from_secs(1), Duration::from_secs(20));
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{addr}/"))];
    let ingested = crawler_with(&index_url, config)
        .crawl(seeds, Scope::Private)
        .await;
    let elapsed = start.elapsed();
    assert_eq!(ingested, 1);
    assert!(elapsed > Duration::from_secs(2), "{elapsed:?}");
    let text = posts.lock().unwrap()[0].1.text.clone();
    assert!(text.ends_with("lastword"), "{}", &text[text.len() - 20..]);
}

#[tokio::test]
async fn bandwidth_wait_beyond_fetch_time_is_cut_off() {
    let (index_url, posts) = spawn_index().await;
    let addr = spawn_large_page().await;
    let config = slow_bandwidth(Duration::from_secs(60), Duration::from_secs(1));
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{addr}/"))];
    let ingested = crawler_with(&index_url, config)
        .crawl(seeds, Scope::Private)
        .await;
    let elapsed = start.elapsed();
    assert_eq!(ingested, 0);
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert!(posts.lock().unwrap().is_empty());
}

/// One large page against three workers fetching small pages without pause: four workers share
/// 64 KiB/s, so the large page's share, 16 KiB/s, reads its 96 KiB in 6 s, within the 10 s
/// fetch time limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_page_gets_its_share_of_the_bandwidth_beside_small_fetches() {
    let mut large = String::from("<p>");
    while large.len() < 96 * KIB {
        large.push_str("filler ");
    }
    let (site, _) = spawn_site(vec![
        ("/large", html(&large)),
        ("/small", html(&"s".repeat(KIB))),
    ])
    .await;
    let config = Config {
        bandwidth_kib_per_sec: NonZeroU32::new(64).unwrap(),
        host_interval: Duration::ZERO,
        fetch_timeout: Duration::from_secs(10),
        ..test_config()
    };
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let stop = Arc::new(AtomicBool::new(false));
    let small_fetches = Arc::new(AtomicUsize::new(0));
    let mut small = JoinSet::new();
    for _ in 0..3 {
        let (crawler, stop, small_fetches) = (
            Arc::clone(&crawler),
            Arc::clone(&stop),
            Arc::clone(&small_fetches),
        );
        let page = url(&format!("http://{site}/small"));
        small.spawn(async move {
            let task = InFlight::new(&crawler.activity);
            while !stop.load(Ordering::SeqCst) {
                crawler
                    .fetch(
                        &page,
                        Scope::Private,
                        MAX_PAGE_BYTES,
                        wants_page_body,
                        &task,
                    )
                    .await
                    .unwrap();
                small_fetches.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    // The small fetches use up the burst first, as a running crawl would have.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let task = InFlight::new(&crawler.activity);
    let start = Instant::now();
    let fetched = crawler
        .fetch(
            &url(&format!("http://{site}/large")),
            Scope::Private,
            MAX_PAGE_BYTES,
            wants_page_body,
            &task,
        )
        .await;
    let elapsed = start.elapsed();
    stop.store(true, Ordering::SeqCst);
    let during = small_fetches.load(Ordering::SeqCst);
    small.join_all().await;
    let fetched = fetched.unwrap_or_else(|err| panic!("{err} after {elapsed:?}"));
    assert!(fetched.body.len() >= 96 * KIB);
    // The limit still holds: 96 KiB at 64 KiB/s with the burst used up.
    assert!(elapsed >= Duration::from_millis(1400), "{elapsed:?}");
    assert!(during > 0);
}

#[tokio::test]
async fn time_limits_beyond_the_clock_do_not_panic() {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", html("page"))]).await;
    let config = Config {
        server_timeout: Duration::MAX,
        fetch_timeout: Duration::MAX,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 1);
    assert_eq!(crawler.activity().0.panicked, 0);
    assert_eq!(posts.lock().unwrap().len(), 1);
}

/// An absolute URL on `host` of exactly `len` bytes, its path made of `c`.
fn url_of_length(host: &str, c: &str, len: usize) -> String {
    let prefix = format!("http://{host}/");
    format!("{prefix}{}", c.repeat(len - prefix.len()))
}

#[tokio::test]
async fn links_and_redirect_targets_over_2048_bytes_are_dropped() {
    let (index_url, _) = spawn_index().await;
    let hits = Hits::default();
    // The page is built from the Host header, since the URL lengths depend on the port.
    let router = Router::new()
        .fallback(
            |State(hits): State<Hits>, headers: axum::http::HeaderMap, uri: Uri| async move {
                hits.lock()
                    .unwrap()
                    .push((uri.path().to_owned(), Instant::now()));
                let host = headers[header::HOST].to_str().unwrap();
                let page = match uri.path() {
                    "/" => html(&format!(
                        "<a href=\"{}\">1</a><a href=\"{}\">2</a>\
                         <a href=\"/to-ok\">3</a><a href=\"/to-long\">4</a>",
                        url_of_length(host, "a", 2048),
                        url_of_length(host, "b", 2049),
                    )),
                    "/to-ok" => Reply::Redirect(url_of_length(host, "c", 2048)),
                    "/to-long" => Reply::Redirect(url_of_length(host, "d", 2049)),
                    _ => return reply(None),
                };
                reply(Some(page))
            },
        )
        .with_state(Arc::clone(&hits));
    let addr = serve(router).await.to_string();
    let seeds = vec![url(&format!("http://{addr}/"))];
    crawler(&index_url).crawl(seeds, Scope::Private).await;

    let path = |c: &str, len: usize| {
        let full = url(&url_of_length(&addr, c, len));
        assert_eq!(full.as_str().len(), len);
        full.path().to_owned()
    };
    let fetched = paths(&hits);
    assert!(fetched.contains(&path("a", 2048)), "link of 2048 bytes");
    assert!(fetched.contains(&path("c", 2048)), "redirect of 2048 bytes");
    assert!(!fetched.contains(&path("b", 2049)), "link of 2049 bytes");
    assert!(
        !fetched.contains(&path("d", 2049)),
        "redirect of 2049 bytes"
    );
    assert_eq!(
        fetched.len(),
        6,
        "/, robots.txt, two redirects, two targets"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_bound_the_fetches_in_flight_per_scope() {
    let (index_url, _) = spawn_index().await;
    let public_trap = spawn_trap(&[], Duration::from_millis(100)).await;
    let private_trap = spawn_trap(&[], Duration::from_millis(100)).await;
    test_seam::add_public_host("workers.test", localhost());
    let config = Config {
        public_workers: NonZeroUsize::new(3).unwrap(),
        private_workers: NonZeroUsize::new(2).unwrap(),
        max_pages_per_host: Some(12),
        ..limits_config()
    };
    let crawler = crawler_with(&index_url, config);
    let public_seeds = vec![url(&format!(
        "http://workers.test:{}/t/0/0",
        public_trap.port
    ))];
    let private_seeds = vec![url(&format!(
        "http://127.0.0.1:{}/t/0/0",
        private_trap.port
    ))];
    tokio::join!(
        Arc::clone(&crawler).crawl(public_seeds, Scope::Public),
        Arc::clone(&crawler).crawl(private_seeds, Scope::Private),
    );
    assert_eq!(trap_hits(&public_trap).len(), 12);
    assert_eq!(trap_hits(&private_trap).len(), 12);
    assert_eq!(public_trap.max_in_flight.load(Ordering::SeqCst), 3);
    assert_eq!(private_trap.max_in_flight.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_page_nested_beyond_the_bound_is_ingested_up_to_the_cut_and_fast() {
    let (index_url, posts) = spawn_index().await;
    let deep = format!(
        "<p>shallow</p><a href=\"/next\">n</a>{}deepword<a href=\"/deep-link\">d</a>{}",
        "<div>".repeat(50_000),
        "</div>".repeat(50_000)
    );
    let (site, hits) = spawn_site(vec![
        ("/", html(&deep)),
        ("/next", html("next")),
        ("/deep-link", html("deep")),
    ])
    .await;
    let seeds = vec![url(&format!("http://{site}/"))];
    let start = Instant::now();
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 2);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    let texts: Vec<String> = posts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, d)| d.text.clone())
        .collect();
    assert!(texts.contains(&"shallow n".to_owned()), "{texts:?}");
    // Links after the cut are not followed.
    assert_eq!(paths(&hits), ["/", "/next", "/robots.txt"]);
}
