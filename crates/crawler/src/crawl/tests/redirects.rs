//! Redirects (D0009).

use std::collections::BTreeMap;

use common::{HostCounts, VerifyOutcome};

use super::*;

#[tokio::test]
async fn redirect_to_the_same_id_is_ingested_once_under_the_final_url() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        ("/page?utm_source=feed", Reply::Redirect("/page".into())),
        (
            "/page",
            html("<a href=\"/page?utm_source=feed\">again</a><a href=\"/page\">self</a>"),
        ),
    ])
    .await;
    test_seam::add_public_host("same-id.test", localhost());
    let base = format!("http://same-id.test:{}", site.port());
    let seeds = vec![url(&format!("{base}/page?utm_source=feed"))];
    let crawler = crawler(&index_url);
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 1);
    assert_eq!(
        paths(&hits),
        ["/page", "/page?utm_source=feed", "/robots.txt"]
    );
    assert_eq!(posted_urls(&posts), [("public", format!("{base}/page"))]);
    let counts = crawler.status().public.hosts["same-id.test"];
    assert_eq!(
        counts,
        HostCounts {
            fetched: 2,
            ingested: 1,
            ..HostCounts::default()
        }
    );
}

#[tokio::test]
async fn redirect_to_an_id_seen_earlier_is_fetched_again() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        ("/", html("<a href=\"/a\">a</a><a href=\"/r\">r</a>")),
        ("/a", html("a")),
        ("/r", Reply::Redirect("/a".into())),
    ])
    .await;
    let config = Config {
        private_workers: NonZeroUsize::MIN,
        ..test_config()
    };
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(
        crawler_with(&index_url, config)
            .crawl(seeds, Scope::Private)
            .await,
        3
    );
    assert_eq!(paths(&hits), ["/", "/a", "/a", "/r", "/robots.txt"]);
    assert_eq!(
        posted(&posts),
        [
            ("private", "/".into()),
            ("private", "/a".into()),
            ("private", "/a".into())
        ]
    );
}

#[tokio::test]
async fn redirect_to_another_host_is_checked_against_its_robots_txt() {
    let (index_url, posts) = spawn_index().await;
    let (to, to_hits) = spawn_site(vec![
        (
            "/robots.txt",
            Reply::Text("User-agent: *\nDisallow: /secret\n"),
        ),
        ("/secret", html("secret")),
        ("/open", html("open")),
    ])
    .await;
    test_seam::add_public_host("from.redirect.test", localhost());
    test_seam::add_public_host("to.redirect.test", localhost());
    let target = format!("http://to.redirect.test:{}", to.port());
    let (from, from_hits) = spawn_site(vec![
        (
            "/",
            html("<a href=\"/go-secret\">s</a><a href=\"/go-open\">o</a>"),
        ),
        ("/go-secret", Reply::Redirect(format!("{target}/secret"))),
        ("/go-open", Reply::Redirect(format!("{target}/open"))),
    ])
    .await;
    let seeds = vec![url(&format!("http://from.redirect.test:{}/", from.port()))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Public).await, 2);
    assert_eq!(
        paths(&from_hits),
        ["/", "/go-open", "/go-secret", "/robots.txt"]
    );
    assert_eq!(paths(&to_hits), ["/open", "/robots.txt"]);
    assert_eq!(
        posted_urls(&posts),
        [
            (
                "public",
                format!("http://from.redirect.test:{}/", from.port())
            ),
            ("public", format!("{target}/open")),
        ]
    );
}

#[tokio::test]
async fn sixth_redirect_and_redirect_loop_end_without_ingest() {
    let (index_url, posts) = spawn_index().await;
    // `/a0` reaches its page in five redirects, `/b0` needs six.
    let mut pages = vec![
        (
            "/",
            html("<a href=\"/a0\">a</a><a href=\"/b0\">b</a><a href=\"/loop1\">l</a>"),
        ),
        ("/a5", html("five redirects")),
        ("/b6", html("six redirects")),
        ("/loop1", Reply::Redirect("/loop2".into())),
        ("/loop2", Reply::Redirect("/loop1".into())),
    ];
    const A: [&str; 6] = ["/a0", "/a1", "/a2", "/a3", "/a4", "/a5"];
    const B: [&str; 7] = ["/b0", "/b1", "/b2", "/b3", "/b4", "/b5", "/b6"];
    for chain in [&A[..], &B[..]] {
        for pair in chain.windows(2) {
            pages.push((pair[0], Reply::Redirect(pair[1].into())));
        }
    }
    let (site, hits) = spawn_site(pages).await;
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 2);
    let mut expected: Vec<&str> = vec!["/", "/loop1", "/loop2", "/robots.txt"];
    expected.extend(A);
    expected.extend(&B[..6]);
    expected.sort();
    assert_eq!(paths(&hits), expected);
    assert_eq!(
        posted(&posts),
        [("private", "/".into()), ("private", "/a5".into())]
    );
}

#[tokio::test]
async fn private_redirect_to_a_host_outside_the_seeds_is_not_fetched() {
    let (index_url, posts) = spawn_index().await;
    let (outside, outside_hits) = spawn_site(vec![("/x", html("outside"))]).await;
    let (seed, seed_hits) = spawn_site(vec![
        ("/", html("<a href=\"/out\">o</a><a href=\"/in\">i</a>")),
        (
            "/out",
            Reply::Redirect(format!("http://127.0.0.1:{}/x", outside.port())),
        ),
        ("/in", Reply::Redirect("/inside".into())),
        ("/inside", html("inside")),
    ])
    .await;
    let seeds = vec![url(&format!("http://localhost:{}/", seed.port()))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 2);
    assert_eq!(paths(&outside_hits), Vec::<String>::new());
    assert_eq!(
        paths(&seed_hits),
        ["/", "/in", "/inside", "/out", "/robots.txt"]
    );
    assert_eq!(
        posted(&posts),
        [("private", "/".into()), ("private", "/inside".into())]
    );
}

#[tokio::test]
async fn private_robots_txt_redirect_to_a_host_outside_the_seeds_is_not_fetched() {
    let (index_url, posts) = spawn_index().await;
    let (outside, outside_hits) = spawn_site(vec![(
        "/robots.txt",
        Reply::Text("User-agent: *\nAllow: /\n"),
    )])
    .await;
    let (seed, seed_hits) = spawn_site(vec![
        (
            "/robots.txt",
            Reply::Redirect(format!("http://127.0.0.1:{}/robots.txt", outside.port())),
        ),
        ("/", html("seed")),
    ])
    .await;
    let seeds = vec![url(&format!("http://localhost:{}/", seed.port()))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 0);
    assert_eq!(paths(&outside_hits), Vec::<String>::new());
    // An unreachable robots.txt disallows everything.
    assert_eq!(paths(&seed_hits), ["/robots.txt"]);
    assert!(posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn redirects_and_seeds_outside_http_count_under_no_host() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        (
            "/",
            html("<a href=\"/mail\">m</a><a href=\"/data\">d</a><a href=\"/ftp\">f</a>"),
        ),
        (
            "/mail",
            Reply::Redirect("mailto:someone@example.org".into()),
        ),
        ("/data", Reply::Redirect("data:text/html,<p>x</p>".into())),
        ("/ftp", Reply::Redirect("ftp://example.org/file".into())),
    ])
    .await;
    let base = public_base("non-http.test", site);
    let crawler = crawler(&index_url);
    let seeds = vec![url(&format!("{base}/")), url("mailto:seed@example.org")];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 1);
    assert_eq!(paths(&hits), ["/", "/data", "/ftp", "/mail", "/robots.txt"]);
    assert_eq!(posted(&posts), [("public", "/".into())]);
    let expected = BTreeMap::from([(
        "non-http.test".to_owned(),
        HostCounts {
            fetched: 4,
            ingested: 1,
            ..HostCounts::default()
        },
    )]);
    assert_eq!(crawler.status().public.hosts, expected);
}

#[tokio::test]
async fn links_and_redirects_with_credentials_are_dropped() {
    let (index_url, posts) = spawn_index().await;
    let (target, target_hits) = spawn_site(vec![
        ("/token", html("token")),
        ("/user", html("user")),
        ("/via-redirect", html("via redirect")),
        ("/plain", html("plain")),
    ])
    .await;
    test_seam::add_public_host("creds-target.test", localhost());
    let port = target.port();
    let (site, hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"http://user:token@creds-target.test:{port}/token\">t</a>\
                 <a href=\"http://user@creds-target.test:{port}/user\">u</a>\
                 <a href=\"http://creds-target.test:{port}/plain\">p</a>\
                 <a href=\"/r\">r</a>"
            )),
        ),
        (
            "/r",
            Reply::Redirect(format!(
                "http://user:token@creds-target.test:{port}/via-redirect"
            )),
        ),
    ])
    .await;
    let base = public_base("creds.test", site);
    let seeds = vec![
        url(&format!("{base}/")),
        url(&format!("http://user:token@creds-target.test:{port}/seed")),
    ];
    let crawler = crawler(&index_url);
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 2);
    let peer_result = format!("http://user:token@creds-target.test:{port}/plain");
    assert_eq!(
        crawler.verify(&peer_result, "plain", false).await,
        VerifyOutcome::Unverifiable
    );
    assert_eq!(paths(&hits), ["/", "/r", "/robots.txt"]);
    assert_eq!(paths(&target_hits), ["/plain", "/robots.txt"]);
    assert_eq!(
        posted_urls(&posts),
        [
            ("public", format!("http://creds-target.test:{port}/plain")),
            ("public", format!("{base}/")),
        ]
    );
}
