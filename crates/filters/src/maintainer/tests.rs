use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::SigningKey;
use reqwest::StatusCode;
use serde_json::{Value, json};

use common::TagDirection::{Belongs, DoesNotBelong};
use common::signing;

use super::*;
use crate::config::Config;
use crate::state::unix_now;
use crate::testutil::{
    Service, Tagger, anonymous, contains, fellow, meta_file, node, public, taggers, votes,
};

/// Every maintainer route with a body that would change something if it were let through.
fn maintainer_calls(
    tagger_key: &str,
    held: &str,
    signed: &str,
) -> Vec<(reqwest::Method, String, Option<Value>)> {
    use reqwest::Method;
    let item = json!({ "filter": "slop", "id": held });
    vec![
        (
            Method::PUT,
            "/filters/useful/reference".into(),
            Some(json!({ "ids": ["page:auth.test/reference"] })),
        ),
        (
            Method::PUT,
            "/taggers".into(),
            Some(json!({ "tagger_key": tagger_key, "trust": "high" })),
        ),
        (
            Method::POST,
            "/bans".into(),
            Some(json!({ "tagger_key": tagger_key })),
        ),
        (Method::GET, "/review".into(), None),
        (Method::POST, "/review/dismiss".into(), Some(item.clone())),
        (Method::POST, "/review/accept".into(), Some(item)),
        (
            Method::POST,
            "/reopen".into(),
            Some(json!({ "id": signed })),
        ),
        (Method::GET, "/filters/slop/entries".into(), None),
        (Method::POST, "/release".into(), None),
    ]
}

fn sorted_files(service: &Service) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = service.files();
    files.sort();
    files
}

#[tokio::test]
async fn the_maintainer_api_refuses_requests_without_the_right_token_and_changes_nothing() {
    let service = Service::start(&[]).await;
    let other = Service::start(&[]).await;
    assert_ne!(service.token, other.token);
    // A signed verdict for reopen, a held tally for review, a pending vote for the ban.
    let group = taggers(&service, &node(1), 3);
    let signed = "page:auth.test/signed";
    service
        .send_all(votes(&service, &group, signed, "slop", Belongs))
        .await;
    service.release().await;
    let held = "page:auth.test/held";
    let anonymous_votes = (0..3)
        .map(|_| anonymous(held, "slop", Belongs, service.today()))
        .collect();
    service.send_all(anonymous_votes).await;
    service
        .send_all(votes(
            &service,
            &group[..1],
            "page:auth.test/pending",
            "slop",
            Belongs,
        ))
        .await;
    service.filters.persist().unwrap();
    assert!(Service::in_review(
        &service.review().await,
        "slop",
        held,
        "reports"
    ));
    let before = sorted_files(&service);

    let refused = [
        None,
        Some("Bearer wrong-token-of-at-least-thirty-two-characters".to_owned()),
        Some(format!("Bearer {}", other.token)),
        Some(format!("Bearer {}x", service.token)),
        Some(format!("Basic {}", service.token)),
        Some(service.token.clone()),
        Some("Bearer ".to_owned()),
    ];
    for auth in &refused {
        for (method, path, body) in maintainer_calls(&public(&group[0].key), held, signed) {
            let mut request = service
                .http
                .request(method.clone(), format!("{}{path}", service.maintainer));
            if let Some(auth) = auth {
                request = request.header(reqwest::header::AUTHORIZATION, auth);
            }
            if let Some(body) = body {
                request = request.json(&body);
            }
            let response = request.send().await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path} with {auth:?}"
            );
            assert_eq!(
                response.headers()[reqwest::header::WWW_AUTHENTICATE],
                "Bearer"
            );
        }
    }
    assert_eq!(
        sorted_files(&service),
        before,
        "a refused request changed the store"
    );
    assert!(Service::in_review(
        &service.review().await,
        "slop",
        held,
        "reports"
    ));

    let health = reqwest::get(format!("{}/health", service.maintainer))
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    // The right token reaches every route; the scheme name is case-insensitive.
    let review = service
        .http
        .get(format!("{}/review", service.maintainer))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("bearer {}", service.token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(review.status(), StatusCode::OK);
    for (method, path, body) in maintainer_calls(&public(&group[0].key), held, signed) {
        let mut request = service.maintainer_request(method.clone(), &path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let status = request.send().await.unwrap().status();
        assert_ne!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        assert!(
            status.is_success() || status == StatusCode::NOT_FOUND,
            "{method} {path}: {status}"
        );
    }
    assert_ne!(sorted_files(&service), before);
    assert!(
        service
            .read("useful", "reference.json")
            .contains("auth.test")
    );
}

#[tokio::test]
async fn the_maintainer_token_is_created_private_and_reused_on_restart() {
    let service = Service::start(&[]).await;
    let path = service.dir.path().join("maintainer.token");
    let text = std::fs::read_to_string(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(text, format!("{}\n", service.token));
    assert_eq!(service.token.len(), 43, "32 bytes, unpadded base64url");
    let decoded = URL_SAFE_NO_PAD.decode(&service.token).unwrap();
    assert_eq!(decoded.len(), 32);

    let restarted = service.restart(&[]).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    let status = restarted
        .http
        .post(format!("{}/release", restarted.maintainer))
        .bearer_auth(&service.token)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_short_maintainer_token_stops_startup_and_a_written_one_is_trimmed() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let path = dir.path().join("maintainer.token");
    let start = |dir: &std::path::Path| {
        let data_dir = dir.display().to_string();
        let config =
            Config::from_vars(|name| (name == "MYRIAD_DATA_DIR").then(|| data_dir.clone()))
                .unwrap();
        Filters::start(config, Arc::new(unix_now))
    };
    let short = "a-token-of-31-characters-xxxxxx";
    std::fs::write(&path, format!("{short}\n")).unwrap();
    let Err(err) = start(dir.path()) else {
        panic!("a 31-character token was accepted");
    };
    assert!(err.contains("maintainer.token"), "{err}");
    assert!(!err.contains(short), "{err}");

    let written = "a-hand-written-token-of-32-chars";
    std::fs::write(&path, format!("  {written} \n\n")).unwrap();
    let clock = Arc::new(AtomicU64::new(unix_now()));
    let service = Service::start_in(dir, clock, &[]).await;
    assert_eq!(service.token, written);
    assert_eq!(
        service
            .maintainer_request(reqwest::Method::GET, "/review")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("  {written} \n\n"),
        "an existing token file is never rewritten"
    );
}

#[tokio::test]
async fn a_ban_refuses_future_votes_and_drops_pending_ones() {
    let service = Service::start(&[]).await;
    let group = taggers(&service, &node(1), 3);
    service
        .send_all(votes(
            &service,
            &group[..1],
            "page:ban.test/1",
            "slop",
            Belongs,
        ))
        .await;
    let ban = json!({ "tagger_key": public(&group[0].key) });
    assert_eq!(
        service.maintain(reqwest::Method::POST, "/bans", ban).await,
        StatusCode::NO_CONTENT
    );
    let refused = group[0].tag("page:ban.test/2", "useful", Belongs, service.today());
    assert_eq!(service.send(&refused).await, StatusCode::FORBIDDEN);
    service
        .send_all(votes(
            &service,
            &group[1..],
            "page:ban.test/1",
            "slop",
            Belongs,
        ))
        .await;
    service.release().await;
    assert!(service.entries("slop").await.is_empty(), "2 votes left");
}

#[tokio::test]
async fn bulk_reopening_by_period_domain_and_issuer_reopens_exactly_the_matching_verdicts() {
    let service = Service::start(&[]).await;
    let first = taggers(&service, &node(1), 3);
    let second = taggers(&service, &node(2), 3);
    let day0 = service.today();
    let verdict = |taggers: &[Tagger], id: &str| votes(&service, taggers, id, "slop", Belongs);

    let mut tags = verdict(&first, "page:x.test/1");
    tags.extend(verdict(&second, "page:y.test/1"));
    service.send_all(tags).await;
    service.release().await;
    service.advance_days(2);
    let mut tags = verdict(&first, "page:x.test/2");
    tags.extend(verdict(&first, "page:y.test/2"));
    service.send_all(tags).await;
    service.release().await;
    service.advance_days(2);
    service.send_all(verdict(&second, "page:x.test/3")).await;
    service.release().await;
    let all = [
        "page:x.test/1",
        "page:y.test/1",
        "page:x.test/2",
        "page:y.test/2",
        "page:x.test/3",
    ];
    let entries = service.entries("slop").await;
    assert!(
        all.iter().all(|id| entries.contains_key(*id)),
        "{entries:?}"
    );

    assert_eq!(
        service
            .maintain(
                reqwest::Method::POST,
                "/reopen",
                json!({ "filter": "slop" })
            )
            .await,
        StatusCode::BAD_REQUEST
    );
    let day2 = day0 + 2;
    let reopened = json!({ "from_day": day2, "to_day": day2, "domains": ["y.test"] });
    assert_eq!(service.reopen(reopened).await, 1);
    assert_eq!(
        service
            .reopen(json!({ "from_day": day2, "to_day": day2 + 1 }))
            .await,
        1
    );
    let entries = service.entries("slop").await;
    assert!(!entries.contains_key("page:y.test/2") && !entries.contains_key("page:x.test/2"));
    assert_eq!(entries.len(), 3);

    assert_eq!(
        service.reopen(json!({ "issuer": public(&node(2)) })).await,
        2
    );
    assert_eq!(
        service.reopen(json!({ "issuer": public(&node(3)) })).await,
        0
    );
    service.release().await;
    let release = service.fetch("slop").await;
    assert!(release.bloom.contains("page:x.test/1"));
    for gone in &all[1..] {
        assert!(!release.bloom.contains(gone), "{gone} still released");
    }
    // A re-opened id needs a new verdict: no counts, days or issuers are left of it.
    let verdicts = service.read("slop", "verdicts.json");
    assert!(verdicts.contains("page:x.test/1") && !verdicts.contains("page:y.test/1"));
    assert_eq!(
        service
            .reopen(json!({ "filter": "slop", "id": "page:x.test/1" }))
            .await,
        1
    );
    assert!(service.entries("slop").await.is_empty());
}

#[tokio::test]
async fn anonymous_votes_form_no_verdict_and_three_put_a_page_in_review() {
    let service = Service::start(&[]).await;
    let day = service.today();
    let mut tags: Vec<common::Tag> = (0..5)
        .map(|_| anonymous("page:anon.test/1", "slop", Belongs, day))
        .collect();
    tags.extend((0..2).map(|_| anonymous("page:anon.test/2", "slop", Belongs, day)));
    service.send_all(tags).await;
    service.release().await;
    assert!(service.entries("slop").await.is_empty());
    let review = service.review().await;
    assert!(
        Service::in_review(&review, "slop", "page:anon.test/1", "reports"),
        "{review:?}"
    );
    assert_eq!(review.len(), 1, "{review:?}");
}

#[tokio::test]
async fn dismissing_a_held_tally_leaves_no_record_of_it() {
    let service = Service::start(&[]).await;
    let today = service.today();
    let group: Vec<Tagger> = (0..3u8)
        .map(|i| {
            let key = SigningKey::from_bytes(&[0x70 + i; 32]);
            Tagger::with_key(key, &fellow(&node(1), i + 1), today - 8)
        })
        .collect();
    let held = "domain:dismiss.test";
    let reported = "page:dismiss.test/reported";
    let mut tags = votes(&service, &group, held, "transphobic", Belongs);
    tags.extend((0..3).map(|_| anonymous(reported, "transphobic", Belongs, today)));
    service.send_all(tags).await;
    service.filters.persist().unwrap();
    let secret = service.filters.secrets.read().unwrap()["transphobic"];
    let refs: Vec<String> = group
        .iter()
        .map(|tagger| {
            store::encode_ref(&tags::tagger_ref(
                &secret,
                tagger.key.verifying_key().as_bytes(),
            ))
        })
        .collect();
    let authors = service.read("transphobic", "authors.json");
    assert!(
        refs.iter().all(|r| authors.contains(r.as_str())),
        "{authors}"
    );
    let review = service.review().await;
    assert!(Service::in_review(
        &review,
        "transphobic",
        held,
        "needs_high_trust"
    ));
    assert!(Service::in_review(
        &review,
        "transphobic",
        reported,
        "reports"
    ));

    let dismiss = |id: &str, filter: &str| {
        service.maintain(
            reqwest::Method::POST,
            "/review/dismiss",
            json!({ "filter": filter, "id": id }),
        )
    };
    assert_eq!(dismiss(held, "transphobic").await, StatusCode::NO_CONTENT);
    assert_eq!(
        dismiss(reported, "transphobic").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(dismiss(held, "transphobic").await, StatusCode::NOT_FOUND);
    assert_eq!(dismiss(held, "nofilter").await, StatusCode::NOT_FOUND);
    assert!(service.review().await.is_empty());
    service.release().await;
    assert!(service.entries("transphobic").await.is_empty());

    for (path, bytes) in service.files() {
        let mut needles: Vec<Vec<u8>> = refs.iter().map(|r| r.clone().into_bytes()).collect();
        for tagger in &group {
            needles.push(tagger.key.verifying_key().to_bytes().to_vec());
            needles.push(public(&tagger.key).into_bytes());
        }
        needles.push(b"dismiss.test".to_vec());
        for needle in &needles {
            assert!(
                !contains(&bytes, needle),
                "{} keeps a record of the dismissed tally",
                path.display()
            );
        }
    }
}

#[tokio::test]
async fn accepting_from_review_signs_a_held_tally_and_culls_a_vetoed_domain() {
    let service = Service::start(&[("MYRIAD_TAG_DOMAIN_CAP", "1000")]).await;
    let today = service.today();
    let group = taggers(&service, &node(1), 3);
    let accept = |filter: &str, id: &str| {
        service.maintain(
            reqwest::Method::POST,
            "/review/accept",
            json!({ "filter": filter, "id": id }),
        )
    };

    // A normal-trust removal of a listed page, accepted.
    let listed = "page:accept.test/1";
    service
        .send_all(votes(&service, &group, listed, "slop", Belongs))
        .await;
    service.release().await;
    let against = taggers(&service, &node(2), 3);
    service
        .send_all(votes(&service, &against, listed, "slop", DoesNotBelong))
        .await;
    service.release().await;
    assert!(service.entries("slop").await.contains_key(listed));
    assert_eq!(accept("slop", listed).await, StatusCode::NO_CONTENT);
    assert!(!service.entries("slop").await.contains_key(listed));
    assert_eq!(service.verdict("slop", listed)["high_trust"], true);
    assert_eq!(service.read("slop", "authors.json"), "[]");
    assert_eq!(accept("slop", listed).await, StatusCode::NOT_FOUND);

    // A contested reference entry is not accepted, only dismissed.
    let reference = "page:accept.test/reference";
    service
        .maintain(
            reqwest::Method::PUT,
            "/filters/transphobic/reference",
            json!({ "ids": [reference] }),
        )
        .await;
    service
        .send_all(votes(
            &service,
            &group,
            reference,
            "transphobic",
            DoesNotBelong,
        ))
        .await;
    assert_eq!(accept("transphobic", reference).await, StatusCode::CONFLICT);

    // A vetoed cull, accepted: culled in the next release.
    let high = Tagger::new(&node(2), today - 8);
    service.make_high(&high).await;
    let mut tags = Vec::new();
    for page in 0..100 {
        let id = format!("page:veto.test/{page}");
        tags.extend(votes(&service, &group, &id, "slop", Belongs));
    }
    tags.extend(votes(
        &service,
        &group[..2],
        "page:veto.test/100",
        "useful",
        Belongs,
    ));
    tags.push(high.tag("page:veto.test/100", "useful", Belongs, today));
    service.send_all(tags).await;
    service.release().await;
    let domain = "domain:veto.test";
    let review = service.review().await;
    assert!(Service::in_review(&review, "slop", domain, "cull_vetoed"));
    assert_eq!(accept("slop", domain).await, StatusCode::NO_CONTENT);
    assert_eq!(
        service
            .entries("slop")
            .await
            .get(domain)
            .map(String::as_str),
        Some("cull")
    );
    service.release().await;
    assert!(service.fetch("slop").await.bloom.contains(domain));
    assert!(!Service::in_review(
        &service.review().await,
        "slop",
        domain,
        "cull_vetoed"
    ));

    // Dismissing withdraws it: not culled, not in review, until the rule fires anew.
    let dismiss = json!({ "filter": "slop", "id": domain });
    assert_eq!(
        service
            .maintain(reqwest::Method::POST, "/review/dismiss", dismiss)
            .await,
        StatusCode::NO_CONTENT
    );
    assert!(!service.entries("slop").await.contains_key(domain));
    service.release().await;
    assert!(!service.fetch("slop").await.bloom.contains(domain));
    assert!(!service.review().await.iter().any(|(_, id, _)| id == domain));
    assert!(service.read("slop", "culls.json").contains("veto.test"));
    let reopen = json!({ "from_day": 0, "domains": ["veto.test"] });
    // 100 slop page verdicts and the useful one.
    assert_eq!(service.reopen(reopen).await, 101);
    service.release().await;
    assert!(!service.read("slop", "culls.json").contains("veto.test"));
}

#[tokio::test]
async fn a_label_is_created_retired_and_reopened_on_the_maintainer_port() {
    let service = Service::start(&[]).await;
    let cats = json!({
        "name": "cats", "use": "label", "title": "Cat pictures",
        "description": "Pages with pictures of cats.", "tone": "blue"
    });
    let (status, _) = service.post_text("/filters", Some(cats.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, reason) = service.post_text("/filters", Some(cats.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reason}");
    for (field, value) in [
        ("name", json!("Cats")),
        ("name", json!("a".repeat(33))),
        ("name", json!("cats-reference")),
        ("name", json!("")),
        ("use", json!("block")),
        ("tone", json!("pink")),
        ("title", json!("t".repeat(81))),
        ("description", json!("d".repeat(2_001))),
    ] {
        let mut bad = cats.clone();
        bad[field] = value;
        bad["name"] = if field == "name" {
            bad["name"].clone()
        } else {
            json!("dogs")
        };
        let (status, reason) = service.post_text("/filters", Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {reason}");
        assert!(!reason.is_empty());
    }
    let mut extra = cats.clone();
    extra["name"] = json!("dogs");
    extra["colour"] = json!("blue");
    let (status, _) = service.post_text("/filters", Some(extra)).await;
    assert!(status.is_client_error());
    let without_token = service
        .http
        .post(format!("{}/filters", service.maintainer))
        .json(&cats)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(without_token, StatusCode::UNAUTHORIZED);

    // Active at once: listed, signed, and taking tags; its first release with the next build.
    let hosted = Service::hosted(&service.all_filters().await, "cats");
    assert_eq!(
        (
            &hosted["state"],
            &hosted["use"],
            &hosted["tone"],
            hosted.get("version")
        ),
        (&json!("active"), &json!("label"), &json!("blue"), None)
    );
    let index = service.filter_index().await;
    assert!(signing::verify_filter_index(
        &index,
        &service.filters.public_key
    ));
    let listed = index
        .filters
        .iter()
        .find(|filter| filter.name == "cats")
        .unwrap();
    assert_eq!(listed.title.as_deref(), Some("Cat pictures"));
    let group = taggers(&service, &node(1), 3);
    service
        .send_all(votes(&service, &group, "page:cat.test/1", "cats", Belongs))
        .await;
    service.release().await;
    assert!(
        service
            .entries("cats")
            .await
            .contains_key("page:cat.test/1")
    );
    let version = Service::hosted(&service.all_filters().await, "cats")["version"].clone();
    assert!(version.is_u64(), "{version}");

    // Retired: out of the public index, no tags, no new release, the last one still served,
    // entries kept.
    let (status, _) = service.post_text("/filters/cats/retire", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = service.post_text("/filters/cats/retire", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "idempotent");
    assert!(
        !service
            .filter_index()
            .await
            .filters
            .iter()
            .any(|filter| filter.name == "cats")
    );
    let tag = group[0].tag("page:cat.test/2", "cats", Belongs, service.today());
    assert_eq!(service.send(&tag).await, StatusCode::BAD_REQUEST);
    service.clock.fetch_add(10, Ordering::SeqCst);
    service.release().await;
    let hosted = Service::hosted(&service.all_filters().await, "cats");
    assert_eq!(
        (&hosted["state"], &hosted["version"]),
        (&json!("retired"), &version)
    );
    let manifest = reqwest::get(format!("{}/filters/cats/manifest", service.public))
        .await
        .unwrap();
    assert_eq!(manifest.status(), StatusCode::OK);
    assert!(
        service
            .read("cats", "verdicts.json")
            .contains("page:cat.test/1")
    );

    // Kept across a restart; reopened, it takes tags and builds releases again.
    let restarted = service.restart(&[]).await;
    let hosted = Service::hosted(&restarted.all_filters().await, "cats");
    assert_eq!(
        (&hosted["state"], &hosted["version"]),
        (&json!("retired"), &version)
    );
    let (status, _) = restarted.post_text("/filters/cats/reopen", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        restarted
            .filter_index()
            .await
            .filters
            .iter()
            .any(|filter| filter.name == "cats")
    );
    let tag = group[0].tag("page:cat.test/2", "cats", Belongs, restarted.today());
    assert_eq!(restarted.send(&tag).await, StatusCode::ACCEPTED);
    restarted.clock.fetch_add(10, Ordering::SeqCst);
    restarted.release().await;
    let reopened = Service::hosted(&restarted.all_filters().await, "cats")["version"].clone();
    assert!(reopened.as_u64() > version.as_u64(), "{reopened} {version}");

    // Block filters are configuration; unknown filters are 404.
    let (status, reason) = restarted.post_text("/filters/slop/retire", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reason}");
    let (status, _) = restarted.post_text("/filters/nosuch/reopen", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let slop = Service::hosted(&restarted.all_filters().await, "slop");
    assert_eq!(
        (&slop["use"], &slop["state"]),
        (&json!("block"), &json!("active"))
    );
}

#[tokio::test]
async fn a_maintainer_edits_a_filters_title_description_criteria_and_tone_and_the_index_is_signed_anew()
 {
    let service = Service::start(&[("MYRIAD_FILTERS_META", &meta_file())]).await;
    let put = |path: &str, body: Value| {
        service
            .maintainer_request(reqwest::Method::PUT, path)
            .json(&body)
            .send()
    };
    let before = service.filter_index().await;
    assert_eq!(before.filters[2].title.as_deref(), Some("Transphobic"));
    let edit = json!({
        "title": " Transphobic content ", "description": "Pages that deny trans people.",
        "criteria": "", "tone": "purple"
    });
    let response = put("/filters/transphobic/meta", edit.clone())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let index = service.filter_index().await;
    assert!(signing::verify_filter_index(
        &index,
        &service.filters.public_key
    ));
    let edited = &index.filters[2];
    assert_eq!(
        (
            edited.title.as_deref(),
            edited.description.as_deref(),
            edited.criteria.as_deref(),
            edited.tone.as_deref()
        ),
        (
            Some("Transphobic content"),
            Some("Pages that deny trans people."),
            None,
            Some("purple")
        )
    );
    // A block filter's description is editable too; nothing else about it changes.
    let block = json!({ "title": "Slop", "description": "SEO and AI slop.", "tone": "" });
    let response = put("/filters/slop/meta", block).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let slop = Service::hosted(&service.all_filters().await, "slop");
    assert_eq!(
        (&slop["use"], &slop["description"], slop.get("tone")),
        (&json!("block"), &json!("SEO and AI slop."), None)
    );
    // Kept across a restart.
    let restarted = service.restart(&[]).await;
    let index = restarted.filter_index().await;
    assert_eq!(
        index.filters[2].title.as_deref(),
        Some("Transphobic content")
    );
    // Refusals: an unknown filter, a bad tone, a long title, an unknown field, no token.
    let put = |path: &str, body: Value| {
        restarted
            .maintainer_request(reqwest::Method::PUT, path)
            .json(&body)
            .send()
    };
    let response = put("/filters/nosuch/meta", edit.clone()).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    for (field, value) in [
        ("tone", json!("pink")),
        ("title", json!("t".repeat(81))),
        ("criteria", json!("c".repeat(2_001))),
    ] {
        let mut bad = edit.clone();
        bad[field] = value;
        let response = put("/filters/transphobic/meta", bad).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{field}");
    }
    let mut extra = edit.clone();
    extra["name"] = json!("other");
    let response = put("/filters/transphobic/meta", extra).await.unwrap();
    assert!(response.status().is_client_error());
    let without_token = restarted
        .http
        .put(format!("{}/filters/transphobic/meta", restarted.maintainer))
        .json(&edit)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(without_token, StatusCode::UNAUTHORIZED);
}
