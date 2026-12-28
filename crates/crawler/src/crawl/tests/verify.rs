//! Re-fetch check (D0064).

use common::{Refusals, VerifyOutcome};

use super::*;
use crate::crawl::verify::{Occur, Query, Term, query_terms};
use crate::extract::tests::{DE, EN, FR};

#[tokio::test]
async fn verify_passes_when_any_term_is_in_the_title_or_the_text() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        (
            "/page",
            Reply::Html(
                "<html><head><title>Swarm Gazette</title></head>\
                 <body><p>Daily NEWS about Bees</p></body></html>"
                    .into(),
            ),
        ),
        ("/old", Reply::Redirect("/page".into())),
    ])
    .await;
    let base = public_base("verify-pass.test", site);
    // A crawl uses up the host's page limit; a verify fetch counts toward none.
    let config = Config {
        max_pages_per_host: Some(1),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("{base}/page"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 1);
    let status = crawler.status();
    let page = format!("{base}/page");
    for terms in [
        "gazette",
        "  GAZETTE\tnews  bees ",
        "swarm news",
        // Substrings, as choice 8 says.
        "gaz ews",
        // Query syntax is not part of a term.
        "\"swarm gazette\" -absentword title:bees",
    ] {
        assert_eq!(
            crawler.verify(&page, terms, false).await,
            VerifyOutcome::Pass,
            "{terms}"
        );
    }
    let old = format!("{base}/old");
    assert_eq!(
        crawler.verify(&old, "bees", false).await,
        VerifyOutcome::Pass
    );
    assert_eq!(crawler.status(), status);
    // Enrichment is off by default.
    assert_eq!(posts.lock().unwrap().len(), 1);

    // Through the route, as the engine calls it.
    let api = spawn_crawler_server(&crawler).await;
    let request = common::VerifyRequest {
        url: page,
        terms: "swarm bees".into(),
        or_fallback: false,
        exists: false,
    };
    let response = reqwest::Client::new()
        .post(format!("{api}/verify"))
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "\"pass\"");
    assert_eq!(paths(&hits).len(), 10, "{:?}", paths(&hits));
}

#[tokio::test]
async fn verify_fails_on_404_410_missing_terms_and_private_addresses_without_a_connection() {
    let (index_url, _) = spawn_index().await;
    let (target, target_hits) = spawn_site(vec![("/", html("private words"))]).await;
    let port = target.port();
    let (site, hits) = spawn_site(vec![
        ("/page", html("other words")),
        ("/gone", Reply::Status(410)),
        (
            "/to-loopback",
            Reply::Redirect(format!("http://localhost:{port}/")),
        ),
    ])
    .await;
    let base = public_base("verify-fail.test", site);
    let crawler = crawler(&index_url);
    for page in [
        format!("{base}/missing"),
        format!("{base}/gone"),
        format!("{base}/page"),
        format!("http://127.0.0.1:{port}/"),
        format!("http://[::1]:{port}/"),
        format!("http://[::ffff:127.0.0.1]:{port}/"),
        format!("http://localhost:{port}/"),
        format!("{base}/to-loopback"),
        "http://10.1.2.3/".into(),
        "http://169.254.169.254/latest/meta-data/".into(),
        "http://0.0.0.0/".into(),
    ] {
        assert_eq!(
            crawler.verify(&page, "private", false).await,
            VerifyOutcome::Fail,
            "{page}"
        );
    }
    // No term on the page at all.
    assert_eq!(
        crawler
            .verify(&format!("{base}/page"), "absent \"missing\" -gone", true)
            .await,
        VerifyOutcome::Fail
    );
    assert_eq!(paths(&target_hits), Vec::<String>::new());
    assert_eq!(
        paths(&hits),
        [
            "/gone",
            "/missing",
            "/page",
            "/page",
            "/robots.txt",
            "/to-loopback"
        ]
    );
    // Verify fetches are not in `/status`, their refusals are: seven addresses, `localhost`
    // looked up once for both of its URLs.
    let status = crawler.status();
    assert!(status.public.hosts.is_empty());
    assert_eq!(
        status.public.refused,
        Refusals {
            private: 7,
            ..Refusals::default()
        }
    );
}

/// Deny and allow ranges are this node's choice, not the peer's lie: a result inside a denied
/// range or outside the allowed ones is unverifiable, never fetched, and counted as refused.
#[tokio::test]
async fn results_in_denied_or_not_allowed_ranges_are_unverifiable_without_a_connection() {
    let (index_url, _) = spawn_index().await;
    let (target, target_hits) = spawn_site(vec![("/", html("ranged words"))]).await;
    let port = target.port();
    test_seam::add_host_at("denied.verify.test", "198.51.100.7".parse().unwrap());
    test_seam::add_host_at("outside.verify.test", "203.0.113.7".parse().unwrap());
    test_seam::add_host_at("inside.verify.test", "192.0.2.7".parse().unwrap());
    let (site, site_hits) = spawn_site(vec![
        ("/page", html("ranged words")),
        (
            "/to-denied",
            Reply::Redirect(format!("http://denied.verify.test:{port}/")),
        ),
    ])
    .await;
    let inside = format!("http://inside.verify.test:{}", site.port());
    let parse = |s: &str| net::Cidr::parse(s).unwrap();
    let config = Config {
        ranges: Ranges {
            allow: vec![parse("198.51.100.0/24"), parse("192.0.2.0/24")],
            deny: vec![parse("198.51.100.0/25")],
            ..Ranges::default()
        },
        ip_allowlist: vec!["198.51.100.8".parse().unwrap()],
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    for page in [
        format!("http://denied.verify.test:{port}/"),
        format!("http://outside.verify.test:{port}/"),
        format!("http://198.51.100.8:{port}/"),
        format!("{inside}/to-denied"),
    ] {
        assert_eq!(
            crawler.verify(&page, "ranged", false).await,
            VerifyOutcome::Unverifiable,
            "{page}"
        );
    }
    assert_eq!(
        crawler
            .verify(&format!("{inside}/page"), "ranged", false)
            .await,
        VerifyOutcome::Pass
    );
    // A private address is still the peer's lie.
    assert_eq!(
        crawler.verify("http://10.1.2.3/", "ranged", false).await,
        VerifyOutcome::Fail
    );
    assert_eq!(paths(&target_hits), Vec::<String>::new());
    assert_eq!(paths(&site_hits), ["/page", "/robots.txt", "/to-denied"]);
    assert_eq!(
        crawler.status().public.refused,
        Refusals {
            private: 1,
            not_allowed: 1,
            denied: 2,
        }
    );
}

#[tokio::test]
async fn an_allow_list_does_not_turn_private_addresses_into_unverifiable() {
    let (index_url, _) = spawn_index().await;
    let config = Config {
        allow_domains: domains(&["example.org"]),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    for page in [
        "http://127.0.0.1/",
        "http://[::1]/",
        "http://10.1.2.3/",
        "http://169.254.169.254/",
    ] {
        assert_eq!(
            crawler.verify(page, "private", false).await,
            VerifyOutcome::Fail,
            "{page}"
        );
    }
    // Off the allow list, and a public IP outside MYRIAD_IP_ALLOWLIST: neither is a lie.
    for page in ["http://example.com/", "http://8.8.8.8/"] {
        assert_eq!(
            crawler.verify(page, "term", false).await,
            VerifyOutcome::Unverifiable,
            "{page}"
        );
    }
}

#[tokio::test]
async fn verify_is_unverifiable_on_timeouts_errors_5xx_robots_preferences_and_redirect_limits() {
    let (index_url, posts) = spawn_index().await;
    let (denied, denied_hits) = spawn_site(vec![("/", html("term"))]).await;
    let denied = public_base("verify-denied.test", denied);
    let (site, hits) = spawn_site(vec![
        (
            "/robots.txt",
            Reply::Text("User-agent: *\nDisallow: /private\n"),
        ),
        ("/private", html("term")),
        ("/error", Reply::Status(503)),
        ("/forbidden", Reply::Status(403)),
        ("/text", Reply::Text("term")),
        ("/to-denied", Reply::Redirect(format!("{denied}/"))),
        ("/loop1", Reply::Redirect("/loop2".into())),
        ("/loop2", Reply::Redirect("/loop1".into())),
        ("/r0", Reply::Redirect("/r1".into())),
        ("/r1", Reply::Redirect("/r2".into())),
        ("/r2", Reply::Redirect("/r3".into())),
        ("/r3", Reply::Redirect("/r4".into())),
        ("/r4", Reply::Redirect("/r5".into())),
        ("/r5", Reply::Redirect("/r6".into())),
        ("/r6", html("term")),
    ])
    .await;
    let base = public_base("verify-unverifiable.test", site);
    let slow = public_base("verify-slow.test", spawn_dripping_site(100));
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let closed = public_base("verify-closed.test", closed);
    let config = Config {
        server_timeout: Duration::from_secs(1),
        deny_domains: domains(&["verify-denied.test"]),
        enrich_from_peers: true,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    for (page, terms) in [
        (format!("{base}/private"), "term"),
        (format!("{base}/error"), "term"),
        (format!("{base}/forbidden"), "term"),
        (format!("{base}/text"), "term"),
        (format!("{denied}/"), "term"),
        (format!("{base}/to-denied"), "term"),
        (format!("{base}/loop1"), "term"),
        // A sixth redirect.
        (format!("{base}/r0"), "term"),
        (format!("{slow}/"), "a"),
        (format!("{closed}/"), "term"),
        // A public IP outside MYRIAD_IP_ALLOWLIST is not a lie, only not crawled here.
        ("http://8.8.8.8/".into(), "term"),
        ("ftp://example.org/".into(), "term"),
        ("not a url".into(), "term"),
        (format!("{base}/r6"), " \t "),
    ] {
        assert_eq!(
            crawler.verify(&page, terms, false).await,
            VerifyOutcome::Unverifiable,
            "{page}"
        );
    }
    assert_eq!(paths(&denied_hits), Vec::<String>::new());
    let mut expected = vec![
        "/error",
        "/forbidden",
        "/loop1",
        "/loop2",
        "/robots.txt",
        "/text",
        "/to-denied",
    ];
    expected.extend(["/r0", "/r1", "/r2", "/r3", "/r4", "/r5"]);
    expected.sort();
    assert_eq!(paths(&hits), expected);
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(crawler.status(), CrawlStatus::default());
}

#[tokio::test]
async fn enrichment_off_ingests_nothing_and_on_ingests_a_passing_page() {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![
        ("/page", html(&format!("<p>{EN}</p>"))),
        (
            "/noindex",
            Reply::Html(format!(
                "<head><meta name=\"robots\" content=\"noindex\"></head><p>{EN}</p>"
            )),
        ),
        ("/german", html(&format!("<p>{DE}</p>"))),
    ])
    .await;
    let base = public_base("verify-enrich.test", site);
    let page = format!("{base}/page");

    let off = crawler(&index_url);
    assert_eq!(off.verify(&page, "fox", false).await, VerifyOutcome::Pass);
    assert!(posts.lock().unwrap().is_empty());

    let config = Config {
        enrich_from_peers: true,
        languages: vec![Some(Language::En)],
        ..test_config()
    };
    let on = crawler_with(&index_url, config);
    assert_eq!(on.verify(&page, "fox", false).await, VerifyOutcome::Pass);
    // Like a crawled page: `noindex` and the language set apply.
    assert_eq!(
        on.verify(&format!("{base}/noindex"), "fox", false).await,
        VerifyOutcome::Pass
    );
    assert_eq!(
        on.verify(&format!("{base}/german"), "fuchs", false).await,
        VerifyOutcome::Pass
    );
    assert_eq!(on.verify(&page, "honey", false).await, VerifyOutcome::Fail);
    assert_eq!(posted_urls(&posts), [("public", page)]);
    let doc = &posts.lock().unwrap()[0].1;
    assert_eq!(doc.language, Some(Language::En));
    assert!(doc.text.contains("quick brown fox"));
    // Not a crawl fetch, so not in `/status`.
    assert_eq!(on.status(), CrawlStatus::default());
}

#[tokio::test]
async fn verify_logs_neither_the_terms_nor_the_url() {
    let (index_url, _) = spawn_index().await;
    let (site, _) = spawn_site(vec![
        ("/sentinel-page", html("zebraquokka")),
        ("/error", Reply::Status(503)),
    ])
    .await;
    let base = public_base("verify-logs.test", site);
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let unreachable = public_base("verify-logs-closed.test", closed);
    // robots.txt redirects to a name that resolves to a private address: the resolver's
    // refusal is logged, without the name.
    test_seam::add_host_at("verify-logs-private.test", "10.0.0.1".parse().unwrap());
    let (redirecting, _) = spawn_site(vec![(
        "/robots.txt",
        Reply::Redirect("http://verify-logs-private.test/robots.txt".into()),
    )])
    .await;
    let redirecting = public_base("verify-logs-redirect.test", redirecting);
    let crawler = crawler(&index_url);
    let api = spawn_crawler_server(&crawler).await;
    let events = Captured::up_to(tracing::Level::TRACE);
    let capture = tracing::subscriber::set_default(events.clone());
    tracing::trace!("capture works");
    let client = reqwest::Client::new();
    for (url, expected) in [
        (format!("{base}/sentinel-page"), "pass"),
        (format!("{base}/missing"), "fail"),
        (format!("{base}/error"), "unverifiable"),
        // robots.txt unreachable, which is logged, without its URL.
        (format!("{unreachable}/sentinel-page"), "unverifiable"),
        (format!("{redirecting}/sentinel-page"), "unverifiable"),
    ] {
        let request = common::VerifyRequest {
            url,
            terms: "ZebraQuokka".into(),
            or_fallback: false,
            exists: false,
        };
        let response = client
            .post(format!("{api}/verify"))
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), format!("\"{expected}\""));
    }
    drop(capture);
    let lines = events.lines();
    assert!(lines.iter().any(|line| line.contains("capture works")));
    for line in &lines {
        let lower = line.to_lowercase();
        assert!(!lower.contains("zebraquokka"), "{line}");
        assert!(!lower.contains("sentinel-page"), "{line}");
        // The crawler's own lines carry no host either; the HTTP client's connection pool
        // names it at TRACE.
        if line.starts_with(" target=crawler") {
            assert!(!lower.contains("verify-logs"), "{line}");
        }
    }
    assert!(
        lines
            .iter()
            .any(|line| line.contains("robots.txt unreachable")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("resolves to 10.0.0.1 outside the Public scope")),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_check_whose_request_the_engine_dropped_stops_fetching() {
    let (index_url, _) = spawn_index().await;
    // Headers at once, then one byte a second for a minute.
    let slow = public_base("verify-dropped.test", spawn_dripping_site(60));
    let crawler = crawler(&index_url);
    let api = spawn_crawler_server(&crawler).await;
    let request = common::VerifyRequest {
        url: format!("{slow}/page"),
        terms: "zebra".into(),
        or_fallback: false,
        exists: false,
    };
    let engine = tokio::spawn(async move {
        reqwest::Client::new()
            .post(format!("{api}/verify"))
            .json(&request)
            .timeout(Duration::from_secs(1))
            .send()
            .await
    });
    let in_flight = |crawler: &Arc<Crawler>| crawler.activity().0.in_flight;
    let start = Instant::now();
    while in_flight(&crawler) == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the check never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(engine.await.unwrap().is_err(), "the engine gave up");
    let dropped = Instant::now();
    while in_flight(&crawler) > 0 {
        assert!(
            dropped.elapsed() < Duration::from_secs(5),
            "the check went on after the request was dropped"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_verified_page_cut_for_its_nesting_is_logged_without_its_url() {
    let (index_url, _) = spawn_index().await;
    let deep = format!("zebra{}", "<div>".repeat(600));
    let (site, _) = spawn_site(vec![("/nested-sentinel", html(&deep))]).await;
    let base = public_base("verify-nested.test", site);
    let events = Captured::up_to(tracing::Level::TRACE);
    let capture = tracing::subscriber::set_default(events.clone());
    let crawler = crawler(&index_url);
    let outcome = crawler
        .verify(&format!("{base}/nested-sentinel"), "zebra", false)
        .await;
    drop(capture);
    assert_eq!(outcome, VerifyOutcome::Pass);
    let lines = events.lines();
    assert!(
        lines.iter().any(|line| line.contains("MYRIAD_MAX_NESTING")),
        "{lines:?}"
    );
    for line in lines
        .iter()
        .filter(|line| line.starts_with(" target=crawler"))
    {
        assert!(!line.contains("nested-sentinel"), "{line}");
        assert!(!line.contains("verify-nested"), "{line}");
    }
}

fn term(word: &str, prefix: bool) -> Term {
    Term {
        word: word.into(),
        prefix,
    }
}

/// The terms the check can look at: every word outside excluded clauses, in order.
fn words(query: &str) -> Vec<Term> {
    fn collect(query: Query, out: &mut Vec<Term>) {
        match query {
            Query::Words(words) => out.extend(words),
            Query::Clause(clauses) => clauses
                .into_iter()
                .filter(|(occur, _)| *occur != Occur::MustNot)
                .for_each(|(_, clause)| collect(clause, out)),
        }
    }
    let mut out = Vec::new();
    collect(query_terms(query), &mut out);
    out
}

/// The query's structure: `+` required, `?` optional, `-` excluded, nothing for the default;
/// groups in parentheses, a literal's words joined by `_`.
fn shape(query: &str) -> String {
    fn render(query: &Query) -> String {
        match query {
            Query::Words(words) => words
                .iter()
                .map(|t| t.word.as_str())
                .collect::<Vec<_>>()
                .join("_"),
            Query::Clause(clauses) => {
                let inner: Vec<String> = clauses
                    .iter()
                    .map(|(occur, clause)| {
                        let sign = match occur {
                            Occur::Must => "+",
                            Occur::Should => "?",
                            Occur::MustNot => "-",
                            Occur::Default => "",
                        };
                        format!("{sign}{}", render(clause))
                    })
                    .collect();
                format!("({})", inner.join(" "))
            }
        }
    }
    render(&query_terms(query))
}

/// The re-fetch reads syntax the index drops or ignores as the index does. A hand-written
/// grammar read `x^2`, ranges and the words after a stray `)` as terms the page had to hold,
/// so honest peers failed the check and three such queries in a row suspended them.
#[test]
fn syntax_the_index_drops_is_not_checked() {
    for (query, expected) in [
        // A boost is ignored.
        ("x^2 derivative", "(x derivative)"),
        ("fox^", "fox"),
        // Ranges, sets, regexes, `*` alone and existence queries are dropped.
        ("climate [2020 TO 2024]", "(climate )"),
        ("fox >5", "(fox )"),
        ("fox IN [a b]", "(fox )"),
        ("/regex/", ""),
        ("fox *", "(fox )"),
        ("title:*", ""),
        // The parser stops at a stray `)`.
        ("fox) dog", "fox"),
        // Field names are ignored, quotes of either kind are phrases.
        ("title:(fox dog)", "(fox dog)"),
        ("'single quoted' fox", "(single_quoted fox)"),
        // A slop is no word.
        ("\"a b\"~2", "a_b"),
        // `AND` and `OR` without a clause to join are words, as for the index.
        ("AND OR", "or"),
        ("OR fox AND", "(?fox and)"),
    ] {
        assert_eq!(shape(query), expected, "{query}");
    }
}

#[tokio::test]
async fn a_page_the_index_matched_passes_whatever_syntax_the_query_held() {
    let (crawler, [en, ..]) = language_pages().await;
    for query in [
        "swarm^2 gazette",
        "gazette [2020 TO 2024]",
        "gazette) zebra",
        "gazette >5",
    ] {
        assert_eq!(
            crawler.verify(&en, query, false).await,
            VerifyOutcome::Pass,
            "{query}"
        );
    }
}

#[test]
fn or_joins_its_neighbours_and_and_binds_tighter_as_in_the_index() {
    for (query, expected) in [
        ("fox dog", "(fox dog)"),
        ("fox OR dog", "(?fox ?dog)"),
        // `b` and `c` are optional next to the required `a` and `d`.
        ("a b OR c d", "(a ?b ?c d)"),
        ("a AND b OR c", "(?(+a +b) ?c)"),
        ("a OR b AND c", "(?a ?(+b +c))"),
        ("(fox OR dog) hen", "((?fox ?dog) hen)"),
        ("+fox dog OR -cat", "(+fox ?dog ?(-cat))"),
        ("\"don't\" OR jaguar", "(?don_t ?jaguar)"),
        // Lowercase `or` is a word, as in the index.
        ("fox or dog", "(fox or dog)"),
    ] {
        assert_eq!(shape(query), expected, "{query}");
    }
}

/// As in the index (`common::query_guard::shallow`), `(` beyond the first `MAX_GROUPS` read as
/// spaces and a `NOT` chain is one `NOT`. Without the bound, 8 KiB of `(` (the engine's query
/// limit) overflowed a 2 MiB stack, tokio's thread size, which aborts the crawler.
#[test]
fn groups_beyond_the_bound_read_as_in_the_index() {
    let max = common::query_guard::MAX_GROUPS;
    let (open, close) = ("(".repeat(max), ")".repeat(max));
    assert_eq!(
        shape(&format!("{open}((fox OR dog) hen){close}")),
        shape(&format!("{open}(fox OR dog) hen{close}"))
    );
    assert_eq!(words("NOT NOT fox hen"), [term("hen", false)]);
    assert_eq!(shape("(NOT NOT fox) hen"), shape("(NOT fox) hen"));
    // A word repeated within its group counts once, as in the index: one per group, and the
    // groups use up `MAX_QUERY_TERMS` (32) before `hen`.
    let query = format!("{}hen", "(fox ".repeat(1638));
    let foxes: Vec<Term> = (0..max).map(|_| term("fox", false)).collect();
    assert_eq!(words(&query), foxes);
}

/// The shapes and outcomes of the index's
/// `store::tests::deep_nesting_from_a_hostile_query_does_not_overflow_the_stack`, each 8 KiB
/// and parsed on a 2 MiB thread: a page holding only `word` passes the check exactly where the
/// index finds it, under AND or its OR fallback. The last six hold a `)` that closes no group
/// in tantivy's grammar (escaped, quoted, in a regex or a range bound); a bound on depth
/// counted from `)` let them overflow the stack.
#[test]
fn hostile_nesting_reads_as_in_the_index_and_does_not_overflow() {
    for (shape, found) in [
        ("(", true),
        ("(word ", true),
        ("-(", false),
        ("NOT ", false),
        ("NOT (", false),
        ("( NOT ", false),
        ("-NOT ", true),
        ("(a OR (b AND ", false),
        ("a:(", true),
        ("a:(NOT NOT ", false),
        ("x\\):(", true),
        ("((((((((\")))))))))\" ", true),
        ("((((((((')))))))))' ", true),
        ("(a\\) ", false),
        ("(/)/ ", true),
        ("([a TO )] ", true),
    ] {
        // Within the parsed part, so the word after the shapes counts (`MAX_PARSED_BYTES`).
        let fit = common::query_guard::MAX_PARSED_BYTES - "word".len();
        let query = format!("{}word", shape.repeat(fit / shape.len()));
        let passes = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let query = query_terms(&query);
                let page = |term: &Term| term.word == "word";
                [true, false].map(|conjunction| query.passes(conjunction, &page) == Some(true))
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(passes.contains(&true), found, "{shape:?}");
    }
}

#[test]
fn query_terms_drop_syntax_and_excluded_clauses() {
    assert_eq!(
        words("+Swarm  gazette"),
        [term("swarm", false), term("gazette", false)]
    );
    assert_eq!(words("a AND b"), [term("a", false), term("b", false)]);
    // A phrase counts as its words, a trailing `*` makes the last word a prefix.
    assert_eq!(
        words("\"Brown Fox\" lazi*"),
        [term("brown", false), term("fox", false), term("lazi", true)]
    );
    assert_eq!(
        words("\"green app\"* -\"red apple\""),
        [term("green", false), term("app", true)]
    );
    // Excluded terms and groups are not checked.
    assert_eq!(words("fox -dog NOT cat"), [term("fox", false)]);
    assert_eq!(
        words("fox -(dog (cat mouse)) +(hen)"),
        [term("fox", false), term("hen", false)]
    );
    // Field names are dropped, the rest of the word stays.
    assert_eq!(
        words("title:fox body:\"lazy dog\" -url:cat"),
        [term("fox", false), term("lazy", false), term("dog", false)]
    );
    // No leading wildcard, and words split on non-alphanumerics like the index's tokenizer.
    assert_eq!(
        words("*sauce e-mail"),
        [term("sauce", false), term("e", false), term("mail", false)]
    );
    assert_eq!(words("-fox"), []);
    assert_eq!(
        words("\"unclosed phrase"),
        [term("unclosed", false), term("phrase", false)]
    );
}

#[test]
fn query_terms_follow_the_index_limits() {
    // Words of 40 bytes or more are not in the index, so not checked.
    let long = "a".repeat(40);
    let fits = "b".repeat(39);
    assert_eq!(
        words(&format!("fox {long} {fits} Ä{}", "c".repeat(38))),
        [term("fox", false), term(&fits, false)]
    );
    // The 33rd word is dropped, excluded words count, and a phrase keeps the words that fit.
    let excluded: String = (0..30).map(|i| format!("-x{i} ")).collect();
    assert_eq!(
        words(&format!("fox {excluded}hen dog")),
        [term("fox", false), term("hen", false)]
    );
    assert_eq!(
        words(&format!("fox {excluded}\"hen dog\"*")),
        [term("fox", false), term("hen", false)]
    );
    // A prefix shorter than 3 characters, and a fifth one, are plain words; excluded prefixes
    // count; a phrase's prefix is neither.
    assert_eq!(
        words("ab* one* -two* thr* fou* fiv* \"big wo\"*"),
        [
            term("ab", false),
            term("one", true),
            term("thr", true),
            term("fou", true),
            term("fiv", false),
            term("big", false),
            term("wo", true),
        ]
    );
}

#[tokio::test]
async fn words_the_index_drops_are_not_checked() {
    let (crawler, [en, ..]) = language_pages().await;
    let excluded: String = (0..30).map(|i| format!("-x{i} ")).collect();
    for (query, expected) in [
        (format!("fox {}", "zebra".repeat(8)), VerifyOutcome::Pass),
        (format!("fox {}", "zebra".repeat(7)), VerifyOutcome::Fail),
        (format!("fox {excluded}quick zebra"), VerifyOutcome::Pass),
        (format!("fox {excluded}zebra quick"), VerifyOutcome::Fail),
    ] {
        assert_eq!(
            crawler.verify(&en, &query, false).await,
            expected,
            "{query}"
        );
    }
}

/// An English page, plus German, French and Italian ones; returns the crawler and the URLs.
async fn language_pages() -> (Arc<Crawler>, [String; 5]) {
    let (index_url, _) = spawn_index().await;
    let (site, _) = spawn_site(vec![
        (
            "/en",
            Reply::Html(format!(
                "<html><head><title>Swarm Gazette</title></head>\
                 <body><p>{EN} The runners jumped over public libraries. Their theory held.</p>\
                 </body></html>"
            )),
        ),
        ("/de", html(&format!("<p>{DE}</p>"))),
        (
            "/de-plural",
            html(
                "<p>Die alten Häuser der Stadt stehen am Fluss, und die Menschen wohnen dort \
                 seit vielen Jahren gern zusammen mit ihren Nachbarn.</p>",
            ),
        ),
        ("/fr", html(&format!("<p>{FR}</p>"))),
        (
            "/it",
            Reply::Html(
                "<html><head><title>Run</title></head><body><p>Il cane corre veloce nel parco \
                 mentre il contadino guarda dalla finestra della sua casa e si chiede se il \
                 tempo reggerà fino a sera.</p></body></html>"
                    .into(),
            ),
        ),
    ])
    .await;
    let base = public_base("verify-stems.test", site);
    let pages = ["/en", "/de", "/fr", "/it", "/de-plural"].map(|path| format!("{base}{path}"));
    (crawler(&index_url), pages)
}

#[tokio::test]
async fn every_stem_must_be_on_the_page_under_and() {
    let (crawler, [en, ..]) = language_pages().await;
    for query in [
        "fox",
        // Stems: `fox`, `jump`, `runner`, all substrings of the page.
        "foxes jumping runners",
        "\"quick brown\" FOX",
        "+quick -cat -zebra",
        "title:gazette AND swarm",
        // A prefix is matched as typed.
        "librar* jump",
        "farm*",
        "fox NOT zebra",
        "fox -(zebra quokka)",
    ] {
        assert_eq!(
            crawler.verify(&en, query, false).await,
            VerifyOutcome::Pass,
            "{query}"
        );
    }
    for query in [
        "fox zebra",
        "\"brown fox\" zebra",
        "zebra*",
        // A prefix is not stemmed, so `quickl` must be on the page as typed.
        "quickl*",
        "fox -dog zebra",
    ] {
        assert_eq!(
            crawler.verify(&en, query, false).await,
            VerifyOutcome::Fail,
            "{query}"
        );
    }
    // Nothing left to check.
    for query in ["-fox", "[a TO b]", "\"\"", "NOT fox"] {
        assert_eq!(
            crawler.verify(&en, query, false).await,
            VerifyOutcome::Unverifiable,
            "{query}"
        );
    }
}

#[tokio::test]
async fn any_stem_suffices_under_an_explicit_or_and_the_or_fallback() {
    let (crawler, [en, ..]) = language_pages().await;
    for (query, or_fallback) in [
        ("fox OR zebra", false),
        ("(zebra OR fox) jumps", false),
        // OR joins only its neighbours, which are optional next to required words, as in
        // the index: `fox` and `jumps` are on the page.
        ("fox zebra OR quokka jumps", false),
        ("zebra foxes", true),
        ("zebra* quick", true),
        ("+fox zebra", true),
    ] {
        assert_eq!(
            crawler.verify(&en, query, or_fallback).await,
            VerifyOutcome::Pass,
            "{query}"
        );
    }
    for (query, or_fallback) in [
        ("zebra OR quokka", false),
        // An OR no longer makes the rest of the query optional.
        ("(zebra OR quokka) fox", false),
        ("fox OR zebra quokka", false),
        ("fox AND zebra OR quokka", false),
        ("zebra quokka", true),
        // A `+` stays required under the fallback.
        ("+zebra fox", true),
        // Excluded terms do not count, even under OR.
        ("zebra OR -fox", false),
        ("zebra -fox", true),
    ] {
        assert_eq!(
            crawler.verify(&en, query, or_fallback).await,
            VerifyOutcome::Fail,
            "{query}"
        );
    }
    // Through the route, as the engine sends the peer's flag.
    let api = spawn_crawler_server(&crawler).await;
    for (or_fallback, expected) in [(false, "\"fail\""), (true, "\"pass\"")] {
        let request = common::VerifyRequest {
            url: en.clone(),
            terms: "zebra fox".into(),
            or_fallback,
            exists: false,
        };
        let response = reqwest::Client::new()
            .post(format!("{api}/verify"))
            .json(&request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), expected);
    }
}

#[tokio::test]
async fn terms_are_stemmed_with_the_page_languages_stemmer() {
    let (crawler, [en, de, fr, it, _]) = language_pages().await;
    let outcome = |page: &String, query: &'static str| {
        let crawler = Arc::clone(&crawler);
        let page = page.clone();
        async move { crawler.verify(&page, query, false).await }
    };
    // German: `springen` stems to `spring`, which `springt` holds; English leaves it whole.
    assert_eq!(outcome(&de, "springen").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&de, "Hund Hauses").await, VerifyOutcome::Pass);
    // French: `regardait` stems to `regard`, which `regarde` holds.
    assert_eq!(outcome(&fr, "regardait").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&en, "regardait").await, VerifyOutcome::Fail);
    // English: `runs` stems to `run`, which `runners` holds.
    assert_eq!(outcome(&en, "runs").await, VerifyOutcome::Pass);
    // Italian has no stemmer here, so `runs` stays whole and misses the title `Run`.
    assert_eq!(outcome(&it, "runs").await, VerifyOutcome::Fail);
    assert_eq!(outcome(&it, "run cane").await, VerifyOutcome::Pass);
}

#[tokio::test]
async fn a_stem_that_changes_letters_matches_the_pages_stem_of_the_word() {
    let (crawler, [en, _, _, _, de_plural]) = language_pages().await;
    let outcome = |page: &String, query: &'static str| {
        let crawler = Arc::clone(&crawler);
        let page = page.clone();
        async move { crawler.verify(&page, query, false).await }
    };
    // `lazy` and `theory` stem to `lazi` and `theori`, no substrings of the page, but the
    // page's own words stem to them, as in the index.
    assert_eq!(outcome(&en, "lazy").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&en, "theory lazy dog").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&en, "theories").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&en, "lazy zebra").await, VerifyOutcome::Fail);
    // German: `Haus` stems to `haus`, which `Häuser` holds only as its stem.
    assert_eq!(outcome(&de_plural, "Haus").await, VerifyOutcome::Pass);
    assert_eq!(
        outcome(&de_plural, "Häuser Stadt").await,
        VerifyOutcome::Pass
    );
    assert_eq!(outcome(&de_plural, "Haus Fuchs").await, VerifyOutcome::Fail);
    // A prefix also matches the page's stems, as the index's prefix query does on stemmed
    // fields: `theori*` the stem of `theory`, `haus*` the stem of `Häuser`.
    assert_eq!(outcome(&en, "theori*").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&de_plural, "haus*").await, VerifyOutcome::Pass);
    assert_eq!(outcome(&en, "theorx*").await, VerifyOutcome::Fail);
}

#[tokio::test]
async fn short_words_must_be_words_of_the_page_even_under_or() {
    let (crawler, [en, ..]) = language_pages().await;
    for query in [
        // `x` is in `fox`, `t` in almost every page; neither is a word of this one.
        "x OR zebra",
        "\"don't\" OR zebra",
        "t",
        // Too short for a prefix, so the index reads the word `fo`.
        "fo* OR zebra",
    ] {
        assert_eq!(
            crawler.verify(&en, query, false).await,
            VerifyOutcome::Fail,
            "{query}"
        );
    }
    // Longer words are still found inside others, and a short word that is one passes.
    for query in ["jump", "fox* OR zebra", "of OR zebra"] {
        assert_eq!(
            crawler.verify(&en, query, false).await,
            VerifyOutcome::Pass,
            "{query}"
        );
    }
}
