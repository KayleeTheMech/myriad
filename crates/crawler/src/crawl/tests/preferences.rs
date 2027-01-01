//! Crawl preferences (D0026).

use std::collections::{BTreeMap, BTreeSet};

use common::HostCounts;

use super::blocks::{spawn_live_index, until};
use super::*;
use crate::extract::tests::{DE, EN, FR};

fn ids(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

#[tokio::test]
async fn pages_of_denied_domains_are_deleted_from_the_index() {
    let (index_url, live) = spawn_live_index().await;
    live.lock().unwrap().public = ids(&[
        "denied.test/",
        "docs.denied.test/api",
        "kept.test/",
        "notdenied.test/",
    ]);
    let config = Config {
        deny_domains: domains(&["denied.test"]),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    crawler.purge_denied_domains();
    tokio::spawn(Arc::clone(&crawler).sync_index());
    until(&live, |live| !live.deletes.is_empty()).await;
    assert_eq!(
        live.lock().unwrap().public,
        ids(&["kept.test/", "notdenied.test/"])
    );
}

#[tokio::test]
async fn the_delete_of_a_denied_domain_waits_for_an_index_that_is_down() {
    let (index_url, live) = spawn_live_index().await;
    {
        let mut live = live.lock().unwrap();
        live.public = ids(&["denied.test/"]);
        live.down = true;
    }
    let config = Config {
        deny_domains: domains(&["denied.test"]),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    crawler.purge_denied_domains();
    assert!(!crawler.flush().await);
    assert_eq!(live.lock().unwrap().public, ids(&["denied.test/"]));

    live.lock().unwrap().down = false;
    assert!(crawler.flush().await);
    assert_eq!(live.lock().unwrap().public, ids(&[]));
}

#[tokio::test]
async fn an_empty_deny_list_deletes_nothing() {
    let (index_url, live) = spawn_live_index().await;
    let crawler = crawler(&index_url);
    crawler.purge_denied_domains();
    assert!(crawler.flush().await);
    assert!(live.lock().unwrap().deletes.is_empty());
}

#[tokio::test]
async fn hosts_without_a_domain_id_are_listed_by_their_name() {
    let (index_url, posts) = spawn_index().await;
    let (nas, nas_hits) = spawn_site(vec![
        ("/", html("<a href=\"/files\">f</a>")),
        ("/files", html("files")),
    ])
    .await;
    let (other, other_hits) = spawn_site(vec![("/", html("other"))]).await;
    for host in ["q14nas", "q14other", "q14denied"] {
        test_seam::add_host_at(host, "192.168.1.10".parse().unwrap());
    }
    let config = Config {
        allow_domains: domains(&["example.org", "q14nas", "q14denied"]),
        deny_domains: domains(&["q14denied"]),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![
        url(&format!("http://q14nas:{}/", nas.port())),
        // Not on the allow list, and denied by name.
        url(&format!("http://q14other:{}/", other.port())),
        url(&format!("http://q14denied:{}/", other.port())),
    ];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 2);
    assert_eq!(paths(&nas_hits), ["/", "/files", "/robots.txt"]);
    assert_eq!(paths(&other_hits), Vec::<String>::new());
    assert_eq!(
        posted(&posts),
        [("private", "/".into()), ("private", "/files".into())]
    );
    // Ports and a trailing dot do not change the name.
    assert!(crawler.preferred(&url("http://q14nas:8080/")));
    assert!(!crawler.preferred(&url("http://q14other/")));
    assert!(!crawler.preferred(&url("http://q14denied./")));
}

#[tokio::test]
async fn allow_and_deny_lists_refuse_domains_before_any_request_in_both_scopes() {
    let (index_url, posts) = spawn_index().await;
    let (both, both_hits) = spawn_site(vec![("/", html("both"))]).await;
    let (other, other_hits) = spawn_site(vec![("/", html("other"))]).await;
    let both = public_base("pref-both.test", both);
    let other = public_base("pref-other.test", other);
    let (allowed, allowed_hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"/a\">a</a><a href=\"{both}/\">both</a><a href=\"{other}/\">o</a>"
            )),
        ),
        ("/a", html("a")),
        ("/sub", html("sub")),
    ])
    .await;
    let allowed_base = public_base("pref-allowed.test", allowed);
    let sub_base = public_base("sub.pref-allowed.test", allowed);
    // Deny wins over allow.
    let config = Config {
        allow_domains: domains(&["pref-allowed.test", "pref-both.test"]),
        deny_domains: domains(&["pref-both.test"]),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let warnings = Captured::up_to(tracing::Level::WARN);
    let capture = tracing::subscriber::set_default(warnings.clone());
    let seeds = vec![
        url(&format!("{allowed_base}/")),
        url(&format!("{sub_base}/sub")),
        url(&format!("{both}/seed")),
        url(&format!("{other}/seed")),
    ];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 3);
    drop(capture);
    assert_eq!(
        paths(&allowed_hits),
        ["/", "/a", "/robots.txt", "/robots.txt", "/sub"]
    );
    assert_eq!(paths(&both_hits), Vec::<String>::new());
    assert_eq!(paths(&other_hits), Vec::<String>::new());
    assert_eq!(posts.lock().unwrap().len(), 3);
    // Refused fetches count toward no limit, so they are not in `/status` either.
    let hosts: Vec<String> = crawler.status().public.hosts.into_keys().collect();
    assert_eq!(hosts, ["pref-allowed.test", "sub.pref-allowed.test"]);
    let skipped: Vec<String> = warnings
        .lines()
        .into_iter()
        .filter(|line| line.contains("seed skipped"))
        .collect();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    assert!(skipped.iter().any(|line| line.contains("pref-both.test")));
    assert!(skipped.iter().any(|line| line.contains("pref-other.test")));

    // The private scope follows the same lists.
    let (private, private_hits) = spawn_site(vec![("/", html("private"))]).await;
    let config = Config {
        deny_domains: domains(&["127.0.0.1"]),
        ..test_config()
    };
    let seeds = vec![url(&format!("http://{private}/"))];
    let crawler = crawler_with(&index_url, config);
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 0);
    assert_eq!(paths(&private_hits), Vec::<String>::new());
    assert!(crawler.status().private.hosts.is_empty());
}

#[test]
fn host_spellings_do_not_get_around_the_lists() {
    let config = Config {
        allow_domains: domains(&["example.org", "xn--bcher-kva.de", "[::1]"]),
        deny_domains: domains(&["bad.example"]),
        ..test_config()
    };
    let crawler = Crawler::new("http://127.0.0.1:9", config);
    for refused in [
        "http://bad.example/",
        "https://WWW.Bad.Example./x",
        "http://a.b.bad.example:8080/",
        "http://example.com/",
        // No domain id, so on no list.
        "http://github.io/",
        // Its own domain id, which the allow list lacks.
        "http://127.0.0.1/",
    ] {
        assert!(!crawler.preferred(&url(refused)), "{refused}");
    }
    for admitted in [
        "http://example.org/",
        "http://WWW.EXAMPLE.ORG./a",
        "http://bücher.de/",
        "http://[::1]:7000/",
    ] {
        assert!(crawler.preferred(&url(admitted)), "{admitted}");
    }
    // An IPv4-mapped IPv6 spelling meets the deny entry of its IPv4 address.
    let config = Config {
        deny_domains: domains(&["8.8.8.8"]),
        ..test_config()
    };
    let crawler = Crawler::new("http://127.0.0.1:9", config);
    for refused in [
        "http://8.8.8.8/",
        "http://[::ffff:8.8.8.8]/",
        "http://[::ffff:808:808]:80/",
    ] {
        let crawled = crawlable(url(refused)).unwrap();
        assert_eq!(crawled.host_str(), Some("8.8.8.8"), "{refused}");
        assert!(!crawler.preferred(&crawled), "{refused}");
    }
    assert!(crawler.preferred(&crawlable(url("http://[::1]/")).unwrap()));
    // And the allow entry of its IPv4 address admits it.
    let config = Config {
        allow_domains: domains(&["8.8.8.8"]),
        ..test_config()
    };
    let crawler = Crawler::new("http://127.0.0.1:9", config);
    for admitted in ["http://[::ffff:8.8.8.8]/", "http://[::ffff:808:808]:80/"] {
        assert!(
            crawler.preferred(&crawlable(url(admitted)).unwrap()),
            "{admitted}"
        );
    }
    for refused in ["http://[::ffff:8.8.4.4]/", "http://[2001:4860:4860::8888]/"] {
        assert!(
            !crawler.preferred(&crawlable(url(refused)).unwrap()),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn redirect_into_a_denied_domain_is_not_followed_and_counts_nothing() {
    let (index_url, posts) = spawn_index().await;
    let (denied, denied_hits) = spawn_site(vec![
        ("/robots.txt", Reply::Text("User-agent: *\nAllow: /\n")),
        ("/page", html("denied")),
    ])
    .await;
    let denied = public_base("pref-denied.test", denied);
    // A robots.txt that redirects into the denied domain is unreachable: disallow all.
    let (robots, robots_hits) = spawn_site(vec![
        (
            "/robots.txt",
            Reply::Redirect(format!("{denied}/robots.txt")),
        ),
        ("/page", html("behind a redirected robots.txt")),
    ])
    .await;
    let robots = public_base("pref-robots.test", robots);
    let (start, start_hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<a href=\"/go\">go</a><a href=\"{robots}/page\">r</a>"
            )),
        ),
        ("/go", Reply::Redirect(format!("{denied}/page"))),
    ])
    .await;
    let start = public_base("pref-start.test", start);
    let config = Config {
        deny_domains: domains(&["pref-denied.test"]),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("{start}/"))];
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Public).await, 1);
    assert_eq!(paths(&denied_hits), Vec::<String>::new());
    assert_eq!(paths(&start_hits), ["/", "/go", "/robots.txt"]);
    assert_eq!(paths(&robots_hits), ["/robots.txt"]);
    assert_eq!(posted(&posts), [("public", "/".into())]);
    let expected = BTreeMap::from([(
        "pref-start.test".to_owned(),
        HostCounts {
            fetched: 2,
            ingested: 1,
            ..HostCounts::default()
        },
    )]);
    assert_eq!(crawler.status().public.hosts, expected);
}

#[tokio::test]
async fn pages_outside_the_languages_are_not_ingested_but_their_links_are_followed() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![
        (
            "/",
            html(&format!(
                "<p>{EN}</p><a href=\"/de\">de</a><a href=\"/fr\">fr</a><a href=\"/none\">n</a>"
            )),
        ),
        ("/de", html(&format!("<p>{DE}</p>"))),
        (
            "/fr",
            html(&format!("<p>{FR}</p><a href=\"/from-fr\">x</a>")),
        ),
        ("/from-fr", html(&format!("<p>{DE}</p>"))),
        ("/none", html("x")),
    ])
    .await;
    let config = Config {
        languages: vec![Some(Language::De), None],
        ..test_config()
    };
    let seeds = vec![url(&format!("http://{site}/"))];
    let crawler = crawler_with(&index_url, config);
    assert_eq!(Arc::clone(&crawler).crawl(seeds, Scope::Private).await, 3);
    assert_eq!(
        paths(&hits),
        ["/", "/de", "/fr", "/from-fr", "/none", "/robots.txt"]
    );
    assert_eq!(
        posted(&posts),
        [
            ("private", "/de".into()),
            ("private", "/from-fr".into()),
            ("private", "/none".into())
        ]
    );
    let languages: Vec<Option<Language>> = posts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, doc)| doc.language)
        .collect();
    assert!(
        languages
            .iter()
            .all(|l| matches!(l, Some(Language::De) | None))
    );
}
