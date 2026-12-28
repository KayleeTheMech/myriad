use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::response::IntoResponse;
use reqwest::StatusCode;
use serde_json::{Value, json};

use common::TagDirection::Belongs;

use super::*;
use crate::testutil::{Service, fellow, node, public, taggers, votes};

/// Page ids by the nodes holding them; `self` is the engine's own index.
type Holdings = Arc<Mutex<BTreeMap<String, Vec<String>>>>;

#[test]
fn three_in_five_confirm_a_cull_and_a_sample_draws_distinct_pages() {
    assert!(confirms(3, 5) && confirms(5, 5) && !confirms(2, 5));
    assert!(confirms(1, 1) && !confirms(0, 1) && !confirms(0, 0));
    assert!(confirms(2, 3) && !confirms(1, 3));
    let pages: Vec<String> = (0..20).map(|n| format!("page:a.test/{n}")).collect();
    let mut drawn = sample(pages, SAMPLE_PAGES);
    assert_eq!(drawn.len(), SAMPLE_PAGES);
    drawn.sort();
    drawn.dedup();
    assert_eq!(drawn.len(), SAMPLE_PAGES);
    assert_eq!(sample(vec!["page:b.test/".into()], 5).len(), 1);
}

#[tokio::test]
async fn answers_of_the_nodes_own_services_are_read_up_to_a_cap() {
    let router = axum::Router::new().route(
        "/big",
        axum::routing::get(|| async { format!("[\"{}\"]", "x".repeat(4_000)) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let get = || async { reqwest::get(format!("http://{addr}/big")).await.unwrap() };
    let err = read_json::<Vec<String>>(get().await, 1_000)
        .await
        .unwrap_err();
    assert!(err.contains("larger than 1000 bytes"), "{err}");
    let read: Vec<String> = read_json(get().await, 10_000).await.unwrap();
    assert_eq!(read[0].len(), 4_000);
}

#[tokio::test]
async fn votes_on_a_page_no_node_holds_form_no_verdict() {
    let holdings: Holdings = Arc::new(Mutex::new(BTreeMap::from([(
        "crawled.test/1".to_owned(),
        vec!["self".to_owned()],
    )])));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let engine = fake_evidence_engine(holdings.clone(), asked.clone()).await;
    let service = Service::start(&[("MYRIAD_EVIDENCE_ENGINE_URL", &engine)]).await;
    let group = taggers(&service, &node(1), 3);
    let mut tags = votes(&service, &group, "page:crawled.test/1", "slop", Belongs);
    tags.extend(votes(
        &service,
        &group,
        "page:made-up.test/1",
        "slop",
        Belongs,
    ));
    tags.extend(votes(
        &service,
        &group[..1],
        "page:single.test/1",
        "slop",
        Belongs,
    ));
    service.send_all(tags).await;
    service.release().await;
    let entries = service.entries("slop").await;
    assert!(entries.contains_key("page:crawled.test/1"));
    assert!(!entries.contains_key("page:made-up.test/1"));
    assert_eq!(service.held("slop", "page:made-up.test/1"), (3, 0));
    // One batch, of the tallies that reach a verdict only, without the `page:` prefix.
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0]["ids"], json!(["crawled.test/1", "made-up.test/1"]));
    }

    // Once the node crawled it, the tally waiting for it becomes a verdict.
    holdings
        .lock()
        .unwrap()
        .insert("made-up.test/1".into(), vec!["self".into()]);
    service.release().await;
    assert!(
        service
            .entries("slop")
            .await
            .contains_key("page:made-up.test/1")
    );
    assert_eq!(asked.lock().unwrap()[1]["ids"], json!(["made-up.test/1"]));
    // An unreachable engine lets no new page verdict through.
    let unreachable = service
        .restart(&[("MYRIAD_EVIDENCE_ENGINE_URL", "http://127.0.0.1:9")])
        .await;
    unreachable
        .send_all(votes(
            &unreachable,
            &group,
            "page:crawled.test/2",
            "slop",
            Belongs,
        ))
        .await;
    unreachable.release().await;
    assert!(
        !unreachable
            .entries("slop")
            .await
            .contains_key("page:crawled.test/2")
    );
}

/// A stand-in for the node's crawler: `POST /verify` passes the URLs `present` holds and fails
/// the others; each request is recorded.
async fn fake_crawler(
    present: Arc<Mutex<Vec<String>>>,
    asked: Arc<Mutex<Vec<common::VerifyRequest>>>,
) -> String {
    let router = axum::Router::new().route(
        "/verify",
        axum::routing::post(
            move |axum::Json(request): axum::Json<common::VerifyRequest>| {
                let pass = present.lock().unwrap().contains(&request.url);
                asked.lock().unwrap().push(request);
                async move {
                    axum::Json(if pass {
                        common::VerifyOutcome::Pass
                    } else {
                        common::VerifyOutcome::Fail
                    })
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_domain_is_culled_only_once_a_sample_fetch_holds_its_pages() {
    let present = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let crawler = fake_crawler(present.clone(), asked.clone()).await;
    let service = Service::start(&[
        ("MYRIAD_EVIDENCE_CRAWLER_URL", &crawler),
        ("MYRIAD_CULL_MIN_PAGES", "10"),
    ])
    .await;
    let group = taggers(&service, &node(1), 3);
    let mut tags = Vec::new();
    for domain in ["missing.test", "half.test"] {
        for page in 0..10 {
            let id = format!("page:{domain}/{page}");
            tags.extend(votes(&service, &group, &id, "slop", Belongs));
        }
    }
    service.send_all(tags).await;
    // Two `half.test` pages exist, over http: at most two of a sample pass, fewer than three in
    // five; no `missing.test` page exists yet.
    present
        .lock()
        .unwrap()
        .extend((0..2).map(|page| format!("http://half.test/{page}")));
    service.release().await;
    let entries = service.entries("slop").await;
    assert!(!entries.contains_key("domain:missing.test"));
    assert!(!entries.contains_key("domain:half.test"));
    let review = service.review().await;
    for domain in ["domain:missing.test", "domain:half.test"] {
        assert!(
            Service::in_review(&review, "slop", domain, "cull_unconfirmed"),
            "{review:?}"
        );
    }
    {
        let asked = asked.lock().unwrap();
        // Five pages a domain, each over https and then http, as existence checks.
        assert_eq!(asked.len(), 2 * 5 * 2, "{asked:?}");
        assert!(
            asked
                .iter()
                .all(|request| request.exists && request.terms.is_empty())
        );
    }

    // The pages are there now: the next build samples again and culls.
    present
        .lock()
        .unwrap()
        .extend((0..10).map(|page| format!("https://missing.test/{page}")));
    service.release().await;
    let entries = service.entries("slop").await;
    assert_eq!(
        entries.get("domain:missing.test").map(String::as_str),
        Some("cull")
    );
    assert!(!entries.contains_key("domain:half.test"));
    assert!(
        service
            .read("slop", "culls.json")
            .contains("domain:missing.test")
    );
    // A confirmed domain is not fetched again.
    let before = asked.lock().unwrap().len();
    service.release().await;
    let fetched_again: Vec<String> = asked.lock().unwrap()[before..]
        .iter()
        .map(|request| request.url.clone())
        .filter(|url| url.contains("missing.test"))
        .collect();
    assert!(fetched_again.is_empty(), "{fetched_again:?}");

    // The maintainer can accept a held cull, as a vetoed one.
    let accepted = service
        .maintain(
            reqwest::Method::POST,
            "/review/accept",
            json!({ "filter": "slop", "id": "domain:half.test" }),
        )
        .await;
    assert_eq!(accepted, StatusCode::NO_CONTENT);
    service.release().await;
    assert!(
        service
            .entries("slop")
            .await
            .contains_key("domain:half.test")
    );
}

#[tokio::test]
async fn a_crawler_that_never_answers_ends_the_sample_round_at_its_first_timeout() {
    // Accepts connections and keeps them open without a reply.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let crawler = format!("http://{}", listener.local_addr().unwrap());
    let accepted = Arc::new(Mutex::new(0usize));
    let counter = accepted.clone();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            *counter.lock().unwrap() += 1;
            held.push(stream);
        }
    });
    let service = Service::start(&[
        ("MYRIAD_EVIDENCE_CRAWLER_URL", &crawler),
        ("MYRIAD_CULL_MIN_PAGES", "10"),
    ])
    .await;
    let group = taggers(&service, &node(1), 3);
    let mut tags = Vec::new();
    for domain in ["one.test", "two.test"] {
        for page in 0..10 {
            let id = format!("page:{domain}/{page}");
            tags.extend(votes(&service, &group, &id, "slop", Belongs));
        }
    }
    service.send_all(tags).await;
    let started = std::time::Instant::now();
    gather_within(&service.filters, Duration::from_millis(300)).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(*accepted.lock().unwrap(), 1);
}

/// A stand-in for the node's engine: `POST /evidence` answers the ids held by its own index or
/// a node not in `exclude`; each request is recorded.
async fn fake_evidence_engine(holdings: Holdings, asked: Arc<Mutex<Vec<Value>>>) -> String {
    let router = axum::Router::new().route(
        "/evidence",
        axum::routing::post(move |axum::Json(ask): axum::Json<Value>| {
            asked.lock().unwrap().push(ask.clone());
            let holdings = holdings.lock().unwrap().clone();
            let exclude: Vec<String> = serde_json::from_value(ask["exclude"].clone()).unwrap();
            let ids: Vec<String> = serde_json::from_value(ask["ids"].clone()).unwrap();
            let known: Vec<String> = ids
                .into_iter()
                .filter(|id| {
                    holdings.get(id).is_some_and(|holders| {
                        holders
                            .iter()
                            .any(|holder| holder == "self" || !exclude.contains(holder))
                    })
                })
                .collect();
            async move { axum::Json(json!({ "known": known })) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

/// An engine holding every id it is asked about, each reported by `reporters` peers, that
/// refuses a body of more than `most` ids with 413; it notes each request's id count.
async fn crowded_engine(reporters: usize, most: usize, sizes: Arc<Mutex<Vec<usize>>>) -> String {
    let router = axum::Router::new().route(
        "/evidence",
        axum::routing::post(move |axum::Json(ask): axum::Json<EvidenceRequest>| {
            sizes.lock().unwrap().push(ask.ids.len());
            let key = "k".repeat(43);
            let by: BTreeMap<String, Vec<String>> = ask
                .ids
                .iter()
                .map(|id| (id.clone(), vec![key.clone(); reporters]))
                .collect();
            let answer = Evidence {
                known: ask.ids.clone(),
                by,
            };
            async move {
                if ask.ids.len() > most {
                    return StatusCode::PAYLOAD_TOO_LARGE.into_response();
                }
                axum::Json(answer).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

/// A legal answer grows with the peers the engine names, which only the engine knows, and a
/// request with the ids' escaping: a batch whose answer passes the cap, or whose body the
/// engine refuses as too large, is asked again in halves.
#[tokio::test]
async fn a_batch_whose_answer_or_request_is_too_large_is_asked_again_in_halves() {
    let http = reqwest::Client::new();
    let ids: Vec<String> = (0..KNOWN_BATCH)
        .map(|n| format!("page:big.test/{n}"))
        .collect();
    let exclude = BTreeSet::new();
    // 100 reporters per id: about 4.6 MB for the whole batch, over the 4 MiB cap.
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let engine = crowded_engine(100, usize::MAX, sizes.clone()).await;
    let mut found = Vec::new();
    known_in_batches(&http, &engine, &ids, &exclude, &mut found)
        .await
        .unwrap();
    assert_eq!(found, ids);
    assert_eq!(*sizes.lock().unwrap(), [1_000, 500, 500]);

    // A body the engine refuses as too large.
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let engine = crowded_engine(1, 300, sizes.clone()).await;
    let mut found = Vec::new();
    known_in_batches(&http, &engine, &ids, &exclude, &mut found)
        .await
        .unwrap();
    assert_eq!(found, ids);
    assert_eq!(
        *sizes.lock().unwrap(),
        [1_000, 500, 250, 250, 500, 250, 250]
    );

    // A body over the engine's cap, from quotes JSON doubles, is split before it is sent.
    let quoted: Vec<String> = (0..KNOWN_BATCH)
        .map(|n| format!("page:q.test/{n}/{}", "\"".repeat(1_500)))
        .collect();
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let engine = crowded_engine(1, usize::MAX, sizes.clone()).await;
    let mut found = Vec::new();
    known_in_batches(&http, &engine, &quoted, &exclude, &mut found)
        .await
        .unwrap();
    assert_eq!(found, quoted);
    assert_eq!(*sizes.lock().unwrap(), [500, 500]);

    // An engine that refuses even one id: a failure, after a bounded number of requests.
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let engine = crowded_engine(1, 0, sizes.clone()).await;
    let mut found = Vec::new();
    known_in_batches(&http, &engine, &ids[..2], &exclude, &mut found)
        .await
        .unwrap_err();
    assert!(found.is_empty());
    assert_eq!(*sizes.lock().unwrap(), [2, 1]);
}

#[tokio::test]
async fn a_page_held_only_by_its_voters_nodes_forms_no_verdict_and_one_held_by_a_third_does() {
    let group_issuers = [node(1), fellow(&node(1), 1), fellow(&node(1), 2)];
    let holdings: Holdings = Arc::new(Mutex::new(BTreeMap::from([
        (
            "own.test/1".to_owned(),
            vec![public(&group_issuers[0]), public(&group_issuers[1])],
        ),
        ("third.test/1".to_owned(), vec![public(&node(2))]),
        ("index.test/1".to_owned(), vec!["self".to_owned()]),
    ])));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let engine = fake_evidence_engine(holdings.clone(), asked.clone()).await;
    let service = Service::start(&[("MYRIAD_EVIDENCE_ENGINE_URL", &engine)]).await;
    let group = taggers(&service, &node(1), 3);
    let mut tags = Vec::new();
    for id in ["page:own.test/1", "page:third.test/1", "page:index.test/1"] {
        tags.extend(votes(&service, &group, id, "slop", Belongs));
    }
    service.send_all(tags).await;
    service.release().await;
    let entries = service.entries("slop").await;
    assert!(!entries.contains_key("page:own.test/1"));
    assert!(entries.contains_key("page:third.test/1"));
    assert!(entries.contains_key("page:index.test/1"));
    assert_eq!(service.held("slop", "page:own.test/1"), (3, 0));
    // One request for the three tallies of the same issuers, ids without `page:`.
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        let mut exclude: Vec<String> = group_issuers.iter().map(public).collect();
        exclude.sort();
        assert_eq!(asked[0]["exclude"], json!(exclude));
        assert_eq!(
            asked[0]["ids"],
            json!(["index.test/1", "own.test/1", "third.test/1"])
        );
    }
    // Once a third node holds it, the waiting tally forms.
    holdings
        .lock()
        .unwrap()
        .get_mut("own.test/1")
        .unwrap()
        .push(public(&node(2)));
    service.release().await;
    assert!(
        service
            .entries("slop")
            .await
            .contains_key("page:own.test/1")
    );
}
