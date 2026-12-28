//! Scopes and robots.txt (D0002).

use super::*;
use crate::crawl::fetch::error_chain;

#[tokio::test]
async fn robots_txt_disallow_respected() {
    let (index_url, posts) = spawn_index().await;
    // Our own group applies, not the catch-all one.
    let robots = "User-agent: *\nDisallow: /\n\n\
                  User-agent: MyriadNode\nDisallow: /secret\n";
    let (addr, hits) = spawn_site(vec![
        ("/robots.txt", Reply::Text(robots)),
        (
            "/",
            html("<a href=\"/open\">o</a><a href=\"/secret/page\">s</a><a href=\"/secret\">s</a>"),
        ),
        ("/open", html("open")),
        ("/secret", html("secret")),
        ("/secret/page", html("secret")),
    ])
    .await;
    let ingested = crawler(&index_url)
        .crawl(vec![url(&format!("http://{addr}/"))], Scope::Private)
        .await;
    assert_eq!(ingested, 2);
    assert_eq!(paths(&hits), ["/", "/open", "/robots.txt"]);
    assert_eq!(
        posted(&posts),
        [("private", "/".into()), ("private", "/open".into())]
    );
}

#[tokio::test]
async fn robots_txt_missing_allows_and_server_error_disallows() {
    let (index_url, _) = spawn_index().await;
    let (missing, missing_hits) =
        spawn_site(vec![("/", html("<a href=\"/a\">a</a>")), ("/a", html("a"))]).await;
    let (failing, failing_hits) =
        spawn_site(vec![("/robots.txt", Reply::Status(503)), ("/", html("x"))]).await;
    let crawler = crawler(&index_url);
    let seeds = vec![url(&format!("http://{missing}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 2);
    assert_eq!(paths(&missing_hits), ["/", "/a", "/robots.txt"]);
    let seeds = vec![url(&format!("http://{failing}/"))];
    assert_eq!(crawler.crawl(seeds, Scope::Private).await, 0);
    assert_eq!(paths(&failing_hits), ["/robots.txt"]);
}

#[tokio::test]
async fn public_crawl_refuses_loopback_via_hostname_ip_literal_and_redirect() {
    let (index_url, posts) = spawn_index().await;
    let (target, target_hits) = spawn_site(vec![("/", html("private"))]).await;
    let port = target.port();
    let (public, public_hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"http://localhost:{port}/hostname\">1</a>\
                 <a href=\"http://127.0.0.1:{port}/literal\">2</a>\
                 <a href=\"http://[::ffff:127.0.0.1]:{port}/mapped\">3</a>\
                 <a href=\"http://2130706433:{port}/decimal\">4</a>\
                 <a href=\"/to-literal\">5</a><a href=\"/to-hostname\">6</a>"
            )),
        ),
        (
            "/to-literal",
            Reply::Redirect(format!("http://127.0.0.1:{port}/redirected-literal")),
        ),
        (
            "/to-hostname",
            Reply::Redirect(format!("http://localhost:{port}/redirected-hostname")),
        ),
    ])
    .await;
    test_seam::add_public_host("refusal.test", localhost());
    let seeds = vec![
        url(&format!("http://refusal.test:{}/", public.port())),
        url(&format!("http://localhost:{port}/seed-hostname")),
        url(&format!("http://127.0.0.1:{port}/seed-literal")),
    ];
    let ingested = crawler(&index_url).crawl(seeds, Scope::Public).await;
    assert_eq!(ingested, 1);
    assert_eq!(paths(&target_hits), Vec::<String>::new());
    assert_eq!(
        paths(&public_hits),
        ["/", "/robots.txt", "/to-hostname", "/to-literal"]
    );
    assert_eq!(posted(&posts), [("public", "/".into())]);
}

#[tokio::test]
async fn public_crawl_connects_to_the_address_its_resolver_returns() {
    // `.test` never resolves through the system, so reaching the site proves the connection
    // went to the address the guarded resolver returned; this seam skips the range check, which
    // the rebinding test below covers.
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![("/", html("checked"))]).await;
    test_seam::add_public_host("checked.test", localhost());
    let seeds = vec![url(&format!("http://checked.test:{}/", site.port()))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Public).await, 1);
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
    assert_eq!(posted(&posts), [("public", "/".into())]);

    // The private scope has no test seam, and the public resolver refuses every address
    // `localhost` has rather than falling back to one of them.
    let public = net::client(
        Scope::Public,
        &Ranges::default(),
        Arc::default(),
        net::USER_AGENT,
        false,
    );
    let err = public
        .get(format!("http://localhost:{}/", site.port()))
        .send()
        .await
        .unwrap_err();
    assert!(err.is_connect(), "{err}");
    assert_eq!(net::refusal(&err), Some(net::Refusal::Scope), "{err}");
    assert!(
        error_chain(&err).contains("outside the Public scope"),
        "{err}"
    );
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
}

/// Plain-thread site that closes every connection, so each request needs a new connection and
/// a new lookup: robots.txt is 404, any other path a page. Records each request's path.
fn spawn_closing_site() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(path) = read_request(&stream) else {
                continue;
            };
            recorded.lock().unwrap().push(path.clone());
            let reply: &[u8] = if path == "/robots.txt" {
                NOT_FOUND
            } else {
                b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 4\r\nconnection: close\r\n\r\npage"
            };
            let _ = stream.write_all(reply);
        }
    });
    (addr, hits)
}

/// DNS rebinding: the name answers a public address for robots.txt, then a private one for the
/// page. Every lookup goes through the range check, so the second connection is never made.
/// The seam replaces only the system lookup; its answers pass the resolver's production check.
#[tokio::test]
async fn public_crawl_checks_every_lookup_so_a_rebound_name_is_not_connected_to() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_closing_site();
    let host = "rebinding.test";
    test_seam::add_rebinding_host(
        host,
        &["8.8.8.8".parse().unwrap(), "10.0.0.1".parse().unwrap()],
    );
    let page = format!("http://{host}:{}/", site.port());
    let crawler = crawler(&index_url);
    assert_eq!(
        Arc::clone(&crawler)
            .crawl(vec![url(&page)], Scope::Public)
            .await,
        0
    );
    assert_eq!(*hits.lock().unwrap(), ["/robots.txt"]);
    assert_eq!(test_seam::lookups(host), 2);
    assert!(posts.lock().unwrap().is_empty());
    assert_eq!(crawler.status().public.refused.private, 1);

    // The same through the client alone: the refusal is the resolver's, not a failed connect.
    let counts = Arc::new(RefusalCounts::default());
    let public = net::client(
        Scope::Public,
        &Ranges::default(),
        Arc::clone(&counts),
        net::USER_AGENT,
        false,
    );
    let err = public.get(&page).send().await.unwrap_err();
    assert_eq!(net::refusal(&err), Some(net::Refusal::Scope), "{err}");
    assert_eq!(counts.get().private, 1);
    assert!(error_chain(&err).contains("10.0.0.1"), "{err}");
    assert_eq!(*hits.lock().unwrap(), ["/robots.txt"]);
}

#[tokio::test]
async fn private_seed_crawl_lands_only_in_private_index() {
    let (index_url, posts) = spawn_index().await;
    let (public, public_hits) = spawn_site(vec![("/", html("public"))]).await;
    let (other, other_hits) = spawn_site(vec![("/", html("other private host"))]).await;
    test_seam::add_public_host("linked-from-private.test", localhost());
    let (private, private_hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"/a\">a</a>\
             <a href=\"http://linked-from-private.test:{}/\">public</a>\
             <a href=\"http://localhost:{}/\">other</a>",
                public.port(),
                other.port()
            )),
        ),
        ("/a", html("a")),
    ])
    .await;
    let seeds = vec![url(&format!("http://{private}/"))];
    let ingested = crawler(&index_url).crawl(seeds, Scope::Private).await;
    assert_eq!(ingested, 2);
    assert_eq!(paths(&private_hits), ["/", "/a", "/robots.txt"]);
    assert_eq!(paths(&public_hits), Vec::<String>::new());
    assert_eq!(paths(&other_hits), Vec::<String>::new());
    assert_eq!(
        posted(&posts),
        [("private", "/".into()), ("private", "/a".into())]
    );
}

#[tokio::test]
async fn private_crawl_refuses_public_addresses() {
    let (index_url, posts) = spawn_index().await;
    let seeds = vec![
        url("http://8.8.8.8/"),
        url("http://[2001:4860:4860::8888]/"),
    ];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 0);
    assert!(posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn noindex_and_nofollow_are_honoured() {
    let (index_url, posts) = spawn_index().await;
    let (addr, hits) = spawn_site(vec![
        (
            "/",
            Reply::Html(
                "<head><meta name=\"robots\" content=\"noindex\"></head>\
                 <body><a href=\"/followed\">f</a></body>"
                    .into(),
            ),
        ),
        (
            "/followed",
            Reply::Html(
                "<head><meta name=\"robots\" content=\"nofollow\"></head>\
                 <body><a href=\"/never\">n</a></body>"
                    .into(),
            ),
        ),
    ])
    .await;
    let seeds = vec![url(&format!("http://{addr}/"))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 1);
    assert_eq!(paths(&hits), ["/", "/followed", "/robots.txt"]);
    assert_eq!(posted(&posts), [("private", "/followed".into())]);
}

/// D0019: with allow ranges set, the public crawl stays inside them, and a denied host is refused
/// by the address check, without a connection, rather than failing as a fetch.
#[tokio::test]
async fn links_leaving_the_allow_ranges_are_not_fetched_and_a_denied_host_counts_as_refused() {
    let (index_url, posts) = spawn_index().await;
    let (out, out_hits) = spawn_site(vec![("/", html("outside"))]).await;
    let (denied, denied_hits) = spawn_site(vec![("/", html("denied"))]).await;
    test_seam::add_host_at("in.ranges.test", "151.216.3.4".parse().unwrap());
    test_seam::add_host_at("out.ranges.test", "203.0.113.9".parse().unwrap());
    test_seam::add_host_at("denied.ranges.test", "151.216.66.1".parse().unwrap());
    let links = format!(
        "<a href=\"/next\">n</a><a href=\"http://out.ranges.test:{}/\">o</a>\
         <a href=\"http://denied.ranges.test:{}/\">d</a>",
        out.port(),
        denied.port()
    );
    let (site, hits) = spawn_site(vec![("/", html(&links)), ("/next", html("next"))]).await;
    let parse = |s: &str| net::Cidr::parse(s).unwrap();
    let config = Config {
        ranges: Ranges {
            allow: vec![parse("151.216.0.0/16")],
            deny: vec![parse("151.216.66.0/24")],
            ..Ranges::default()
        },
        ..test_config()
    };
    let logs = Captured::up_to(tracing::Level::DEBUG);
    let _capture = tracing::subscriber::set_default(logs.clone());
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://in.ranges.test:{}/", site.port()))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 2);
    assert_eq!(paths(&hits), ["/", "/next", "/robots.txt"]);
    assert_eq!(paths(&out_hits), Vec::<String>::new());
    assert_eq!(paths(&denied_hits), Vec::<String>::new());
    assert_eq!(posted(&posts).len(), 2);
    let status = crawler.status().public;
    assert_eq!(
        status.refused,
        common::Refusals {
            private: 0,
            not_allowed: 1,
            denied: 1,
        }
    );
    let lines = logs.lines();
    assert!(
        lines.iter().any(|line| line.contains("message=refused: ")
            && line.contains("resolves to 151.216.66.1 inside MYRIAD_DENY_CIDRS")
            && line.contains("denied.ranges.test")),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("fetch failed")),
        "{lines:#?}"
    );
}

/// 2.7: host names admitted next to the allow ranges, a leading dot for subdomains; deny ranges
/// win, and a redirect hop or link leaving the names is refused like any address outside.
#[tokio::test]
async fn allowed_host_names_are_crawled_outside_the_allow_ranges_and_nothing_beyond_them() {
    let (index_url, posts) = spawn_index().await;
    let (other, other_hits) = spawn_site(vec![("/", html("other"))]).await;
    let (denied, denied_hits) = spawn_site(vec![("/", html("denied"))]).await;
    let (sub, sub_hits) = spawn_site(vec![("/", html("sub"))]).await;
    let (out, out_hits) = spawn_site(vec![
        ("/", html("<a href=\"/away\">a</a>")),
        (
            "/away",
            Reply::Redirect(format!("http://away.names.test:{}/", other.port())),
        ),
    ])
    .await;
    for (host, at) in [
        ("in.names.test", "151.216.3.4"),
        ("outside.names.test", "203.0.113.9"),
        ("www.sub.congress-names.test", "198.51.100.9"),
        ("other.names.test", "198.51.100.10"),
        ("away.names.test", "198.51.100.11"),
        ("denied.names.test", "192.0.2.5"),
    ] {
        test_seam::add_host_at(host, at.parse().unwrap());
    }
    let links = format!(
        "<a href=\"http://outside.names.test:{}/\">o</a>\
         <a href=\"http://www.sub.congress-names.test:{}/\">s</a>\
         <a href=\"http://other.names.test:{}/\">x</a>\
         <a href=\"http://denied.names.test:{}/\">d</a>",
        out.port(),
        sub.port(),
        other.port(),
        denied.port()
    );
    let (site, hits) = spawn_site(vec![("/", html(&links))]).await;
    let parse = |s: &str| net::Cidr::parse(s).unwrap();
    let config = Config {
        ranges: Ranges {
            allow: vec![parse("151.216.0.0/16")],
            deny: vec![parse("192.0.2.0/24")],
            allow_hosts: vec![
                "outside.names.test".into(),
                "denied.names.test".into(),
                ".congress-names.test".into(),
            ],
            ..Ranges::default()
        },
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://in.names.test:{}/", site.port()))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 3);
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
    assert_eq!(paths(&out_hits), ["/", "/away", "/robots.txt"]);
    assert_eq!(paths(&sub_hits), ["/", "/robots.txt"]);
    assert_eq!(paths(&other_hits), Vec::<String>::new());
    assert_eq!(paths(&denied_hits), Vec::<String>::new());
    assert_eq!(posted(&posts).len(), 3);
    assert_eq!(
        crawler.status().public.refused,
        common::Refusals {
            private: 0,
            not_allowed: 2,
            denied: 1,
        }
    );
}
