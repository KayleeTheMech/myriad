//! Per-host politeness and the bandwidth limit.

use std::sync::atomic::AtomicU64;

use super::*;

#[tokio::test]
async fn per_host_politeness_spaces_requests() {
    let (index_url, _) = spawn_index().await;
    let links: String = (0..4)
        .map(|i| format!("<a href=\"/{i}\">{i}</a>"))
        .collect();
    let mut pages = vec![("/", html(&links))];
    for path in ["/0", "/1", "/2", "/3"] {
        pages.push((path, html(path)));
    }
    let (addr, hits) = spawn_site(pages).await;
    let interval = Duration::from_millis(200);
    let crawler = crawler_with(
        &index_url,
        Config {
            host_interval: interval,
            ..test_config()
        },
    );
    let seeds = vec![url(&format!("http://{addr}/"))];
    assert_eq!(crawler.crawl(seeds, Scope::Private).await, 5);
    let mut times: Vec<Instant> = hits.lock().unwrap().iter().map(|(_, t)| *t).collect();
    times.sort();
    assert_eq!(times.len(), 6);
    for pair in times.windows(2) {
        // Small slack for timer granularity between the limiter and the server's clock.
        assert!(
            pair[1] - pair[0] >= interval - Duration::from_millis(20),
            "{pair:?}"
        );
    }
}

/// Page request times of a crawl of `/` linking `/0` … `/2`, whose robots.txt is `robots`.
async fn page_gaps(robots: &'static str, config: Config) -> Vec<Duration> {
    let (index_url, _) = spawn_index().await;
    let links: String = (0..3)
        .map(|i| format!("<a href=\"/{i}\">{i}</a>"))
        .collect();
    let (addr, hits) = spawn_site(vec![
        ("/robots.txt", Reply::Text(robots)),
        ("/", html(&links)),
        ("/0", html("0")),
        ("/1", html("1")),
        ("/2", html("2")),
    ])
    .await;
    let seeds = vec![url(&format!("http://{addr}/"))];
    assert_eq!(
        crawler_with(&index_url, config)
            .crawl(seeds, Scope::Private)
            .await,
        4
    );
    let mut times: Vec<Instant> = hits
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path != "/robots.txt")
        .map(|(_, t)| *t)
        .collect();
    times.sort();
    times.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

#[tokio::test]
async fn crawl_delay_from_robots_txt_spaces_requests_to_the_host() {
    let gaps = page_gaps("User-agent: *\nCrawl-delay: 0.3\n", test_config()).await;
    assert_eq!(gaps.len(), 3);
    for gap in gaps {
        assert!(gap >= Duration::from_millis(280), "{gap:?}");
    }
}

#[tokio::test]
async fn crawl_delay_is_capped_and_never_shortens_the_host_interval() {
    // A hostile delay of a day is cut to the cap.
    let capped = Config {
        max_crawl_delay: Duration::from_millis(200),
        ..test_config()
    };
    let start = Instant::now();
    for gap in page_gaps("User-agent: *\nCrawl-delay: 86400\n", capped).await {
        assert!(gap >= Duration::from_millis(180), "{gap:?}");
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    // A delay shorter than the host interval leaves the interval.
    let slow = Config {
        host_interval: Duration::from_millis(300),
        ..test_config()
    };
    for gap in page_gaps("User-agent: *\nCrawl-delay: 0.01\n", slow).await {
        assert!(gap >= Duration::from_millis(280), "{gap:?}");
    }
    // Other agents' delays and invalid values are not ours.
    let start = Instant::now();
    let robots = "User-agent: otherbot\nCrawl-delay: 30\n\nUser-agent: *\nCrawl-delay: -4\n";
    page_gaps(robots, test_config()).await;
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// Workers waiting for one host's slot would leave every other host waiting too: with a
/// `Crawl-delay` of 60 s and more links to it than workers, the whole crawl ran at one page a
/// minute. A spaced host now holds one worker; its other links wait without one.
#[tokio::test]
async fn a_host_with_a_long_delay_holds_one_worker_and_the_other_hosts_go_on() {
    let (index_url, _) = spawn_index().await;
    let (other, other_hits) = spawn_site(vec![
        ("/1", html("1")),
        ("/2", html("2")),
        ("/3", html("3")),
    ])
    .await;
    let other = public_base("other-host.test", other);
    let links: String = (0..5)
        .map(|i| format!("<a href=\"/{i}\">{i}</a>"))
        .chain((1..=3).map(|i| format!("<a href=\"{other}/{i}\">o</a>")))
        .collect();
    let mut pages = vec![
        (
            "/robots.txt",
            Reply::Text("User-agent: *\nCrawl-delay: 0.4\n"),
        ),
        ("/", html(&links)),
    ];
    for path in ["/0", "/1", "/2", "/3", "/4"] {
        pages.push((path, html(path)));
    }
    let (slow, slow_hits) = spawn_site(pages).await;
    let slow = public_base("delayed-host.test", slow);
    let config = Config {
        public_workers: NonZeroUsize::new(2).unwrap(),
        ..test_config()
    };
    let seeds = vec![url(&format!("{slow}/"))];
    let crawler = crawler_with(&index_url, config);
    // Nothing is left behind: all nine pages are ingested.
    assert_eq!(crawler.crawl(seeds, Scope::Public).await, 9);
    let times = |hits: &Hits| -> Vec<Instant> {
        let mut times: Vec<Instant> = hits
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path != "/robots.txt")
            .map(|(_, t)| *t)
            .collect();
        times.sort();
        times
    };
    let (slow_times, other_times) = (times(&slow_hits), times(&other_hits));
    assert_eq!((slow_times.len(), other_times.len()), (6, 3));
    // The other host is done before the delayed one's second linked page.
    assert!(
        other_times[2] < slow_times[2],
        "{other_times:?} {slow_times:?}"
    );
    for pair in slow_times.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_millis(380), "{pair:?}");
    }
}

#[tokio::test]
async fn response_headers_count_against_the_bandwidth_limit() {
    let (index_url, _) = spawn_index().await;
    // Every path, robots.txt included, is a 404 with 8 KiB of headers and no body.
    let padded = Router::new()
        .fallback(|| async { (StatusCode::NOT_FOUND, [("x-pad", "a".repeat(8 * KIB))]) });
    let site = serve(padded).await;
    let crawler = crawler_with(
        &index_url,
        Config {
            bandwidth_kib_per_sec: NonZeroU32::new(10).unwrap(),
            ..test_config()
        },
    );
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 0);
    // 2 × 9 KiB against a 10 KiB burst: the second response waited, and the limit is spent.
    assert!(
        start.elapsed() >= Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    let full_burst = NonZeroU32::new(10).unwrap();
    assert!(!matches!(crawler.bandwidth.check_n(full_burst), Ok(Ok(()))));
}

#[tokio::test]
async fn bodies_of_redirects_and_non_html_responses_are_not_read() {
    let (index_url, posts) = spawn_index().await;
    let large = "x".repeat(1024 * KIB);
    let site = Router::new()
        .route(
            "/",
            axum::routing::get({
                let large = large.clone();
                || async move { (StatusCode::FOUND, [(header::LOCATION, "/final")], large) }
            }),
        )
        .route(
            "/final",
            axum::routing::get(|| async { reply(Some(html("<a href=\"/data\">data</a> final"))) }),
        )
        .route("/data", axum::routing::get(|| async move { large }));
    let site = serve(site).await;
    // Reading either megabyte at 16 KiB/s would take a minute.
    let crawler = crawler_with(
        &index_url,
        Config {
            bandwidth_kib_per_sec: NonZeroU32::new(16).unwrap(),
            ..test_config()
        },
    );
    let start = Instant::now();
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(crawler.crawl(seeds, Scope::Private).await, 1);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(posted(&posts), [("private", "/final".into())]);
}

/// Plain-thread HTTP server counting body bytes as they are written, independent of the
/// crawler's own accounting. Every page links to the next two, so the crawl never runs dry.
fn spawn_counting_site(page_bytes: usize) -> (SocketAddr, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let written = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&written);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let counter = Arc::clone(&counter);
            std::thread::spawn(move || {
                let Some(path) = read_request(&stream) else {
                    return;
                };
                let Some(n) = path.strip_prefix("/p/").and_then(|n| n.parse::<u64>().ok()) else {
                    let _ = stream.write_all(NOT_FOUND);
                    return;
                };
                let mut body = format!(
                    "<html><body><a href=\"/p/{}\">a</a><a href=\"/p/{}\">b</a><p>",
                    2 * n + 1,
                    2 * n + 2
                );
                while body.len() < page_bytes - 20 {
                    body.push_str("filler ");
                }
                body.push_str("</p></body></html>");
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                for chunk in body.as_bytes().chunks(4 * KIB) {
                    if stream.write_all(chunk).is_err() {
                        return;
                    }
                    counter.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                }
            });
        }
    });
    (addr, written)
}

/// Both scopes' clients are built from the configured user agent, so robots.txt, pages and
/// re-fetch checks all name the contact.
#[tokio::test]
async fn every_fetch_sends_the_configured_user_agent() {
    type Agents = Arc<Mutex<Vec<(String, String)>>>;
    let (index_url, _) = spawn_index().await;
    let agents = Agents::default();
    let router = Router::new()
        .fallback(
            |State(agents): State<Agents>, uri: Uri, headers: axum::http::HeaderMap| async move {
                let agent = headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                agents
                    .lock()
                    .unwrap()
                    .push((uri.path().to_owned(), agent.to_owned()));
                reply((uri.path() != "/robots.txt").then(|| html("swarm bees")))
            },
        )
        .with_state(Arc::clone(&agents));
    let addr = serve(router).await;
    let agent = "MyriadNode/0.1 (+https://example.org/crawler)";
    let crawler = crawler_with(
        &index_url,
        Config {
            user_agent: agent.into(),
            ..test_config()
        },
    );
    test_seam::add_public_host("user-agent.test", localhost());
    let public = format!("http://user-agent.test:{}/", addr.port());
    let private = format!("http://{addr}/private");
    for (seed, scope) in [(&public, Scope::Public), (&private, Scope::Private)] {
        assert_eq!(Arc::clone(&crawler).crawl(vec![url(seed)], scope).await, 1);
    }
    let checked = format!("{public}checked");
    crawler.verify(&checked, "bees", false).await;
    let agents = agents.lock().unwrap().clone();
    let mut paths: Vec<&str> = agents.iter().map(|(path, _)| path.as_str()).collect();
    paths.sort();
    paths.dedup();
    assert_eq!(paths, ["/", "/checked", "/private", "/robots.txt"]);
    assert!(agents.iter().all(|(_, a)| a == agent), "{agents:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bandwidth_within_ten_percent_of_cap() {
    const CAP_KIB: u32 = 256;
    let index = Router::new().route(
        "/private/documents",
        post(|| async { StatusCode::NO_CONTENT }),
    );
    let index_url = format!("http://{}", serve(index).await);
    let (addr, written) = spawn_counting_site(64 * KIB);
    let crawler = crawler_with(
        &index_url,
        Config {
            bandwidth_kib_per_sec: NonZeroU32::new(CAP_KIB).unwrap(),
            ..test_config()
        },
    );
    let crawl =
        tokio::spawn(crawler.crawl(vec![url(&format!("http://{addr}/p/0"))], Scope::Private));
    // The window starts after the limiter's one-second burst and with socket buffers already
    // full, so both ends of the window carry the same amount of buffered data.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let start = written.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let end = written.load(Ordering::Relaxed);
    crawl.abort();
    let rate = (end - start) as f64 / 30.0;
    let cap = f64::from(CAP_KIB) * KIB as f64;
    eprintln!(
        "measured {:.1} KiB/s, cap {CAP_KIB} KiB/s",
        rate / KIB as f64
    );
    assert!(
        (rate - cap).abs() <= 0.1 * cap,
        "{:.1} KiB/s against a cap of {CAP_KIB} KiB/s",
        rate / KIB as f64
    );
}
