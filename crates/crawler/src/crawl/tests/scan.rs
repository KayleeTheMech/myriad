//! The seed scan (D0030) against servers on loopback.

use tokio::net::TcpSocket;

use super::*;
use crate::crawl::scan::{Found, seed_url};

/// A port on 127.0.0.1 nothing listens on, and the socket that keeps it so: while it is held, no other test's
/// server is given the port.
fn closed_port() -> (TcpSocket, u16) {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = socket.local_addr().unwrap().port();
    (socket, port)
}

fn scan_config(scan: &str, ports: Vec<u16>) -> Config {
    let parse = |s: &str| net::Cidr::parse(s).unwrap();
    Config {
        ranges: Ranges {
            allow: vec![parse("100.64.0.0/10")],
            scan: vec![parse(scan)],
            ..Ranges::default()
        },
        scan_ports: ports,
        scan_interval: Duration::from_secs(3_600),
        ..test_config()
    }
}

#[tokio::test]
async fn an_open_port_in_the_scan_ranges_is_found_and_crawled_and_a_closed_one_is_no_host() {
    let (index_url, posts) = spawn_index().await;
    let (site, hits) = spawn_site(vec![("/", html("found by the scan"))]).await;
    test_seam::probe_on_loopback("100.64.7.0/26");
    test_seam::add_host_at("scanned.test", "100.64.7.7".parse().unwrap());
    let (_held, closed) = closed_port();
    let crawler = crawler_with(
        &index_url,
        scan_config("100.64.7.7/32", vec![site.port(), closed]),
    );
    assert_eq!(crawler.status().scan, Some(common::ScanStatus::default()));
    // No seeds: the public crawl waits for what the scan finds.
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(Vec::new(), Scope::Public));
    let scan = tokio::spawn(Arc::clone(&crawler).scan());
    for _ in 0..100 {
        if !posts.lock().unwrap().is_empty() && crawler.status().scan.unwrap().next_at.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!crawl.is_finished(), "a scanned crawl waits for more hosts");
    crawl.abort();
    scan.abort();
    let page = format!("http://scanned.test:{}/", site.port());
    assert_eq!(posted_urls(&posts), [("public", page)]);
    assert_eq!(paths(&hits), ["/", "/robots.txt"]);
    let status = crawler.status();
    let scan = status.scan.unwrap();
    assert_eq!(
        (scan.probed, scan.open_ports, scan.hosts_added),
        (2, 1, 1),
        "{scan:?}"
    );
    let now = unix_now();
    assert!(scan.started_at.is_some_and(|at| at <= now));
    assert!(scan.next_at.is_some_and(|at| at > now + 3_000));
    assert!(!status.public.finished);
}

#[tokio::test]
async fn the_scan_keeps_its_rate_within_ten_percent_and_finds_a_host_once() {
    let (index_url, _) = spawn_index().await;
    test_seam::probe_on_loopback("100.64.8.0/26");
    let (_held, closed) = closed_port();
    let mut config = scan_config("100.64.8.0/26", vec![closed]);
    config.scan_rate = NonZeroU32::new(20).unwrap();
    let crawler = crawler_with(&index_url, config);
    let mut found = Found::default();
    let start = Instant::now();
    crawler.scan_pass(&mut found).await;
    let elapsed = start.elapsed().as_secs_f64();
    // 62 addresses, one port each, evenly spaced at 20 a second: 61 gaps of 50 ms.
    let expected = 61.0 / 20.0;
    assert!(
        (elapsed - expected).abs() <= expected * 0.1,
        "{elapsed:.2} s for an expected {expected:.2} s"
    );
    let scan = crawler.status().scan.unwrap();
    assert_eq!((scan.probed, scan.open_ports, scan.hosts_added), (62, 0, 0));
    assert!(crawler.take_found().is_empty());
}

#[test]
fn a_host_found_again_is_not_added_again() {
    let crawler = crawler_with(
        "http://127.0.0.1:9",
        scan_config("100.64.9.0/24", vec![80, 443]),
    );
    let mut found = Found::default();
    let ip: Ipv4Addr = "100.64.9.1".parse().unwrap();
    crawler.take_open(&mut found, (ip, vec![80], None));
    crawler.take_open(&mut found, (ip, vec![80, 443], None));
    crawler.take_open(&mut found, (ip, vec![80, 443], None));
    let seeds: Vec<String> = crawler.take_found().iter().map(Url::to_string).collect();
    assert_eq!(seeds, ["http://100.64.9.1/", "https://100.64.9.1/"]);
    let scan = crawler.status().scan.unwrap();
    assert_eq!((scan.open_ports, scan.hosts_added), (2, 1));
}

#[test]
fn seeds_are_https_on_443_and_http_with_the_port_otherwise() {
    assert_eq!(
        seed_url("100.64.10.3", 443).as_str(),
        "https://100.64.10.3/"
    );
    assert_eq!(seed_url("100.64.10.3", 80).as_str(), "http://100.64.10.3/");
    assert_eq!(
        seed_url("stage.test", 8080).as_str(),
        "http://stage.test:8080/"
    );
}

#[tokio::test]
async fn a_scanned_host_is_crawled_by_a_reverse_name_only_if_it_resolves_back_in_scope() {
    let mut config = scan_config("100.64.11.0/24", vec![80]);
    config.ranges.deny = vec![net::Cidr::parse("100.64.11.3/32").unwrap()];
    let crawler = crawler_with("http://127.0.0.1:9", config);
    let ip = |s: &str| -> Ipv4Addr { s.parse().unwrap() };
    // Resolves back to the scanned address: taken.
    test_seam::add_reverse(ip("100.64.11.1").into(), &["back.scan.test"]);
    test_seam::add_host_at("back.scan.test", "100.64.11.1".parse().unwrap());
    // The first name points elsewhere, the second back: the second is taken.
    test_seam::add_reverse(
        ip("100.64.11.2").into(),
        &["elsewhere.scan.test", "second.scan.test"],
    );
    test_seam::add_host_at("elsewhere.scan.test", "100.64.11.9".parse().unwrap());
    test_seam::add_host_at("second.scan.test", "100.64.11.2".parse().unwrap());
    // Resolves back, but into a deny range the public crawl never connects to.
    test_seam::add_reverse(ip("100.64.11.3").into(), &["denied.scan.test"]);
    test_seam::add_host_at("denied.scan.test", "100.64.11.3".parse().unwrap());
    assert_eq!(
        crawler.host_name(ip("100.64.11.1")).await.as_deref(),
        Some("back.scan.test")
    );
    assert_eq!(
        crawler.host_name(ip("100.64.11.2")).await.as_deref(),
        Some("second.scan.test")
    );
    assert_eq!(crawler.host_name(ip("100.64.11.3")).await, None);
    // No PTR record at all, as on a network without reverse DNS.
    assert_eq!(crawler.host_name(ip("100.64.11.4")).await, None);
    let mut found = Found::default();
    let name = crawler.host_name(ip("100.64.11.1")).await;
    crawler.take_open(&mut found, (ip("100.64.11.1"), vec![80], name));
    crawler.take_open(&mut found, (ip("100.64.11.4"), vec![80], None));
    let seeds: Vec<String> = crawler.take_found().iter().map(Url::to_string).collect();
    assert_eq!(seeds, ["http://back.scan.test/", "http://100.64.11.4/"]);
}
