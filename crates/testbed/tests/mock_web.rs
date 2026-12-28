//! Gate tests of the testbed's web (D0104): determinism, size, and a manifest whose slop
//! flags match what the pages contain. They run against real servers on `127.0.0.1:0`.
//!
//! The slop detectors below look at the served HTML only, never at the generator's classification,
//! so a flag and its content can only agree if the generator really produced the signal.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::net::SocketAddr;

use scraper::{Html, Selector};
use sha2::{Digest, Sha256};

use testbed::generate::{self, ALL_SLOP, Kind, MIXED_SLOP, Site, Slop};
use testbed::mock_sites::{self, DEFAULT_HOSTS, ManifestEntry, RequestRecord, Web};
use testbed::wiki_sample;

const SEED: u64 = generate::DEFAULT_SEED;
const CRAWLER_UA: &str = "myriad-testbed/0.1";
const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:130.0) Gecko/20100101 Firefox/130.0";

fn default_web(seed: u64) -> Web {
    Web::new(mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap(), seed)
}

struct Client {
    http: reqwest::Client,
    base: String,
}

impl Client {
    async fn new(web: Web, user_agent: &str) -> Client {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = mock_sites::app(web).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Client::at(&base, user_agent)
    }

    /// Another client of the same server.
    fn at(base: &str, user_agent: &str) -> Client {
        Client {
            http: reqwest::Client::builder()
                .user_agent(user_agent)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            base: base.to_owned(),
        }
    }

    async fn get(&self, host: &str, path: &str) -> (u16, String) {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .header(reqwest::header::HOST, host)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    }

    async fn page(&self, host: &str, path: &str) -> String {
        let (status, body) = self.get(host, path).await;
        assert_eq!(status, 200, "{host}{path}");
        body
    }

    async fn manifest(&self, host: &str) -> Vec<ManifestEntry> {
        serde_json::from_str(&self.page(host, "/manifest.json").await).unwrap()
    }
}

fn path_of(url: &str) -> String {
    reqwest::Url::parse(url).unwrap().path().to_owned()
}

fn sel(css: &str) -> Selector {
    Selector::parse(css).unwrap()
}

/// All hosts of the default web with the sites a generator needs.
fn with_sites(seed: u64, mut each: impl FnMut(&Site)) {
    let hosts: Vec<(String, u32)> = mock_sites::parse_hosts(DEFAULT_HOSTS)
        .unwrap()
        .into_iter()
        .collect();
    let mixed: Vec<(String, u32)> = hosts
        .iter()
        .filter(|(h, _)| Kind::of(h) == Kind::Mixed)
        .cloned()
        .collect();
    let twins = generate::twins(seed, &mixed);
    for (host, count) in &hosts {
        let peers: Vec<(String, u32)> = hosts
            .iter()
            .filter(|(h, _)| h != host && Kind::of(h) == Kind::Slop)
            .cloned()
            .collect();
        each(&Site {
            seed,
            host,
            count: *count,
            port: "",
            peers: &peers,
            twins: if host == generate::PUBLIC_HOST {
                &twins
            } else {
                &[]
            },
        });
    }
}

/// The twins of the default web's mixed hosts.
fn twin_pages(seed: u64) -> Vec<generate::Twin> {
    let mixed: Vec<(String, u32)> = mock_sites::parse_hosts(DEFAULT_HOSTS)
        .unwrap()
        .into_iter()
        .filter(|(h, _)| Kind::of(h) == Kind::Mixed)
        .collect();
    generate::twins(seed, &mixed)
}

// --- slop detectors ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Signal {
    KeywordStuffing,
    HiddenText,
    Doorway,
    LinkFarm,
    NearDuplicate,
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Words of the article's own paragraphs, without byline and ad blocks.
fn body_words(doc: &Html) -> Vec<String> {
    doc.select(&sel("article > p:not(.byline)"))
        .flat_map(|p| words(&p.text().collect::<String>()))
        .collect()
}

fn link_targets(doc: &Html) -> Vec<String> {
    doc.select(&sel("a[href]"))
        .map(|a| a.value().attr("href").unwrap().to_owned())
        .collect()
}

/// Signals visible in one page. Near duplicates need other pages, see [`near_duplicates`].
fn signals(host: &str, html: &str) -> HashSet<Signal> {
    let doc = Html::parse_document(html);
    let mut found = HashSet::new();

    let body = body_words(&doc);
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in &body {
        *counts.entry(word).or_default() += 1;
    }
    let top = counts.values().copied().max().unwrap_or(0);
    if body.len() >= 20 && top * 100 > body.len() * 15 {
        found.insert(Signal::KeywordStuffing);
    }

    let hiding = [
        "display:none",
        "visibility:hidden",
        "left:-9999px",
        "font-size:0",
    ];
    let hidden_text = doc.select(&sel("[style]")).any(|e| {
        let style = e.value().attr("style").unwrap_or_default();
        hiding.iter().any(|h| style.contains(h)) && e.text().any(|t| !t.trim().is_empty())
    });
    if hidden_text {
        found.insert(Signal::HiddenText);
    }

    let links = link_targets(&doc);
    if body.len() < 30 && links.len() >= 15 {
        found.insert(Signal::Doorway);
    }

    let foreign = links
        .iter()
        .filter_map(|l| reqwest::Url::parse(l).ok())
        .filter(|u| u.host_str().is_some_and(|h| h != host))
        .count();
    if foreign >= 15 {
        found.insert(Signal::LinkFarm);
    }
    found
}

/// Pages that share at least half of their word triples with another page.
fn near_duplicates(pages: &[Vec<String>]) -> HashSet<usize> {
    let shingles: Vec<HashSet<String>> = pages
        .iter()
        .map(|words| words.windows(3).map(|w| w.join(" ")).collect())
        .collect();
    let mut owners: HashMap<&str, Vec<usize>> = HashMap::new();
    for (page, set) in shingles.iter().enumerate() {
        for shingle in set {
            owners.entry(shingle).or_default().push(page);
        }
    }
    let mut flagged = HashSet::new();
    for (page, set) in shingles.iter().enumerate() {
        let mut shared: HashMap<usize, usize> = HashMap::new();
        for shingle in set {
            for &other in &owners[shingle.as_str()] {
                if other != page {
                    *shared.entry(other).or_default() += 1;
                }
            }
        }
        if shared.values().any(|&n| n * 2 >= set.len()) && !set.is_empty() {
            flagged.insert(page);
        }
    }
    flagged
}

// --- gate: same seed, same bytes --------------------------------------------------------------

fn digest_of_web(seed: u64) -> Vec<u8> {
    let mut hash = Sha256::new();
    with_sites(seed, |site| {
        hash.update(generate::index_html(site));
        for number in 0..site.total() {
            hash.update(generate::page_html(site, number, false));
            hash.update(generate::page_html(site, number, true));
        }
        hash.update(generate::trap_html(site, 3, 7));
    });
    hash.finalize().to_vec()
}

#[tokio::test]
async fn the_same_seed_gives_identical_bytes() {
    assert_eq!(digest_of_web(SEED), digest_of_web(SEED));
    assert_ne!(digest_of_web(SEED), digest_of_web(SEED + 1));

    let first = Client::new(default_web(SEED), CRAWLER_UA).await;
    let second = Client::new(default_web(SEED), CRAWLER_UA).await;
    let other = Client::new(default_web(SEED + 1), CRAWLER_UA).await;
    let hosts: Vec<String> = mock_sites::parse_hosts(DEFAULT_HOSTS)
        .unwrap()
        .into_keys()
        .collect();
    for host in &hosts {
        let manifest = first.page(host, "/manifest.json").await;
        assert_eq!(
            manifest,
            second.page(host, "/manifest.json").await,
            "{host}"
        );
        assert_ne!(manifest, other.page(host, "/manifest.json").await, "{host}");
        for path in ["/", "/page/0", "/page/17", "/page/999", "/robots.txt"] {
            assert_eq!(
                first.page(host, path).await,
                second.page(host, path).await,
                "{host}{path}"
            );
        }
    }
    assert_eq!(
        first.get("slop-a.test", "/trap/5/9").await,
        second.get("slop-a.test", "/trap/5/9").await
    );
}

// --- gate: at least 1000 pages per host -------------------------------------------------------

#[tokio::test]
async fn every_generated_host_has_more_than_1000_manifest_pages() {
    let client = Client::new(default_web(SEED), CRAWLER_UA).await;
    let hosts = mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap();
    assert_eq!(
        hosts.len(),
        7,
        "7 generated hosts plus 3 Wikipedia hosts make 10"
    );
    let twin_count = twin_pages(SEED).len();
    for (host, count) in &hosts {
        let manifest = client.manifest(host).await;
        assert!(manifest.len() > 1000, "{host}: {} pages", manifest.len());
        let twins = if host == generate::PUBLIC_HOST {
            twin_count
        } else {
            0
        };
        assert_eq!(manifest.len(), *count as usize + twins);
        let urls: HashSet<&str> = manifest.iter().map(|e| e.url.as_str()).collect();
        let ids: HashSet<&str> = manifest.iter().map(|e| e.canonical_id.as_str()).collect();
        assert_eq!(urls.len(), manifest.len(), "{host}: duplicate URLs");
        assert_eq!(ids.len(), manifest.len(), "{host}: duplicate canonical ids");
        for entry in [&manifest[0], &manifest[manifest.len() - 1]] {
            assert_eq!(
                entry.canonical_id,
                common::canonical_page_id(&entry.url).unwrap()
            );
            assert_eq!(entry.host, *host);
            client.page(host, &path_of(&entry.url)).await;
        }
        let beyond = format!("/page/{}", manifest.len());
        assert_eq!(client.get(host, &beyond).await.0, 404, "{host}");
    }
}

// --- gate: manifest slop flags match the content ----------------------------------------------

#[tokio::test]
async fn manifest_slop_flags_match_the_generated_content() {
    let server = Client::new(default_web(SEED), CRAWLER_UA).await;
    let browser = Client::at(&server.base, BROWSER_UA);
    let hosts: Vec<String> = mock_sites::parse_hosts(DEFAULT_HOSTS)
        .unwrap()
        .into_keys()
        .collect();

    for host in &hosts {
        let manifest = server.manifest(host).await;
        let mut pages = Vec::with_capacity(manifest.len());
        for entry in &manifest {
            pages.push(server.page(host, &path_of(&entry.url)).await);
        }
        let near = near_duplicates(
            &pages
                .iter()
                .map(|html| body_words(&Html::parse_document(html)))
                .collect::<Vec<_>>(),
        );

        let mut seen: HashSet<Signal> = HashSet::new();
        let mut mismatches = Vec::new();
        let mut slop_pages = 0;
        let mut cloaked = 0;
        for (number, (entry, html)) in manifest.iter().zip(&pages).enumerate() {
            let mut found = signals(host, html);
            if near.contains(&number) {
                found.insert(Signal::NearDuplicate);
            }
            if found.is_empty() == entry.slop {
                mismatches.push(format!(
                    "page {number}: slop {} but signals {found:?}",
                    entry.slop
                ));
            }
            seen.extend(&found);
            if entry.slop {
                slop_pages += 1;
                let seen_by_browser = browser.page(host, &path_of(&entry.url)).await;
                if seen_by_browser != *html {
                    cloaked += 1;
                    let doc_signals = signals(host, &seen_by_browser);
                    assert!(
                        doc_signals.is_empty(),
                        "{host} page {number}: browser view of a cloaked page is not clean"
                    );
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "{host}: {} mismatches, first: {:?}",
            mismatches.len(),
            &mismatches[..mismatches.len().min(5)]
        );

        let share = slop_pages as f64 / manifest.len() as f64;
        match Kind::of(host) {
            Kind::Newspaper | Kind::Blog => {
                assert_eq!(slop_pages, 0, "{host}");
                assert_eq!(cloaked, 0);
            }
            Kind::Mixed => {
                assert!((0.25..=0.55).contains(&share), "{host}: slop share {share}");
                assert!(!seen.contains(&Signal::LinkFarm), "{host}");
                assert!(seen.len() >= MIXED_SLOP.len(), "{host}: {seen:?}");
                assert_eq!(cloaked, 0, "{host}");
            }
            Kind::Slop => {
                assert_eq!(slop_pages, manifest.len(), "{host}: every page is slop");
                assert!(seen.len() >= ALL_SLOP.len() - 1, "{host}: {seen:?}");
                assert!(cloaked > 0, "{host}: no cloaked pages");
            }
        }
    }
}

#[test]
fn every_kind_of_slop_occurs_on_the_hosts_that_should_have_it() {
    with_sites(SEED, |site| {
        let kinds: HashSet<Slop> = (0..site.count)
            .filter_map(|n| generate::slop_kind(site, n))
            .collect();
        match Kind::of(site.host) {
            Kind::Slop => assert_eq!(kinds, ALL_SLOP.into_iter().collect(), "{}", site.host),
            Kind::Mixed => assert_eq!(kinds, MIXED_SLOP.into_iter().collect(), "{}", site.host),
            _ => assert!(kinds.is_empty(), "{}", site.host),
        }
    });
}

#[tokio::test]
async fn cloaked_pages_differ_by_user_agent_and_say_so() {
    let server = Client::new(default_web(SEED), CRAWLER_UA).await;
    let browser = Client::at(&server.base, BROWSER_UA);
    let no_agent = Client {
        http: reqwest::Client::new(),
        base: server.base.clone(),
    };
    let site_pages: Vec<u32> = {
        let mut cloaked = Vec::new();
        with_sites(SEED, |site| {
            if site.host == "slop-a.test" {
                cloaked = (0..site.count)
                    .filter(|&n| generate::slop_kind(site, n) == Some(Slop::Cloaked))
                    .take(5)
                    .collect();
            }
        });
        cloaked
    };
    assert_eq!(site_pages.len(), 5);
    for number in site_pages {
        let path = format!("/page/{number}");
        let crawler_view = server.page("slop-a.test", &path).await;
        let browser_view = browser.page("slop-a.test", &path).await;
        assert_ne!(crawler_view, browser_view);
        // Clients without a user agent are not browsers.
        assert_eq!(no_agent.page("slop-a.test", &path).await, crawler_view);
        assert!(!signals("slop-a.test", &crawler_view).is_empty());
        assert!(signals("slop-a.test", &browser_view).is_empty());
    }
}

// --- hosts of each class ----------------------------------------------------------------------

#[tokio::test]
async fn newspapers_have_ad_blocks_and_bias_labels_per_article() {
    let client = Client::new(default_web(SEED), CRAWLER_UA).await;
    for host in ["news-a.test", "news-b.test"] {
        let manifest = client.manifest(host).await;
        assert!(manifest.iter().all(|e| e.language == "en"));
        assert!(manifest.iter().any(|e| e.bias.is_empty()), "{host}");
        let split = generate::stance_split(host).unwrap();
        // The editorial stance is the ratio of sides over the articles touching each stance.
        for (&(first, second), percent) in generate::STANCES.iter().zip(split) {
            let has = |e: &ManifestEntry, side: &str| e.bias.iter().any(|l| l == side);
            let firsts = manifest.iter().filter(|e| has(e, first)).count();
            let seconds = manifest.iter().filter(|e| has(e, second)).count();
            assert!(
                !manifest.iter().any(|e| has(e, first) && has(e, second)),
                "{host}: an article takes both sides on {first}"
            );
            let touched = (firsts + seconds) * 100 / manifest.len();
            let share = firsts * 100 / (firsts + seconds);
            assert!((40..=60).contains(&touched), "{host} {first}: {touched} %");
            assert!(
                share.abs_diff(percent as usize) <= 10,
                "{host} {first}: {share} %, expected {percent} %"
            );
        }
        for number in [0, 1, 250, 1000] {
            let doc = Html::parse_document(&client.page(host, &format!("/page/{number}")).await);
            assert!(
                doc.select(&sel("aside.ad")).count() >= 2,
                "{host} page {number}"
            );
        }
    }
    for host in ["blog.test", "mixed-a.test", "slop-a.test"] {
        assert!(
            client
                .manifest(host)
                .await
                .iter()
                .all(|e| e.bias.is_empty()),
            "{host}"
        );
    }
}

#[tokio::test]
async fn link_farms_link_across_slop_hosts() {
    let client = Client::new(default_web(SEED), CRAWLER_UA).await;
    for (host, other) in [
        ("slop-a.test", "slop-b.test"),
        ("slop-b.test", "slop-a.test"),
    ] {
        let manifest = client.manifest(host).await;
        let mut farm_pages = 0;
        for entry in manifest.iter().take(120) {
            let html = client.page(host, &path_of(&entry.url)).await;
            if signals(host, &html).contains(&Signal::LinkFarm) {
                farm_pages += 1;
                let doc = Html::parse_document(&html);
                let hosts: HashSet<String> = link_targets(&doc)
                    .iter()
                    .filter_map(|l| reqwest::Url::parse(l).ok())
                    .filter_map(|u| u.host_str().map(str::to_owned))
                    .collect();
                assert_eq!(hosts, HashSet::from([other.to_owned()]), "{host}");
            }
        }
        assert!(farm_pages > 0, "{host}: no link farm among 120 pages");
    }
}

#[tokio::test]
async fn crawler_traps_are_endless_on_slop_hosts_only_and_outside_the_manifest() {
    let client = Client::new(default_web(SEED), CRAWLER_UA).await;
    for host in ["slop-a.test", "slop-b.test"] {
        let entry_page = Html::parse_document(&client.page(host, "/page/0").await);
        let entry = link_targets(&entry_page)
            .into_iter()
            .find(|l| l.starts_with("/trap/"))
            .unwrap_or_else(|| panic!("{host}: page 0 does not lead into the trap"));
        let mut path = entry;
        let mut previous_depth = 0;
        for _ in 0..300 {
            let doc = Html::parse_document(&client.page(host, &path).await);
            let deeper: Vec<String> = link_targets(&doc)
                .into_iter()
                .filter(|l| l.starts_with("/trap/"))
                .collect();
            assert_eq!(deeper.len(), 3, "{host}{path}");
            let depth: u32 = deeper[0].split('/').nth(2).unwrap().parse().unwrap();
            assert_eq!(depth, previous_depth + 1);
            previous_depth = depth;
            path = deeper[0].clone();
        }
        assert!(
            client
                .manifest(host)
                .await
                .iter()
                .all(|e| !e.url.contains("/trap/"))
        );
    }
    for host in ["blog.test", "news-a.test", "mixed-a.test"] {
        assert_eq!(client.get(host, "/trap/0/0").await.0, 404, "{host}");
    }
}

// --- request log ------------------------------------------------------------------------------

fn record(host: &str, path: &str, user_agent: Option<&str>) -> RequestRecord {
    RequestRecord {
        host: host.to_owned(),
        path: path.to_owned(),
        user_agent: user_agent.map(str::to_owned),
        client_ip: Some("127.0.0.1".to_owned()),
    }
}

impl Client {
    async fn requests(&self, host: &str) -> Vec<RequestRecord> {
        serde_json::from_str(&self.page(host, "/requests.json").await).unwrap()
    }
}

#[tokio::test]
async fn requests_json_lists_every_request_served_to_a_host_in_order() {
    let server = Client::new(default_web(SEED), CRAWLER_UA).await;
    let no_agent = Client {
        http: reqwest::Client::new(),
        base: server.base.clone(),
    };
    assert_eq!(server.requests("blog.test:29900").await, []);

    for path in [
        "/robots.txt",
        "/",
        "/page/3?x=1&y=%20",
        "/nope",
        "/page/99999",
    ] {
        server.get("Blog.test:29900", path).await;
    }
    server.get("slop-a.test", "/trap/0/5").await;
    no_agent.get("news-a.test", "/page/1").await;
    // The two interfaces are not recorded, and neither are requests to unknown hosts.
    server.get("blog.test:29900", "/manifest.json").await;
    server.get("unknown.test", "/").await;
    assert_eq!(server.get("unknown.test", "/requests.json").await.0, 404);

    let expected = vec![
        record("blog.test", "/robots.txt", Some(CRAWLER_UA)),
        record("blog.test", "/", Some(CRAWLER_UA)),
        record("blog.test", "/page/3?x=1&y=%20", Some(CRAWLER_UA)),
        record("blog.test", "/nope", Some(CRAWLER_UA)),
        record("blog.test", "/page/99999", Some(CRAWLER_UA)),
    ];
    assert_eq!(server.requests("blog.test").await, expected);
    // Reading the log does not add to it, and the port does not select a different log.
    assert_eq!(server.requests("BLOG.test:29900").await, expected);
    assert_eq!(
        server.requests("slop-a.test").await,
        [record("slop-a.test", "/trap/0/5", Some(CRAWLER_UA))]
    );
    assert_eq!(
        server.requests("news-a.test").await,
        [record("news-a.test", "/page/1", None)]
    );
    assert_eq!(server.requests("news-b.test").await, []);
}

#[tokio::test]
async fn requests_json_is_served_for_wikipedia_hosts_too() {
    let data = tempfile::tempdir().unwrap();
    let dump = data.path().join("dump");
    fs::create_dir_all(&dump).unwrap();
    write_fixture_dump(&dump, "en");
    wiki_sample::sample_with_total("en", 13_000, &dump, &data.path().join("out/en"), "index")
        .unwrap();
    let web = Web::new(mock_sites::Hosts::new(), SEED)
        .with_wikipedia(&data.path().join("out"))
        .unwrap();
    let client = Client::new(web, CRAWLER_UA).await;
    client.get("en.wikipedia.test", "/wiki/Article_0").await;
    assert_eq!(
        client.requests("en.wikipedia.test").await,
        [record(
            "en.wikipedia.test",
            "/wiki/Article_0",
            Some(CRAWLER_UA)
        )]
    );
}

// --- intranet host ----------------------------------------------------------------------------

fn token_is_lowercase_alphanumeric(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// The default hosts plus the intranet, as one process would serve them in a test.
fn web_with_intranet() -> Web {
    let mut hosts = mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap();
    hosts.insert(generate::INTRANET_HOST.to_owned(), 100);
    Web::new(hosts, SEED)
}

fn hrefs(html: &str) -> Vec<String> {
    link_targets(&Html::parse_document(html))
}

#[tokio::test]
async fn intranet_pages_carry_the_word_and_link_to_the_public_site_only() {
    let client = Client::new(web_with_intranet(), CRAWLER_UA).await;
    let host = "intranet.test:29900";
    let manifest = client.manifest(host).await;
    assert_eq!(manifest.len(), 100);
    assert!(manifest.iter().all(|e| !e.slop && e.bias.is_empty()));
    assert!(manifest.iter().all(|e| e.host == generate::INTRANET_HOST));
    assert!(
        manifest
            .iter()
            .all(|e| !e.url.contains("from-public") && !e.url.contains("only-from-intranet"))
    );
    assert!(token_is_lowercase_alphanumeric(generate::INTRANET_WORD));

    let back = "http://blog.test:29900/only-from-intranet";
    let mut paths = vec!["/".to_owned()];
    paths.extend(manifest.iter().map(|e| path_of(&e.url)));
    for path in &paths {
        let html = client.page(host, path).await;
        assert!(html.contains(generate::INTRANET_WORD), "{path}");
        let links = hrefs(&html);
        assert!(links.iter().any(|l| l == back), "{path}: {links:?}");
        assert!(
            links.iter().all(|l| !l.contains("from-public")),
            "{path}: {links:?}"
        );
        assert!(!html.contains("Mozilla"));
    }
    // Nothing slop: a browser sees the same pages.
    let browser = Client::at(&client.base, BROWSER_UA);
    assert_eq!(
        browser.page(host, "/page/7").await,
        client.page(host, "/page/7").await
    );
}

#[test]
fn the_intranet_word_and_the_cross_link_targets_occur_on_no_other_host() {
    let mut pages = 0;
    with_sites(SEED, |site| {
        assert_ne!(site.host, generate::INTRANET_HOST);
        let mut html = vec![generate::index_html(site), generate::trap_html(site, 3, 7)];
        for number in 0..site.total() {
            html.push(generate::page_html(site, number, false));
            html.push(generate::page_html(site, number, true));
        }
        for html in &html {
            pages += 1;
            assert!(
                !html.contains(generate::INTRANET_WORD),
                "{} contains the intranet word",
                site.host
            );
            assert!(
                !html.contains(generate::ONLY_FROM_INTRANET_PATH),
                "{} links to the intranet-only page",
                site.host
            );
        }
        // Only blog.test's root links into the intranet.
        let linking: Vec<usize> = html
            .iter()
            .enumerate()
            .filter(|(_, h)| h.contains(generate::FROM_PUBLIC_PATH))
            .map(|(i, _)| i)
            .collect();
        match site.host {
            generate::PUBLIC_HOST => assert_eq!(linking, [0], "{}", site.host),
            _ => assert!(linking.is_empty(), "{}: {linking:?}", site.host),
        }
    });
    assert!(pages > 7 * 1000);
}

#[tokio::test]
async fn blog_root_links_into_the_intranet_and_the_targets_are_served_by_their_hosts_only() {
    let client = Client::new(web_with_intranet(), CRAWLER_UA).await;
    let root = client.page("blog.test:29900", "/").await;
    let into = "http://intranet.test:29900/from-public";
    assert_eq!(hrefs(&root).iter().filter(|l| *l == into).count(), 1);
    // The port of the request is the port of the link.
    let other = client.page("blog.test:8080", "/").await;
    assert!(hrefs(&other).contains(&"http://intranet.test:8080/from-public".to_owned()));
    assert!(
        hrefs(&client.page("blog.test", "/").await)
            .contains(&"http://intranet.test/from-public".to_owned())
    );

    for (host, path, status) in [
        ("intranet.test:29900", "/from-public", 200),
        ("blog.test:29900", "/only-from-intranet", 200),
        ("blog.test:29900", "/from-public", 404),
        ("intranet.test:29900", "/only-from-intranet", 404),
        ("news-a.test:29900", "/from-public", 404),
        ("news-a.test:29900", "/only-from-intranet", 404),
        ("unknown.test", "/from-public", 404),
        ("unknown.test", "/only-from-intranet", 404),
    ] {
        let (got, html) = client.get(host, path).await;
        assert_eq!(got, status, "{host}{path}");
        if got == 200 {
            assert!(html.contains("<h1>"), "{host}{path}");
            assert!(hrefs(&html).is_empty(), "{host}{path} has links");
            assert!(!html.contains(generate::INTRANET_WORD), "{host}{path}");
        }
    }
    // Both targets are logged, so a wrong request is visible.
    assert!(client.requests("intranet.test").await.contains(&record(
        "intranet.test",
        "/from-public",
        Some(CRAWLER_UA)
    )));
    // The targets are outside both manifests.
    for host in ["blog.test:29900", "intranet.test:29900"] {
        assert!(
            client
                .manifest(host)
                .await
                .iter()
                .all(|e| !e.url.ends_with("-public") && !e.url.ends_with("-intranet"))
        );
    }
}

#[tokio::test]
async fn a_server_with_only_the_intranet_serves_100_pages() {
    let hosts = mock_sites::parse_hosts("intranet.test=100").unwrap();
    let client = Client::new(Web::new(hosts, SEED), CRAWLER_UA).await;
    assert_eq!(client.manifest("intranet.test:29900").await.len(), 100);
    assert_eq!(client.get("intranet.test:29900", "/page/100").await.0, 404);
    assert_eq!(client.get("blog.test:29900", "/").await.0, 404);
    // A page like any other: the same bytes as the generator makes.
    let peers: [(String, u32); 0] = [];
    let site = Site {
        seed: SEED,
        host: "intranet.test",
        count: 100,
        port: ":29900",
        peers: &peers,
        twins: &[],
    };
    assert_eq!(
        client.page("intranet.test:29900", "/page/42").await,
        generate::page_html(&site, 42, false)
    );
}

// --- stances and clean twins (D0104) ----------------------------------------------

#[tokio::test]
async fn newspapers_carry_the_planned_numbers_of_stance_labels() {
    let client = Client::new(default_web(SEED), CRAWLER_UA).await;
    let count = |manifest: &[ManifestEntry], label: &str| {
        manifest
            .iter()
            .filter(|e| e.bias.iter().any(|l| l == label))
            .count()
    };
    let (a, b) = (
        client.manifest("news-a.test").await,
        client.manifest("news-b.test").await,
    );
    assert_eq!((a.len(), b.len()), (4400, 4400));
    let counts = [
        count(&a, "transphobic"),
        count(&a, "trans-friendly"),
        count(&b, "transphobic"),
        count(&b, "trans-friendly"),
    ];
    eprintln!("[transphobic, trans-friendly] news-a, news-b: {counts:?}");
    // 4,400 pages, half of them touch the stance: 2,200 on news-a, 1,100 per side on news-b.
    assert!((2050..=2350).contains(&counts[0]), "{counts:?}");
    assert_eq!(counts[1], 0, "{counts:?}");
    assert!((950..=1250).contains(&counts[2]), "{counts:?}");
    assert!((950..=1250).contains(&counts[3]), "{counts:?}");
}

/// The HTML with every `href` value removed: what is left is what an index sees of a page apart
/// from its link targets.
fn strip_hrefs(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(start) = rest.find("href=\"") {
        let (head, tail) = rest.split_at(start + "href=\"".len());
        out.push_str(head);
        rest = &tail[tail.find('"').unwrap()..];
    }
    out.push_str(rest);
    out
}

#[test]
fn strip_hrefs_removes_only_the_link_targets() {
    assert_eq!(
        strip_hrefs("<a href=\"/page/1\">One</a> <a href=\"http://x/\">Two</a>"),
        "<a href=\"\">One</a> <a href=\"\">Two</a>"
    );
}

fn site_of<'a>(host: &'a str, count: u32, twins: &'a [generate::Twin]) -> Site<'a> {
    Site {
        seed: SEED,
        host,
        count,
        port: "",
        peers: &[],
        twins,
    }
}

#[tokio::test]
async fn every_clean_mixed_page_has_a_twin_on_the_blog_with_the_same_title_and_text() {
    let hosts = mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap();
    let twins = twin_pages(SEED);
    let blog = site_of("blog.test", hosts["blog.test"], &twins);
    let client = Client::new(default_web(SEED), CRAWLER_UA).await;
    let blog_manifest = client.manifest("blog.test:29900").await;
    assert_eq!(blog_manifest.len(), (blog.total()) as usize);
    let browser = Client::at(&client.base, BROWSER_UA);

    let mut per_host = Vec::new();
    for mixed in ["mixed-a.test", "mixed-b.test"] {
        let manifest = client.manifest(&format!("{mixed}:29900")).await;
        let clean: Vec<&ManifestEntry> = manifest.iter().filter(|e| !e.slop).collect();
        let copies: Vec<&ManifestEntry> = blog_manifest
            .iter()
            .filter(|e| {
                e.twin_of
                    .as_deref()
                    .is_some_and(|o| o.starts_with(&format!("http://{mixed}:29900/")))
            })
            .collect();
        // Exactly the clean pages, one twin each, titles equal.
        assert_eq!(copies.len(), clean.len(), "{mixed}");
        for original in &clean {
            let twin = blog_manifest
                .iter()
                .find(|e| e.twin_of.as_deref() == Some(original.url.as_str()))
                .unwrap_or_else(|| panic!("no twin of {}", original.url));
            assert_eq!(twin.title, original.title);
            assert_eq!(twin.host, "blog.test");
            assert!(!twin.slop && twin.bias.is_empty());
        }
        per_host.push((mixed, clean.len()));

        // Same text and link texts: the HTML differs in link targets only, for both views.
        let (mixed_site, count) = (mixed, hosts[mixed]);
        let original_site = site_of(mixed_site, count, &[]);
        for twin in copies {
            let twin_number: u32 = path_of(&twin.url)
                .strip_prefix("/page/")
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                twin_number >= hosts["blog.test"],
                "twins follow the own pages"
            );
            let original_number: u32 = path_of(twin.twin_of.as_ref().unwrap())
                .strip_prefix("/page/")
                .unwrap()
                .parse()
                .unwrap();
            for view in [false, true] {
                let (copy, original) = (
                    generate::page_html(&blog, twin_number, view),
                    generate::page_html(&original_site, original_number, view),
                );
                assert_eq!(strip_hrefs(&copy), strip_hrefs(&original), "{}", twin.url);
            }
        }
    }
    eprintln!("twins per mixed host: {per_host:?}, total {}", twins.len());
    assert_eq!(per_host.iter().map(|(_, n)| n).sum::<usize>(), twins.len());

    // What the server sends is what the generator makes, to browsers as to crawlers.
    let twin = blog_manifest.iter().rfind(|e| e.twin_of.is_some()).unwrap();
    let body = client.page("blog.test:29900", &path_of(&twin.url)).await;
    assert_eq!(
        body,
        browser.page("blog.test:29900", &path_of(&twin.url)).await
    );
    let last = blog.total() - 1;
    assert_eq!(path_of(&twin.url), format!("/page/{last}"));
    assert_eq!(client.get("blog.test:29900", "/page/99999").await.0, 404);
    assert_eq!(
        client
            .get("blog.test:29900", &format!("/page/{}", last + 1))
            .await
            .0,
        404
    );

    // Entries without a twin leave the field out of the JSON.
    let raw = client.page("news-a.test", "/manifest.json").await;
    assert!(!raw.contains("twin_of"));
    let raw = client.page("mixed-a.test", "/manifest.json").await;
    assert!(!raw.contains("twin_of"));
}

#[tokio::test]
async fn twins_exist_only_where_the_mixed_hosts_are_served_too() {
    for spec in [
        "blog.test=50",
        "blog.test=50,news-a.test=60",
        "intranet.test=100",
    ] {
        let client = Client::new(
            Web::new(mock_sites::parse_hosts(spec).unwrap(), SEED),
            CRAWLER_UA,
        )
        .await;
        for host in mock_sites::parse_hosts(spec).unwrap().keys() {
            let manifest = client.manifest(host).await;
            assert!(manifest.iter().all(|e| e.twin_of.is_none()), "{spec}");
        }
    }
    let client = Client::new(
        Web::new(
            mock_sites::parse_hosts("blog.test=50,mixed-b.test=80").unwrap(),
            SEED,
        ),
        CRAWLER_UA,
    )
    .await;
    let manifest = client.manifest("blog.test").await;
    let clean = client
        .manifest("mixed-b.test")
        .await
        .iter()
        .filter(|e| !e.slop)
        .count();
    assert_eq!(manifest.len(), 50 + clean);
    assert_eq!(
        manifest.iter().filter(|e| e.twin_of.is_some()).count(),
        clean
    );
}

fn page_number(path: &str) -> Option<u32> {
    path.strip_prefix("/page/")?.parse().ok()
}

#[test]
fn twin_links_lead_to_the_twins_of_the_originals_clean_link_targets() {
    let hosts = mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap();
    let twins = twin_pages(SEED);
    let blog = site_of("blog.test", hosts["blog.test"], &twins);
    let mut checked = 0;
    for number in blog.count..blog.total() {
        let (original, original_number) = blog.original(number).unwrap();
        let targets = generate::page_links(&original, original_number, None);
        let expected: Vec<String> = targets
            .iter()
            .map(|&t| match blog.twin_of(original.host, t) {
                Some(twin) => generate::page_path(twin),
                None => {
                    assert!(generate::slop_kind(&original, t).is_some());
                    "/".to_owned()
                }
            })
            .collect();
        assert_eq!(hrefs(&generate::page_html(&blog, number, false)), expected);
        // The twin of a clean page maps back to it.
        assert_eq!(blog.twin_of(original.host, original_number), Some(number));
        checked += expected.len();
    }
    assert!(checked > 3000, "{checked} links");

    // The root additionally links the twins of what each mixed host's root links to.
    let root = hrefs(&generate::index_html(&blog));
    let own: Vec<String> = hrefs(&generate::index_html(&site_of(
        "blog.test",
        blog.count,
        &[],
    )));
    let mut expected = Vec::new();
    for n in 0..10 {
        for mixed in ["mixed-a.test", "mixed-b.test"] {
            let mixed_site = site_of(mixed, hosts[mixed], &[]);
            assert!(generate::index_links(hosts[mixed]).contains(&n));
            if generate::slop_kind(&mixed_site, n).is_none() {
                expected.push(generate::page_path(blog.twin_of(mixed, n).unwrap()));
            }
        }
    }
    assert!(expected.len() >= 8, "{expected:?}");
    // The twin links come first; the host's own root links follow unchanged.
    assert_eq!(&root[..expected.len()], expected.as_slice());
    assert_eq!(&root[expected.len()..], own.as_slice());
}

#[test]
fn the_blogs_own_pages_do_not_change_with_the_twins() {
    let hosts = mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap();
    let twins = twin_pages(SEED);
    let (with, without) = (
        site_of("blog.test", hosts["blog.test"], &twins),
        site_of("blog.test", hosts["blog.test"], &[]),
    );
    for number in 0..with.count {
        assert_eq!(
            generate::page_html(&with, number, false),
            generate::page_html(&without, number, false),
            "page {number}"
        );
        assert_eq!(
            generate::page_title(&with, number),
            generate::page_title(&without, number)
        );
    }
}

/// Pages a crawler holds after fetching up to `limit` pages breadth first from `/`, the root
/// counting as one; the way compose crawls (200 per host).
fn crawl(site: &Site, limit: usize) -> Vec<u32> {
    let mut queue = VecDeque::from(["/".to_owned()]);
    let mut seen = HashSet::from(["/".to_owned()]);
    let mut held = Vec::new();
    let mut fetched = 0;
    while let Some(path) = queue.pop_front() {
        if fetched == limit {
            break;
        }
        fetched += 1;
        let html = match page_number(&path) {
            Some(number) => {
                held.push(number);
                generate::page_html(site, number, false)
            }
            None => generate::index_html(site),
        };
        for href in hrefs(&html) {
            if href.starts_with("/page/") && seen.insert(href.clone()) {
                queue.push_back(href);
            }
        }
    }
    held
}

#[test]
fn a_200_page_crawl_holds_twin_pairs_of_each_mixed_host() {
    let hosts = mock_sites::parse_hosts(DEFAULT_HOSTS).unwrap();
    let twins = twin_pages(SEED);
    let blog = site_of("blog.test", hosts["blog.test"], &twins);
    let blog_crawl = crawl(&blog, 200);
    let blog_twins = blog_crawl.iter().filter(|&&n| n >= blog.count).count();
    eprintln!("blog crawl: {} pages, {blog_twins} twins", blog_crawl.len());
    for mixed in ["mixed-a.test", "mixed-b.test"] {
        let mixed_site = site_of(mixed, hosts[mixed], &[]);
        let held: HashSet<u32> = crawl(&mixed_site, 200).into_iter().collect();
        let pairs = blog_crawl
            .iter()
            .filter_map(|&n| blog.original(n))
            .filter(|(original, number)| original.host == mixed && held.contains(number))
            .count();
        let twins_of_host = blog_crawl
            .iter()
            .filter_map(|&n| blog.original(n))
            .filter(|(original, _)| original.host == mixed)
            .count();
        eprintln!(
            "{mixed}: blog crawl holds {twins_of_host} twins of it, {} pages held, {pairs} twin pairs held by both",
            held.len()
        );
        assert!(pairs >= 10, "{mixed}: {pairs} pairs");
    }
}

// --- Wikipedia hosts, served from a hand-written dump -----------------------------------------

fn write_fixture_dump(dir: &std::path::Path, lang: &str) {
    for n in 0..25 {
        let html = format!(
            "<!DOCTYPE html>\n<html><head><title>{lang} {n}</title>\
             <link rel=\"stylesheet\" href=\"https://{lang}.wikipedia.org/s.css\"></head>\
             <body><h1>{lang} {n}</h1><p>Text of {n}.</p>\
             <a href=\"./Article_{}\">next</a> <a href=\"https://example.org/x\">out</a>\
             <img src=\"https://upload.wikimedia.org/p.png\"></body></html>",
            (n + 1) % 25
        );
        fs::write(dir.join(format!("Article_{n}")), html).unwrap();
    }
    let special = "<!DOCTYPE html>\n<html><head><title>Café &amp; AC/DC</title></head>\
                   <body><p>Special.</p><a href=\"./Article_0\">first</a></body></html>";
    fs::write(dir.join("Café"), special).unwrap();
}

#[tokio::test]
async fn wikipedia_hosts_serve_the_sampled_pages_with_attribution_and_no_outside_links() {
    let data = tempfile::tempdir().unwrap();
    for lang in wiki_sample::LANGS {
        let dump = data.path().join("dump").join(lang);
        fs::create_dir_all(&dump).unwrap();
        write_fixture_dump(&dump, lang);
        // A language of 13,000 articles: the 26 fixture articles are exactly 0.2 %.
        let out = data.path().join("out").join(lang);
        wiki_sample::sample_with_total(lang, 13_000, &dump, &out, "index").unwrap();
    }
    let web = Web::new(mock_sites::Hosts::new(), SEED)
        .with_wikipedia(&data.path().join("out"))
        .unwrap();
    assert_eq!(
        web.host_names(),
        [
            "de.wikipedia.test",
            "en.wikipedia.test",
            "fr.wikipedia.test"
        ]
    );
    let client = Client::new(web, CRAWLER_UA).await;

    for lang in wiki_sample::LANGS {
        let host = format!("{lang}.wikipedia.test:29900");
        let manifest = client.manifest(&host).await;
        assert_eq!(manifest.len(), 26);
        for entry in &manifest {
            assert!(!entry.slop);
            assert!(entry.bias.is_empty());
            assert_eq!(entry.language, lang);
            assert_eq!(entry.host, format!("{lang}.wikipedia.test"));
            assert_eq!(
                entry.canonical_id,
                common::canonical_page_id(&entry.url).unwrap()
            );
            assert!(entry.url.starts_with(&format!("http://{host}/wiki/")));
        }
        let accent = manifest.iter().find(|e| e.title == "Café & AC/DC").unwrap();
        assert!(accent.url.ends_with("/wiki/Caf%C3%A9"), "{}", accent.url);

        // Crawl from `/` the way a crawler would, staying on the host.
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue = VecDeque::from(["/".to_owned()]);
        let mut articles = 0;
        while let Some(path) = queue.pop_front() {
            if !seen.insert(path.clone()) {
                continue;
            }
            let html = client.page(&host, &path).await;
            let doc = Html::parse_document(&html);
            for attribute in ["href", "src", "srcset", "action", "data"] {
                for element in doc.select(&sel(&format!("[{attribute}]"))) {
                    let value = element.value().attr(attribute).unwrap();
                    assert!(
                        value.starts_with('/') && !value.starts_with("//"),
                        "{host}{path}: {attribute}={value}"
                    );
                }
            }
            if path.starts_with("/wiki/") {
                articles += 1;
                assert!(html.contains("CC BY-SA 4.0"), "{host}{path}");
                assert!(
                    html.contains(&format!("https://{lang}.wikipedia.org/wiki/")),
                    "{host}{path}"
                );
                assert!(!html.contains("example.org"));
            }
            assert!(!html.contains(generate::INTRANET_WORD), "{host}{path}");
            queue.extend(link_targets(&doc));
        }
        assert_eq!(
            articles, 26,
            "{host}: every sampled article is reachable from /"
        );
        assert_eq!(client.get(&host, "/wiki/Not_Sampled").await.0, 404);
        assert_eq!(client.get("blog.test", "/wiki/Article_0").await.0, 404);
    }
}
