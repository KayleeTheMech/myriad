//! Volunteered seeds (`POST /seeds`) against the crawler's own router and real sites on loopback.

use std::path::{Path, PathBuf};

use common::DomainOrigin;

use super::*;
use crate::crawl::check_volunteered_file;
use crate::crawl::frontier::Frontier;

/// An empty data directory of its own.
fn data_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "myriad-volunteer-{name}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn volunteer_config(dir: &Path) -> Config {
    Config {
        accept_volunteers: true,
        data_dir: Some(dir.to_path_buf()),
        ..test_config()
    }
}

async fn post_seed(base: &str, url: &str) -> StatusCode {
    reqwest::Client::new()
        .post(format!("{base}/seeds"))
        .json(&serde_json::json!({ "url": url }))
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn a_volunteered_seed_is_crawled_outside_the_allow_ranges_and_the_crawl_waits_for_it() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![("/", html("volunteered"))]).await;
    // Both names resolve outside the allow range; only the volunteered one is crawled.
    test_seam::add_host_at("volunteer.test", "100.64.9.9".parse().unwrap());
    test_seam::add_host_at("operator.test", "100.64.9.10".parse().unwrap());
    let dir = data_dir("crawled");
    let mut config = volunteer_config(&dir);
    config.ranges = Ranges {
        allow: vec![net::Cidr::parse("192.0.2.0/24").unwrap()],
        ..Ranges::default()
    };
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    // No seeds: the crawl waits for volunteers instead of finishing.
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!crawl.is_finished());
    let page = format!("http://volunteer.test:{}/", site.port());
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    for _ in 0..100 {
        if !posts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(posted_urls(&posts), [("public", page)]);
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
    // The lift is for the volunteered host: the operator's seed host stays outside the range.
    let other = url(&format!("http://operator.test:{}/", site.port()));
    let operator = tokio::spawn(Arc::clone(&crawler).crawl(vec![other], Scope::Public));
    for _ in 0..100 {
        if crawler.status().public.refused.not_allowed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(crawler.status().public.refused.not_allowed, 1);
    assert_eq!(posts.lock().unwrap().len(), 1);
    crawl.abort();
    operator.abort();
    let _ = std::fs::remove_dir_all(dir);
}

/// Polls the public crawl's `finished` until it equals `want`; fails after five seconds.
async fn finished_becomes(crawler: &Crawler, want: bool) {
    for _ in 0..100 {
        if crawler.status().public.finished == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("public crawl finished is not {want}");
}

#[tokio::test]
async fn an_idle_crawl_waiting_for_volunteers_reports_finished_and_is_unfinished_while_it_crawls() {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", html("idle"))]).await;
    test_seam::add_public_host("idle.test", localhost());
    let mut config = volunteer_config(&data_dir("idle"));
    config.data_dir = None;
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    // Nothing to fetch: finished, though the crawl keeps waiting for a volunteer.
    finished_becomes(&crawler, true).await;
    assert!(!crawl.is_finished());
    let page = format!("http://idle.test:{}/", site.port());
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    // The seed's page is posted to the index, and the crawl is idle and finished again.
    for _ in 0..100 {
        if !posts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(posted_urls(&posts), [("public", page)]);
    finished_becomes(&crawler, true).await;
    assert!(!crawl.is_finished());
    crawl.abort();
}

#[tokio::test]
async fn the_crawl_is_unfinished_from_the_arrival_of_a_volunteered_seed_until_it_is_crawled() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![("/", html("slow"))]).await;
    test_seam::add_public_host("slow.test", localhost());
    let mut config = volunteer_config(&data_dir("unfinished"));
    config.data_dir = None;
    // The robots.txt fetch and then the page wait out the spacing, so the crawl is seen working.
    config.host_interval = Duration::from_millis(600);
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    finished_becomes(&crawler, true).await;
    let page = format!("http://slow.test:{}/", site.port());
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    finished_becomes(&crawler, false).await;
    assert!(posts.lock().unwrap().is_empty());
    finished_becomes(&crawler, true).await;
    assert_eq!(posted_urls(&posts), [("public", page)]);
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
    crawl.abort();
}

#[tokio::test]
async fn a_volunteered_seed_wakes_a_continuous_crawl_with_revisits() {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", html("wake"))]).await;
    test_seam::add_public_host("wake.test", localhost());
    let mut config = volunteer_config(&data_dir("wake"));
    config.data_dir = None;
    config.revisit_interval = Some(Duration::from_secs(3_600));
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let page = format!("http://wake.test:{}/", site.port());
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    for _ in 0..100 {
        if !posts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(posted_urls(&posts), [("public", page)]);
    crawl.abort();
}

#[tokio::test]
async fn urls_the_public_crawl_may_not_fetch_are_refused_with_400() {
    let dir = data_dir("refused");
    let mut config = volunteer_config(&dir);
    config.deny_domains = HashSet::from(["denied.example".to_owned()]);
    config.ip_allowlist = vec!["93.184.216.34".parse().unwrap()];
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let base = spawn_crawler_server(&crawler).await;
    let too_long = format!("http://example.org/{}", "a".repeat(2_100));
    for refused in [
        "ftp://example.org/",
        "mailto:me@example.org",
        "not a url",
        "",
        "http://user:secret@example.org/",
        "http://127.0.0.1:8080/",
        "http://192.168.1.5/",
        "http://[::1]/",
        "http://8.8.8.8/",
        "http://denied.example/",
        too_long.as_str(),
    ] {
        assert_eq!(
            post_seed(&base, refused).await,
            StatusCode::BAD_REQUEST,
            "{refused}"
        );
    }
    let malformed = reqwest::Client::new()
        .post(format!("{base}/seeds"))
        .body("{}")
        .header("content-type", "application/json")
        .send()
        .await
        .unwrap();
    assert!(malformed.status().is_client_error());
    // An allowlisted public IP literal and a name are taken.
    assert_eq!(
        post_seed(&base, "http://93.184.216.34/").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_seed(&base, "https://example.org/about#team").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(crawler.take_found().len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn volunteered_seeds_survive_a_restart_and_are_crawled_again() {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", html("kept"))]).await;
    test_seam::add_public_host("kept.test", localhost());
    let dir = data_dir("restart");
    let page = format!("http://kept.test:{}/", site.port());
    let first = crawler_with(&index_url, volunteer_config(&dir));
    let base = spawn_crawler_server(&first).await;
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    drop(first);

    let second = crawler_with(&index_url, volunteer_config(&dir));
    // Queued from the file before any request; a new submission of it is not counted twice.
    assert_eq!(second.volunteer(&page), Ok(()));
    assert_eq!(second.take_found(), [url(&page)]);
    let seeds = std::fs::read_to_string(dir.join("volunteered-seeds.txt")).unwrap();
    assert_eq!(seeds.lines().count(), 1, "{seeds}");

    let third = crawler_with(&index_url, volunteer_config(&dir));
    let crawl = tokio::spawn(Arc::clone(&third).crawl(Vec::new(), Scope::Public));
    for _ in 0..100 {
        if !posts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(posted_urls(&posts), [("public", page)]);
    crawl.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn the_cap_answers_503_and_a_known_seed_still_gets_202() {
    let dir = data_dir("cap");
    let mut config = volunteer_config(&dir);
    config.max_volunteered = NonZeroUsize::new(2).unwrap();
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let base = spawn_crawler_server(&crawler).await;
    assert_eq!(
        post_seed(&base, "http://one.example/").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_seed(&base, "http://two.example/").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_seed(&base, "http://three.example/").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        post_seed(&base, "http://one.example/").await,
        StatusCode::ACCEPTED
    );
    // A restart under a smaller cap keeps no more than the cap.
    let mut smaller = volunteer_config(&dir);
    smaller.max_volunteered = NonZeroUsize::new(1).unwrap();
    assert_eq!(
        crawler_with("http://127.0.0.1:9", smaller)
            .take_found()
            .len(),
        1
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn without_volunteering_the_route_answers_503() {
    let crawler = crawler_with("http://127.0.0.1:9", test_config());
    let base = spawn_crawler_server(&crawler).await;
    assert_eq!(
        post_seed(&base, "http://one.example/").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn a_name_resolving_only_to_private_addresses_is_refused_at_submission() {
    test_seam::add_host_at("internal.test", "10.0.0.5".parse().unwrap());
    test_seam::add_host_at("lan.test", "10.8.0.5".parse().unwrap());
    test_seam::add_host_at("outside.test", "100.64.9.9".parse().unwrap());
    test_seam::add_multi_host(
        "mixed.test",
        &["192.0.2.7".parse().unwrap(), "10.0.0.5".parse().unwrap()],
    );
    let dir = data_dir("private-name");
    let mut config = volunteer_config(&dir);
    config.ranges = Ranges {
        local: vec![net::Cidr::parse("10.8.0.0/16").unwrap()],
        allow: vec![net::Cidr::parse("192.0.2.0/24").unwrap()],
        ..Ranges::default()
    };
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let base = spawn_crawler_server(&crawler).await;
    assert_eq!(
        post_seed(&base, "http://internal.test/").await,
        StatusCode::BAD_REQUEST
    );
    // One private address among public ones refuses the name, as at fetch.
    assert_eq!(
        post_seed(&base, "http://mixed.test/").await,
        StatusCode::BAD_REQUEST
    );
    // An operator's local range counts as public; outside the allow range is lifted for seeds.
    assert_eq!(
        post_seed(&base, "http://lan.test/").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_seed(&base, "http://outside.test/").await,
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn a_lookup_that_never_answers_times_out_and_the_seed_is_accepted() {
    test_seam::hang_on("hang.test");
    let dir = data_dir("hanging-lookup");
    let crawler = crawler_with("http://127.0.0.1:9", volunteer_config(&dir));
    let base = spawn_crawler_server(&crawler).await;
    let started = std::time::Instant::now();
    assert_eq!(
        post_seed(&base, "http://hang.test/").await,
        StatusCode::ACCEPTED
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

async fn delete_seed(base: &str, url: &str) -> StatusCode {
    reqwest::Client::new()
        .delete(format!("{base}/seeds"))
        .json(&serde_json::json!({ "url": url }))
        .send()
        .await
        .unwrap()
        .status()
}

async fn listed(base: &str) -> Vec<(String, Option<u64>)> {
    let seeds: Vec<common::crawl::VolunteeredSeed> = reqwest::get(format!("{base}/seeds"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    seeds.into_iter().map(|s| (s.url, s.added)).collect()
}

#[tokio::test]
async fn volunteered_seeds_are_listed_newest_first_and_removed_from_file_and_queue() {
    let dir = data_dir("manage");
    std::fs::create_dir_all(&dir).unwrap();
    // One seed saved before times were recorded, and two with times.
    std::fs::write(
        dir.join("volunteered-seeds.txt"),
        "http://legacy.example/\n100\thttp://old.example/\n200\thttp://new.example/\n",
    )
    .unwrap();
    let crawler = crawler_with("http://127.0.0.1:9", volunteer_config(&dir));
    let base = spawn_crawler_server(&crawler).await;
    assert_eq!(
        post_seed(&base, "http://fresh.example/").await,
        StatusCode::ACCEPTED
    );
    let seeds = listed(&base).await;
    let urls: Vec<_> = seeds.iter().map(|(url, _)| url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "http://fresh.example/",
            "http://new.example/",
            "http://old.example/",
            "http://legacy.example/"
        ]
    );
    assert!(seeds[0].1.is_some_and(|added| added > 200));
    assert_eq!(seeds[3].1, None);
    let counts = crawler.status().volunteered;
    assert_eq!((counts.total, counts.queued), (4, 4));

    // Removed while still queued: gone from the list, the queue and the file.
    assert_eq!(
        delete_seed(&base, "http://old.example/#top").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        delete_seed(&base, "http://old.example/").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        delete_seed(&base, "http://never.example/").await,
        StatusCode::NOT_FOUND
    );
    let counts = crawler.status().volunteered;
    assert_eq!((counts.total, counts.queued), (3, 3));
    let queued = crawler.take_found();
    assert_eq!(queued.len(), 3);
    assert!(!queued.contains(&url("http://old.example/")));
    let file = std::fs::read_to_string(dir.join("volunteered-seeds.txt")).unwrap();
    assert!(!file.contains("old.example"), "{file}");
    assert_eq!(file.lines().count(), 3);

    // Taken up by the crawl: no longer queued, still removable.
    let counts = crawler.status().volunteered;
    assert_eq!((counts.total, counts.queued), (3, 0));
    assert_eq!(
        delete_seed(&base, "http://new.example/").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(listed(&base).await.len(), 2);

    // A restart does not bring a removed seed back.
    let again = crawler_with("http://127.0.0.1:9", volunteer_config(&dir));
    let mut left: Vec<_> = again.take_found().iter().map(Url::to_string).collect();
    left.sort();
    assert_eq!(left, ["http://fresh.example/", "http://legacy.example/"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn removing_a_seed_stops_lifting_its_host_over_the_allow_ranges() {
    let (site, _) = spawn_site(vec![("/", html("lifted"))]).await;
    test_seam::add_host_at("lifted.test", "100.64.9.20".parse().unwrap());
    let mut config = volunteer_config(&data_dir("lift"));
    config.data_dir = None;
    config.ranges = Ranges {
        allow: vec![net::Cidr::parse("192.0.2.0/24").unwrap()],
        ..Ranges::default()
    };
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let base = spawn_crawler_server(&crawler).await;
    let page = format!("http://lifted.test:{}/", site.port());
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    assert_eq!(delete_seed(&base, &page).await, StatusCode::NO_CONTENT);
    assert!(crawler.volunteered_hosts.read().unwrap().is_empty());
}

#[tokio::test]
async fn removing_the_last_seed_of_a_host_stops_its_walk_in_the_running_crawl() {
    let (index_url, _) = spawn_index().await;
    let links: String = (0..6)
        .map(|i| format!("<a href=\"/{i}\">{i}</a>"))
        .collect();
    let mut pages = vec![("/", html(&links))];
    for path in ["/0", "/1", "/2", "/3", "/4", "/5"] {
        pages.push((path, html(path)));
    }
    let (site, hits) = spawn_site(pages).await;
    test_seam::add_host_at("walk.test", "100.64.9.30".parse().unwrap());
    let mut config = volunteer_config(&data_dir("walk"));
    config.data_dir = None;
    // Spaced requests keep the links waiting in the frontier while the seed is removed.
    config.host_interval = Duration::from_millis(400);
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    let page = format!("http://walk.test:{}/", site.port());
    assert_eq!(post_seed(&base, &page).await, StatusCode::ACCEPTED);
    for _ in 0..100 {
        if paths(&hits).contains(&"/0".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(delete_seed(&base, &page).await, StatusCode::NO_CONTENT);
    // A fetch already running may finish; after that the host is not fetched again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let settled = paths(&hits).len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(paths(&hits).len(), settled, "{:?}", paths(&hits));
    assert!(settled < 7, "{:?}", paths(&hits));
    crawl.abort();
}

#[tokio::test]
async fn a_volunteered_name_never_reaches_the_gateway_of_a_local_range() {
    test_seam::add_host_at("gateway.test", "10.8.0.1".parse().unwrap());
    test_seam::add_host_at("server.test", "10.8.0.5".parse().unwrap());
    // Passes the lookup at submission, then moves to the gateway at fetch.
    test_seam::add_rebinding_host(
        "rebind.test",
        &["10.8.0.5".parse().unwrap(), "10.8.0.1".parse().unwrap()],
    );
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![("/", html("gateway"))]).await;
    let dir = data_dir("gateway");
    let mut config = volunteer_config(&dir);
    config.ranges = Ranges {
        local: vec![net::Cidr::parse("10.8.0.0/24").unwrap()],
        ..Ranges::default()
    };
    let crawler = crawler_with(&index_url, config);
    let base = spawn_crawler_server(&crawler).await;
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    let at = |name: &str| format!("http://{name}:{}/", site.port());
    assert_eq!(
        post_seed(&base, &at("gateway.test")).await,
        StatusCode::BAD_REQUEST
    );
    // Another address of the range is the demo's own servers and stays crawlable.
    assert_eq!(
        post_seed(&base, &at("server.test")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_seed(&base, &at("rebind.test")).await,
        StatusCode::ACCEPTED
    );
    for _ in 0..100 {
        if paths(&hits).len() >= 2 && !posts.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Only the server's own robots.txt and page were fetched; the rebound name got no request.
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
    assert_eq!(posted_urls(&posts), [("public", at("server.test"))]);
    crawl.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn skipped_lines_of_the_seeds_file_are_counted_and_never_logged() {
    let captured = Captured::up_to(tracing::Level::INFO);
    let dir = data_dir("skipped");
    std::fs::create_dir_all(&dir).unwrap();
    let crawler = crawler_with("http://127.0.0.1:9", volunteer_config(&dir));
    // Good, a duplicate, not a URL, a non-http scheme, a blank line, a time without a URL.
    std::fs::write(
        dir.join("volunteered-seeds.txt"),
        "http://good.example/\n100\thttp://good.example/\nsecret-junk\nftp://secret-ftp.example/\n\n5\t\n",
    )
    .unwrap();
    let _guard = tracing::subscriber::set_default(captured.clone());
    assert_eq!(crawler.load_volunteered(), 4);
    let lines = captured.lines().join("\n");
    assert!(lines.contains("skipped"), "{lines}");
    assert!(lines.contains('4'), "{lines}");
    assert!(!lines.contains("secret"), "{lines}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_seeds_file_over_the_size_bound_is_a_startup_error_and_is_not_read() {
    let dir = data_dir("big");
    std::fs::create_dir_all(&dir).unwrap();
    let config = Config {
        max_volunteered: NonZeroUsize::new(2).unwrap(),
        ..volunteer_config(&dir)
    };
    let file = dir.join("volunteered-seeds.txt");
    // Two lines of the longest URL fit; blank padding beyond that does not.
    std::fs::write(&file, "http://a.example/\n".repeat(2)).unwrap();
    assert_eq!(check_volunteered_file(&config), Ok(()));
    std::fs::write(&file, "\n".repeat(5_000)).unwrap();
    let error = check_volunteered_file(&config).unwrap_err();
    assert!(error.contains("volunteered-seeds.txt"), "{error}");
    assert!(error.contains("MYRIAD_MAX_VOLUNTEERED_SEEDS"), "{error}");
    std::fs::write(&file, format!("http://a.example/{}\n", "x".repeat(5_000))).unwrap();
    assert!(check_volunteered_file(&config).is_err());
    // A running crawler built on it loads nothing rather than reading the file.
    let crawler = crawler_with("http://127.0.0.1:9", config);
    assert!(crawler.take_found().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_seeds_file_bound_does_not_overflow_for_a_huge_setting() {
    let dir = data_dir("huge");
    std::fs::create_dir_all(&dir).unwrap();
    let config = Config {
        max_volunteered: NonZeroUsize::MAX,
        ..volunteer_config(&dir)
    };
    std::fs::write(dir.join("volunteered-seeds.txt"), "http://a.example/\n").unwrap();
    assert_eq!(check_volunteered_file(&config), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

/// A site whose front page links to three others, and a crawler with a budget of two fetches
/// for a volunteered domain.
async fn budget_site(name: &str, host: &str) -> (Arc<Crawler>, String, Hits, PathBuf) {
    let (index_url, _posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        (
            "/",
            html(r#"<a href="/p1">1</a><a href="/p2">2</a><a href="/p3">3</a>"#),
        ),
        ("/p1", html("one")),
        ("/p2", html("two")),
        ("/p3", html("three")),
        ("/own", html("own")),
    ])
    .await;
    let dir = data_dir(name);
    let config = Config {
        max_pages_per_volunteered_domain: Some(2),
        ..volunteer_config(&dir)
    };
    let crawler = crawler_with(&index_url, config);
    (crawler, public_base(host, site), hits, dir)
}

async fn until_hits(hits: &Hits, n: usize) {
    for _ in 0..200 {
        if paths(hits).len() >= n {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Time for a fetch that should not happen.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test]
async fn a_volunteered_domain_stops_at_its_budget_but_a_submitted_url_is_still_fetched() {
    let (crawler, base, hits, dir) = budget_site("budget", "budget.test").await;
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    crawler.volunteer(&format!("{base}/")).unwrap();
    until_hits(&hits, 3).await;
    // The front page, one of its links, and robots.txt.
    assert_eq!(paths(&hits).len(), 3, "{:?}", paths(&hits));
    let domains = crawler.status().public.domains;
    assert_eq!(domains["budget.test"].fetched, 2);
    assert_eq!(domains["budget.test"].origin, DomainOrigin::Volunteered);
    crawler.volunteer(&format!("{base}/own")).unwrap();
    until_hits(&hits, 4).await;
    assert!(paths(&hits).contains(&"/own".to_owned()));
    assert_eq!(paths(&hits).len(), 4, "{:?}", paths(&hits));
    // A link the budget refused before is fetched once it is submitted.
    let refused = ["/p1", "/p2", "/p3"]
        .into_iter()
        .find(|path| !paths(&hits).contains(&(*path).to_owned()))
        .unwrap();
    crawler.volunteer(&format!("{base}{refused}")).unwrap();
    until_hits(&hits, 5).await;
    assert!(paths(&hits).contains(&refused.to_owned()));
    crawl.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_configured_seed_on_the_domain_lifts_the_volunteered_budget() {
    let (crawler, base, hits, dir) = budget_site("configured", "configured.test").await;
    crawler.volunteer(&format!("{base}/own")).unwrap();
    let seeds = vec![url(&format!("{base}/"))];
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(seeds, Scope::Public));
    until_hits(&hits, 6).await;
    assert_eq!(paths(&hits).len(), 6, "{:?}", paths(&hits));
    let domain = crawler.status().public.domains["configured.test"];
    assert_eq!(domain.origin, DomainOrigin::Seed);
    crawl.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_domain_a_configured_seed_links_to_loses_the_volunteered_budget() {
    let (crawler, base, hits, dir) = budget_site("reached", "reached.test").await;
    // The budget is used up before the configured seed's link to the submitted page is seen.
    let front = format!("<a href=\"{base}/\">there</a>");
    let (seed_site, _hits) = spawn_site(vec![("/", html(&front))]).await;
    let seed = url(&format!("{}/", public_base("linking.test", seed_site)));
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    crawler.volunteer(&format!("{base}/")).unwrap();
    until_hits(&hits, 3).await;
    assert_eq!(paths(&hits).len(), 3, "{:?}", paths(&hits));
    crawl.abort();
    let second = tokio::spawn(Arc::clone(&crawler).crawl(vec![seed], Scope::Public));
    // The front page is read again, and the links refused before are fetched.
    until_hits(&hits, 7).await;
    for path in ["/p1", "/p2", "/p3"] {
        assert!(
            paths(&hits).contains(&path.to_owned()),
            "{:?}",
            paths(&hits)
        );
    }
    second.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn submitting_a_page_of_a_linked_site_does_not_limit_it() {
    let (crawler, base, hits, dir) = budget_site("linked", "linked.test").await;
    let front = format!("<a href=\"{base}/\">there</a>");
    let (seed_site, _hits) = spawn_site(vec![("/", html(&front))]).await;
    let seed = url(&format!("{}/", public_base("linker.test", seed_site)));
    crawler.volunteer(&format!("{base}/own")).unwrap();
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(vec![seed], Scope::Public));
    // robots.txt, the submitted page, the linked front page and its three links.
    until_hits(&hits, 6).await;
    assert_eq!(paths(&hits).len(), 6, "{:?}", paths(&hits));
    crawl.abort();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_followed_page_keeps_its_budget_on_revisit_until_found_otherwise() {
    let mut frontier = Frontier::new(&Config::default(), 1);
    let page = url("http://a.test/x");
    frontier.push_submitted(page.clone(), "a.test");
    frontier.next(|_| false).unwrap();
    assert!(frontier.finish_followed(&page, true));
    frontier.push_revisit(page.clone()).unwrap();
    assert!(frontier.is_followed(&page));
    frontier.next(|_| false).unwrap();
    frontier.finish_followed(&page, false);
    assert!(frontier.unfollow(&page), "read again once found otherwise");
    assert!(!frontier.is_followed(&page));
}

#[tokio::test]
async fn links_dropped_for_a_full_frontier_are_counted_in_status() {
    let (index_url, _posts) = spawn_index().await;
    let (site, _hits) = spawn_site(vec![(
        "/",
        html(r#"<a href="/p1">1</a><a href="/p2">2</a><a href="/p3">3</a>"#),
    )])
    .await;
    let config = Config {
        max_queued_links: NonZeroUsize::MIN,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seed = url(&format!("{}/", public_base("full.test", site)));
    Arc::clone(&crawler).crawl(vec![seed], Scope::Public).await;
    assert_eq!(crawler.status().public.dropped.queue_full, 2);
}

#[tokio::test]
async fn volunteering_does_not_log_the_host_at_info_level() {
    let captured = Captured::up_to(tracing::Level::INFO);
    let dir = data_dir("log");
    let crawler = crawler_with("http://127.0.0.1:9", volunteer_config(&dir));
    let _guard = tracing::subscriber::set_default(captured.clone());
    crawler
        .volunteer("http://secret-site.example/page")
        .unwrap();
    let lines = captured.lines().join("\n");
    assert!(lines.contains("seed volunteered"), "{lines}");
    assert!(!lines.contains("secret-site"), "{lines}");
    let _ = std::fs::remove_dir_all(dir);
}
