use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{StatusCode, Uri, header};
use axum::response::IntoResponse;
use proptest::prelude::*;
use serde_json::{Value, json};

use common::{Tier, signing};

use super::*;
use crate::peers::unix_now;
use crate::testutil::*;

/// An address the test resolver may answer for a name; publicly routable, never connected to.
const PUBLIC: &str = "93.184.216.34";

#[test]
fn filter_urls_are_taken_in_one_form_or_refused() {
    let ok = |text: &str, want: &str| {
        assert_eq!(filter_url(text).as_deref(), Ok(want), "{text:?}");
    };
    ok(
        "http://Filters.Example.org:80/filters/cats/",
        "http://filters.example.org/filters/cats",
    );
    ok(
        "HTTPS://example.org:29175/filters/cats#key=abc",
        "https://example.org:29175/filters/cats",
    );
    ok(
        "http://example.org/filters/../filters/cats",
        "http://example.org/filters/cats",
    );
    // IPv4 forms are written out; the address check judges what they reach.
    for form in ["0x7f.1", "2130706433", "127.1", "0177.0.0.1", "127.0.0.%31"] {
        ok(
            &format!("http://{form}:29175/filters/cats"),
            "http://127.0.0.1:29175/filters/cats",
        );
    }
    ok(
        "http://[::FFFF:127.0.0.1]:29175/filters/cats",
        "http://[::ffff:7f00:1]:29175/filters/cats",
    );
    // An IDN is kept as punycode, so a look-alike shows as one.
    let idn = filter_url("http://аррӏе.com/filters/cats").unwrap();
    assert!(idn.starts_with("http://xn--"), "{idn}");
    assert!(idn.is_ascii());

    let long = format!("http://example.org/filters/{}", "a".repeat(600));
    let long_name = format!("http://example.org/filters/{}", "a".repeat(65));
    let long_label = format!("http://{}.org/filters/cats", "a".repeat(64));
    for text in [
        "",
        "filters/cats",
        "file:///etc/passwd",
        "ftp://example.org/filters/cats",
        "gopher://example.org:70/filters/cats",
        "javascript:alert(1)//filters/cats",
        "data:text/plain,/filters/cats",
        "http:/example.org/filters/cats\\",
        "http:\\\\example.org\\filters\\cats",
        "http://user@example.org/filters/cats",
        "http://user:pw@example.org/filters/cats",
        "http://example.org@127.0.0.1/filters/cats",
        "http://127.0.0.1:29175@example.org/filters/cats",
        "http://@example.org/filters/cats",
        "http://exa mple.org/filters/cats",
        "http://example.org/filters/cats\n",
        "http://example.org/filters/ca\tts",
        "http://exa\u{0}mple.org/filters/cats",
        "http://localhost./filters/cats",
        "http://example.org./filters/cats",
        "http://a..org/filters/cats",
        "http://-a.org/filters/cats",
        "http://a_b.org/filters/cats",
        "http://[fe80::1%25eth0]/filters/cats",
        "http://[fe80::1%eth0]/filters/cats",
        "http://example.org:0/filters/cats",
        "http://example.org:22/filters/cats",
        "http://example.org:25/filters/cats",
        "http://example.org:6667/filters/cats",
        "http://example.org:65536/filters/cats",
        "http://example.org/filters/cats?x=1",
        "http://example.org/filters/cats?",
        "http://example.org/filters/Cats",
        "http://example.org/filters/%63ats",
        "http://example.org/filters/cats%2F..",
        "http://example.org/filters/%2e%2e",
        "http://example.org/filters/a/b",
        "http://example.org/other/cats",
        "http://example.org/filters/",
        "http://example.org",
        &long,
        &long_name,
        &long_label,
    ] {
        assert!(
            filter_url(text).is_err(),
            "{text:?}: {:?}",
            filter_url(text)
        );
    }
}

#[test]
fn only_publicly_routable_addresses_pass() {
    for (text, ok) in [
        ("8.8.8.8", true),
        ("93.184.216.34", true),
        ("127.0.0.1", false),
        ("127.255.255.254", false),
        ("10.1.2.3", false),
        ("192.168.1.1", false),
        ("172.16.0.1", false),
        ("172.31.255.255", false),
        ("169.254.169.254", false),
        ("100.64.0.1", false),
        ("0.0.0.0", false),
        ("0.1.2.3", false),
        ("192.0.0.8", false),
        ("192.0.2.1", false),
        ("198.18.0.1", false),
        ("224.0.0.1", false),
        ("240.0.0.1", false),
        ("255.255.255.255", false),
        ("::", false),
        ("::1", false),
        ("::127.0.0.1", false),
        ("::ffff:0:7f00:1", false),
        ("::ffff:10.0.0.1", false),
        ("::ffff:127.0.0.1", false),
        ("::ffff:8.8.8.8", true),
        ("64:ff9b::7f00:1", false),
        ("64:ff9b::808:808", true),
        ("64:ff9b:1::808:808", false),
        ("2002:7f00:1::", false),
        ("2002:808:808::", true),
        ("2001::1", false),
        ("2001:db8::1", false),
        ("100::1", false),
        ("fe80::1", false),
        ("fec0::1", false),
        ("fd00::1", false),
        ("fc00::1", false),
        ("ff02::1", false),
        ("2606:4700::1111", true),
    ] {
        assert_eq!(routable(text.parse().unwrap()), ok, "{text}");
    }
}

#[test]
fn hosts_that_are_never_public_are_refused_from_the_url() {
    for (url, refused) in [
        ("http://127.0.0.1:29175/filters/cats", true),
        ("http://[::1]:29175/filters/cats", true),
        ("http://localhost:29175/filters/cats", true),
        ("http://filters.localhost/filters/cats", true),
        ("http://printer.local/filters/cats", true),
        ("http://filters.internal/filters/cats", true),
        ("http://nas.home.arpa/filters/cats", true),
        ("http://filters-1:29175/filters/cats", true),
        ("http://8.8.8.8/filters/cats", false),
        ("https://filters.example.org/filters/cats", false),
    ] {
        assert_eq!(host_refusal(url).is_some(), refused, "{url}");
    }
}

/// Inputs shaped like filter URLs from hostile parts, for the parser property below.
fn url_like() -> impl Strategy<Value = String> {
    let scheme = prop::sample::select(vec![
        "http://",
        "https://",
        "HTTP://",
        "http:/",
        "http:\\\\",
        "ftp://",
        "file://",
        "javascript:",
        "",
    ]);
    let userinfo = prop::sample::select(vec!["", "", "", "u@", "u:p@", "@", "a%40b@"]);
    let host = prop_oneof![
        prop::sample::select(vec![
            "example.org",
            "Filters.Example.ORG",
            "127.0.0.1",
            "0x7f.1",
            "2130706433",
            "127.1",
            "0177.0.0.1",
            "127.0.0.%31",
            "0.0.0.0",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "[64:ff9b::7f00:1]",
            "[fe80::1%25eth0]",
            "localhost",
            "localhost.",
            "аррӏе.com",
            "xn--80ak6aa92e.com",
            "１２７.０.０.１",
            "ｌｏｃａｌｈｏｓｔ",
            "exa%2Emple.org",
            "a..b",
            "-a.org",
        ])
        .prop_map(str::to_owned),
        "[a-zA-Z0-9.%:\\[\\]_-]{0,24}",
    ];
    let port = prop::sample::select(vec![
        "", "", ":0", ":22", ":80", ":29175", ":65535", ":65536", ":-1", ":x",
    ]);
    let path = prop_oneof![
        prop::sample::select(vec![
            "/filters/cats",
            "/filters/cats/",
            "/filters/Cats",
            "/filters/%63ats",
            "/filters/../filters/cats",
            "/filters/%2e%2e/cats",
            "/other/cats",
            "",
            "/",
        ])
        .prop_map(str::to_owned),
        "/filters/[a-z0-9%./\\\\-]{0,70}",
    ];
    let suffix = prop::sample::select(vec!["", "", "?q", "#key=abc", "\t", "\n", " "]);
    (scheme, userinfo, host, port, path, suffix)
        .prop_map(|(s, u, h, p, path, x)| format!("{s}{u}{h}{p}{path}{x}"))
}

/// What every URL [`filter_url`] accepts must be.
fn assert_accepted_form(text: &str, url: &str) -> Result<(), TestCaseError> {
    prop_assert!(url.len() <= MAX_URL_BYTES, "{text:?} -> {url}");
    prop_assert!(url.is_ascii(), "{text:?} -> {url}");
    prop_assert!(
        url.starts_with("http://") || url.starts_with("https://"),
        "{text:?} -> {url}"
    );
    prop_assert!(
        !url.contains(['@', '?', '#', '%', '\\', ' ']),
        "{text:?} -> {url}"
    );
    let again = filter_url(url);
    prop_assert_eq!(again.as_deref(), Ok(url), "not idempotent: {:?}", text);
    let parsed = reqwest::Url::parse(url).unwrap();
    prop_assert_eq!(parsed.as_str(), url);
    let name = parsed.path().strip_prefix("/filters/").unwrap();
    prop_assert!(is_filter_name(name), "{text:?} -> {url}");
    let host = parsed.host_str().unwrap();
    if let Some(ip) = ip_literal(host) {
        prop_assert_eq!(host_refusal(url).is_some(), !routable(ip), "{}", url);
    } else {
        prop_assert!(host_name(host), "{text:?} -> {url}");
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn the_filter_url_parser_never_panics_and_takes_only_its_one_form(text in url_like()) {
        if let Ok(url) = filter_url(&text) {
            assert_accepted_form(&text, &url)?;
        }
    }

    #[test]
    fn the_filter_url_parser_takes_any_text(text in "\\PC{0,600}", bytes in prop::collection::vec(any::<u8>(), 0..700)) {
        for text in [text, String::from_utf8_lossy(&bytes).into_owned()] {
            if let Ok(url) = filter_url(&text) {
                assert_accepted_form(&text, &url)?;
            }
        }
    }

    #[test]
    fn an_ipv6_address_reaching_an_ipv4_one_is_judged_by_it(bits in any::<u32>()) {
        let v4 = Ipv4Addr::from(bits);
        let o = v4.octets();
        let nat64 = Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, u16::from_be_bytes([o[0], o[1]]), u16::from_be_bytes([o[2], o[3]]));
        let sixto4 = Ipv6Addr::new(0x2002, u16::from_be_bytes([o[0], o[1]]), u16::from_be_bytes([o[2], o[3]]), 0, 0, 0, 0, 1);
        let judged = routable(IpAddr::V4(v4));
        prop_assert_eq!(routable(IpAddr::V6(v4.to_ipv6_mapped())), judged);
        prop_assert_eq!(routable(IpAddr::V6(nat64)), judged);
        prop_assert_eq!(routable(IpAddr::V6(sixto4)), judged);
        prop_assert!(!routable(IpAddr::V6(v4.to_ipv6_compatible())));
    }
}

/// A filter host on loopback serving filter `o1`, counting every request it gets.
struct Host {
    port: u16,
    key: String,
    requests: Arc<AtomicUsize>,
}

/// [`Host`]; with `redirect_to`, the manifest answers a redirect there instead.
async fn host(redirect_to: Option<String>) -> Host {
    let key = random_key();
    let served = Arc::new(release(&key, "o1", Tier::Label, 1, unix_now() + 3600, &[]));
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let router = Router::new().fallback(move |uri: Uri| {
        seen.fetch_add(1, Ordering::SeqCst);
        let (served, redirect_to) = (served.clone(), redirect_to.clone());
        async move {
            match (uri.path(), redirect_to) {
                ("/filters/o1/manifest", Some(to)) => {
                    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
                }
                ("/filters/o1/manifest", None) => served.manifest.clone().into_response(),
                ("/filters/o1/bloom", _) => served.bloom.clone().into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let url = serve(router).await;
    Host {
        port: url.rsplit(':').next().unwrap().parse().unwrap(),
        key: signing::encode_key(&key.verifying_key()),
        requests,
    }
}

/// A node that refuses private outside hosts, as by default, with `alice` and `vars`.
async fn guarded_node(vars: &[(&str, &str)]) -> Node {
    let mut all = vec![
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS", "false"),
    ];
    all.extend_from_slice(vars);
    let node = Node::start(&all).await;
    register_user(&node, "alice", &login_secret()).await;
    node
}

async fn subscribe(node: &Node, user: &str, url: &str, key: &str) -> (u16, String) {
    let body = json!({ "user": user, "url": url, "key": key });
    let response = node.post("/users/subscriptions", body).await;
    (response.status().as_u16(), response.text().await.unwrap())
}

/// The preview's status and answer; `Value::Null` for an answer that is no JSON.
async fn preview(node: &Node, user: &str, url: &str, key: &str) -> (u16, Value) {
    let mut path =
        reqwest::Url::parse(&format!("{}/users/subscriptions/preview", node.user)).unwrap();
    path.query_pairs_mut()
        .append_pair("url", url)
        .append_pair("key", key)
        .append_pair("user", user);
    let response = reqwest::get(path).await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// A hostile URL pointing at the filter host on loopback is refused by the subscription and the
/// preview, and the host never hears a request; a public name resolving to it is subscribed, so
/// the refusals are the guard's, not an unreachable host.
#[tokio::test]
async fn hostile_filter_urls_reach_no_address_of_the_node() {
    let host = host(None).await;
    let node = guarded_node(&[
        ("MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR", "1000"),
        ("MYRIAD_OUTSIDE_FETCHES_PER_HOUR", "1000"),
    ])
    .await;
    let p = host.port;
    // A look-alike name whose punycode the test resolver points at loopback.
    let look_alike = format!("http://lоcalhost-{p}.test:{p}/filters/o1");
    let look_alike_host = reqwest::Url::parse(&look_alike).unwrap();
    let ip = |text: &str| text.parse::<IpAddr>().unwrap();
    test_dns::set(look_alike_host.host_str().unwrap(), &[&[ip("127.0.0.1")]]);
    let loopback = format!("loopback-{p}.test");
    test_dns::set(&loopback, &[&[ip("127.0.0.1")]]);
    // One private address among public ones refuses the name: the connector may try any.
    let mixed = format!("mixed-{p}.test");
    test_dns::set(&mixed, &[&[ip(PUBLIC), ip("10.0.0.1"), ip("8.8.8.8")]]);
    let mapped = format!("mapped-{p}.test");
    test_dns::set(&mapped, &[&[ip("::ffff:127.0.0.1")]]);
    let long = format!("http://127.0.0.1:{p}/filters/{}", "a".repeat(600));

    // (url, status of the subscription); every one is refused before any request is sent.
    let cases: Vec<(String, u16)> = vec![
        (format!("http://127.0.0.1:{p}/filters/o1"), 403),
        (format!("http://0x7f.1:{p}/filters/o1"), 403),
        (format!("http://2130706433:{p}/filters/o1"), 403),
        (format!("http://127.1:{p}/filters/o1"), 403),
        (format!("http://0177.0.0.1:{p}/filters/o1"), 403),
        (format!("http://127.0.0.%31:{p}/filters/o1"), 403),
        (format!("http://１２７.０.０.１:{p}/filters/o1"), 403),
        (format!("http://0.0.0.0:{p}/filters/o1"), 403),
        (format!("http://[::1]:{p}/filters/o1"), 403),
        (format!("http://[::ffff:127.0.0.1]:{p}/filters/o1"), 403),
        (format!("http://[::127.0.0.1]:{p}/filters/o1"), 403),
        (format!("http://[64:ff9b::7f00:1]:{p}/filters/o1"), 403),
        (format!("http://[2002:7f00:1::]:{p}/filters/o1"), 403),
        (format!("http://[fe80::1%25eth0]:{p}/filters/o1"), 400),
        (format!("http://localhost:{p}/filters/o1"), 403),
        (format!("http://LOCALHOST:{p}/filters/o1"), 403),
        (format!("http://ｌｏｃａｌｈｏｓｔ:{p}/filters/o1"), 403),
        (format!("http://filters.localhost:{p}/filters/o1"), 403),
        (format!("http://localhost.:{p}/filters/o1"), 400),
        (format!("http://{loopback}:{p}/filters/o1"), 403),
        (format!("http://{loopback}.:{p}/filters/o1"), 400),
        (format!("http://{mixed}:{p}/filters/o1"), 403),
        (format!("http://{mapped}:{p}/filters/o1"), 403),
        (look_alike, 403),
        (format!("http://alice@127.0.0.1:{p}/filters/o1"), 400),
        (format!("http://example.org@127.0.0.1:{p}/filters/o1"), 400),
        (
            format!("http://127.0.0.1:{p}\\@example.org/filters/o1"),
            400,
        ),
        (format!("http://127.0.0.1:{p}/filters/o1?x=1"), 400),
        (format!("http://127.0.0.1:{p}/filters/%6f1"), 400),
        (format!("http://127.0.0.1:{p}/filters/o1%2F.."), 400),
        (format!("http://127.0.0.1:{p}/other/o1"), 400),
        (format!("gopher://127.0.0.1:{p}/filters/o1"), 400),
        ("http://127.0.0.1:22/filters/o1".to_owned(), 400),
        ("http://127.0.0.1:0/filters/o1".to_owned(), 400),
        (long, 400),
    ];
    for (url, want) in &cases {
        let (status, reason) = subscribe(&node, "alice", url, &host.key).await;
        assert_eq!(status, *want, "{url}: {reason}");
        if status == 403 {
            assert_eq!(reason, NOT_PUBLIC, "{url}");
        }
        let (status, shown) = preview(&node, "alice", url, &host.key).await;
        match want {
            400 => assert_eq!(status, 400, "preview {url}"),
            _ => {
                assert_eq!(status, 200, "preview {url}");
                assert_eq!(shown["subscribable"], false, "preview {url}");
                assert_eq!(shown["reason"], NOT_PUBLIC, "preview {url}");
                assert!(shown.get("filter").is_none(), "preview {url}");
            }
        }
    }
    assert_eq!(
        host.requests.load(Ordering::SeqCst),
        0,
        "a request reached the host"
    );

    let public = format!("public-{p}.test");
    test_dns::set(&public, &[&[ip(PUBLIC)]]);
    let url = format!("http://{public}:{p}/filters/o1");
    assert_eq!(subscribe(&node, "alice", &url, &host.key).await.0, 204);
    assert!(host.requests.load(Ordering::SeqCst) > 0);
}

/// A name that answers a public address to the first lookup and loopback to the next is
/// refused at connect time: the check and the connection use the same lookup.
#[tokio::test]
async fn a_name_rebinding_to_loopback_after_the_check_is_refused_at_connect_time() {
    let host = host(None).await;
    let node = guarded_node(&[]).await;
    let p = host.port;
    let name = format!("rebind-{p}.test");
    let (public, loopback): (IpAddr, IpAddr) =
        (PUBLIC.parse().unwrap(), "127.0.0.1".parse().unwrap());
    test_dns::set(&name, &[&[public], &[loopback]]);
    let url = format!("http://{name}:{p}/filters/o1");
    let (status, reason) = subscribe(&node, "alice", &url, &host.key).await;
    assert_eq!(status, 502, "{reason}");
    assert_eq!(
        reason,
        "the host gave no release of this filter signed by this key"
    );
    assert_eq!(host.requests.load(Ordering::SeqCst), 0);

    // Subscribed while public; once the name points at loopback the poll fetches nothing.
    let name = format!("flip-{p}.test");
    test_dns::set(&name, &[&[public]]);
    let url = format!("http://{name}:{p}/filters/o1");
    assert_eq!(subscribe(&node, "alice", &url, &host.key).await.0, 204);
    let before = host.requests.load(Ordering::SeqCst);
    assert!(before > 0);
    super::super::poll(
        &node.engine,
        &reqwest::Client::new(),
        true,
        &mut HashSet::new(),
    )
    .await;
    assert!(
        host.requests.load(Ordering::SeqCst) > before,
        "the poll fetches it"
    );
    let polled = host.requests.load(Ordering::SeqCst);
    test_dns::set(&name, &[&[loopback]]);
    super::super::poll(
        &node.engine,
        &reqwest::Client::new(),
        true,
        &mut HashSet::new(),
    )
    .await;
    assert_eq!(host.requests.load(Ordering::SeqCst), polled);
}

/// A public host's redirect towards the node's own address is not followed.
#[tokio::test]
async fn an_outside_hosts_redirect_is_not_followed() {
    let inside = host(None).await;
    let target = format!("http://127.0.0.1:{}/filters/o1/manifest", inside.port);
    let outside = host(Some(target)).await;
    let node = guarded_node(&[]).await;
    let name = format!("redirect-{}.test", outside.port);
    test_dns::set(&name, &[&[PUBLIC.parse().unwrap()]]);
    let url = format!("http://{name}:{}/filters/o1", outside.port);
    let (status, _) = subscribe(&node, "alice", &url, &outside.key).await;
    assert_eq!(status, 502);
    assert_eq!(outside.requests.load(Ordering::SeqCst), 1);
    assert_eq!(inside.requests.load(Ordering::SeqCst), 0);
}

/// Previews and subscriptions that fetch an outside host are counted per user and per node;
/// a refusal from the URL alone costs nothing.
#[tokio::test]
async fn outside_fetches_are_capped_per_user_and_per_node() {
    let host = host(None).await;
    let node = guarded_node(&[
        ("MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR", "2"),
        ("MYRIAD_OUTSIDE_FETCHES_PER_HOUR", "3"),
    ])
    .await;
    register_user(&node, "bob", &login_secret()).await;
    let p = host.port;
    let name = format!("budget-{p}.test");
    test_dns::set(&name, &[&[PUBLIC.parse().unwrap()]]);
    let url = format!("http://{name}:{p}/filters/o1");
    let refused_by_url = format!("http://127.0.0.1:{p}/filters/o1");
    for _ in 0..3 {
        let (_, shown) = preview(&node, "alice", &refused_by_url, &host.key).await;
        assert_eq!(shown["reason"], NOT_PUBLIC);
    }
    for _ in 0..2 {
        let (_, shown) = preview(&node, "alice", &url, &host.key).await;
        assert_eq!(shown["subscribable"], true, "{shown}");
    }
    let (status, reason) = subscribe(&node, "alice", &url, &host.key).await;
    assert_eq!(status, 429);
    assert!(reason.contains("as a user may in an hour"), "{reason}");
    let (_, shown) = preview(&node, "bob", &url, &host.key).await;
    assert_eq!(shown["subscribable"], true, "{shown}");
    let (_, shown) = preview(&node, "bob", &url, &host.key).await;
    assert_eq!(shown["subscribable"], false);
    let reason = shown["reason"].as_str().unwrap();
    assert!(reason.contains("this node fetched as many"), "{reason}");
    let fetched = host.requests.load(Ordering::SeqCst);
    assert_eq!(fetched, 3, "one index request per counted preview");
}
