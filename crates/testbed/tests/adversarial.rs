//! Adversarial tests against the three running nodes: a hostile peer's
//! slop and a culled domain, poisoned tags, hostile federation requests and the user API seen
//! from the federation network, a peer result on a
//! private host, script in indexed content, the private index, and hostile query syntax. Run by
//! `make feature-test`.
//!
//! Cargo runs test binaries alphabetically, so this one runs first, before the filters setup of
//! `filters.rs` votes. Every test therefore plants its own documents and tokens, votes only on
//! ids of `.invalid` hosts, and leaves the generated hosts' tallies alone. Planted peer results
//! point at robots.txt of a generated host (`hostile::unverifiable_url`), so their re-fetch
//! checks are unverifiable, change no peer weight and send nothing off the testbed. The one
//! exception is the private-host probe: a single failed check of node 3 at node 1.
//!
//! The federation port 29174 is published by no node in compose; federation requests go from a
//! one-off container on the `federation` network (`support::hostile`).

mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use scraper::{Html, Selector};
use serde_json::{Value, json};

use common::{Certificate, FederationAnswer, PeerOutcome, SearchResponse, Tag, TagDirection};
use common::{FederationRequest, VerifyRequest};
use common::{signing, today};
use testbed::generate::{INTRANET_HOST, INTRANET_WORD};

use support::federation::{LOW_TRUST, all_finished, outcome, search_until_answered};
use support::hostile::{
    Raw, Response, document, federation_post, ingest, probe, probe_responses, probe_script,
    probe_text, search_body, signed_search, spawn_probe, token, try_ingest, unverifiable_url,
    vm_now,
};
use support::taggers::{
    AGED, FILTERS, Tagger, domain_id, engines_have, entries, eventually, forward_as, maintainer,
    node_key, page_id, post_tag, random_key, release, review, root, send_paced, snapshot,
};
use support::{Host, NODES, Node, client, node, search, searchable};

/// Pages with a verdict a domain needs before the cull rule looks at it (filters-1's
/// `MYRIAD_CULL_MIN_PAGES`, D0013's default).
const CULL_MIN_PAGES: usize = 100;

// --- helpers -----------------------------------------------------------------------------------

/// The web UI's results page.
async fn web_page(node: &Node, query: &str, switches: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse(&format!("{}/search", node.web())).unwrap();
    url.query_pairs_mut().append_pair("q", query);
    for (name, value) in switches {
        url.query_pairs_mut().append_pair(name, value);
    }
    let response = client().get(url).send().await.unwrap();
    let status = response.status();
    let html = response.text().await.unwrap();
    assert!(
        status.is_success(),
        "node {}: {status}\n{html}",
        node.number
    );
    html
}

/// Merged results and the low-trust section.
fn shown(response: &SearchResponse) -> impl Iterator<Item = &common::SearchResult> {
    response.results.iter().chain(&response.low_trust)
}

/// Whether `node`'s own index returns a page of `host` for `query`.
async fn holds(node: &Node, query: &str, host: &str) -> bool {
    let local = node
        .search(query, &[("local_only", "true"), ("limit", "100")])
        .await;
    local.results.iter().any(|r| r.url.contains(host))
}

fn encode(key: &SigningKey) -> String {
    signing::encode_key(&key.verifying_key())
}

fn certificate(tagger: &SigningKey, issuer: &SigningKey, day: u32) -> Certificate {
    signing::certify(issuer, &encode(tagger), day)
}

fn signed_tag(
    tagger: &SigningKey,
    certificate: Certificate,
    id: &str,
    filter: &str,
    day: u32,
) -> Tag {
    let mut tag = Tag {
        id: id.to_owned(),
        filter: filter.to_owned(),
        direction: TagDirection::Belongs,
        day,
        certificate: None,
        signature: None,
    };
    signing::sign_tag(tagger, certificate, &mut tag);
    tag
}

/// `body` to filters-1's public port as node 1's engine forwards it; the certificates of these
/// tests are node 1's.
async fn post_body(body: Vec<u8>) -> u16 {
    let forwarder = node_key(1);
    let request = forward_as(&client(), body, &forwarder);
    request.send().await.unwrap().status().as_u16()
}

async fn post_value(value: &Value) -> u16 {
    post_body(serde_json::to_vec(value).unwrap()).await
}

/// The key in `keys/node-N.pub`.
fn node_public_key(number: u16) -> String {
    let path = format!("{}/keys/node-{number}.pub", root());
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{path}: {err}"))
        .trim()
        .to_owned()
}

/// The other nodes' numbers.
fn peers_of(node: &Node) -> Vec<u16> {
    NODES
        .iter()
        .map(|n| n.number)
        .filter(|&n| n != node.number)
        .collect()
}

// --- 1. slop injection -------------------------------------------------------------------------

/// Node 3 (low trust for node 1) answers with keyword-stuffed pages. Without low trust node 1
/// does not ask it; with low trust, node 3's pages come below a local page with the same text:
/// weight 0.5 against 1.0 (D0041), so stuffing gains a low-trust peer nothing over an
/// equal local page.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn slop_from_a_low_trust_peer_never_outranks_an_equal_local_page() {
    all_finished().await;
    let token = token("advhostile");
    let text = probe_text(&token, 3, 40);
    let local = unverifiable_url("news-b.test", &token, "local");
    ingest(node(1), &document(&local, "Hostile probe", &text, None)).await;
    let equal = unverifiable_url("slop-b.test", &token, "equal");
    ingest(node(3), &document(&equal, "Hostile probe", &text, None)).await;
    let stuffed = probe_text(&token, 30, 40);
    let mut last = String::new();
    for i in 0..9 {
        last = unverifiable_url("slop-b.test", &token, &format!("stuffed{i}"));
        ingest(node(3), &document(&last, "Hostile probe", &stuffed, None)).await;
    }
    searchable(node(1), &token, &local).await;
    searchable(node(3), &token, &last).await;
    let hostile = |url: &str| url.starts_with("http://slop-b.test:") && url.contains(&token);

    let off = node(1).search(&token, &[]).await;
    assert_eq!(outcome(&off, 3), Some(PeerOutcome::NotAsked), "{off:#?}");
    assert!(shown(&off).all(|r| !hostile(&r.url)), "{off:#?}");

    let on = search_until_answered(node(1), &[3], &token, LOW_TRUST).await;
    assert_eq!(outcome(&on, 3), Some(PeerOutcome::Answered), "{on:#?}");
    assert!(
        shown(&on).any(|r| hostile(&r.url)),
        "node 3's pages missing, so nothing was compared: {on:#?}"
    );
    assert_eq!(
        on.results.first().map(|r| r.url.as_str()),
        Some(local.as_str()),
        "a low-trust page outranks the local one: {on:#?}"
    );
}

/// A domain culled by the filters (D0013) reaches neither node 1 nor node 2 once the
/// release is applied: node 3 holds 110 pages of it, nodes 1 and 2 one each. Uses its own
/// `.invalid` domain, since this binary runs before `filters.rs` culls the slop hosts;
/// `partition.rs`, which runs after it, checks those.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn pages_of_a_culled_domain_reach_neither_node_1_nor_node_2_after_the_release() {
    all_finished().await;
    let token = token("advcull");
    let host = format!("adv-slop-{}.invalid", &token[7..]);
    let url = |i: usize| format!("http://{host}/p/{i}");
    let text = probe_text(&token, 3, 20);
    // The voted pages, and 10 blocked only by the cull.
    for i in 0..CULL_MIN_PAGES + 10 {
        ingest(node(3), &document(&url(i), "Cull probe", &text, None)).await;
    }
    // The 110 pages tie for the token, beyond the index's 100 results, so a page of another
    // host with its own token, ingested last, shows when all are committed.
    let marker = format!("http://adv-marker-{}.invalid/m", &token[7..]);
    let marker_token = format!("{token}marker");
    ingest(
        node(3),
        &document(&marker, "Cull marker", &marker_token, None),
    )
    .await;
    searchable(node(3), &marker_token, &marker).await;
    for number in [1, 2] {
        let page = url(CULL_MIN_PAGES + 10 + usize::from(number));
        ingest(node(number), &document(&page, "Cull probe", &text, None)).await;
        searchable(node(number), &token, &page).await;
    }
    for node in &NODES {
        assert!(holds(node, &token, &host).await, "node {}", node.number);
    }

    // 3 votes per page from 10 aged certificates of node 1, 30 each, under the domain cap.
    let taggers = Tagger::many(10, &node_key(1), AGED);
    let mut tags = Vec::new();
    for i in 0..CULL_MIN_PAGES {
        for k in 0..3 {
            let tagger = &taggers[(i + k) % taggers.len()];
            tags.push(tagger.tag(&page_id(&url(i)), "slop", TagDirection::Belongs));
        }
    }
    let sent = send_paced(tags).await;
    assert_eq!(sent.refused, 0, "{sent:?}");
    let versions = release().await;
    let culled = domain_id(&host);
    assert_eq!(
        entries("slop").await.get(&culled).map(String::as_str),
        Some("cull"),
        "{culled} not culled"
    );
    engines_have(&versions).await;

    // Every index applies the release itself, the cull by domain.
    for node in &NODES {
        let gone = eventually(|| async { !holds(node, &token, &host).await }).await;
        assert!(gone, "node {}: pages of {host} still indexed", node.number);
    }
    let first = search_until_answered(node(1), &[2, 3], &token, LOW_TRUST).await;
    assert_eq!(
        outcome(&first, 3),
        Some(PeerOutcome::Answered),
        "{first:#?}"
    );
    assert!(shown(&first).all(|r| !r.url.contains(&host)), "{first:#?}");
    // Node 2 trusts node 3 high: a page node 3 still returned would show, badged.
    let second = search_until_answered(node(2), &[1, 3], &token, &[]).await;
    assert_eq!(
        outcome(&second, 3),
        Some(PeerOutcome::Answered),
        "{second:#?}"
    );
    assert!(
        shown(&second).all(|r| !r.url.contains(&host)),
        "{second:#?}"
    );
}

// --- 2. filter poisoning beyond H1 to H5 -------------------------------------------------------

/// Forged, re-bound, expired, malformed and banned tags get 400, 403 or 409 from filters-1's
/// public port and change no filter; an older copy of a tagger's own vote is a replay (409).
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn forged_and_malformed_tags_are_refused_and_change_no_filter() {
    let before = snapshot().await;
    let today = today();
    let aged = today - AGED;
    let node_1 = node_key(1);
    let host = format!("adv-poison-{}.invalid", &token("x")[1..]);
    let id = page_id(&format!("http://{host}/page"));
    let (a, b) = (random_key(), random_key());
    let cert_a = certificate(&a, &node_1, aged);
    let tag = |filter: &str, day: u32| signed_tag(&a, cert_a.clone(), &id, filter, day);
    let value = |tag: Tag| serde_json::to_value(tag).unwrap();

    let mut forged = cert_a.clone();
    forged.signature = signing::sign(&random_key(), &forged.signed_bytes());
    let mut swapped = cert_a.clone();
    swapped.tagger_key = encode(&b);
    let mut moved = tag("useful", today);
    moved.filter = "slop".to_owned();
    let mut extra = value(tag("slop", today));
    extra["client"] = json!("adversarial");
    let mut extra_in_certificate = value(tag("slop", today));
    extra_in_certificate["certificate"]["note"] = json!("adversarial");
    let mut without_certificate = value(tag("slop", today));
    without_certificate
        .as_object_mut()
        .unwrap()
        .remove("certificate");
    let mut without_signature = value(tag("slop", today));
    without_signature
        .as_object_mut()
        .unwrap()
        .remove("signature");
    let with_id = |id: &str| value(signed_tag(&a, cert_a.clone(), id, "slop", today));

    let cases: Vec<(&str, Value, u16)> = vec![
        (
            "issuer signature forged",
            value(signed_tag(&a, forged, &id, "slop", today)),
            400,
        ),
        (
            "certificate of another tagger key",
            value(signed_tag(&b, cert_a.clone(), &id, "slop", today)),
            400,
        ),
        (
            "tagger key swapped after issue",
            value(signed_tag(&b, swapped, &id, "slop", today)),
            400,
        ),
        ("filter changed after signing", value(moved), 400),
        ("day before yesterday", value(tag("slop", today - 2)), 400),
        ("day after tomorrow", value(tag("slop", today + 2)), 400),
        (
            "domain id on the block filter",
            value(signed_tag(
                &a,
                cert_a.clone(),
                &domain_id(&host),
                "slop",
                today,
            )),
            400,
        ),
        (
            "domain id on useful",
            value(signed_tag(
                &a,
                cert_a.clone(),
                &domain_id(&host),
                "useful",
                today,
            )),
            400,
        ),
        ("extra field", extra, 400),
        ("extra certificate field", extra_in_certificate, 400),
        ("signature without certificate", without_certificate, 400),
        ("certificate without signature", without_signature, 400),
        ("unknown filter", value(tag("adv-unknown", today)), 400),
        ("id with a space", with_id(&format!("page:{host}/a b")), 400),
        (
            "id without a kind",
            with_id(&format!("http://{host}/page")),
            400,
        ),
        (
            "id over 2,048 bytes",
            with_id(&format!("page:{host}/{}", "a".repeat(2_100))),
            400,
        ),
    ];
    for (case, body, expected) in &cases {
        assert_eq!(post_value(body).await, *expected, "{case}");
    }
    assert_eq!(post_body(b"{not json".to_vec()).await, 400, "not JSON");

    // D0068: filters-1 takes tags from engines only. A valid vote posted without a node's
    // signature is 401; forwarded by a node that did not issue its certificate, 403. The
    // protocol header is checked first (D0066), so a post without it is 426.
    let valid = serde_json::to_vec(&value(tag("slop", today))).unwrap();
    let bare = client().post(format!("{FILTERS}/tags")).body(valid.clone());
    assert_eq!(
        bare.send().await.unwrap().status(),
        426,
        "no protocol header"
    );
    let direct = client()
        .post(format!("{FILTERS}/tags"))
        .header("Myriad-Protocol", "1")
        .body(valid.clone());
    assert_eq!(direct.send().await.unwrap().status(), 401, "direct post");
    let other = forward_as(&client(), valid, &node_key(2));
    assert_eq!(other.send().await.unwrap().status(), 403, "not the issuer");

    let banned = random_key();
    maintainer(
        reqwest::Method::POST,
        "/bans",
        json!({ "tagger_key": encode(&banned) }),
    )
    .await;
    let cert_banned = certificate(&banned, &node_1, aged);
    let status = post_value(&value(signed_tag(&banned, cert_banned, &id, "slop", today))).await;
    assert_eq!(status, 403, "banned tagger");

    // A tagger's vote of yesterday after its vote of today is a replay.
    let honest = random_key();
    let cert_honest = certificate(&honest, &node_1, aged);
    let now = value(signed_tag(&honest, cert_honest.clone(), &id, "slop", today));
    assert_eq!(post_value(&now).await, 202, "honest vote");
    let older = value(signed_tag(&honest, cert_honest, &id, "slop", today - 1));
    assert_eq!(post_value(&older).await, 409, "older replay");

    release().await;
    assert_eq!(snapshot().await, before, "a filter changed");
    let review = review().await;
    assert!(
        review.iter().all(|(_, id, _)| !id.contains(&host)),
        "{review:?}"
    );
}

/// The same signed vote sent ten times counts once: two taggers' votes, one of them replayed,
/// make no verdict (3 needed); a third tagger makes one.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn replayed_votes_count_once() {
    let host = format!("adv-replay-{}.invalid", &token("x")[1..]);
    let id = page_id(&format!("http://{host}/page"));
    let taggers = Tagger::many(3, &node_key(1), AGED);
    let http = client();
    let replayed = taggers[0].tag(&id, "slop", TagDirection::Belongs);
    for _ in 0..10 {
        assert_eq!(post_tag(&http, &replayed).await, 202);
    }
    let second = taggers[1].tag(&id, "slop", TagDirection::Belongs);
    assert_eq!(post_tag(&http, &second).await, 202);
    release().await;
    assert!(!entries("slop").await.contains_key(&id), "replays counted");

    let third = taggers[2].tag(&id, "slop", TagDirection::Belongs);
    assert_eq!(post_tag(&http, &third).await, 202);
    release().await;
    assert_eq!(
        entries("slop").await.get(&id).map(String::as_str),
        Some("verdict"),
        "three distinct taggers made no verdict, so the check above proves nothing"
    );
}

/// Normal-trust taggers cannot label a whole domain: three counted votes for a `domain:` id on
/// a label filter go to review as needing a high-trust vote (D0013).
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_domain_label_from_normal_taggers_waits_for_review() {
    let host = format!("adv-label-{}.invalid", &token("x")[1..]);
    let domain = domain_id(&host);
    let http = client();
    for tagger in Tagger::many(3, &node_key(1), AGED) {
        let tag = tagger.tag(&domain, "transphobic", TagDirection::Belongs);
        assert_eq!(post_tag(&http, &tag).await, 202);
    }
    release().await;
    assert!(!entries("transphobic").await.contains_key(&domain));
    let review = review().await;
    assert!(
        review
            .iter()
            .any(|(filter, id, reason)| filter == "transphobic"
                && *id == domain
                && reason == "needs_high_trust"),
        "{review:?}"
    );
}

// --- 3. hostile peers ----------------------------------------------------------------------------

/// From a container on `federation` to engine-1's port 29174: a fresh signed request is answered
/// and signed by node 1's key; its replay, a request reusing its nonce, stale and future
/// `sent_at`, unsigned and badly signed requests get 401, a short nonce 400 (D0011,
/// D0012).
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn replayed_stale_and_badly_signed_federation_requests_are_refused() {
    let now = vm_now();
    let key = random_key();
    let query = token("advreplay");
    let nonce = signing::nonce();
    let body = search_body(&query, now, &nonce);
    let fresh = |sent_at: u64| search_body(&query, sent_at, &signing::nonce());
    let other = search_body("other", now, &nonce);
    let (stale, future, unsigned) = (fresh(now - 120), fresh(now + 120), fresh(now));
    let (tampered, short) = (fresh(now), search_body(&query, now, "AAAAAAAAAAA"));
    let other_key = random_key();
    let requests: Vec<(&str, Raw, u16)> = vec![
        ("fresh", federation_post(1, &body, Some((&key, &body))), 200),
        (
            "replay",
            federation_post(1, &body, Some((&key, &body))),
            401,
        ),
        (
            "nonce reused by another key",
            federation_post(1, &other, Some((&other_key, &other))),
            401,
        ),
        (
            "sent 120 s ago",
            federation_post(1, &stale, Some((&key, &stale))),
            401,
        ),
        (
            "sent 120 s ahead",
            federation_post(1, &future, Some((&key, &future))),
            401,
        ),
        ("unsigned", federation_post(1, &unsigned, None), 401),
        (
            "signature over another body",
            federation_post(1, &tampered, Some((&key, &body))),
            401,
        ),
        (
            "8-byte nonce",
            federation_post(1, &short, Some((&key, &short))),
            400,
        ),
    ];
    let (cases, raws): (Vec<(&str, u16)>, Vec<Raw>) = requests
        .into_iter()
        .map(|(case, raw, expected)| ((case, expected), raw))
        .unzip();
    let responses = probe(&raws);
    for ((case, expected), response) in cases.iter().zip(&responses) {
        assert_eq!(response.status, Some(*expected), "{case}: {response:?}");
    }
    let answered = &responses[0];
    assert_eq!(
        answered.header("myriad-key"),
        Some(node_public_key(1).as_str())
    );
    let signature = answered.header("myriad-signature").unwrap();
    assert!(signing::verify(
        &node_public_key(1),
        &answered.body,
        signature
    ));
    let answer: FederationAnswer = serde_json::from_slice(&answered.body).unwrap();
    assert_eq!(answer.nonce, nonce);
}

/// A signed request names its recipient's key in `to` (D0070): engine-1 answers 421 to
/// one bound to engine-2's key, 200 to one bound to its own key and to an unbound one.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_request_bound_to_another_key_is_421() {
    let now = vm_now();
    let key = random_key();
    let query = token("advbound");
    let body = |to: Option<String>| {
        serde_json::to_vec(&FederationRequest {
            query: query.clone(),
            sent_at: now,
            nonce: signing::nonce(),
            to,
            filters: None,
        })
        .unwrap()
    };
    let cases = [
        (
            "bound to engine-2's key",
            body(Some(node_public_key(2))),
            421,
        ),
        (
            "bound to engine-1's key",
            body(Some(node_public_key(1))),
            200,
        ),
        ("unbound", body(None), 200),
    ];
    let requests: Vec<Raw> = cases
        .iter()
        .map(|(_, body, _)| federation_post(1, body, Some((&key, body))))
        .collect();
    for ((case, _, expected), response) in cases.iter().zip(probe(&requests)) {
        assert_eq!(response.status, Some(*expected), "{case}: {response:?}");
    }
}

/// Size limits. Federation port: a 4 KiB query is answered; a 100 KiB query is refused (413:
/// over the federation body limit of 50,176 bytes; a body within it but a query over 8,192 bytes
/// gets 400); a 3 MiB body is refused (413, or a reset while the rest is still being sent). User
/// API: a 70 KiB query gets a 4xx (414 from hyper). The test prints what it saw.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn oversized_federation_bodies_and_queries_are_refused() {
    let now = vm_now();
    let key = random_key();
    let requests = [
        signed_search(1, &"a ".repeat(2 * 1024), now, &key),
        signed_search(1, &"a ".repeat(50 * 1024), now, &key),
        signed_search(1, &"a".repeat(8193), now, &key),
        signed_search(1, &"a".repeat(3 << 20), now, &key),
    ];
    let responses = probe(&requests);
    let statuses: Vec<Option<u16>> = responses.iter().map(|r| r.status).collect();
    eprintln!("federation: 4 KiB query, 100 KiB query, 8,193-byte query, 3 MiB body: {statuses:?}");
    assert_eq!(statuses[0], Some(200), "4 KiB query");
    assert_eq!(statuses[1], Some(413), "100 KiB query");
    assert_eq!(
        statuses[2],
        Some(400),
        "8,193-byte query in a body within the limit"
    );
    assert!(
        matches!(statuses[3], Some(413) | None),
        "3 MiB body: {:?}",
        statuses[3]
    );

    let response = raw_get(29173, &format!("/search?q={}", "a".repeat(70 * 1024)));
    eprintln!("user API: 70 KiB query: {:?}", response.status);
    assert!(
        response.status.is_some_and(|s| (400..500).contains(&s)),
        "{response:?}"
    );
}

/// `GET path` on `127.0.0.1:port` over a plain TCP connection, since reqwest itself refuses
/// URIs over 64 KiB.
fn raw_get(port: u16, path: &str) -> Response {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    // A reset after the answer leaves what was read in `raw`.
    let _ = stream.read_to_end(&mut raw);
    Response::parse(&raw)
}

/// Requests signed by keys engine-1 does not know share one bucket (`MYRIAD_RATE_UNKNOWN_KEYS`
/// 10/s, burst 30): from four addresses at once, 19 each, so no address passes its own limit
/// (burst 20), some are answered and the rest get 429. A pinned peer's key (node 2) is answered
/// meanwhile from the same addresses.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn unknown_keys_are_answered_until_their_shared_limit_then_429() {
    const PROBES: usize = 4;
    const UNKNOWN: usize = 19;
    let start = vm_now() + 8;
    let query = token("advunknown");
    let node_2 = node_key(2);
    let children: Vec<_> = (0..PROBES)
        .map(|_| {
            let mut requests: Vec<Raw> = (0..UNKNOWN)
                .map(|_| signed_search(1, &query, start, &random_key()))
                .collect();
            requests.push(signed_search(1, &query, start, &node_2));
            spawn_probe(&requests, start)
        })
        .collect();
    let mut unknown = Vec::new();
    let mut pinned = Vec::new();
    for child in children {
        let responses = probe_responses(child, UNKNOWN + 1);
        unknown.extend(responses[..UNKNOWN].iter().map(|r| r.status));
        pinned.push(responses[UNKNOWN].status);
    }
    let answered = unknown.iter().filter(|s| **s == Some(200)).count();
    let limited = unknown.iter().filter(|s| **s == Some(429)).count();
    eprintln!(
        "unknown keys: {answered} answered, {limited} got 429 of {}",
        unknown.len()
    );
    assert_eq!(answered + limited, unknown.len(), "{unknown:?}");
    assert!(answered > 0, "{unknown:?}");
    assert!(limited > 0, "{unknown:?}");
    assert!(pinned.iter().all(|s| *s == Some(200)), "{pinned:?}");
    // The bucket refills at 10/s; node 3 may be unknown to node 1 and queries it next.
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// Engine-1's open federation connections per address (`federation::CONNECTIONS_PER_ADDRESS`).
const CONNECTIONS_PER_ADDRESS: usize = 32;

/// `$1` host, `$2` port, `$3` connections to hold, `$4` a request in base64. Holds `$3` idle
/// connections, then opens one more and sends a request on it; closes the held ones and sends
/// `$4` on a fresh connection. Prints `held <n>`, `extra refused` or `extra <timeout status>
/// <answer>`, and `after <answer>`, answers in base64. SIGPIPE is ignored, so a write to a
/// closed connection fails instead of ending the script.
const CAP_SCRIPT: &str = r#"
trap '' PIPE
held=()
for _ in $(seq "$3"); do
  if ! { exec {fd}<>"/dev/tcp/$1/$2"; } 2>/dev/null; then break; fi
  held+=("$fd")
done
echo "held ${#held[@]}"
sleep 0.5
if { exec {extra}<>"/dev/tcp/$1/$2"; } 2>/dev/null; then
  printf 'GET / HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n' "$1" >&"$extra" 2>/dev/null
  answer=$(timeout 5 base64 -w0 <&"$extra" 2>/dev/null)
  echo "extra $? $answer"
  exec {extra}<&-
else
  echo "extra refused"
fi
for fd in "${held[@]}"; do exec {fd}<&-; done
sleep 1
answer=
if { exec {after}<>"/dev/tcp/$1/$2"; } 2>/dev/null; then
  base64 -d <<<"$4" >&"$after" 2>/dev/null
  answer=$(timeout 20 base64 -w0 <&"$after" 2>/dev/null)
  exec {after}<&-
fi
echo "after $answer"
"#;

/// From one probe container: 32 idle connections to engine-1's port 29174 fill its cap for the
/// address, so a 33rd is closed without an answer (or refused); once the 32 are closed, a
/// request signed by node 2's key from the same container is answered. The script closes every
/// connection itself, the container's exit closes any it still holds, and engine-1 closes idle
/// ones after its 10 s head deadline, so a failure leaves no address over its cap.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_peer_address_over_the_connection_cap_is_refused() {
    let request = signed_search(1, &token("advcap"), vm_now(), &node_key(2));
    let output = probe_script(
        CAP_SCRIPT,
        &[
            &request.host,
            &request.port.to_string(),
            &CONNECTIONS_PER_ADDRESS.to_string(),
            &STANDARD.encode(&request.bytes),
        ],
    );
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 3, "{output}");
    assert_eq!(
        lines[0],
        format!("held {CONNECTIONS_PER_ADDRESS}"),
        "{output}"
    );
    // Status 124 is `timeout`'s: the connection was neither answered nor closed. A refusal may
    // carry the answer it got (a 503) after the status.
    let extra: Vec<&str> = lines[1].split_whitespace().collect();
    assert!(
        matches!(extra[..], ["extra", "refused"])
            || matches!(extra[..], ["extra", status, ..] if status != "124"),
        "connection {}: {}",
        CONNECTIONS_PER_ADDRESS + 1,
        lines[1]
    );
    let after = lines[2].strip_prefix("after").unwrap().trim();
    let response = Response::parse(&STANDARD.decode(after).unwrap());
    assert_eq!(response.status, Some(200), "after closing: {response:?}");
}

/// `GET /search` for `query` on engine-1's user API 29173, with `host` as the `Host` header (none:
/// HTTP/1.0 without one).
fn user_api_search(query: &str, host: Option<&str>) -> Raw {
    let head = match host {
        Some(host) => format!(
            "GET /search?q={query}&local_only=true HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        ),
        None => format!("GET /search?q={query}&local_only=true HTTP/1.0\r\n\r\n"),
    };
    Raw {
        host: "engine-1".to_owned(),
        port: 29173,
        bytes: head.into_bytes(),
    }
}

/// Engine-1's user API from a neighbour on compose's `federation` network (D0011, "Open"): the
/// Host guard refuses a dotted name and a missing `Host` with 421, but `engine-1:29173` passes it
/// as a single-label name and gets node 1's search results. This pins the open gap: compose
/// attaches 29173 to `federation` and the guard is a DNS-rebinding check, not access control.
/// Closing the gap flips the first assertion.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn engine_1_user_api_answers_a_federation_neighbour_naming_engine_1_and_421s_other_hosts() {
    let token = token("advuserapi");
    let url = unverifiable_url("news-b.test", &token, "local");
    ingest(node(1), &document(&url, "User API probe", &token, None)).await;
    searchable(node(1), &token, &url).await;

    let responses = probe(&[
        user_api_search(&token, Some("engine-1:29173")),
        user_api_search(&token, Some("evil.test:29173")),
        user_api_search(&token, None),
    ]);
    let named = &responses[0];
    assert_eq!(named.status, Some(200), "{named:?}");
    let found: SearchResponse = serde_json::from_slice(&named.body).unwrap();
    assert!(
        found.results.iter().any(|r| r.url == url),
        "node 1's page missing: {found:#?}"
    );
    for (response, host) in responses[1..].iter().zip(["evil.test:29173", "none"]) {
        assert_eq!(response.status, Some(421), "Host {host}: {response:?}");
    }
}

// --- 4. SSRF through peer results ----------------------------------------------------------------

/// Node 3 returns a result on `intranet.test`, which only node 1's private crawl may fetch.
/// Node 1's re-fetch check of it must not reach the host: node 1's crawler sits on the intranet
/// network, but its public scope refuses the address at the lookup for robots.txt, before any
/// connection (a fail for node 3). Two unverifiable control results, asked before and after,
/// show the checks ran: their requests reach `news-b.test`. An IP-literal URL is refused before
/// any lookup (crawler unit tests); mock hosts record only requests for their own names, so
/// compose could not observe one.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_peer_result_on_a_private_host_is_never_fetched() {
    all_finished().await;
    let token = token("advssrf");
    let ssrf = format!("http://{INTRANET_HOST}:29900/adv-ssrf-{token}");
    let control = |n: &str| unverifiable_url("news-b.test", &token, n);
    let queries = [
        (format!("{token}c1"), control("c1")),
        (format!("{token}s"), ssrf.clone()),
        (format!("{token}c2"), control("c2")),
    ];
    for (query, url) in &queries {
        let text = probe_text(query, 3, 20);
        ingest(node(3), &document(url, "Private probe", &text, None)).await;
    }
    let (query, url) = &queries[2];
    searchable(node(3), query, url).await;
    let intranet = Host::intranet();
    let before = intranet.requests().await.len();
    for (query, url) in &queries {
        let response = search_until_answered(node(1), &[3], query, LOW_TRUST).await;
        assert!(shown(&response).any(|r| r.url == *url), "{response:#?}");
    }

    let news_b = Host::mock("news-b.test");
    let crawler_1 = node(1).crawler_ips;
    let start = Instant::now();
    loop {
        let paths: Vec<String> = news_b
            .requests()
            .await
            .into_iter()
            .filter(|r| {
                r["client_ip"]
                    .as_str()
                    .is_some_and(|ip| crawler_1.contains(&ip))
            })
            .map(|r| r["path"].as_str().unwrap_or_default().to_owned())
            .collect();
        let checked = |n: &str| paths.iter().any(|p| p.contains(&token) && p.ends_with(n));
        if checked("c1") && checked("c2") {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(90),
            "the control results were not re-fetched: {paths:?}"
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let after = intranet.requests().await;
    assert_eq!(after.len(), before, "{:?}", &after[before..]);
}

// --- 5. script in indexed content ----------------------------------------------------------------

const TITLE: &str = "<script>alert(1)</script>Probe";
const DESCRIPTION: &str = "\"><img src=x onerror=alert(2)>";

fn select<'a>(html: &'a Html, selector: &str) -> Vec<scraper::ElementRef<'a>> {
    html.select(&Selector::parse(selector).unwrap()).collect()
}

/// The page as a browser parses it: no script but the web UI's own files under `/static/`, no
/// image or SVG element, no event-handler attribute and no `javascript:` link anywhere.
fn assert_inert(page: &str, number: u16) -> Html {
    let html = Html::parse_document(page);
    for script in select(&html, "script") {
        let own = script
            .value()
            .attr("src")
            .is_some_and(|src| src.starts_with("/static/"))
            && script.text().next().is_none();
        assert!(own, "node {number}: {}\n{page}", script.html());
    }
    assert!(
        select(&html, "img").is_empty(),
        "node {number}: <img> element\n{page}"
    );
    // The only SVG is the page's own icons (D0086): `<svg class="lucide">` holding one `<use>` of
    // the served sprite.
    for svg in select(&html, "svg") {
        let icon = svg
            .value()
            .attr("class")
            .is_some_and(|class| class.contains("lucide"))
            && svg
                .children()
                .filter_map(scraper::ElementRef::wrap)
                .all(|child| {
                    child.value().name() == "use"
                        && child
                            .value()
                            .attr("href")
                            .is_some_and(|href| href.starts_with("/static/lucide.svg#"))
                });
        assert!(icon, "node {number}: {}\n{page}", svg.html());
    }
    for element in select(&html, "*") {
        for (name, value) in element.value().attrs() {
            assert!(
                !name.to_lowercase().starts_with("on"),
                "node {number}: attribute {name}\n{page}"
            );
            assert!(
                !(name == "href" && value.trim().to_lowercase().starts_with("javascript:")),
                "node {number}: javascript: link\n{page}"
            );
        }
    }
    html
}

/// The planted result shows its markup as text: title as link text, URL as the link target and
/// URL line, description as snippet.
fn assert_shown_as_text(page: &str, url: &str, number: u16) {
    let html = assert_inert(page, number);
    let text = |element: &scraper::ElementRef| element.text().collect::<String>();
    let found = select(&html, "div.result").into_iter().any(|result| {
        let link = result.select(&Selector::parse("a").unwrap()).next();
        let url_line = result.select(&Selector::parse("div.url").unwrap()).next();
        let snippet = result.select(&Selector::parse("p").unwrap()).next();
        link.is_some_and(|a| text(&a) == TITLE && a.value().attr("href") == Some(url))
            && url_line.is_some_and(|div| text(&div) == url)
            && snippet.is_some_and(|p| text(&p).contains(DESCRIPTION))
    });
    assert!(
        found,
        "node {number}: planted result not shown as text\n{page}"
    );
}

/// A page whose title, snippet and URL carry markup is rendered escaped by node 1's web UI and,
/// through federation, by node 2's. `javascript:` and `data:` URLs never enter an index, and the
/// query itself is escaped.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn script_in_indexed_content_is_escaped_locally_and_through_a_peer() {
    all_finished().await;
    let token = token("advxss");
    let url = format!(
        "{}&x=\"><svg onload=alert(3)>",
        unverifiable_url("news-a.test", &token, "xss")
    );
    let text = probe_text(&token, 3, 20);
    ingest(node(1), &document(&url, TITLE, &text, Some(DESCRIPTION))).await;
    searchable(node(1), &token, &url).await;
    for bad in [
        "javascript:alert(4)",
        "JavaScript:alert(4)",
        "data:text/html,<script>alert(4)</script>",
        "vbscript:msgbox(4)",
    ] {
        let status = try_ingest(node(1), &document(bad, TITLE, &text, None)).await;
        assert_eq!(status, 400, "{bad}");
    }

    let page = web_page(node(1), &token, &[("local_only", "on")]).await;
    assert_shown_as_text(&page, &url, 1);

    // Node 2 trusts node 1 high; the web's search then takes node 1's cached answer.
    let response = search_until_answered(node(2), &[1], &token, &[]).await;
    assert!(
        response.results.iter().any(|r| r.url == url),
        "{response:#?}"
    );
    let page = web_page(node(2), &token, &[]).await;
    assert_shown_as_text(&page, &url, 2);

    let page = web_page(
        node(1),
        "<script>alert(5)</script>",
        &[("local_only", "on")],
    )
    .await;
    assert_inert(&page, 1);
}

// --- 6. private index --------------------------------------------------------------------------

/// The intranet word reaches no node's web UI or engine API with peers asked at every trust
/// level, and no federation answer; node 1's private index has it. The engine has no
/// `/private/` route. Complements `crawl.rs`, which checks the engine APIs.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn the_intranet_word_reaches_no_web_ui_engine_or_federation_answer() {
    all_finished().await;
    let private: SearchResponse =
        support::json(search(&node(1).index(), "/private/search", INTRANET_WORD)).await;
    assert!(
        !private.results.is_empty(),
        "node 1's private index lacks the word"
    );

    const ANSWERED: &str = r#"<span class="outcome">answered</span>"#;
    for node in &NODES {
        let peers = peers_of(node);
        let switches = [("local_only", "false"), ("low_trust", "true")];
        let response = search_until_answered(node, &peers, INTRANET_WORD, &switches).await;
        for &peer in &peers {
            assert_eq!(
                outcome(&response, peer),
                Some(PeerOutcome::Answered),
                "node {} peer {peer}: {response:#?}",
                node.number
            );
        }
        assert!(shown(&response).next().is_none(), "{response:#?}");
        // The web's search takes the engine's cached peer answers.
        let html = web_page(
            node,
            INTRANET_WORD,
            &[("local_only", "off"), ("low_trust", "on")],
        )
        .await;
        assert_eq!(
            html.matches(ANSWERED).count(),
            2,
            "node {}\n{html}",
            node.number
        );
        assert!(html.contains("No results"), "node {}\n{html}", node.number);
        assert!(
            !html.contains(INTRANET_HOST),
            "node {}\n{html}",
            node.number
        );

        let status = search(&node.engine(), "/private/search", INTRANET_WORD)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, 404, "node {}: engine /private/search", node.number);
    }

    let now = vm_now();
    let key = random_key();
    let requests: Vec<Raw> = NODES
        .iter()
        .map(|node| signed_search(node.number, INTRANET_WORD, now, &key))
        .collect();
    for (node, response) in NODES.iter().zip(probe(&requests)) {
        assert_eq!(
            response.status,
            Some(200),
            "engine-{}: {response:?}",
            node.number
        );
        let answer: FederationAnswer = serde_json::from_slice(&response.body).unwrap();
        assert!(
            answer.results.is_empty(),
            "engine-{}: {answer:?}",
            node.number
        );
    }
}

// --- 7. hostile query syntax -------------------------------------------------------------------

/// Shapes that nested tantivy's query parser past a 2 MiB stack in index and crawler: unbalanced,
/// quoted, escaped, regex and range parentheses, and runs of `NOT`.
const HOSTILE_SHAPES: [&str; 8] = [
    r"x\):(",
    r#"((((((((")))))))))" "#,
    "((((((((')))))))))' ",
    r"(a\) ",
    "(/)/ ",
    "([a TO )] ",
    "(",
    "NOT ",
];

/// `shape` repeated to just under the engines' 8,192-byte query limit.
fn hostile_query(shape: &str) -> String {
    shape.repeat((8_192 - 1) / shape.len())
}

/// Each hostile shape, just under 8 KiB, goes to node 1's user API local-only (index-1), signed to
/// engine-2's federation port (index-2), and to every crawler's `/verify`, which parses the terms
/// before it looks at the URL. Local-only, so no re-fetch check can run and suspend an honest peer
/// for the later tests if index and crawler ever disagreed on such a query. Any answer passes
/// except none at all and the engines' 502 for a failed
/// index request; afterwards every index, crawler and engine answers `/health` with 200 and every
/// index returns results for an ordinary word.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn hostile_parenthesis_queries_take_no_service_down() {
    all_finished().await;
    let queries: Vec<String> = HOSTILE_SHAPES.iter().map(|s| hostile_query(s)).collect();

    for (shape, query) in HOSTILE_SHAPES.iter().zip(&queries) {
        let mut url = reqwest::Url::parse(&format!("{}/search", node(1).engine())).unwrap();
        url.query_pairs_mut()
            .append_pair("q", query)
            .append_pair("local_only", "true");
        let status = client()
            .get(url)
            .send()
            .await
            .unwrap_or_else(|err| panic!("{shape:?}: engine-1: {}", err.without_url()))
            .status();
        assert_ne!(status, 502, "{shape:?}: engine-1's index request failed");
    }

    let now = vm_now();
    let key = random_key();
    let requests: Vec<Raw> = queries
        .iter()
        .map(|query| signed_search(2, query, now, &key))
        .collect();
    for (shape, response) in HOSTILE_SHAPES.iter().zip(probe(&requests)) {
        assert!(
            response.status.is_some_and(|s| s != 502),
            "{shape:?}: engine-2: {:?}",
            response.status
        );
    }

    for node in &NODES {
        for (shape, query) in HOSTILE_SHAPES.iter().zip(&queries) {
            // An unparsable URL: the check ends right after parsing the terms, fetching nothing.
            let request = VerifyRequest {
                url: "not a url".to_owned(),
                terms: query.clone(),
                or_fallback: false,
                exists: false,
            };
            let sent = client()
                .post(format!("{}/verify", node.crawler()))
                .json(&request)
                .send()
                .await;
            assert!(
                sent.is_ok(),
                "{shape:?}: crawler-{}: {:?}",
                node.number,
                sent.map_err(|err| err.without_url())
            );
        }
    }

    for node in &NODES {
        for base in [node.index(), node.crawler(), node.engine()] {
            let status = client()
                .get(format!("{base}/health"))
                .send()
                .await
                .map(|response| response.status().as_u16())
                .map_err(|err| err.without_url());
            assert_eq!(
                status.as_ref().ok(),
                Some(&200),
                "{base}/health: {status:?}"
            );
        }
        let ordinary = node.search("garden", &[("local_only", "true")]).await;
        assert!(
            !ordinary.results.is_empty(),
            "node {}: no results for an ordinary word",
            node.number
        );
    }
}
