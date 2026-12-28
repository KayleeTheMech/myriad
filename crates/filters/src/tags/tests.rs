use std::sync::{Arc, Mutex};

use ed25519_dalek::SigningKey;
use reqwest::StatusCode;
use serde_json::{Value, json};

use common::TagDirection::{Belongs, DoesNotBelong};
use common::{Tag, signing};

use super::*;
use crate::store;
use crate::testutil::{
    Service, Tagger, anonymous, contains, fellow, node, public, root, root_var, taggers, votes,
};

#[tokio::test]
async fn a_tag_carries_adr_0007_fields_only_and_bad_tags_are_refused() {
    let service = Service::start(&[]).await;
    let tagger = Tagger::new(&node(1), service.today() - 8);
    let today = service.today();
    let tag = tagger.tag("page:fields.test/1", "slop", Belongs, today);
    let valid = serde_json::to_value(&tag).unwrap();

    let mut extra = valid.clone();
    extra["url"] = json!("https://fields.test/1?ref=x");
    assert_eq!(service.send_raw(&extra).await, StatusCode::BAD_REQUEST);
    let mut extra_in_certificate = valid.clone();
    extra_in_certificate["certificate"]["email"] = json!("a@b.test");
    assert_eq!(
        service.send_raw(&extra_in_certificate).await,
        StatusCode::BAD_REQUEST
    );

    let mut bad_signature = tag.clone();
    bad_signature.direction = DoesNotBelong;
    let mut no_certificate = tag.clone();
    no_certificate.certificate = None;
    let mut forged_certificate = tag.clone();
    forged_certificate.certificate.as_mut().unwrap().day -= 1;
    for refused in [
        bad_signature,
        no_certificate,
        forged_certificate,
        tagger.tag("page:fields.test/1", "nolist", Belongs, today),
        tagger.tag("fields.test/1", "slop", Belongs, today),
        tagger.tag("page:", "slop", Belongs, today),
        tagger.tag("page:a b", "slop", Belongs, today),
        tagger.tag("page:fields.test/1", "slop", Belongs, today + 2),
    ] {
        assert_eq!(
            service.send(&refused).await,
            StatusCode::BAD_REQUEST,
            "{refused:?}"
        );
    }
    assert_eq!(service.send_raw(&json!("x")).await, StatusCode::BAD_REQUEST);
    assert_eq!(service.send_raw(&valid).await, StatusCode::ACCEPTED);
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The only test that installs a subscriber: everything any test in this binary logs, at every
/// level, lands in one buffer.
#[tokio::test]
async fn sentinel_tagger_key_appears_in_no_store_file_and_no_log() {
    let capture = Capture::default();
    let writer = capture.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .try_init()
        .unwrap();

    let service = Service::start(&[]).await;
    let sentinel = Tagger::with_key(
        SigningKey::from_bytes(&[0x5e; 32]),
        &node(1),
        service.today() - 8,
    );
    let others = taggers(&service, &node(2), 2);
    let signed_id = "page:sentinel-page.test/signed";
    let pending_id = "page:sentinel-page.test/pending";
    let mut tags = votes(&service, &others, signed_id, "slop", Belongs);
    tags.push(sentinel.tag(signed_id, "slop", Belongs, service.today()));
    tags.push(sentinel.tag(pending_id, "useful", Belongs, service.today()));
    service.send_all(tags).await;
    let mut refused = sentinel.tag(pending_id, "slop", Belongs, service.today());
    refused.day += 5;
    assert_eq!(service.send(&refused).await, StatusCode::BAD_REQUEST);
    let key = json!({ "tagger_key": public(&sentinel.key), "trust": "high" });
    assert_eq!(
        service
            .maintain(reqwest::Method::PUT, "/taggers", key)
            .await,
        StatusCode::NO_CONTENT
    );
    service.release().await;
    service.filters.persist().unwrap();

    let key_bytes = sentinel.key.verifying_key().to_bytes();
    let wire = public(&sentinel.key);
    let hex: String = key_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let secret = sentinel.key.to_bytes();
    let files = service.files();
    // The store holds the authors document, and the key is nowhere in it.
    assert!(
        files
            .iter()
            .any(|(path, bytes)| path.ends_with("state.db") && contains(bytes, b"authors.json"))
    );
    for (path, bytes) in &files {
        for needle in [&key_bytes[..], wire.as_bytes(), hex.as_bytes(), &secret[..]] {
            assert!(
                !contains(bytes, needle),
                "{} holds the tagger key",
                path.display()
            );
        }
    }
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("tag accepted") && logs.contains("tag rejected"),
        "{logs}"
    );
    for needle in [wire.as_str(), hex.as_str(), "sentinel-page"] {
        assert!(!logs.contains(needle), "{needle} logged");
    }
    // The maintainer token: its creation is logged, the token never is.
    assert!(logs.contains("maintainer.token"), "{logs}");
    assert!(!logs.contains(&service.token), "maintainer token logged");
    // The test's own HTTP client logs its connections; the service never logs an address.
    for line in logs.lines().filter(|line| line.contains(" filters::")) {
        assert!(!line.contains("127.0.0.1"), "{line}");
    }
    for line in logs.lines().filter(|line| line.contains("tag ")) {
        assert!(
            line.ends_with("tag accepted") || line.ends_with("tag rejected"),
            "{line}"
        );
    }
}

#[tokio::test]
async fn low_and_unknown_forwarders_are_refused_and_lowering_trust_makes_reports() {
    let service = Service::start(&[]).await;
    let low = taggers(&service, &node(3), 3);
    let unknown = taggers(&service, &node(4), 3);
    let issuer_two = taggers(&service, &node(2), 3);
    // Only nodes this service accepts forward: a low or unknown node's tags are refused, not
    // taken as reports.
    for tag in votes(&service, &low, "page:low.test/1", "slop", Belongs)
        .into_iter()
        .chain(votes(
            &service,
            &unknown,
            "page:unknown.test/1",
            "slop",
            Belongs,
        ))
    {
        assert_eq!(service.send(&tag).await, StatusCode::FORBIDDEN);
    }
    let mut tags = votes(&service, &issuer_two, "page:two.test/0", "slop", Belongs);
    tags.extend(votes(
        &service,
        &issuer_two[..2],
        "page:two.test/1",
        "slop",
        Belongs,
    ));
    service.send_all(tags).await;
    service.release().await;
    assert_eq!(
        service
            .entries("slop")
            .await
            .into_keys()
            .collect::<Vec<_>>(),
        ["page:two.test/0"]
    );
    let review = service.review().await;
    for id in ["page:low.test/1", "page:unknown.test/1"] {
        assert!(!Service::in_review(&review, "slop", id, "reports"), "{id}");
    }

    // Node 2 lowered to low trust: new votes of its users are refused.
    let peers = format!(
        "http://engine-2:29174 low {},http://engine-3:29174 low {}",
        public(&node(2)),
        public(&node(3))
    );
    let lowered = service.restart(&[("MYRIAD_PEERS", &peers)]).await;
    for tag in votes(
        &lowered,
        &issuer_two[2..],
        "page:two.test/1",
        "slop",
        Belongs,
    ) {
        assert_eq!(lowered.send(&tag).await, StatusCode::FORBIDDEN);
    }
    lowered.release().await;
    assert!(
        !lowered
            .entries("slop")
            .await
            .contains_key("page:two.test/1")
    );
    assert!(lowered.read("slop", "authors.json") == "[]");
    let review = lowered.review().await;
    assert!(
        !Service::in_review(&review, "slop", "page:two.test/1", "reports"),
        "{review:?}"
    );
    // Its signed verdict stays until re-opened by issuer.
    assert!(
        lowered
            .entries("slop")
            .await
            .contains_key("page:two.test/0")
    );
}

#[tokio::test]
async fn the_per_ip_limit_answers_429() {
    let service = Service::start(&[("MYRIAD_TAG_RATE_PER_IP", "2,20")]).await;
    let day = service.today();
    let mut statuses = Vec::new();
    for i in 0..40 {
        let tag = anonymous(&format!("page:rate.test/{i}"), "slop", Belongs, day);
        statuses.push(service.send(&tag).await);
    }
    let limited = statuses
        .iter()
        .filter(|s| **s == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert!(
        statuses[..20].iter().all(|s| *s == StatusCode::ACCEPTED),
        "{statuses:?}"
    );
    assert!(limited >= 10, "{statuses:?}");
}

#[tokio::test]
async fn the_per_ip_limit_reads_x_forwarded_for_only_from_a_trusted_proxy() {
    let post = |service: &Service, forwarded: &str, page: usize| {
        let tag = anonymous(
            &format!("page:proxy.test/{page}"),
            "slop",
            Belongs,
            service.today(),
        );
        let body = serde_json::to_vec(&tag).unwrap();
        service
            .forwarded(&body, &node(1))
            .header("x-forwarded-for", forwarded)
            .send()
    };

    // Not trusted: the claimed addresses are ignored, all share 127.0.0.1's budget.
    let direct = Service::start(&[("MYRIAD_TAG_RATE_PER_IP", "1,1")]).await;
    let first = post(&direct, "198.51.100.1", 0).await.unwrap().status();
    let second = post(&direct, "198.51.100.2", 1).await.unwrap().status();
    assert_eq!(
        (first, second),
        (StatusCode::ACCEPTED, StatusCode::TOO_MANY_REQUESTS)
    );

    // Behind a trusted proxy each client has its own budget, IPv6 by /64.
    let proxied = Service::start(&[
        ("MYRIAD_TAG_RATE_PER_IP", "1,1"),
        ("MYRIAD_TRUSTED_PROXIES", "127.0.0.1"),
    ])
    .await;
    for (page, (client, expected)) in [
        ("198.51.100.1", StatusCode::ACCEPTED),
        ("198.51.100.1", StatusCode::TOO_MANY_REQUESTS),
        ("198.51.100.2", StatusCode::ACCEPTED),
        ("2001:db8:1:2::1", StatusCode::ACCEPTED),
        ("2001:db8:1:2::9", StatusCode::TOO_MANY_REQUESTS),
        // A client's own claim left of the proxy's entry changes nothing.
        ("203.0.113.5, 198.51.100.2", StatusCode::TOO_MANY_REQUESTS),
    ]
    .into_iter()
    .enumerate()
    {
        let status = post(&proxied, client, page).await.unwrap().status();
        assert_eq!(status, expected, "{client}");
    }
}

/// `value` as JSON with every character of every string, keys included, written as `\uXXXX`:
/// the longest form a client can give a tag without padding. Strings must be in the BMP.
fn escaped_json(value: &Value) -> String {
    let string = |text: &str| -> String {
        let chars: String = text
            .chars()
            .map(|c| format!("\\u{:04x}", c as u32))
            .collect();
        format!("\"{chars}\"")
    };
    match value {
        Value::String(text) => string(text),
        Value::Object(fields) => {
            let fields: Vec<String> = fields
                .iter()
                .map(|(key, value)| format!("{}:{}", string(key), escaped_json(value)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        other => other.to_string(),
    }
}

#[tokio::test]
async fn the_longest_valid_tag_fits_the_body_limit_and_a_larger_body_is_413() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    // With the node certificate a community node attaches (D0073).
    let tagger = &Tagger::chained(&node(6), &root(), today - 8, today - 20);
    // The longest id, of characters serde_json escapes.
    let id = format!("page:{}", "\\".repeat(MAX_ID_BYTES - 5));
    let tag = tagger.tag(&id, "slop", DoesNotBelong, service.today());
    let post = |body: String| service.forwarded(body.as_bytes(), &node(6)).send();

    let compact = serde_json::to_string(&tag).unwrap();
    let escaped = escaped_json(&serde_json::to_value(&tag).unwrap());
    assert!(compact.len() < 5 * 1024, "{}", compact.len());
    assert!(escaped.len() < MAX_TAG_BYTES, "{}", escaped.len());
    assert_eq!(post(compact).await.unwrap().status(), StatusCode::ACCEPTED);
    assert_eq!(
        post(escaped.clone()).await.unwrap().status(),
        StatusCode::ACCEPTED
    );

    // Padded with whitespace to the limit: still read; one byte more is refused unread.
    let padded = format!("{escaped:<width$}", width = MAX_TAG_BYTES);
    assert_eq!(
        post(padded.clone()).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let response = post(format!("{padded} ")).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn the_domain_cap_and_probation_hold() {
    let service = Service::start(&[]).await;
    let group = taggers(&service, &node(1), 3);
    let mut tags = Vec::new();
    for page in 0..=50 {
        tags.extend(votes(
            &service,
            &group,
            &format!("page:cap.test/{page}"),
            "slop",
            Belongs,
        ));
    }
    tags.extend(votes(
        &service,
        &group,
        "page:other.test/1",
        "slop",
        Belongs,
    ));
    service.send_all(tags).await;
    service.release().await;
    let entries = service.entries("slop").await;
    assert_eq!(entries.len(), 51, "50 on cap.test, 1 on other.test");
    assert!(!entries.contains_key("page:cap.test/50"));
    let review = service.review().await;
    assert!(Service::in_review(
        &review,
        "slop",
        "page:cap.test/50",
        "reports"
    ));

    // The cap is per day.
    service.advance_days(1);
    service
        .send_all(votes(&service, &group, "page:cap.test/50", "slop", Belongs))
        .await;
    service.release().await;
    assert!(
        service
            .entries("slop")
            .await
            .contains_key("page:cap.test/50")
    );

    // Certificates count only once they are 7 days old at the service's day.
    let fresh: Vec<Tagger> = (0..3u8)
        .map(|k| Tagger::new(&fellow(&node(1), k + 1), service.today() - 6))
        .collect();
    service
        .send_all(votes(
            &service,
            &fresh,
            "page:probation.test/1",
            "slop",
            Belongs,
        ))
        .await;
    service.release().await;
    assert!(
        !service
            .entries("slop")
            .await
            .contains_key("page:probation.test/1")
    );
    service.advance_days(1);
    service
        .send_all(votes(
            &service,
            &fresh,
            "page:probation.test/1",
            "slop",
            Belongs,
        ))
        .await;
    service.release().await;
    assert!(
        service
            .entries("slop")
            .await
            .contains_key("page:probation.test/1")
    );
}

#[tokio::test]
async fn domain_tags_are_refused_on_slop_and_useful_and_need_high_trust_elsewhere() {
    let service = Service::start(&[]).await;
    let group = taggers(&service, &node(1), 3);
    let domain = "domain:blog.test";
    for filter in ["slop", "useful"] {
        let mut tags = votes(&service, &group, domain, filter, Belongs);
        tags.push(anonymous(domain, filter, Belongs, service.today()));
        for tag in tags {
            assert_eq!(
                service.send(&tag).await,
                StatusCode::BAD_REQUEST,
                "{filter}"
            );
        }
    }
    service.release().await;
    assert!(service.entries("slop").await.is_empty());
    assert!(service.entries("useful").await.is_empty());
    assert!(service.review().await.is_empty());
    assert!(!service.fetch("slop").await.bloom.contains(domain));

    // On another label filter, three normal-trust taggers are held back for review.
    service
        .send_all(votes(&service, &group, domain, "transphobic", Belongs))
        .await;
    service.release().await;
    assert!(!service.entries("transphobic").await.contains_key(domain));
    let review = service.review().await;
    assert!(
        Service::in_review(&review, "transphobic", domain, "needs_high_trust"),
        "{review:?}"
    );

    // A high-trust vote in the majority's direction lists it.
    let high = Tagger::new(&node(2), service.today() - 8);
    service.make_high(&high).await;
    service
        .send_all(vec![high.tag(
            domain,
            "transphobic",
            Belongs,
            service.today(),
        )])
        .await;
    service.release().await;
    assert_eq!(
        service
            .entries("transphobic")
            .await
            .get(domain)
            .map(String::as_str),
        Some("verdict")
    );
    assert!(service.fetch("transphobic").await.bloom.contains(domain));
}

#[tokio::test]
async fn a_replayed_older_vote_does_not_overwrite_a_later_one() {
    let service = Service::start(&[]).await;
    let group = taggers(&service, &node(1), 3);
    let today = service.today();
    let id = "page:replay.test/1";
    let older = group[0].tag(id, "slop", Belongs, today - 1);
    assert_eq!(service.send(&older).await, StatusCode::ACCEPTED);
    let later = group[0].tag(id, "slop", DoesNotBelong, today);
    assert_eq!(service.send(&later).await, StatusCode::ACCEPTED);
    assert_eq!(service.send(&older).await, StatusCode::CONFLICT);
    let body = service.conflict(&older).await;
    assert_eq!(body.error, common::Conflict::Stale);
    assert_eq!(
        serde_json::to_string(&body).unwrap(),
        r#"{"error":"stale"}"#
    );
    // The tagger's vote decides the majority: 2 to 1 against only if the later vote stands.
    service
        .send_all(vec![
            group[1].tag(id, "slop", Belongs, today),
            group[2].tag(id, "slop", DoesNotBelong, today),
        ])
        .await;
    service.release().await;
    assert!(!service.entries("slop").await.contains_key(id));
    assert_eq!(service.verdict("slop", id)["direction"], "does_not_belong");
    // Tags from before yesterday are refused outright.
    let stale = group[1].tag("page:replay.test/2", "slop", Belongs, today - 2);
    assert_eq!(service.send(&stale).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn replayed_tags_after_a_collapse_do_not_inflate_the_verdict() {
    let service = Service::start(&[]).await;
    let id = "page:inflate.test/1";
    let tags = votes(
        &service,
        &taggers(&service, &node(1), 3),
        id,
        "slop",
        Belongs,
    );
    service.send_all(tags.clone()).await;
    service.release().await;
    // The records are gone, so the replay forms a new tally that agrees and merges.
    service.send_all(tags).await;
    service.release().await;
    let counts = |verdict: &Value| {
        (
            verdict["belongs"].as_u64(),
            verdict["does_not_belong"].as_u64(),
            verdict["taggers"].as_u64(),
        )
    };
    assert_eq!(
        counts(&service.verdict("slop", id)),
        (Some(3), Some(0), Some(3))
    );

    // A larger agreeing tally's counts replace the smaller one's; issuers join.
    service
        .send_all(votes(
            &service,
            &taggers(&service, &node(2), 4),
            id,
            "slop",
            Belongs,
        ))
        .await;
    service.release().await;
    let merged = service.verdict("slop", id);
    assert_eq!(counts(&merged), (Some(4), Some(0), Some(4)));
    // Node 1 and two fellows, then node 2 and three fellows.
    assert_eq!(merged["issuers"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn replays_of_yesterdays_tags_do_not_use_up_todays_domain_cap() {
    let service = Service::start(&[("MYRIAD_TAG_DOMAIN_CAP", "3")]).await;
    let group = taggers(&service, &node(1), 3);
    let yesterday = service.today();
    let page = |n: u32| format!("page:cap.test/{n}");
    let mut tags = Vec::new();
    for n in 0..3 {
        tags.extend(votes(&service, &group, &page(n), "slop", Belongs));
    }
    service.send_all(tags).await;
    service.release().await;
    assert_eq!(service.entries("slop").await.len(), 3);

    service.advance_days(1);
    // Ed25519 signatures are deterministic: these are the same bytes as yesterday's tags.
    let replays: Vec<Tag> = (0..3)
        .map(|n| group[0].tag(&page(n), "slop", Belongs, yesterday))
        .collect();
    service.send_all(replays).await;
    service
        .send_all(votes(&service, &group, &page(3), "slop", Belongs))
        .await;
    service.release().await;
    assert!(
        service.entries("slop").await.contains_key(&page(3)),
        "the replays used up today's cap"
    );
    let stale = group[0].tag(&page(4), "slop", Belongs, yesterday - 1);
    assert_eq!(service.send(&stale).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn reports_on_new_ids_stop_at_the_cap_and_known_ids_still_count() {
    let service = Service::start(&[]).await;
    let day = service.today();
    {
        let mut state = service.filters.state.lock().unwrap();
        let slop = state
            .iter_mut()
            .find(|filter| filter.name == "slop")
            .unwrap();
        slop.reports
            .extend((1..store::MAX_REPORTED_IDS).map(|i| (format!("page:made-up.test/{i}"), 1)));
    }
    let report = |id: &str, filter: &str| anonymous(id, filter, Belongs, day);
    let last = report("page:made-up.test/0", "slop");
    assert_eq!(service.send(&last).await, StatusCode::ACCEPTED);
    // Anonymous or not counting, a report on yet another id is accepted (an engine stops at a
    // 5xx) but not stored.
    let dropped = report("page:made-up.test/new", "slop");
    assert_eq!(service.send(&dropped).await, StatusCode::ACCEPTED);
    let young = Tagger::new(&node(2), day);
    let low_vote = young.tag("page:made-up.test/low", "slop", Belongs, day);
    assert_eq!(service.send(&low_vote).await, StatusCode::ACCEPTED);
    // Ids already reported still count, and other filters have their own cap.
    assert_eq!(service.send(&last).await, StatusCode::ACCEPTED);
    let elsewhere = report("page:made-up.test/new", "useful");
    assert_eq!(service.send(&elsewhere).await, StatusCode::ACCEPTED);

    let state = service.filters.state.lock().unwrap();
    let slop = state.iter().find(|filter| filter.name == "slop").unwrap();
    assert_eq!(slop.reports.len(), store::MAX_REPORTED_IDS);
    assert_eq!(slop.reports["page:made-up.test/0"], 2);
    assert!(!slop.reports.contains_key("page:made-up.test/new"));
    assert!(!slop.reports.contains_key("page:made-up.test/low"));
}

#[tokio::test]
async fn reports_stop_at_the_byte_budget_and_counted_votes_behind_them_still_land() {
    let service = Service::start(&[]).await;
    let day = service.today();
    // Made-up ids of the longest kind, as many as the byte budget holds.
    let long = |n: usize| {
        let prefix = format!("page:made-up.test/{n}/");
        format!("{prefix}{}", "a".repeat(MAX_ID_BYTES - prefix.len()))
    };
    let fits = store::MAX_REPORT_BYTES / MAX_ID_BYTES;
    let flood = (0..fits).map(|n| anonymous(&long(n), "slop", Belongs, day));
    service.send_all(flood.collect()).await;
    // An engine's queue after a flood of made-up ids: a report first, then a counted vote.
    let counted = taggers(&service, &node(2), 1);
    let queued = [
        anonymous(&long(fits), "slop", Belongs, day),
        votes(&service, &counted, "page:real.test/1", "slop", Belongs).remove(0),
    ];
    for tag in &queued {
        assert_eq!(service.send(tag).await, StatusCode::ACCEPTED);
    }

    let restarted = {
        let state = service.filters.state.lock().unwrap();
        let slop = state.iter().find(|filter| filter.name == "slop").unwrap();
        assert_eq!(slop.reports.len(), fits);
        assert!(!slop.reports.contains_key(&long(fits)));
        assert_eq!(slop.report_bytes, fits * MAX_ID_BYTES);
        assert!(slop.report_bytes <= store::MAX_REPORT_BYTES);
        assert_eq!(slop.pending["page:real.test/1"].len(), 1);
        slop.report_bytes
    };
    // The budget is counted again from the file after a restart.
    service.filters.persist().unwrap();
    let again = service.restart(&[]).await;
    let state = again.filters.state.lock().unwrap();
    let slop = state.iter().find(|filter| filter.name == "slop").unwrap();
    assert_eq!(slop.report_bytes, restarted);
}

/// D0068: a filters service takes tags only from engines, not from holders of a certificate.
#[test]
fn a_request_without_a_key_or_signature_header_reaches_no_verification() {
    use axum::http::{HeaderMap, HeaderValue};

    let body = b"{}";
    let [(key_name, key), (signature_name, signature), _] =
        signing::request_headers(&node(1), body);
    let headers = |pairs: &[(&str, &str)]| {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    };
    // `claimed_signature` takes no body, so what it passes on is all a verification could get.
    assert!(claimed_signature(&headers(&[])).is_none());
    assert!(claimed_signature(&headers(&[(key_name, &key)])).is_none());
    assert!(claimed_signature(&headers(&[(signature_name, &signature)])).is_none());
    assert!(
        claimed_signature(&headers(&[
            (key_name, "nokey"),
            (signature_name, &signature)
        ]))
        .is_none()
    );
    assert!(
        claimed_signature(&headers(&[(key_name, &key), (signature_name, &signature)])).is_some()
    );
    // The protocol header is checked first: a signed request without it is 426 either way.
    let signed = headers(&[(key_name, &key), (signature_name, &signature)]);
    assert_eq!(
        admit(&signed, body).unwrap_err(),
        axum::http::StatusCode::UPGRADE_REQUIRED
    );
}

#[tokio::test]
async fn a_tag_without_an_engines_signature_is_refused() {
    let service = Service::start(&[]).await;
    let today = service.today();
    let tagger = Tagger::new(&node(1), today - 8);
    let tag = tagger.tag("page:direct.test/1", "slop", Belongs, today);
    let body = serde_json::to_vec(&tag).unwrap();
    let url = format!("{}/tags", service.public);

    // A valid tagger certificate and signature, posted straight to the public port: no protocol
    // header, so not read; with one, no signature.
    let direct = service.http.post(&url).body(body.clone()).send().await;
    assert_eq!(direct.unwrap().status(), StatusCode::UPGRADE_REQUIRED);
    let direct = service.http.post(&url).body(body.clone());
    let direct = direct.header("myriad-protocol", "1").send().await;
    assert_eq!(direct.unwrap().status(), StatusCode::UNAUTHORIZED);
    // Signed by an engine on another protocol major or none: not read, nothing stored.
    let mut request = service.http.post(&url).body(body.clone());
    for (name, value) in signing::request_headers(&node(1), &body) {
        let value = if name == "myriad-protocol" {
            "2".to_owned()
        } else {
            value
        };
        request = request.header(name, value);
    }
    assert_eq!(
        request.send().await.unwrap().status(),
        StatusCode::UPGRADE_REQUIRED
    );
    let mut request = service.http.post(&url).body(body.clone());
    for (name, value) in signing::request_headers(&node(1), &body)
        .into_iter()
        .take(2)
    {
        request = request.header(name, value);
    }
    assert_eq!(
        request.send().await.unwrap().status(),
        StatusCode::UPGRADE_REQUIRED
    );
    // A node's signature over another body, or another key's over this one.
    let other = serde_json::to_vec(&json!({ "x": 1 })).unwrap();
    let mut request = service.http.post(&url).body(body.clone());
    for (name, value) in signing::request_headers(&node(1), &other) {
        request = request.header(name, value);
    }
    assert_eq!(
        request.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mut request = service.http.post(&url).body(body.clone());
    let [(key, _), (_, signature), (protocol, version)] = signing::request_headers(&node(1), &body);
    let impostor = public(&node(2));
    request = request
        .header(key, impostor)
        .header("myriad-signature", signature)
        .header(protocol, version);
    assert_eq!(
        request.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(service.filters.state.lock().unwrap()[0].pending.is_empty());

    // The same bytes forwarded by the engine that issued the certificate are taken.
    let forwarded = service.forwarded(&body, &node(1)).send().await;
    assert_eq!(forwarded.unwrap().status(), StatusCode::ACCEPTED);
    assert_eq!(service.filters.state.lock().unwrap()[0].pending.len(), 1);
}

#[tokio::test]
async fn only_the_node_that_issued_a_certificate_forwards_its_tags() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    let tagger = Tagger::new(&node(2), today - 8);
    let body =
        serde_json::to_vec(&tagger.tag("page:issuer.test/1", "slop", Belongs, today)).unwrap();
    // An accepted node, a low one and a stranger are not the issuer.
    for forwarder in [node(1), node(3), SigningKey::from_bytes(&[0x42; 32])] {
        let status = service
            .forwarded(&body, &forwarder)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{}", public(&forwarder));
    }
    let status = service
        .forwarded(&body, &node(2))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::ACCEPTED);
    // The user's own vote counts for its issuer, as D0055 says.
    let state = service.filters.state.lock().unwrap();
    let vote = state[0].pending["page:issuer.test/1"]
        .values()
        .next()
        .unwrap();
    assert_eq!(vote.issuer, public(&node(2)));
}

#[tokio::test]
async fn an_unsigned_tag_needs_a_forwarder_the_service_knows() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    let report = |n: u32| {
        serde_json::to_vec(&anonymous(
            &format!("page:anon.test/{n}"),
            "slop",
            Belongs,
            today,
        ))
        .unwrap()
    };
    // The maintainer's own node and a high peer: known. A low peer and a stranger: not.
    for (forwarder, expected) in [
        (node(1), StatusCode::ACCEPTED),
        (node(2), StatusCode::ACCEPTED),
        (node(3), StatusCode::FORBIDDEN),
        (node(6), StatusCode::FORBIDDEN),
    ] {
        let status = service
            .forwarded(&report(0), &forwarder)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, expected, "{}", public(&forwarder));
    }
    // A member node of the root's community is known once a tag of its user showed its chain.
    let member = Tagger::chained(&node(6), &root(), today - 8, today - 20);
    let signed =
        serde_json::to_vec(&member.tag("page:anon.test/9", "slop", Belongs, today)).unwrap();
    let status = service
        .forwarded(&signed, &node(6))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::ACCEPTED);
    let status = service
        .forwarded(&report(1), &node(6))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::ACCEPTED);
    // A member node the root did not certify is not.
    let stranger = Tagger::chained(&node(7), &node(8), today - 8, today - 20);
    let signed =
        serde_json::to_vec(&stranger.tag("page:anon.test/8", "slop", Belongs, today)).unwrap();
    let status = service
        .forwarded(&signed, &node(7))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_tag_whose_node_certificate_carries_an_address_is_accepted() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    let mut member = Tagger::chained(&node(6), &root(), today - 8, today - 20);
    member.certificate.issuer_certificate = Some(Box::new(signing::certify_node(
        &root(),
        &public(&node(6)),
        today - 20,
        Some("engine-6:29174".into()),
    )));
    let signed =
        serde_json::to_vec(&member.tag("page:addr.test/1", "slop", Belongs, today)).unwrap();
    let status = service
        .forwarded(&signed, &node(6))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::ACCEPTED);
}
