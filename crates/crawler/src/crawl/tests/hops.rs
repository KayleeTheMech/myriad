//! Domain hops (`max_site_hops`): a link to another registrable domain is a hop, one within the
//! domain is not.

use super::*;

/// Requested paths of a site, robots.txt left out.
fn fetched(hits: &Hits) -> Vec<String> {
    let mut paths = paths(hits);
    paths.retain(|path| path != "/robots.txt");
    paths
}

/// A site per domain on its own port, each linking to the next: `hop-a.test` links within itself
/// (`/` to `/a1` to `/a2`) before it links to `hop-b.test`, which links to `hop-c.test`, which
/// links to `hop-d.test`. Returns the seed and each site's hits, a to d.
async fn chain() -> (String, [Hits; 4]) {
    let (d, d_hits) = spawn_site(vec![("/", html("end"))]).await;
    let (c, c_hits) = spawn_site(vec![(
        "/",
        html(&format!(
            "<a href=\"/c1\">in</a><a href=\"http://hop-d.test:{}/\">d</a>",
            d.port()
        )),
    )])
    .await;
    let (b, b_hits) = spawn_site(vec![(
        "/",
        html(&format!(
            "<a href=\"/b1\">in</a><a href=\"http://hop-c.test:{}/\">c</a>",
            c.port()
        )),
    )])
    .await;
    let (a, a_hits) = spawn_site(vec![
        ("/", html("<a href=\"/a1\">in</a>")),
        ("/a1", html("<a href=\"/a2\">in</a>")),
        (
            "/a2",
            html(&format!(
                "<a href=\"http://hop-b.test:{}/\">b</a>",
                b.port()
            )),
        ),
    ])
    .await;
    for (host, _) in [
        ("hop-a.test", a),
        ("hop-b.test", b),
        ("hop-c.test", c),
        ("hop-d.test", d),
    ] {
        test_seam::add_public_host(host, localhost());
    }
    (
        format!("http://hop-a.test:{}/", a.port()),
        [a_hits, b_hits, c_hits, d_hits],
    )
}

/// How many of a to d the crawl fetched pages from, with `limit` as `max_site_hops`.
async fn domains_reached(limit: Option<u32>) -> (usize, Vec<Vec<String>>) {
    let (index_url, _) = spawn_index().await;
    let (seed, sites) = chain().await;
    let config = Config {
        max_site_hops: limit,
        ..test_config()
    };
    crawler_with(&index_url, config)
        .crawl(vec![url(&seed)], Scope::Public)
        .await;
    let fetched: Vec<Vec<String>> = sites.iter().map(fetched).collect();
    (
        fetched.iter().filter(|paths| !paths.is_empty()).count(),
        fetched,
    )
}

#[tokio::test]
async fn links_within_a_domain_are_no_hops_and_the_limit_stops_at_its_domain() {
    let (reached, fetched) = domains_reached(Some(0)).await;
    // Zero hops: a's own pages, three links deep, and nothing beyond.
    assert_eq!(reached, 1, "{fetched:?}");
    assert_eq!(fetched[0], ["/", "/a1", "/a2"]);

    let (reached, fetched) = domains_reached(Some(1)).await;
    assert_eq!(reached, 2, "{fetched:?}");
    // b's own link inside b is followed, c's page is not.
    assert_eq!(fetched[1], ["/", "/b1"]);

    let (reached, fetched) = domains_reached(Some(2)).await;
    assert_eq!(reached, 3, "{fetched:?}");
    assert!(fetched[3].is_empty());
}

/// A seed site's redirector (`/out`) into another domain is a hop like a link: with no hop
/// left neither the target nor its robots.txt is fetched and nothing of it is ingested; with
/// one hop the target is crawled and its own links stop there.
#[tokio::test]
async fn a_redirect_into_another_domain_needs_a_hop_left() {
    for (limit, followed) in [(0, false), (1, true)] {
        let (index_url, posts) = spawn_index().await;
        let (far, far_hits) = spawn_site(vec![
            ("/", html("<a href=\"/more\">more</a>")),
            ("/more", html("more")),
        ])
        .await;
        let far = public_base("redirected-far.test", far);
        let (seed, _) = spawn_site(vec![
            ("/", html("<a href=\"/out\">out</a>")),
            ("/out", Reply::Redirect(format!("{far}/"))),
        ])
        .await;
        let seed = public_base("redirector.test", seed);
        let config = Config {
            max_site_hops: Some(limit),
            ..test_config()
        };
        crawler_with(&index_url, config)
            .crawl(vec![url(&format!("{seed}/"))], Scope::Public)
            .await;
        let ingested: Vec<String> = posted_urls(&posts).into_iter().map(|(_, u)| u).collect();
        if followed {
            assert_eq!(fetched(&far_hits), ["/", "/more"], "limit {limit}");
            assert!(ingested.contains(&format!("{far}/")), "{ingested:?}");
        } else {
            assert!(paths(&far_hits).is_empty(), "limit {limit}: {far_hits:?}");
            assert_eq!(ingested, [format!("{seed}/")]);
        }
    }
}

#[tokio::test]
async fn unset_follows_links_into_every_domain() {
    let (reached, fetched) = domains_reached(None).await;
    assert_eq!(reached, 4, "{fetched:?}");
}

/// `test_config` with a domain hop limit, so the frontier keeps its domain table.
fn limited() -> Config {
    Config {
        max_site_hops: Some(5),
        ..test_config()
    }
}

/// A domain keeps the fewest hops of any path to it, whichever path comes first.
#[test]
fn a_shorter_path_to_a_domain_wins() {
    let mut frontier = Frontier::new(&limited(), 1);
    assert_eq!(frontier.hops_of("b.test"), 0);
    frontier.push_hopped(url("http://b.test/long"), 1, "b.test", 3);
    assert_eq!(frontier.hops_of("b.test"), 3);
    frontier.push_hopped(url("http://b.test/short"), 1, "b.test", 1);
    assert_eq!(frontier.hops_of("b.test"), 1);
    // A longer path later, to a link already queued or not, does not raise it.
    frontier.push_hopped(url("http://b.test/short"), 1, "b.test", 2);
    frontier.push_hopped(url("http://b.test/other"), 1, "b.test", 4);
    assert_eq!(frontier.hops_of("b.test"), 1);
}

/// Links into ever new domains cannot grow the table past its bound, and a domain it holds keeps
/// updating; a dropped link leaves no count behind.
#[test]
fn the_domain_table_is_bounded() {
    let config = Config {
        max_seen_links: NonZeroUsize::new(2).unwrap(),
        ..limited()
    };
    let mut frontier = Frontier::new(&config, 1);
    for n in 0..10 {
        let domain = format!("d{n}.test");
        frontier.push_hopped(url(&format!("http://{domain}/")), 1, &domain, 1);
    }
    assert_eq!(frontier.queue.len(), 2);
    assert_eq!(frontier.dropped_full, 8);
    assert_eq!(frontier.hops_of("d0.test"), 1);
    frontier.push_hopped(url("http://d0.test/more"), 1, "d0.test", 0);
    assert_eq!(frontier.hops_of("d0.test"), 0);
    assert_eq!(frontier.push_revisit(url("http://d9.test/")), None);
}

/// Without a limit (the default) no table is kept: its bound drops no link and no revisit of a
/// long crawl, and it costs no memory.
#[test]
fn without_a_limit_the_domain_table_drops_nothing() {
    let config = Config {
        max_seen_links: NonZeroUsize::new(2).unwrap(),
        ..test_config()
    };
    assert_eq!(config.max_site_hops, None);
    let mut frontier = Frontier::new(&config, 1);
    for n in 0..10 {
        let domain = format!("d{n}.test");
        frontier.push_hopped(url(&format!("http://{domain}/")), 1, &domain, 1);
    }
    assert_eq!(frontier.queue.len(), 10);
    assert_eq!(frontier.dropped_full, 0);
    assert_eq!(frontier.hops_of("d0.test"), 0);
    assert_eq!(frontier.push_revisit(url("http://other.test/")), Some(true));
}

/// The shorter path to `hop-b.test` decides how far its pages' links go: the page behind the
/// direct link from the seed reaches c with a limit of 2, though the path through x is longer.
#[tokio::test]
async fn the_domain_keeps_the_shorter_of_two_paths() {
    let (index_url, _) = spawn_index().await;
    let (c, c_hits) = spawn_site(vec![("/", html("end"))]).await;
    let (b, _) = spawn_site(vec![
        (
            "/near",
            html(&format!(
                "<a href=\"http://short-c.test:{}/\">c</a>",
                c.port()
            )),
        ),
        (
            "/far",
            html(&format!(
                "<a href=\"http://short-c.test:{}/far\">c</a>",
                c.port()
            )),
        ),
    ])
    .await;
    let (x, _) = spawn_site(vec![(
        "/",
        html(&format!(
            "<a href=\"http://short-b.test:{}/far\">b</a>",
            b.port()
        )),
    )])
    .await;
    let (a, _) = spawn_site(vec![(
        "/",
        html(&format!(
            "<a href=\"http://short-x.test:{}/\">x</a><a href=\"http://short-b.test:{}/near\">b</a>",
            x.port(),
            b.port()
        )),
    )])
    .await;
    for (host, _) in [
        ("short-a.test", a),
        ("short-b.test", b),
        ("short-c.test", c),
        ("short-x.test", x),
    ] {
        test_seam::add_public_host(host, localhost());
    }
    let config = Config {
        max_site_hops: Some(2),
        ..test_config()
    };
    let seeds = vec![url(&format!("http://short-a.test:{}/", a.port()))];
    crawler_with(&index_url, config)
        .crawl(seeds, Scope::Public)
        .await;
    // b is one hop from the seed, so its pages' links to c (two hops) are followed, including the
    // page the longer path through x found.
    assert_eq!(fetched(&c_hits), ["/", "/far"]);
}
