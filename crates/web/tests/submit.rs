use std::sync::{Arc, Mutex};

use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use common::test_support::serve as spawn;
use sha2::{Digest, Sha256};

/// A crawler that answers `/seeds` with `status` and records the URLs it was sent.
async fn crawler(status: StatusCode) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .route(
            "/seeds",
            post(
                move |State(seen): State<Arc<Mutex<Vec<String>>>>,
                      Json(body): Json<serde_json::Value>| async move {
                    seen.lock()
                        .unwrap()
                        .push(body["url"].as_str().unwrap().to_owned());
                    status
                },
            ),
        )
        .with_state(seen.clone());
    (spawn(router).await, seen)
}

async fn web(config: web::Config) -> String {
    spawn(web::app(&config, None).unwrap()).await
}

fn config(crawler: &str, bits: u32, per_hour: u64) -> web::Config {
    let vars = |name: &str| match name {
        "MYRIAD_SUBMIT_BITS" => Some(bits.to_string()),
        "MYRIAD_SUBMIT_PER_HOUR" => Some(per_hour.to_string()),
        "MYRIAD_ENGINE_URL" => Some("http://127.0.0.1:1".to_owned()),
        "MYRIAD_CRAWLER_URL" => Some(crawler.to_owned()),
        _ => None,
    };
    web::Config::from_vars(vars).unwrap()
}

fn leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0;
    for byte in bytes {
        if *byte == 0 {
            bits += 8;
        } else {
            return bits + byte.leading_zeros();
        }
    }
    bits
}

/// What the browser does: a nonce giving the challenge's difficulty.
fn solve(challenge: &str) -> String {
    let bits: u32 = challenge.split('.').nth(2).unwrap().parse().unwrap();
    (0u64..)
        .map(|n| n.to_string())
        .find(|n| leading_zero_bits(&Sha256::digest(format!("{challenge}{n}"))) >= bits)
        .unwrap()
}

async fn get_body(web: &str, path: &str) -> String {
    reqwest::get(format!("{web}{path}"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

async fn challenge(web: &str) -> String {
    let page = get_body(web, "/submit").await;
    let rest = page.split(r#"name="challenge" value=""#).nth(1).unwrap();
    rest.split('"').next().unwrap().to_owned()
}

async fn post_answer(web: &str, url: &str, challenge: &str, nonce: &str) -> (StatusCode, String) {
    let encode = |text: &str| -> String {
        text.bytes()
            .map(|b| match b {
                b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    let body = format!(
        "url={}&challenge={}&nonce={}",
        encode(url),
        encode(challenge),
        encode(nonce)
    );
    let response = reqwest::Client::new()
        .post(format!("{web}/submit"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .unwrap();
    let status = StatusCode::from_u16(response.status().as_u16()).unwrap();
    (status, response.text().await.unwrap())
}

async fn submit(web: &str, url: &str) -> (StatusCode, String) {
    let challenge = challenge(web).await;
    post_answer(web, url, &challenge, &solve(&challenge)).await
}

#[tokio::test]
async fn every_page_links_to_submit_and_about_and_the_operators_links_show_only_when_set() {
    let bare = web(web::Config::new("http://127.0.0.1:1", "http://127.0.0.1:1")).await;
    for path in ["/", "/about", "/submit"] {
        let page = get_body(&bare, path).await;
        assert!(
            page.contains(r#"<a href="/submit">Index your webpage</a>"#),
            "{path}"
        );
        assert!(
            page.contains(r#"<a href="/about">About this project</a>"#),
            "{path}"
        );
        assert!(!page.contains("Project on GitHub"), "{path}");
        assert!(!page.contains("Contact:"), "{path}");
    }
    let about = get_body(&bare, "/about").await;
    assert!(about.contains("experiment"));

    let vars = |name: &str| match name {
        "MYRIAD_PROJECT_URL" => Some("https://github.com/example/myriad".to_owned()),
        "MYRIAD_OPERATOR_CONTACT" => Some("ops@example.org".to_owned()),
        _ => None,
    };
    let set = web(web::Config::from_vars(vars).unwrap()).await;
    for path in ["/", "/about"] {
        let page = get_body(&set, path).await;
        assert!(
            page.contains(r#"<a href="https://github.com/example/myriad">Project on GitHub</a>"#),
            "{path}"
        );
        assert!(
            page.contains(r#"<a href="mailto:ops@example.org">Contact: ops@example.org</a>"#),
            "{path}"
        );
    }
    let text =
        |name: &str| (name == "MYRIAD_OPERATOR_CONTACT").then(|| "ask <at> the stand".to_owned());
    let plain = web(web::Config::from_vars(text).unwrap()).await;
    let page = get_body(&plain, "/").await;
    assert!(
        page.contains("<span>Contact: ask &#60;at&#62; the stand</span>"),
        "{page}"
    );
}

#[test]
fn a_project_url_that_is_not_a_web_address_fails_the_settings() {
    let err = web::Config::from_vars(|name| {
        (name == "MYRIAD_PROJECT_URL").then(|| "javascript:alert(1)".to_owned())
    })
    .unwrap_err();
    assert!(err.starts_with("MYRIAD_PROJECT_URL"), "{err}");
}

#[tokio::test]
async fn the_submit_page_loads_the_worker_script_from_the_service_and_needs_javascript() {
    let web = web(config("http://127.0.0.1:1", 4, 3)).await;
    let page = get_body(&web, "/submit").await;
    assert!(page.contains(r#"<script src="/static/js/submit.js" defer></script>"#));
    assert!(page.contains("JavaScript is needed to submit"));
    assert!(page.contains("disabled"));
    let response = reqwest::get(format!("{web}/static/js/submit.js"))
        .await
        .unwrap();
    assert_eq!(
        response.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    // The worker is allowed by name, not by the fallback to script-src.
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap();
    assert!(
        csp.contains("script-src 'self'") && csp.contains("worker-src 'self'"),
        "{csp}"
    );
}

#[tokio::test]
async fn a_solved_challenge_posts_the_url_to_the_crawler_and_a_replay_is_declined() {
    let (crawler, seen) = crawler(StatusCode::ACCEPTED).await;
    let web = web(config(&crawler, 4, 10)).await;
    let challenge = challenge(&web).await;
    let nonce = solve(&challenge);
    let (status, page) = post_answer(&web, "https://example.org/", &challenge, &nonce).await;
    assert_eq!(status, 200);
    assert!(page.contains("Queued"), "{page}");
    assert_eq!(*seen.lock().unwrap(), ["https://example.org/"]);
    let (status, page) = post_answer(&web, "https://example.org/again", &challenge, &nonce).await;
    assert_eq!(status, 400);
    assert!(page.contains("challenge"), "{page}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_wrong_answer_or_a_missing_url_never_reaches_the_crawler() {
    let (crawler, seen) = crawler(StatusCode::ACCEPTED).await;
    let web = web(config(&crawler, 12, 10)).await;
    let challenge = challenge(&web).await;
    let right = solve(&challenge);
    let wrong = (0u64..)
        .map(|n| n.to_string())
        .find(|n| leading_zero_bits(&Sha256::digest(format!("{challenge}{n}"))) < 12)
        .unwrap();
    let (status, page) = post_answer(&web, "https://example.org/", &challenge, &wrong).await;
    assert_eq!(status, 400);
    assert!(page.contains("answer"), "{page}");
    let (status, _) = post_answer(&web, "  ", &challenge, &right).await;
    assert_eq!(status, 400);
    assert!(seen.lock().unwrap().is_empty());
    // Neither attempt used the challenge up.
    let (status, _) = post_answer(&web, "https://example.org/", &challenge, &right).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn the_hourly_limit_holds_and_the_crawlers_refusals_show_on_the_page() {
    let (crawler_ok, seen) = crawler(StatusCode::ACCEPTED).await;
    let web_ok = web(config(&crawler_ok, 1, 2)).await;
    for _ in 0..2 {
        assert_eq!(submit(&web_ok, "https://example.org/").await.0, 200);
    }
    let (status, page) = submit(&web_ok, "https://example.org/").await;
    assert_eq!(status, 429);
    assert!(page.contains("Too many submissions"), "{page}");
    assert_eq!(seen.lock().unwrap().len(), 2);

    let (refusing, _) = crawler(StatusCode::BAD_REQUEST).await;
    let (status, page) = submit(&web(config(&refusing, 1, 3)).await, "ftp://example.org/").await;
    assert_eq!(status, 400);
    assert!(page.contains("Refused"), "{page}");

    let (busy, _) = crawler(StatusCode::SERVICE_UNAVAILABLE).await;
    let (status, page) = submit(&web(config(&busy, 1, 3)).await, "https://example.org/").await;
    assert_eq!(status, 503);
    assert!(page.contains("busy"), "{page}");

    let down = web(config("http://127.0.0.1:1", 1, 3)).await;
    let (status, page) = submit(&down, "https://example.org/").await;
    assert_eq!(status, 502);
    assert!(page.contains("not reachable"), "{page}");
}

#[tokio::test]
async fn the_next_challenge_is_one_bit_harder_after_an_accepted_submission() {
    let (crawler, _) = crawler(StatusCode::ACCEPTED).await;
    let web = web(config(&crawler, 3, 10)).await;
    let bits = |challenge: &str| challenge.split('.').nth(2).unwrap().to_owned();
    assert_eq!(bits(&challenge(&web).await), "3");
    submit(&web, "https://example.org/").await;
    assert_eq!(bits(&challenge(&web).await), "4");
}

#[tokio::test]
async fn an_uncrawlable_address_is_refused_before_the_proof_is_used_or_the_crawler_asked() {
    let (crawler, seen) = crawler(StatusCode::ACCEPTED).await;
    let web = web(config(&crawler, 4, 1)).await;
    let challenge = challenge(&web).await;
    let nonce = solve(&challenge);
    for bad in [
        "ftp://example.org/",
        "https://localhost/",
        "http://127.0.0.1:29172/seeds",
        "https://user:pw@example.org/",
    ] {
        let (status, page) = post_answer(&web, bad, &challenge, &nonce).await;
        assert_eq!(status, 400, "{bad}");
        assert!(page.contains("Refused"), "{bad}: {page}");
    }
    assert!(seen.lock().unwrap().is_empty());
    // The same proof still serves a good address, and the hourly slot was untouched.
    let (status, _) = post_answer(&web, "https://example.org/", &challenge, &nonce).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn a_submission_the_crawler_did_not_queue_does_not_count_against_the_limits() {
    let (refusing, _) = crawler(StatusCode::BAD_REQUEST).await;
    let (busy, _) = crawler(StatusCode::SERVICE_UNAVAILABLE).await;
    for (crawler, expected) in [
        (refusing.as_str(), 400),
        (busy.as_str(), 503),
        ("http://127.0.0.1:1", 502),
    ] {
        // One an hour and one a day: a counted failure would turn the second into a 429.
        let mut config = config(crawler, 1, 1);
        config.submit_per_day = 1;
        let web = web(config).await;
        for _ in 0..3 {
            assert_eq!(submit(&web, "https://example.org/").await.0, expected);
        }
        // The failed proof is spent: it cannot be sent to the crawler again.
        let challenge = challenge(&web).await;
        let nonce = solve(&challenge);
        assert_eq!(
            post_answer(&web, "https://example.org/", &challenge, &nonce)
                .await
                .0,
            expected
        );
        let (status, page) = post_answer(&web, "https://example.org/", &challenge, &nonce).await;
        assert_eq!(status, 400, "{page}");
        assert!(page.contains("answered already"), "{page}");
    }
}

#[tokio::test]
async fn a_queued_submission_counts_and_a_declined_one_changes_nothing() {
    let (crawler, seen) = crawler(StatusCode::ACCEPTED).await;
    let mut config = config(&crawler, 1, 1);
    config.submit_per_day = 1;
    let web = web(config).await;
    assert_eq!(submit(&web, "https://example.org/").await.0, 200);
    for _ in 0..3 {
        assert_eq!(submit(&web, "https://example.org/").await.0, 429);
    }
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_overlong_nonce_is_declined_and_an_oversized_body_is_cut_off() {
    let (crawler, seen) = crawler(StatusCode::ACCEPTED).await;
    let web = web(config(&crawler, 1, 3)).await;
    let challenge = challenge(&web).await;
    let long = "1".repeat(21);
    let (status, page) = post_answer(&web, "https://example.org/", &challenge, &long).await;
    assert_eq!(status, 400);
    assert!(page.contains("answer"), "{page}");
    let huge = "1".repeat(64 * 1024 - 1_000);
    let (status, _) = post_answer(&web, "https://example.org/", &challenge, &huge).await;
    assert_eq!(status, 413);
    assert!(seen.lock().unwrap().is_empty());
    let (status, _) =
        post_answer(&web, "https://example.org/", &challenge, &solve(&challenge)).await;
    assert_eq!(status, 200);
}
