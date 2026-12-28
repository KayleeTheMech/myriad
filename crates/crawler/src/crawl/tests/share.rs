//! Shared seeds (D0033): the crawler offers them to its engine, crawls its share and keeps out of
//! the sites other nodes own.

use axum::Json;
use common::shares::{CrawlOffer, CrawlShare};

use super::*;
use crate::crawl::share::{hosts_of, owned_elsewhere};

type Offers = Arc<Mutex<Vec<CrawlOffer>>>;

/// An engine stand-in whose `POST /crawl/share` records each offer and answers `share`.
async fn spawn_engine(share: CrawlShare) -> (String, Offers) {
    let offers = Offers::default();
    let state = (Arc::clone(&offers), share);
    let router = Router::new()
        .route(
            "/crawl/share",
            post(
                |State((offers, share)): State<(Offers, CrawlShare)>,
                 Json(offer): Json<CrawlOffer>| async move {
                    offers.lock().unwrap().push(offer);
                    Json(share)
                },
            ),
        )
        .with_state(state);
    (format!("http://{}", serve(router).await), offers)
}

/// Two sites on loopback, `share-a.test` linking to `share-b.test`; their bases and hits.
async fn two_sites() -> ((String, Hits), (String, Hits)) {
    let (b, b_hits) = spawn_site(vec![("/", html("b"))]).await;
    let b_base = format!("{}/", public_base("share-b.test", b));
    let (a, a_hits) = spawn_site(vec![
        (
            "/",
            html(&format!("<a href=\"/a1\">in</a><a href=\"{b_base}\">b</a>")),
        ),
        ("/a1", html("a1")),
    ])
    .await;
    let a_base = format!("{}/", public_base("share-a.test", a));
    ((a_base, a_hits), (b_base, b_hits))
}

async fn wait_for(posts: &Posts, count: usize) {
    for _ in 0..100 {
        if posts.lock().unwrap().len() >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Links found on the last page would be fetched by now.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test]
async fn the_crawler_offers_its_shared_seeds_and_crawls_only_its_share() {
    let (index_url, posts) = spawn_index().await;
    let ((a, a_hits), (b, b_hits)) = two_sites().await;
    let b_site = common::shares::site_of(&b).unwrap();
    let (engine, offers) = spawn_engine(CrawlShare {
        seeds: vec![a.clone()],
        elsewhere: vec![b_site],
        nodes: vec!["self".into(), "other".into()],
    })
    .await;
    let config = Config {
        shared_seeds: vec![url(&a), url(&b)],
        max_site_hops: Some(1),
        share_max_index_pages: Some(5_000),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    // No own seeds: the crawl waits for its share.
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(posts.lock().unwrap().is_empty());
    crawler.poll_share(&engine).await.unwrap();
    wait_for(&posts, 2).await;
    crawl.abort();

    let offer = offers.lock().unwrap()[0].clone();
    assert_eq!(offer.seeds, [a.clone(), b.clone()]);
    assert_eq!(offer.site_hops, Some(1));
    assert_eq!(offer.bandwidth_kib_per_sec, 100_000);
    assert_eq!(offer.max_index_pages, Some(5_000));
    assert_eq!(fetched(&a_hits), ["/", "/a1"]);
    assert!(paths(&b_hits).is_empty(), "another node's site was entered");
    // A second answer queues no seed twice.
    crawler.take_share(CrawlShare {
        seeds: vec![a.clone()],
        ..CrawlShare::default()
    });
    assert!(crawler.take_found().is_empty());
}

#[tokio::test]
async fn an_own_seed_on_a_site_another_node_owns_is_still_crawled() {
    let (index_url, posts) = spawn_index().await;
    let ((a, a_hits), _) = two_sites().await;
    let crawler = crawler_with(
        &index_url,
        Config {
            shared_seeds: vec![url(&a)],
            ..test_config()
        },
    );
    crawler.take_share(CrawlShare {
        elsewhere: vec![common::shares::site_of(&a).unwrap()],
        ..CrawlShare::default()
    });
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(vec![url(&a)], Scope::Public));
    wait_for(&posts, 2).await;
    crawl.abort();
    assert_eq!(fetched(&a_hits), ["/", "/a1"]);
}

/// A peer that changes its seeds every round must not make the crawler remember them all.
#[tokio::test]
async fn rotating_share_seeds_do_not_grow_the_taken_set() {
    let crawler = crawler_with("http://127.0.0.1:1", test_config());
    for round in 0..50 {
        crawler.take_share(CrawlShare {
            seeds: (0..20)
                .map(|n| format!("https://rot-{round}-{n}.test/"))
                .collect(),
            ..CrawlShare::default()
        });
        assert_eq!(crawler.share.lock().unwrap().taken.len(), 20);
    }
}

#[tokio::test]
async fn an_engine_that_does_not_answer_leaves_the_share() {
    let crawler = crawler_with("http://127.0.0.1:1", test_config());
    crawler.take_share(CrawlShare {
        elsewhere: vec!["b.test".into()],
        ..CrawlShare::default()
    });
    assert!(crawler.poll_share("http://127.0.0.1:1").await.is_err());
    assert!(crawler.elsewhere().contains("b.test"));
}

#[test]
fn foreign_sites_match_hosts_with_and_without_www_and_ports() {
    let elsewhere: HashSet<String> = ["reddit.com", "blog.test:7100"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let none = HashSet::new();
    for link in ["https://www.reddit.com/r/x", "http://blog.test:7100/1"] {
        assert!(owned_elsewhere(&url(link), &elsewhere, &none), "{link}");
    }
    for link in ["https://old.reddit.com/", "http://blog.test:7101/"] {
        assert!(!owned_elsewhere(&url(link), &elsewhere, &none), "{link}");
    }
    let own: HashSet<String> = ["www.reddit.com".to_owned()].into();
    assert!(!owned_elsewhere(
        &url("https://www.reddit.com/"),
        &elsewhere,
        &own
    ));
    assert_eq!(hosts_of("blog.test:7100"), ["blog.test", "www.blog.test"]);
    assert_eq!(hosts_of("reddit.com"), ["reddit.com", "www.reddit.com"]);
    assert_eq!(hosts_of("[::1]"), ["[::1]", "www.[::1]"]);
}

/// A frontier with queued links of ten hosts, and parked ones for `h0.test`, whose fetch holds
/// its turn.
fn loaded_frontier() -> Frontier {
    let mut frontier = Frontier::new(&test_config(), 2);
    for n in 0..3 {
        for host in 0..10 {
            frontier.push(url(&format!("http://h{host}.test/{n}")), 1);
        }
    }
    let (first, _, turn) = frontier.next(|_| true).unwrap();
    assert!(turn && first.host_str() == Some("h0.test"));
    for n in 3..6 {
        frontier.push(url(&format!("http://h0.test/{n}")), 1);
    }
    frontier
}

/// A submitted page is fetched before earlier links, also on a host with a fetch running or a link just released.
/// Of two submitted pages, the later one goes first.
#[test]
fn a_seed_goes_ahead_of_every_waiting_link() {
    let take = |frontier: &mut Frontier| frontier.next(|_| true).unwrap().0.to_string();
    let mut frontier = loaded_frontier();
    frontier.push_seed(url("http://new.test/a"), "new.test");
    assert_eq!(take(&mut frontier), "http://new.test/a");

    for released in [false, true] {
        let mut frontier = loaded_frontier();
        let running = url("http://h0.test/0");
        if released {
            frontier.done(&running, true);
        }
        frontier.push_seed(url("http://h0.test/first"), "h0.test");
        frontier.push_seed(url("http://h0.test/second"), "h0.test");
        if released {
            // The released link takes the host's turn, and the seeds follow it.
            assert_eq!(take(&mut frontier), "http://h0.test/3");
        }
        frontier.done(&running, true);
        assert_eq!(take(&mut frontier), "http://h0.test/second");
        frontier.done(&running, true);
        assert_eq!(take(&mut frontier), "http://h0.test/first");
    }
}

fn waiting_links(frontier: &Frontier) -> (Vec<String>, usize, Vec<(String, u32)>) {
    let queued = frontier.queue.iter().map(|(url, _)| url.to_string());
    let mut waiting: Vec<_> = frontier.waiting.clone().into_iter().collect();
    waiting.sort();
    (queued.collect(), frontier.parked_len, waiting)
}

/// Dropping the newly foreign hosts together leaves the frontier as dropping them one by one.
#[test]
fn dropping_hosts_in_one_pass_equals_dropping_them_one_by_one() {
    let hosts: HashSet<String> = ["h0.test", "h3.test", "h7.test", "absent.test"]
        .map(String::from)
        .into();
    let (mut together, mut one_by_one) = (loaded_frontier(), loaded_frontier());
    together.drop_hosts(&hosts);
    for host in &hosts {
        one_by_one.drop_hosts(&HashSet::from([host.clone()]));
    }
    assert_eq!(waiting_links(&together), waiting_links(&one_by_one));
    assert_eq!(together.changed, one_by_one.changed);
    let (queued, parked, waiting) = waiting_links(&together);
    assert_eq!(queued.len(), 21);
    assert!(queued.iter().all(|link| !link.contains("h3.test")));
    assert_eq!(parked, 0);
    assert_eq!(waiting.len(), 7);
    assert!(together.changed.contains("h0.test"));
    // Nothing to drop changes nothing.
    let before = waiting_links(&together);
    together.drop_hosts(&HashSet::new());
    assert_eq!(waiting_links(&together), before);
}

/// Requested paths of a site, robots.txt left out.
fn fetched(hits: &Hits) -> Vec<String> {
    let mut paths = paths(hits);
    paths.retain(|path| path != "/robots.txt");
    paths
}
