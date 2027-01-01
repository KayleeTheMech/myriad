//! Testbed exception (D0019, D0104) and status (D0009).

use std::collections::BTreeMap;

use common::{HostCounts, Refusals};

use super::*;
use crate::crawl::unix_now;

#[tokio::test]
async fn testbed_host_is_public_to_both_scopes_and_its_neighbour_stays_private() {
    let (index_url, posts) = spawn_index().await;
    let (inside, inside_hits) = spawn_site(vec![("/", html("inside"))]).await;
    let (outside, outside_hits) = spawn_site(vec![("/", html("outside"))]).await;
    test_seam::add_host_at("in.testbed.test", "10.99.0.7".parse().unwrap());
    test_seam::add_host_at("out.testbed.test", "10.99.1.7".parse().unwrap());
    let inside_url = format!("http://in.testbed.test:{}/", inside.port());
    let outside_url = format!("http://out.testbed.test:{}/", outside.port());
    let seeds = vec![url(&inside_url), url(&outside_url)];

    // Without the variable, D0002 applies: both are private.
    assert_eq!(
        crawler(&index_url)
            .crawl(seeds.clone(), Scope::Public)
            .await,
        0
    );
    assert_eq!(paths(&inside_hits), Vec::<String>::new());

    let config = Config {
        ranges: Ranges {
            local: vec![net::Cidr::parse_local("10.99.0.0/24").unwrap()],
            ..Ranges::default()
        },
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(seeds.clone(), Scope::Public)
            .await,
        1
    );
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 1);
    assert_eq!(paths(&inside_hits), ["/", "/robots.txt"]);
    assert_eq!(paths(&outside_hits), ["/", "/robots.txt"]);
    assert_eq!(
        posted_urls(&posts),
        [("private", outside_url), ("public", inside_url)]
    );
    let status = crawler.status();
    let refused = HostCounts {
        fetched: 1,
        ..HostCounts::default()
    };
    assert_eq!(status.public.hosts["out.testbed.test"], refused);
    assert_eq!(status.private.hosts["in.testbed.test"], refused);
}

#[tokio::test]
async fn status_counts_hops_errors_and_refusals_but_not_robots_txt() {
    let (index_url, _) = spawn_index().await;
    let (site, _) = spawn_site(vec![
        (
            "/",
            html(
                "<a href=\"/r\">r</a><a href=\"/missing\">m</a>\
                 <a href=\"http://127.0.0.1:9/refused\">x</a>",
            ),
        ),
        ("/r", Reply::Redirect("/a".into())),
        ("/a", html("a")),
    ])
    .await;
    test_seam::add_public_host("status.test", localhost());
    let crawler = crawler(&index_url);
    assert!(!crawler.status().public.finished);
    let base = format!("http://status.test:{}", site.port());
    let seeds = vec![url(&format!("{base}/"))];
    let start = unix_now();
    Arc::clone(&crawler).crawl(seeds, Scope::Public).await;
    Arc::clone(&crawler).crawl(Vec::new(), Scope::Private).await;
    let end = unix_now();
    let mut status = crawler.status();
    // The crawl's detail (2.13): when, how fast, how much, and what failed.
    let public = &mut status.public;
    assert!(
        public
            .started_at
            .is_some_and(|at| (start..=end).contains(&at))
    );
    assert_eq!(public.pages_per_minute, 2);
    // Three page heads, two page bodies and robots.txt's 404 head, at least.
    assert!(public.bytes_fetched > 200, "{}", public.bytes_fetched);
    // `/missing` is a 404; the redirect hop and the refusal are no fetch errors.
    assert_eq!(
        public.fetch_errors,
        FetchErrors {
            status: 1,
            ..FetchErrors::default()
        }
    );
    let recent: Vec<(String, String)> = public
        .recent
        .iter()
        .map(|page| (page.url.clone(), page.title.clone()))
        .collect();
    let mut recent_sorted = recent.clone();
    recent_sorted.sort();
    assert_eq!(
        recent_sorted,
        [
            (format!("{base}/"), "t".to_owned()),
            (format!("{base}/a"), "t".to_owned())
        ]
    );
    assert!(
        public
            .recent
            .iter()
            .all(|page| (start..=end).contains(&page.at))
    );
    public.started_at = None;
    public.pages_per_minute = 0;
    public.bytes_fetched = 0;
    public.fetch_errors = FetchErrors::default();
    public.recent.clear();
    let expected = CrawlStatus {
        public: ScopeStatus {
            finished: true,
            hosts: BTreeMap::from([
                (
                    "127.0.0.1".into(),
                    HostCounts {
                        fetched: 1,
                        ..HostCounts::default()
                    },
                ),
                (
                    "status.test".into(),
                    HostCounts {
                        fetched: 4,
                        ingested: 2,
                        ..HostCounts::default()
                    },
                ),
            ]),
            // The link to 127.0.0.1, refused as an IP literal.
            refused: Refusals {
                private: 1,
                ..Refusals::default()
            },
            domains: BTreeMap::from([
                (
                    "127.0.0.1".into(),
                    common::DomainCounts {
                        fetched: 1,
                        ingested: 0,
                        origin: common::DomainOrigin::Outside,
                    },
                ),
                (
                    "status.test".into(),
                    common::DomainCounts {
                        fetched: 4,
                        ingested: 2,
                        origin: common::DomainOrigin::Seed,
                    },
                ),
            ]),
            domain_count: 2,
            seed_fetched: 4,
            ..ScopeStatus::default()
        },
        private: ScopeStatus {
            finished: true,
            ..ScopeStatus::default()
        },
        ..CrawlStatus::default()
    };
    assert_eq!(status, expected);
}

#[test]
fn status_counts_the_waiting_links_of_fetched_hosts_and_leaves_queued_only_hosts_out() {
    let config = Config {
        max_queued_links: NonZeroUsize::new(8).unwrap(),
        ..test_config()
    };
    let crawler = Crawler::new("http://127.0.0.1:9", config.clone());
    let fetched = HostCounts {
        fetched: 1,
        ..HostCounts::default()
    };
    let mut counts = crawler.counts.lock().unwrap();
    counts.status.public.hosts.insert("a.test".into(), fetched);
    drop(counts);
    // Two workers: a busy host may park four links.
    let mut frontier = Frontier::new(&config, 2);
    for n in 0..6 {
        frontier.push(url(&format!("http://a.test/{n}")), 0);
    }
    frontier.push(url("http://b.test/"), 0);
    frontier.push(url("http://b.test/1"), 0);
    let queued = |frontier: &mut Frontier| {
        crawler.publish_queued(Scope::Public, frontier);
        crawler
            .status()
            .public
            .hosts
            .into_iter()
            .map(|(host, counts)| (host, counts.queued))
            .collect::<BTreeMap<_, _>>()
    };
    // The frontier is full: six of a.test and two of b.test, which has no fetch yet.
    frontier.push(url("http://c.test/"), 0);
    assert_eq!(
        queued(&mut frontier),
        BTreeMap::from([("a.test".into(), 6)])
    );
    assert_eq!(crawler.counts.lock().unwrap().queued.len(), 2);
    // a.test and b.test are taken with their turns; a.test's next five links meet the busy
    // host, four are parked and one dropped.
    let (first, _, turn) = frontier.next(|_| true).unwrap();
    assert!(turn);
    let (next, _, _) = frontier.next(|_| true).unwrap();
    assert_eq!(next.host_str(), Some("b.test"));
    assert!(frontier.next(|_| true).is_none());
    assert_eq!(
        queued(&mut frontier),
        BTreeMap::from([("a.test".into(), 4)])
    );
    assert_eq!(frontier.dropped_parked, 1);
    frontier.done(&first, true);
    frontier.done(&next, true);
    while let Some((url, _, turn)) = frontier.next(|_| true) {
        frontier.done(&url, turn);
    }
    assert_eq!(
        queued(&mut frontier),
        BTreeMap::from([("a.test".into(), 0)])
    );
}

#[tokio::test]
async fn a_trailing_dot_names_the_same_host() {
    let (index_url, posts) = spawn_index().await;
    let (dot, dot_hits) = spawn_site(vec![
        ("/a", html("a")),
        ("/b", html("b")),
        ("/c", html("c")),
        ("/d", html("d")),
    ])
    .await;
    test_seam::add_public_host("dot.test", localhost());
    let port = dot.port();
    let (start, _) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"http://dot.test.:{port}/a\">a</a><a href=\"/r\">r</a>\
                 <a href=\"http://dot.test:{port}/c\">c</a>\
                 <a href=\"http://dot.test..:{port}/d\">d</a>"
            )),
        ),
        ("/r", Reply::Redirect(format!("http://dot.test.:{port}/b"))),
    ])
    .await;
    let start = public_base("dot-start.test", start);
    let config = Config {
        max_pages_per_host: Some(3),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!(
        "http://dot-start.test.:{}/",
        url(&start).port().unwrap()
    ))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 4);
    let hits = paths(&dot_hits);
    assert_eq!(hits.len(), 4, "{hits:?}");
    assert_eq!(hits.iter().filter(|p| *p == "/robots.txt").count(), 1);
    let hosts = crawler.status().public.hosts;
    let names: Vec<&String> = hosts.keys().collect();
    assert_eq!(names, ["dot-start.test", "dot.test"]);
    assert_eq!(hosts["dot.test"].fetched, 3);
    for (_, url) in posted_urls(&posts) {
        assert!(!url.contains(".:"), "{url}");
    }
    assert_eq!(
        crawlable(url("http://Example.ORG../x")).unwrap().as_str(),
        "http://example.org/x"
    );
}

#[test]
fn pages_per_minute_counts_the_ingests_of_the_last_60_seconds() {
    let mut counts = Counts::default();
    let now = Instant::now() + Duration::from_secs(300);
    let page = url("http://rate.test/");
    for ago in [120, 61, 60, 59, 30, 0] {
        counts.ingested(Scope::Public, now - Duration::from_secs(ago), &page, "t");
    }
    counts.ingested(Scope::Private, now, &page, "t");
    assert_eq!(counts.per_minute(Scope::Public, now), 3);
    assert_eq!(counts.per_minute(Scope::Private, now), 1);
    // A minute on, the window holds nothing.
    let later = now + Duration::from_secs(60);
    assert_eq!(counts.per_minute(Scope::Public, later), 0);
    assert_eq!(counts.per_minute(Scope::Private, later), 0);
}

#[test]
fn recent_keeps_the_last_public_pages_oldest_first_and_none_of_the_private_crawl() {
    let mut counts = Counts::default();
    let now = Instant::now();
    for n in 0..common::RECENT_PAGES + 5 {
        let page = url(&format!("http://recent.test/{n}"));
        counts.ingested(Scope::Public, now, &page, &format!("page {n}"));
        counts.ingested(Scope::Private, now, &url("http://nas/"), "private");
    }
    let recent = &counts.status.public.recent;
    assert_eq!(recent.len(), common::RECENT_PAGES);
    assert_eq!(recent[0].url, "http://recent.test/5");
    assert_eq!(recent[0].title, "page 5");
    assert_eq!(
        recent.last().unwrap().url,
        format!("http://recent.test/{}", common::RECENT_PAGES + 4)
    );
    assert!(counts.status.private.recent.is_empty());
}

#[tokio::test]
async fn each_failed_fetch_counts_once_by_reason() {
    let (index_url, _) = spawn_index().await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let drip = spawn_dripping_site(100);
    let (robots_site, robots_hits) = spawn_site(vec![
        ("/robots.txt", Reply::Status(503)),
        ("/", html("never fetched")),
    ])
    .await;
    test_seam::add_public_host("closed.test", localhost());
    test_seam::add_public_host("drip.test", localhost());
    test_seam::add_public_host("robots.test", localhost());
    let (site, _) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"/gone\">g</a><a href=\"/broken\">b</a><a href=\"/huge\">h</a>\
                 <a href=\"http://closed.test:{closed_port}/\">c</a>\
                 <a href=\"http://drip.test:{}/\">d</a>\
                 <a href=\"http://robots.test:{}/\">r</a>",
                drip.port(),
                robots_site.port()
            )),
        ),
        ("/broken", Reply::Status(500)),
        (
            "/huge",
            Reply::Bytes("text/html", vec![b'a'; MAX_PAGE_BYTES + 1]),
        ),
    ])
    .await;
    let start = public_base("errors.test", site);
    let config = Config {
        fetch_timeout: Duration::from_secs(2),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&format!("{start}/"))], Scope::Public)
            .await,
        1
    );
    assert_eq!(
        crawler.status().public.fetch_errors,
        FetchErrors {
            timeout: 1,
            connect: 1,
            status: 2,
            too_large: 1,
            robots: 1,
            ..FetchErrors::default()
        }
    );
    assert_eq!(paths(&robots_hits), ["/robots.txt"]);
    assert_eq!(
        crawler.status().private.fetch_errors,
        FetchErrors::default()
    );
}
