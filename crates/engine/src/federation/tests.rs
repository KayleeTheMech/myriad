use std::sync::atomic::Ordering;

use common::{FederationAnswer, signing};

use super::*;
use crate::testutil::*;

#[tokio::test]
async fn signed_request_gets_signed_answer_from_public_index_only() {
    let index = IndexStub::start((1..=105).map(result).collect()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let requester = random_key();
    let nonce = signing::nonce();
    let response = post_federation(
        &node,
        request_body("rust", peers::unix_now(), &nonce),
        Some(&requester),
    )
    .await;
    assert_eq!(response.status(), 200);
    let headers = response.headers().clone();
    let body = response.bytes().await.unwrap();
    assert_eq!(
        keys::signed_by(&headers, &body),
        Some(node.engine.key.verifying_key())
    );
    let answer: FederationAnswer = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer.nonce, nonce);
    assert_eq!(answer.results.len(), MAX_RESULTS);
    assert_eq!(answer.results[0].url, result(1).url);
    assert_eq!(answer.results[0].rank, 1);
    assert_eq!(answer.results[MAX_RESULTS - 1].rank, 100);
    assert!(answer.results.iter().all(|r| !r.url.contains("private")));
    assert_eq!(
        index.other.load(Ordering::SeqCst),
        0,
        "no private route used"
    );
    assert!(!answer.or_fallback);
}

#[tokio::test]
async fn the_answer_carries_the_index_or_fallback_flag() {
    let index = IndexStub::start(vec![result(1)]).await;
    index.or_fallback.store(true, Ordering::SeqCst);
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let response = post_federation(&node, fresh("a b"), Some(&random_key())).await;
    let answer: FederationAnswer = response.json().await.unwrap();
    assert!(answer.or_fallback);
}

#[tokio::test]
async fn a_peers_query_over_the_byte_limit_is_400_not_a_failed_index_request() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let key = random_key();
    let longest = "a".repeat(MAX_QUERY_BYTES);
    let response = post_federation(&node, fresh(&longest), Some(&key)).await;
    assert_eq!(response.status(), 200);
    let response = post_federation(&node, fresh(&format!("{longest}a")), Some(&key)).await;
    assert_eq!(response.status(), 400);
    assert_eq!(
        response.text().await.unwrap(),
        "",
        "status only on this port"
    );
    // 100 KiB made the index URL too long for the client, and the peer got 502; such a body
    // is now over the listener's body limit.
    let response = post_federation(&node, fresh(&"a ".repeat(50 * 1024)), Some(&key)).await;
    assert_eq!(response.status(), 413);
    assert_eq!(index.searches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unsigned_or_badly_signed_requests_get_401() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    assert_eq!(post_federation(&node, fresh("a"), None).await.status(), 401);

    let key = random_key();
    let body = fresh("a");
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/search", node.federation))
        .body(fresh("b"));
    for (name, value) in keys::sign(&key, &body) {
        request = request.header(name, value);
    }
    assert_eq!(request.send().await.unwrap().status(), 401, "changed body");
    assert_eq!(index.searches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stale_sent_at_and_repeated_nonce_are_refused() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let key = random_key();
    let now = peers::unix_now();
    // Beyond ±61, so a server clock a few seconds later than `now` still refuses both.
    for sent_at in [now - 65, now + 65] {
        let response = post_federation(
            &node,
            request_body("a", sent_at, &signing::nonce()),
            Some(&key),
        );
        assert_eq!(response.await.status(), 401, "sent_at {sent_at} vs {now}");
    }
    let within = request_body("a", now - 55, &signing::nonce());
    assert_eq!(
        post_federation(&node, within, Some(&key)).await.status(),
        200
    );

    let nonce = signing::nonce();
    let first = request_body("a", now, &nonce);
    assert_eq!(
        post_federation(&node, first, Some(&key)).await.status(),
        200
    );
    let replay = request_body("b", now, &nonce);
    assert_eq!(
        post_federation(&node, replay, Some(&random_key()))
            .await
            .status(),
        401
    );
    assert_eq!(index.searches.load(Ordering::SeqCst), 2);
}

#[test]
fn a_nonce_is_held_while_its_request_is_fresh_and_dropped_within_two_windows() {
    let fresh_for = Duration::from_secs(2 * MAX_CLOCK_SKEW_SECS + 1);
    let start = Instant::now();
    let mut nonces = Nonces {
        rotated_at: start,
        ..Nonces::default()
    };
    let step = Duration::from_millis(500);
    let mut seen: Vec<(Instant, String)> = Vec::new();
    for i in 0..1200 {
        let now = start + step * i;
        for (at, nonce) in seen.iter().filter(|(at, _)| now - *at <= fresh_for) {
            assert_eq!(
                nonces.check(nonce, now),
                NonceCheck::Replayed,
                "{:?} after first use",
                now - *at
            );
        }
        assert_eq!(nonces.check(&i.to_string(), now), NonceCheck::First);
        seen.push((now, i.to_string()));
    }
    let held = nonces.current.len() + nonces.previous.len();
    assert!(held <= 2 * 245, "{held} held");
    let now = start + step * 1200;
    assert_eq!(nonces.check("0", now), NonceCheck::First);
}

#[tokio::test]
async fn a_full_nonce_store_answers_503_and_still_refuses_replays() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let key = random_key();
    let first = fresh("a");
    let response = post_federation(&node, first.clone(), Some(&key)).await;
    assert_eq!(response.status(), 200);
    {
        let mut nonces = node.engine.nonces.lock().unwrap();
        for i in nonces.current.len()..MAX_NONCES {
            nonces.current.insert(i.to_string());
        }
    }
    let response = post_federation(&node, fresh("a"), Some(&key)).await;
    assert_eq!(response.status(), 503);
    let response = post_federation(&node, first, Some(&key)).await;
    assert_eq!(response.status(), 401, "replay");
    assert_eq!(index.searches.load(Ordering::SeqCst), 1);
}

fn held_nonces(node: &Node) -> usize {
    let nonces = node.engine.nonces.lock().unwrap();
    nonces.current.len() + nonces.previous.len()
}

#[tokio::test]
async fn refused_requests_do_not_fill_the_nonce_store() {
    let index = IndexStub::start(vec![result(1)]).await;
    let limited = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_RATE_PER_KEY", "1000,1000"),
        ("MYRIAD_RATE_PER_IP", "1000,1000"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1,1"),
    ])
    .await;
    let response = post_federation(&limited, fresh("a"), Some(&random_key())).await;
    assert_eq!(response.status(), 200);
    for _ in 0..5 {
        let response = post_federation(&limited, fresh("a"), Some(&random_key())).await;
        assert_eq!(response.status(), 429);
    }
    assert_eq!(held_nonces(&limited), 1);

    let peers_only = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_ANSWER_FROM", "peers"),
    ])
    .await;
    for _ in 0..5 {
        let response = post_federation(&peers_only, fresh("a"), Some(&random_key())).await;
        assert_eq!(response.status(), 403);
    }
    assert_eq!(held_nonces(&peers_only), 0);
}

fn bound_to(query: &str, to: Option<&str>) -> Vec<u8> {
    serde_json::to_vec(&FederationRequest {
        query: query.into(),
        sent_at: peers::unix_now(),
        nonce: signing::nonce(),
        to: to.map(str::to_owned),
        filters: None,
    })
    .unwrap()
}

#[tokio::test]
async fn a_request_bound_to_another_key_is_421_before_limits_nonces_or_the_index() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_RATE_PER_KEY", "1,1"),
        ("MYRIAD_RATE_PER_IP", "1000,1000"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1000,1000"),
    ])
    .await;
    let key = random_key();
    let other = signing::encode_key(&random_key().verifying_key());
    for to in [other.as_str(), "not a key", ""] {
        for _ in 0..2 {
            let response = post_federation(&node, bound_to("a", Some(to)), Some(&key)).await;
            assert_eq!(response.status(), 421, "to {to:?}");
        }
    }
    assert_eq!(index.searches.load(Ordering::SeqCst), 0);
    assert_eq!(held_nonces(&node), 0);
    // The signer's budget of one is untouched.
    let own = Some(node.engine.public_key.as_str());
    let response = post_federation(&node, bound_to("a", own), Some(&key)).await;
    assert_eq!(response.status(), 200);
    // Older senders leave `to` out; their requests are still answered.
    let response = post_federation(&node, bound_to("a", None), Some(&random_key())).await;
    assert_eq!(response.status(), 200);
    assert_eq!(index.searches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_body_limit_admits_the_longest_valid_request_and_answers_413_above_it() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let key = random_key();
    // Every byte of the longest query escaped to six in JSON.
    let escaped = fresh(&"\u{1}".repeat(MAX_QUERY_BYTES));
    assert!(escaped.len() > 6 * MAX_QUERY_BYTES && escaped.len() <= MAX_BODY_BYTES);
    let response = post_federation(&node, escaped, Some(&key)).await;
    assert_eq!(response.status(), 200);

    let over = fresh(&"a".repeat(MAX_BODY_BYTES));
    let response = post_federation(&node, over, Some(&key)).await;
    assert_eq!(response.status(), 413);
    assert_eq!(index.searches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn answer_from_peers_refuses_unknown_keys_with_403() {
    let index = IndexStub::start(vec![result(1)]).await;
    let pinned = random_key();
    let saved = random_key();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("peers.json"),
        format!(
            r#"{{"http://127.0.0.1:9/": {{"key": "{}"}}}}"#,
            signing::encode_key(&saved.verifying_key())
        ),
    )
    .unwrap();
    let peers = format!(
        "http://127.0.0.1:1 high {}",
        signing::encode_key(&pinned.verifying_key())
    );
    let node = Node::start_in(
        dir.path(),
        &[
            ("MYRIAD_INDEX_URL", &index.url),
            ("MYRIAD_ANSWER_FROM", "peers"),
            ("MYRIAD_PEERS", &peers),
        ],
    )
    .await;
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        403
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&pinned))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&saved))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn per_key_limit_answers_429_on_its_own() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_RATE_PER_KEY", "1,2"),
        ("MYRIAD_RATE_PER_IP", "1000,1000"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1000,1000"),
    ])
    .await;
    let key = random_key();
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&key))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&key))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&key))
            .await
            .status(),
        429
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn replayed_requests_do_not_use_up_the_signers_budget() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_RATE_PER_KEY", "1,2"),
        ("MYRIAD_RATE_PER_IP", "1000,1000"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1000,1000"),
    ])
    .await;
    let key = random_key();
    let stale = request_body("a", peers::unix_now() - 61, &signing::nonce());
    let replayed = fresh("a");
    assert_eq!(
        post_federation(&node, replayed.clone(), Some(&key))
            .await
            .status(),
        200
    );
    for _ in 0..3 {
        assert_eq!(
            post_federation(&node, stale.clone(), Some(&key))
                .await
                .status(),
            401
        );
        assert_eq!(
            post_federation(&node, replayed.clone(), Some(&key))
                .await
                .status(),
            401
        );
    }
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&key))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn per_ip_limit_answers_429_on_its_own() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_RATE_PER_KEY", "1000,1000"),
        ("MYRIAD_RATE_PER_IP", "1,2"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1000,1000"),
    ])
    .await;
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        429
    );
    assert_eq!(
        post_federation(&node, fresh("a"), None).await.status(),
        429,
        "before 401"
    );
}

/// `POST /federation/search` of a fresh request with `X-Forwarded-For: forwarded_for`.
async fn post_forwarded(node: &Node, forwarded_for: &str) -> u16 {
    let body = fresh("a");
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/search", node.federation))
        .header("x-forwarded-for", forwarded_for)
        .body(body.clone());
    for (name, value) in keys::sign(&random_key(), &body) {
        request = request.header(name, value);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn the_per_ip_limit_reads_x_forwarded_for_only_from_a_trusted_proxy() {
    let index = IndexStub::start(vec![result(1)]).await;
    let limits = [
        ("MYRIAD_INDEX_URL", index.url.as_str()),
        ("MYRIAD_RATE_PER_KEY", "1000,1000"),
        ("MYRIAD_RATE_PER_IP", "1,1"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1000,1000"),
    ];
    // Not trusted: the claimed addresses are ignored, all share 127.0.0.1's budget.
    let direct = Node::start(&limits).await;
    assert_eq!(post_forwarded(&direct, "198.51.100.1").await, 200);
    assert_eq!(post_forwarded(&direct, "198.51.100.2").await, 429);

    // Behind a trusted proxy each client has its own budget, IPv6 by /64.
    let mut vars = limits.to_vec();
    vars.push(("MYRIAD_TRUSTED_PROXIES", "127.0.0.1"));
    let proxied = Node::start(&vars).await;
    for (client, expected) in [
        ("198.51.100.1", 200),
        ("198.51.100.2", 200),
        ("198.51.100.1", 429),
        ("2001:db8:1:2::1", 200),
        ("2001:db8:1:2::9", 429),
        // A client's own claim left of the proxy's entry changes nothing.
        ("203.0.113.5, 198.51.100.2", 429),
    ] {
        assert_eq!(post_forwarded(&proxied, client).await, expected, "{client}");
    }
}

#[tokio::test]
async fn the_listener_answers_503_over_the_address_cap_unless_from_a_trusted_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    for trusted in [None, Some("::ffff:127.0.0.1")] {
        let mut vars = vec![("MYRIAD_INDEX_URL", "http://127.0.0.1:1")];
        vars.extend(trusted.map(|proxy| ("MYRIAD_TRUSTED_PROXIES", proxy)));
        let node = Node::start(&vars).await;
        let addr = node.federation.trim_start_matches("http://").to_owned();
        // Each holds a slot with an unfinished head, well within the head deadline.
        let mut held = Vec::new();
        for _ in 0..CONNECTIONS_PER_ADDRESS {
            let mut stream = TcpStream::connect(&addr).await.unwrap();
            stream.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
            held.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut extra = TcpStream::connect(&addr).await.unwrap();
        let _ = extra
            .write_all(b"GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n")
            .await;
        let mut answer = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(5), extra.read_to_end(&mut answer));
        assert!(
            read.await.is_ok(),
            "{trusted:?}: neither answered nor closed"
        );
        let answer = String::from_utf8_lossy(&answer);
        if trusted.is_some() {
            assert!(answer.starts_with("HTTP/1.1 404"), "{answer:?}");
        } else {
            assert!(answer.starts_with("HTTP/1.1 503"), "{answer:?}");
        }
    }
}

#[tokio::test]
async fn unknown_keys_limit_answers_429_on_its_own() {
    let index = IndexStub::start(vec![result(1)]).await;
    let pinned = random_key();
    let peers = format!(
        "http://127.0.0.1:1 low {}",
        signing::encode_key(&pinned.verifying_key())
    );
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_RATE_PER_KEY", "1000,1000"),
        ("MYRIAD_RATE_PER_IP", "1000,1000"),
        ("MYRIAD_RATE_UNKNOWN_KEYS", "1,2"),
    ])
    .await;
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        200
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&random_key()))
            .await
            .status(),
        429
    );
    assert_eq!(
        post_federation(&node, fresh("a"), Some(&pinned))
            .await
            .status(),
        200,
        "peers are not counted"
    );
}

#[tokio::test]
async fn a_request_on_another_protocol_major_or_none_is_426_and_every_answer_names_ours() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let key = random_key();
    let post = |route: &'static str, protocol: Option<&'static str>| {
        let body = fresh("a");
        let mut request = reqwest::Client::new()
            .post(format!("{}/federation/{route}", node.federation))
            .body(body.clone());
        for (name, value) in keys::sign(&key, &body) {
            if name != signing::PROTOCOL_HEADER {
                request = request.header(name, value);
            }
        }
        if let Some(protocol) = protocol {
            request = request.header(signing::PROTOCOL_HEADER, protocol);
        }
        async move { request.send().await.unwrap() }
    };
    for protocol in [None, Some("2"), Some("0"), Some("01"), Some("")] {
        let response = post("search", protocol).await;
        assert_eq!(response.status(), 426, "{protocol:?}");
        assert_eq!(response.headers()[signing::PROTOCOL_HEADER], "1");
        assert_eq!(
            response.text().await.unwrap(),
            "",
            "status only on this port"
        );
    }
    // Not asked of the index, and no nonce used up by the refused requests.
    assert_eq!(index.searches.load(Ordering::SeqCst), 0);
    let response = post("search", Some("1")).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[signing::PROTOCOL_HEADER], "1");
    // Refusals and unknown routes carry it too, as does the listener's own 413.
    let unsigned = post_federation(&node, fresh("a"), None).await;
    assert_eq!(unsigned.status(), 401);
    assert_eq!(unsigned.headers()[signing::PROTOCOL_HEADER], "1");
    let big = post_federation(&node, fresh(&"a ".repeat(50 * 1024)), Some(&key)).await;
    assert_eq!(big.status(), 413);
    assert_eq!(big.headers()[signing::PROTOCOL_HEADER], "1");
    // The member routes answer 404 first on a node that is not the root.
    for route in ["info", "known", "certificates", "crawl-offer"] {
        let response = post(route, Some("2")).await;
        assert_eq!(response.status(), 426, "{route}");
    }
}

/// `POST /federation/info` to `node` with `body`, signed by `key` if given.
async fn post_info(
    node: &Node,
    body: &[u8],
    key: Option<&ed25519_dalek::SigningKey>,
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/info", node.federation))
        .header("content-type", "application/json")
        .header(signing::PROTOCOL_HEADER, signing::PROTOCOL)
        .body(body.to_vec());
    if let Some(key) = key {
        for (name, value) in keys::sign(key, body) {
            request = request.header(name, value);
        }
    }
    request.send().await.unwrap()
}

fn stamp(sent_at: u64, to: Option<String>) -> Vec<u8> {
    let nonce = signing::nonce();
    serde_json::to_vec(&Stamp { sent_at, nonce, to }).unwrap()
}

#[tokio::test]
async fn info_is_admitted_and_signed_like_a_search() {
    let node = Node::start(&[("MYRIAD_INDEX_URL", "http://127.0.0.1:1")]).await;
    let requester = random_key();
    let now = peers::unix_now();
    let to = Some(node.engine.public_key.clone());

    let body = stamp(now, to.clone());
    let response = post_info(&node, &body, Some(&requester)).await;
    assert_eq!(response.status(), 200);
    let headers = response.headers().clone();
    let answer = response.bytes().await.unwrap();
    assert_eq!(
        keys::signed_by(&headers, &answer),
        Some(node.engine.key.verifying_key())
    );
    let info: NodeInfo = serde_json::from_slice(&answer).unwrap();
    assert_eq!(info.key, node.engine.public_key);
    let sent: Stamp = serde_json::from_slice(&body).unwrap();
    assert_eq!(info.nonce, sent.nonce);
    assert_eq!(info.pages, None, "the index does not answer");
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.protocol, signing::PROTOCOL);
    assert!(info.hosts.is_empty() && info.subscribes.is_empty());

    assert_eq!(
        post_info(&node, &body, Some(&requester)).await.status(),
        401,
        "replay"
    );
    let unsigned = stamp(now, to.clone());
    assert_eq!(post_info(&node, &unsigned, None).await.status(), 401);
    let stale = stamp(now - 65, to);
    assert_eq!(
        post_info(&node, &stale, Some(&requester)).await.status(),
        401
    );
    let other = Some(signing::encode_key(&random_key().verifying_key()));
    let misdirected = stamp(now, other);
    let status = post_info(&node, &misdirected, Some(&requester))
        .await
        .status();
    assert_eq!(status, 421);
    assert_eq!(
        post_info(&node, b"{}", Some(&requester)).await.status(),
        400
    );
}
