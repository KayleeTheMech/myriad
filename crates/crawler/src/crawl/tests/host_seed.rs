//! Bare host seeds: https first, http after a connect or TLS failure, retried with a backoff.

use super::*;

fn config_with_delays(delays: &[Duration]) -> Config {
    Config {
        seed_retry_delays: delays.to_vec(),
        ..test_config()
    }
}

/// A port nothing listens on.
fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn bases(https: &str, http: &str) -> [Url; 2] {
    [url(https), url(http)]
}

#[tokio::test]
async fn http_answers_when_a_tls_handshake_with_the_plain_server_fails() {
    let (site, _) = spawn_site(vec![("/", html("plain"))]).await;
    test_seam::add_public_host("hs-tls.test", localhost());
    let port = site.port();
    let pair = bases(
        &format!("https://hs-tls.test:{port}/"),
        &format!("http://hs-tls.test:{port}/"),
    );
    let crawler = crawler_with("http://127.0.0.1:9", config_with_delays(&[]));
    assert_eq!(
        crawler.answering_base(&pair, Scope::Public).await,
        Some(pair[1].clone())
    );
}

#[tokio::test]
async fn http_answers_when_the_first_scheme_cannot_connect_and_the_kept_seed_is_crawled() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![("/", html("the http site"))]).await;
    test_seam::add_public_host("hs-connect.test", localhost());
    let pair = bases(
        &format!("http://hs-connect.test:{}/", closed_port()),
        &format!("http://hs-connect.test:{}/", site.port()),
    );
    let crawler = crawler_with(&index_url, config_with_delays(&[]));
    let kept = Arc::clone(&crawler)
        .answering_hosts(vec![pair.clone()], Scope::Public)
        .await;
    assert_eq!(kept, [pair[1].clone()]);
    // The probe asked for robots.txt only.
    assert_eq!(paths(&hits), ["/robots.txt"]);
    assert_eq!(Arc::clone(&crawler).crawl(kept, Scope::Public).await, 1);
    assert_eq!(posted(&posts), [("public", "/".to_owned())]);
}

#[tokio::test]
async fn an_http_error_status_answers_and_the_second_scheme_is_not_tried() {
    test_seam::add_public_host("hs-status.test", localhost());
    for code in [500, 404] {
        let (first, first_hits) = spawn_site(vec![("/robots.txt", Reply::Status(code))]).await;
        let (second, second_hits) = spawn_site(vec![("/", html("second"))]).await;
        let pair = bases(
            &format!("http://hs-status.test:{}/", first.port()),
            &format!("http://hs-status.test:{}/", second.port()),
        );
        let crawler = crawler_with("http://127.0.0.1:9", config_with_delays(&[Duration::ZERO]));
        assert_eq!(
            crawler.answering_base(&pair, Scope::Public).await,
            Some(pair[0].clone()),
            "{code}"
        );
        assert_eq!(paths(&first_hits), ["/robots.txt"], "{code}");
        assert!(paths(&second_hits).is_empty(), "{code}");
    }
}

#[tokio::test]
async fn a_loopback_host_is_refused_by_the_public_crawl_without_a_request() {
    let (site, hits) = spawn_site(vec![("/", html("private"))]).await;
    let pair = bases(
        &format!("https://127.0.0.1:{}/", site.port()),
        &format!("http://127.0.0.1:{}/", site.port()),
    );
    let crawler = crawler_with("http://127.0.0.1:9", config_with_delays(&[Duration::ZERO]));
    assert_eq!(crawler.answering_base(&pair, Scope::Public).await, None);
    assert!(paths(&hits).is_empty());
    assert_eq!(crawler.status().public.refused.private, 1);
    // The private crawl takes the same host.
    assert_eq!(
        crawler.answering_base(&pair, Scope::Private).await,
        Some(pair[1].clone())
    );
}

#[tokio::test]
async fn a_host_that_comes_up_during_the_backoff_is_found_by_a_retry() {
    test_seam::add_public_host("hs-retry.test", localhost());
    let port = closed_port();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let listener = loop {
            match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                Ok(listener) => break listener,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };
        let router = Router::new().fallback(|| async { "up" });
        axum::serve(listener, router).await.unwrap();
    });
    let pair = bases(
        &format!("https://hs-retry.test:{port}/"),
        &format!("http://hs-retry.test:{port}/"),
    );
    let delay = Duration::from_millis(100);
    let crawler = crawler_with("http://127.0.0.1:9", config_with_delays(&[delay; 5]));
    assert_eq!(
        crawler.answering_base(&pair, Scope::Public).await,
        Some(pair[1].clone())
    );
}

#[tokio::test]
async fn a_host_that_never_answers_is_given_up_after_the_last_delay() {
    test_seam::add_public_host("hs-gone.test", localhost());
    let port = closed_port();
    let pair = bases(
        &format!("https://hs-gone.test:{port}/"),
        &format!("http://hs-gone.test:{port}/"),
    );
    let crawler = crawler_with(
        "http://127.0.0.1:9",
        config_with_delays(&[Duration::from_millis(5); 3]),
    );
    assert_eq!(crawler.answering_base(&pair, Scope::Public).await, None);
    // Four rounds of two schemes, each a connect failure in `/status`.
    assert_eq!(crawler.status().public.fetch_errors.connect, 8);
}

#[test]
fn the_default_delays_are_ten_thirty_and_ninety_seconds() {
    assert_eq!(
        Config::default().seed_retry_delays,
        [10, 30, 90].map(Duration::from_secs)
    );
}
