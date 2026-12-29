//! Memory bounds of one crawl (D0027): frontier, seen set, hosts, robots.txt cache and
//! per-host wait state.

use super::*;

/// A root linking to `/0` … `/{n - 1}`, each a page without links.
fn fan_out(n: usize) -> Vec<(&'static str, Reply)> {
    let links: String = (0..n)
        .map(|i| format!("<a href=\"/{i}\">{i}</a>"))
        .collect();
    let mut pages = vec![("/", html(&links))];
    for i in 0..n {
        pages.push((String::leak(format!("/{i}")), html("leaf")));
    }
    pages
}

#[tokio::test]
async fn a_full_frontier_drops_new_links_and_logs_how_many() {
    let (index_url, _) = spawn_index().await;
    let (site, hits) = spawn_site(fan_out(10)).await;
    let config = Config {
        max_queued_links: NonZeroUsize::new(3).unwrap(),
        private_workers: NonZeroUsize::MIN,
        ..test_config()
    };
    let logs = Captured::up_to(tracing::Level::INFO);
    let _capture = tracing::subscriber::set_default(logs.clone());
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(crawler.crawl(seeds, Scope::Private).await, 4);
    assert_eq!(paths(&hits), ["/", "/0", "/1", "/2", "/robots.txt"]);
    let lines = logs.lines();
    let dropped: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("links dropped for a full frontier"))
        .collect();
    assert_eq!(dropped.len(), 1, "{lines:?}");
    assert!(dropped[0].contains(" dropped=7"), "{dropped:?}");
}

#[test]
fn a_link_dropped_for_a_full_frontier_can_be_queued_later() {
    let config = Config {
        max_queued_links: NonZeroUsize::MIN,
        ..test_config()
    };
    let mut frontier = Frontier::new(&config, 1);
    frontier.push(url("http://a.test/x"), 1);
    frontier.push(url("http://a.test/y"), 1);
    assert_eq!(frontier.dropped_full, 1);
    assert_eq!(frontier.queue.pop_front().unwrap().0.path(), "/x");
    frontier.push(url("http://a.test/y"), 2);
    // Seen once queued: the same id under another spelling is not queued twice.
    frontier.push(url("http://a.test/y?utm_source=feed"), 2);
    assert_eq!(frontier.queue.len(), 1);
    assert_eq!(frontier.dropped_full, 1);
}

/// A heavily linked host with spaced requests parks at most one worker's share of the frontier
/// (8 links, 2 workers: 4); its further links are dropped and counted, so other hosts' links
/// still find room. Before the cap, its parked links filled the frontier.
#[test]
fn a_spaced_host_parks_at_most_one_workers_share_of_the_frontier() {
    let config = Config {
        max_queued_links: NonZeroUsize::new(8).unwrap(),
        ..test_config()
    };
    let mut frontier = Frontier::new(&config, 2);
    for i in 0..10 {
        frontier.push(url(&format!("http://slow.test/{i}")), 1);
    }
    assert_eq!(frontier.dropped_full, 2);
    let spaced = |url: &Url| url.host_str() == Some("slow.test");
    let (first, _, turn) = frontier.next(spaced).unwrap();
    assert!(turn);
    // The other seven come up while the host is busy: four parked, three dropped.
    assert!(frontier.next(spaced).is_none());
    assert_eq!(frontier.parked_len, 4);
    assert_eq!((frontier.dropped_full, frontier.dropped_parked), (2, 3));
    for i in 0..4 {
        frontier.push(url(&format!("http://fast.test/{i}")), 1);
    }
    assert_eq!((frontier.dropped_full, frontier.dropped_parked), (2, 3));
    assert_eq!(
        frontier.next(spaced).unwrap().0.as_str(),
        "http://fast.test/0"
    );
    // The parked links follow one at a time, in order, taking turns with the other host.
    frontier.done(&first, true);
    assert_eq!(
        frontier.next(spaced).unwrap().0.as_str(),
        "http://fast.test/1"
    );
    assert_eq!(
        frontier.next(spaced).unwrap().0.as_str(),
        "http://slow.test/1"
    );
}

/// Links pushed while their host is busy are parked at once, so one page full of links to a busy
/// spaced host takes at most its share (8 links, 2 workers: 4) and leaves the rest to other
/// hosts; before, they were queued and filled the frontier until the next pop.
#[test]
fn links_pushed_for_a_busy_host_are_parked_at_once_up_to_its_share() {
    let config = Config {
        max_queued_links: NonZeroUsize::new(8).unwrap(),
        ..test_config()
    };
    let mut frontier = Frontier::new(&config, 2);
    let spaced = |_: &Url| true;
    frontier.push(url("http://slow.test/"), 0);
    let (first, _, turn) = frontier.next(spaced).unwrap();
    assert!(turn);
    for i in 0..10 {
        frontier.push(url(&format!("http://slow.test/{i}")), 1);
    }
    assert_eq!((frontier.queue.len(), frontier.parked_len), (0, 4));
    assert_eq!((frontier.dropped_full, frontier.dropped_parked), (0, 6));
    // A link dropped for the host's share stays seen.
    frontier.push(url("http://slow.test/9"), 2);
    assert_eq!(frontier.dropped_parked, 6);
    for i in 0..4 {
        frontier.push(url(&format!("http://fast.test/{i}")), 1);
    }
    assert_eq!((frontier.queue.len(), frontier.dropped_full), (4, 0));
    // The released link waits for the turn of the host queued before it.
    frontier.done(&first, true);
    for expected in ["http://fast.test/0", "http://slow.test/0"] {
        assert_eq!(frontier.next(spaced).unwrap().0.as_str(), expected);
    }
}

/// The one-time warning is about a full frontier only: drops for a host's share before it do
/// not silence it.
#[test]
fn the_frontier_full_warning_is_not_silenced_by_earlier_parked_drops() {
    let logs = Captured::up_to(tracing::Level::WARN);
    let _capture = tracing::subscriber::set_default(logs.clone());
    let config = Config {
        max_queued_links: NonZeroUsize::new(2).unwrap(),
        ..test_config()
    };
    // One parked link per host.
    let mut frontier = Frontier::new(&config, 2);
    frontier.push(url("http://slow.test/"), 0);
    frontier.next(|_: &Url| true).unwrap();
    frontier.push(url("http://slow.test/1"), 1);
    frontier.push(url("http://slow.test/2"), 1);
    assert_eq!((frontier.dropped_full, frontier.dropped_parked), (0, 1));
    for i in 0..3 {
        frontier.push(url(&format!("http://fast.test/{i}")), 1);
    }
    assert_eq!((frontier.dropped_full, frontier.dropped_parked), (2, 1));
    let lines = logs.lines();
    let warnings = lines
        .iter()
        .filter(|line| line.contains("frontier full"))
        .count();
    assert_eq!(warnings, 1, "{lines:?}");
}

/// The end-of-crawl lines count each cause apart. A public crawl with 2 workers and a frontier
/// of 4 (2 parked per host): the root's ten links fill the frontier with four (six dropped);
/// `/0` takes the host's turn, `/1` and `/2` are parked and `/3` is dropped.
#[tokio::test]
async fn the_end_of_crawl_lines_count_full_and_parked_drops_apart() {
    let (index_url, _) = spawn_index().await;
    let (site, hits) = spawn_site(fan_out(10)).await;
    let base = public_base("parked-drops.test", site);
    let config = Config {
        max_queued_links: NonZeroUsize::new(4).unwrap(),
        public_workers: NonZeroUsize::new(2).unwrap(),
        ..test_config()
    };
    let logs = Captured::up_to(tracing::Level::INFO);
    let _capture = tracing::subscriber::set_default(logs.clone());
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("{base}/"))];
    assert_eq!(crawler.crawl(seeds, Scope::Public).await, 4);
    assert_eq!(paths(&hits), ["/", "/0", "/1", "/2", "/robots.txt"]);
    let lines = logs.lines();
    let line = |message: &str| -> Vec<&String> {
        lines.iter().filter(|line| line.contains(message)).collect()
    };
    let full = line("links dropped for a full frontier");
    assert_eq!(full.len(), 1, "{lines:?}");
    assert!(full[0].contains(" dropped=6"), "{full:?}");
    let parked = line("links dropped beyond a spaced host's share of the frontier");
    assert_eq!(parked.len(), 1, "{lines:?}");
    assert!(parked[0].contains(" dropped=1"), "{parked:?}");
}

#[test]
fn the_seen_set_forgets_its_oldest_ids_beyond_its_capacity() {
    let mut seen = Seen::new(3);
    for id in ["a", "b", "c", "d"] {
        seen.insert(id);
    }
    assert!(!seen.contains("a"));
    assert!(["b", "c", "d"].iter().all(|id| seen.contains(id)));
    // A repeated insert does not take a second place.
    seen.insert("d");
    seen.insert("e");
    assert!(!seen.contains("b") && seen.contains("c"));
    assert_eq!((seen.ids.len(), seen.order.len()), (3, 3));
}

#[tokio::test]
async fn a_crawl_fetches_from_at_most_max_hosts_hosts() {
    let (index_url, _) = spawn_index().await;
    let (others, other_hits) = spawn_site(vec![
        ("/b", html("b")),
        ("/c", html("c")),
        ("/d", html("d")),
    ])
    .await;
    let links: String = ["b", "c", "d"]
        .iter()
        .map(|h| {
            let base = public_base(&format!("{h}.hosts.test"), others);
            format!("<a href=\"{base}/{h}\">{h}</a>")
        })
        .collect();
    let (root, root_hits) = spawn_site(vec![("/", html(&links))]).await;
    let root = public_base("a.hosts.test", root);
    let config = Config {
        max_hosts: NonZeroUsize::new(2).unwrap(),
        public_workers: NonZeroUsize::MIN,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("{root}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 2);
    assert_eq!(paths(&root_hits), ["/", "/robots.txt"]);
    // No robots.txt request for a host beyond the limit either.
    assert_eq!(paths(&other_hits), ["/b", "/robots.txt"]);
    let hosts: Vec<String> = crawler.status().public.hosts.into_keys().collect();
    assert_eq!(hosts.len(), 2, "{hosts:?}");
}

#[test]
fn the_robots_cache_drops_the_least_recently_used_origin() {
    let mut cache = RobotsCache::new(NonZeroUsize::new(2).unwrap());
    let a = cache.cell(Scope::Public, "http://a.test");
    let b = cache.cell(Scope::Public, "http://b.test");
    // `a` is used again, so `b` is the least recently used when `c` comes.
    assert!(Arc::ptr_eq(&a, &cache.cell(Scope::Public, "http://a.test")));
    cache.cell(Scope::Public, "http://c.test");
    assert_eq!(cache.len(), 2);
    assert!(Arc::ptr_eq(&a, &cache.cell(Scope::Public, "http://a.test")));
    assert!(!Arc::ptr_eq(
        &b,
        &cache.cell(Scope::Public, "http://b.test")
    ));
    assert_eq!(cache.len(), 2);
    // Scopes are separate entries.
    let private = cache.cell(Scope::Private, "http://a.test");
    assert!(!Arc::ptr_eq(&a, &private));
}

#[test]
fn host_wait_state_forgets_hosts_whose_wait_is_over() {
    let mut slots = HostSlots::default();
    let start = Instant::now();
    let first = slots.reserve("busy.test", Duration::from_secs(60));
    assert!(first <= Instant::now());
    for i in 0..3_000 {
        slots.reserve(&format!("h{i}.test"), Duration::ZERO);
    }
    assert!(slots.next.len() <= 1_024, "{}", slots.next.len());
    // A host still within its interval is kept, and its next request waits.
    let next = slots.reserve("busy.test", Duration::from_secs(60));
    assert!(next >= start + Duration::from_secs(60));
}
