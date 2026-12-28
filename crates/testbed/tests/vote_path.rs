//! A vote from the browser path to a label that other nodes hold (`ARCHITECTURE.md`, "A vote, from
//! the browser to a label on another node"). Run only by the extra phase of
//! `make feature-test`, which restarts filters-1 with `MYRIAD_TAG_PROBATION_DAYS=0`: a
//! certificate the engine issues today is otherwise in probation for 7 days and no verdict can
//! form from it.
//!
//! Observed: three users registered on node 1 each send a vote on one page for `transphobic`, signed
//! with their tagger key under their certificate and held by node 1's engine, which sends it to
//! filters-1 itself; two votes (below `MYRIAD_VERDICT_MIN_VOTES`) leave the page out of the next
//! release, the third puts it in as a verdict; node 1 then badges the page `transphobic` in its
//! search, and node 2's index ranks it down by its disfavor use of that filter. Node 2 badges it
//! too: every filter but a block filter badges (`Lookup::labels`); the test does not check node
//! 2's badge.
//! The third vote goes through node 1's web as the browser script sends it: the user logs in at
//! `/account/login` (session cookie), the tag form and its CSRF token are read from a results
//! page, the tag is signed in Rust over the bytes `tagger.js` signs (the host's filter name, the
//! page id, the direction, today) and posted to `/tag` with the header token, as `tagging.js`'s
//! `postTag` does. Observed: the web answers 200 with the engine's hold in `X-Tag-Send-At`, the
//! engine queues the tag under that user with exactly that signature, sends it, and the vote
//! counts toward the verdict.
//! A second test sends three votes through the web's consent path instead: the plain "belongs"
//! form queues the tag unsigned and answers with the consent page, which lists it with its wire
//! fields and token and sends nothing, and the Confirm with certificate and signatures makes the
//! web answer that the vote was signed and sent; the three signed votes then make a verdict.
//! Not observed: the JavaScript itself (its WebCrypto signing and DOM handling are reproduced
//! in Rust, so a drift between them and this test is not caught), the forwarded client address
//! (the engine limits per address; not asserted), and the number of votes a page needs beyond
//! the minimum of 3.

mod support;

use std::time::Duration;

use reqwest::StatusCode;
use scraper::{Html, Selector};
use serde_json::{Value, json};

use common::{Certificate, IngestDocument, Language, SearchResponse, Tag, TagDirection, signing};

use support::taggers::{engines_have, entries, eventually, page_id, release};
use support::users::{User, compose, post, register};
use support::{Node, client, node};

const FILTER: &str = "transphobic";
/// A filter the priming vote goes to, so it does not touch `FILTER` and stays below the minimum.
const PRIME_FILTER: &str = "trans-friendly";
const HOLD_SECS: u64 = 3;
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Fails unless filters-1 runs with probation 0: the phase of the Makefile sets it, a plain
/// `cargo test --ignored` does not.
fn require_no_probation() {
    let config = compose(&["exec", "-T", "filters-1", "filters", "config"]);
    assert!(
        config.contains("tag_probation_days = \"0\""),
        "filters-1 is in probation; run `make feature-test` (its vote-path phase restarts filters-1 \
         with MYRIAD_TAG_PROBATION_DAYS=0):\n{config}"
    );
}

/// The queued tag of `url` signed as the browser signs it: the key over `Tag::signed_bytes` with
/// today's day, and the certificate, in the fields of `POST /tags`.
fn signed_fields(user: &User, certificate: &Certificate, url: &str, filter: &str) -> Value {
    let mut tag = Tag {
        id: page_id(url),
        filter: filter.to_owned(),
        direction: TagDirection::Belongs,
        day: common::today(),
        certificate: None,
        signature: None,
    };
    let signature = signing::sign(&user.key, &tag.signed_bytes());
    tag.signature = Some(signature.clone());
    json!({
        "url": url,
        "filter": filter,
        "action": "belongs",
        "user": user.name,
        "day": tag.day,
        "certificate": certificate,
        "signature": signature,
        "hold_secs": HOLD_SECS,
    })
}

async fn tag(body: Value) -> Value {
    let (status, text) = post("/tags", body).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// The user's pending groups: (maintainer, number of queued tags).
async fn pending(user: &User) -> Vec<(String, usize)> {
    let url = format!("{}/tags/pending?user={}", node(1).engine(), user.name);
    let groups: Value = support::json(client().get(url)).await;
    groups
        .as_array()
        .unwrap()
        .iter()
        .map(|group| {
            let tags = group["tags"].as_array().unwrap().len();
            (group["maintainer"].as_str().unwrap().to_owned(), tags)
        })
        .collect()
}

/// The first vote of a user waits for the consent dialog; its Confirm is an empty submission,
/// which also sends the queued priming vote.
async fn consent(user: &User, certificate: &Certificate) {
    let url = format!(
        "http://blog.test:29900/vote-path-prime-{}",
        signing::nonce()
    );
    let answer = tag(signed_fields(user, certificate, &url, PRIME_FILTER)).await;
    assert_eq!(answer["consented"], false, "{answer}");
    let groups = pending(user).await;
    let (maintainer, _) = groups.first().expect("the priming vote is queued");
    let (status, text) = post(
        "/tags/submit",
        json!({ "maintainer": maintainer, "user": user.name }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(pending(user).await.is_empty());
}

/// One user's held vote on `url`: queued with a send time, still queued right after, gone
/// from the queue once the engine has sent it.
async fn vote(user: &User, certificate: &Certificate, url: &str) {
    let answer = tag(signed_fields(user, certificate, url, FILTER)).await;
    assert_eq!(answer["consented"], true, "{answer}");
    assert!(answer["send_at"].is_u64(), "not held: {answer}");
    assert_eq!(pending(user).await.len(), 1, "the held vote is not queued");
    let sent = eventually_within(SEND_TIMEOUT, || async { pending(user).await.is_empty() }).await;
    assert!(sent, "the engine never sent {}'s held vote", user.name);
}

/// The Cookie header value of the cookies a response sets.
fn cookie_pairs(response: &reqwest::Response) -> Vec<String> {
    let values = response.headers().get_all("set-cookie").iter();
    values
        .map(|value| {
            value
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// The text of `attribute` of the first element `selector` matches.
fn attribute(html: &Html, selector: &str, attribute: &str) -> Option<String> {
    let selector = Selector::parse(selector).unwrap();
    let element = html.select(&selector).next()?;
    Some(element.value().attr(attribute)?.to_owned())
}

/// The user's web session on node 1 as `tagger.js` opens it: the account page gives the visitor
/// cookie and the CSRF token, `POST /account/login` (JSON, token in `X-CSRF-Token`) the session
/// cookie. Returns the Cookie header of both.
async fn web_login(user: &User) -> String {
    let web = node(1).web();
    let page = client().get(format!("{web}/account")).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let mut cookies = cookie_pairs(&page);
    let html = Html::parse_document(&page.text().await.unwrap());
    let token = attribute(&html, "#tagger", "data-token").expect("the account page has no token");
    let response = client()
        .post(format!("{web}/account/login"))
        .header("cookie", cookies.join("; "))
        .header("x-csrf-token", token)
        .json(&json!({ "user": user.name, "login": user.login }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "web login refused");
    let session = cookie_pairs(&response);
    assert!(!session.is_empty(), "the web set no session cookie");
    cookies.extend(session);
    cookies.join("; ")
}

/// What `tagging.js` takes from a result's tag form for `FILTER`'s "belongs" button.
struct TagForm {
    page_id: String,
    token: String,
    url: String,
    filter: String,
    back: String,
    host_filter: String,
}

/// Node 1's results page for `token` as the user sees it, and the "belongs" form of `FILTER` for
/// `url`, read from the result `carrier`: a tag is a local override for the whole node, so once
/// an earlier voter has tagged `url` its own result shows the label and offers no "belongs"
/// button. The form's fields are the same for every result but the URL; waits for the index.
async fn tag_form(cookies: &str, token: &str, url: &str, carrier: &str) -> TagForm {
    let carrier_id = page_id(carrier);
    let found = eventually(|| async {
        let page = web_search(cookies, token).await;
        form_of(&page, &carrier_id).is_some()
    })
    .await;
    assert!(
        found,
        "no tag form for {FILTER} on {carrier} in node 1's results page"
    );
    let form = form_of(&web_search(cookies, token).await, &carrier_id).unwrap();
    TagForm {
        page_id: page_id(url),
        url: url.to_owned(),
        ..form
    }
}

/// A client that shows redirects instead of following them.
fn no_redirects() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

/// A form post to node 1's web as a browser without the script sends it: urlencoded fields, the
/// CSRF token among them, the session cookies.
async fn web_form(cookies: &str, path: &str, fields: &[(&str, &str)]) -> reqwest::Response {
    let mut body = reqwest::Url::parse("http://form.invalid/").unwrap();
    body.query_pairs_mut().extend_pairs(fields);
    no_redirects()
        .post(format!("{}{path}", node(1).web()))
        .header("cookie", cookies)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.query().unwrap_or_default().to_owned())
        .send()
        .await
        .unwrap()
}

/// The unsigned tag rows (`li[data-id]`) of a consent page: what `signForm` in
/// `tagger.js` signs, as (id, filter, host filter, direction).
fn rows(html: &Html) -> Vec<[String; 4]> {
    let selector = Selector::parse("li[data-id]").unwrap();
    let data = |row: scraper::ElementRef, name: &str| {
        row.value().attr(name).unwrap_or_default().to_owned()
    };
    html.select(&selector)
        .map(|row| {
            [
                data(row, "data-id"),
                data(row, "data-filter"),
                data(row, "data-host-filter"),
                data(row, "data-direction"),
            ]
        })
        .collect()
}

async fn page_text(response: reqwest::Response) -> Html {
    Html::parse_document(&response.text().await.unwrap())
}

/// One vote on `url` that goes through the consent page, the way a user without the script
/// sends a first vote: the "belongs" button queues the tag unsigned (plain form post, token in
/// the body) and the answer is the consent page (nothing sent yet) with the tag's wire fields
/// and CSRF token; its Confirm carries the certificate and the signature `signForm` makes over
/// the host's filter name. Asserted: what the engine queues at each step, the page that says the
/// vote was sent, and the empty queue afterwards.
async fn page_vote(user: &User, certificate: &Certificate, token: &str, url: &str, carrier: &str) {
    let cookies = web_login(user).await;
    let form = tag_form(&cookies, token, url, carrier).await;
    let id = page_id(url);

    let queued_response = web_form(
        &cookies,
        "/tag",
        &[
            ("csrf", &form.token),
            ("url", &form.url),
            ("filter", &form.filter),
            ("back", &form.back),
            ("action", "belongs"),
        ],
    )
    .await;
    // A first vote to this maintainer waits for consent: the answer is the consent page.
    assert_eq!(
        queued_response.status(),
        StatusCode::OK,
        "the tag form was refused"
    );
    let mine = queued(user).await;
    assert_eq!(mine.len(), 1, "queued under {}: {mine:?}", user.name);
    assert_eq!(mine[0]["id"], id);
    assert!(
        mine[0].get("signature").is_none_or(Value::is_null),
        "the plain form queued a signed tag: {}",
        mine[0]
    );
    assert!(
        mine[0].get("send_at").is_none_or(Value::is_null),
        "a vote without consent was held: {}",
        mine[0]
    );

    // The consent page lists the tag for the browser to sign and offers the first submission.
    let pending_page = page_text(queued_response).await;
    let listed = rows(&pending_page);
    assert_eq!(listed.len(), 1, "consent page rows: {listed:?}");
    assert_eq!(listed[0][0], id);
    assert_eq!(listed[0][1], form.filter);
    assert_eq!(listed[0][3], "belongs");
    let form_selector = r#"form[action="/tags/submit"]"#;
    let submit_token = attribute(
        &pending_page,
        &format!(r#"{form_selector} input[name="csrf"]"#),
        "value",
    )
    .expect("the consent page has no submit token");
    let maintainer = attribute(
        &pending_page,
        &format!(r#"{form_selector} input[name="maintainer"]"#),
        "value",
    )
    .expect("the consent page has no maintainer");

    // A certificate without signatures is refused by the web before the engine is asked.
    let refused = web_form(
        &cookies,
        "/tags/submit",
        &[
            ("csrf", &submit_token),
            ("maintainer", &maintainer),
            ("confirm", "yes"),
            ("certificate", &serde_json::to_string(certificate).unwrap()),
            ("signed", ""),
        ],
    )
    .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(queued(user).await.len(), 1);

    // A submission without the confirmation shows what would go again and sends nothing.
    let consent_response = web_form(
        &cookies,
        "/tags/submit",
        &[("csrf", &submit_token), ("maintainer", &maintainer)],
    )
    .await;
    assert_eq!(consent_response.status(), StatusCode::OK);
    let consent_page = page_text(consent_response).await;
    assert_eq!(
        attribute(&consent_page, r#"input[name="confirm"]"#, "value").as_deref(),
        Some("yes"),
        "no consent page"
    );
    assert_eq!(queued(user).await.len(), 1, "the consent page sent a tag");

    // Confirm, with the signatures the script would make over the consent page's rows.
    let day = common::today();
    let mut signed = Vec::new();
    for [row_id, filter, host_filter, direction] in rows(&consent_page) {
        assert_eq!(direction, "belongs");
        let tag = Tag {
            id: row_id.clone(),
            filter: host_filter,
            direction: TagDirection::Belongs,
            day,
            certificate: None,
            signature: None,
        };
        let signature = signing::sign(&user.key, &tag.signed_bytes());
        signed.push(json!({
            "id": row_id, "filter": filter, "direction": "belongs", "day": day, "signature": signature,
        }));
    }
    assert_eq!(signed.len(), 1, "the consent page lists the queued tag");
    let consent_token = attribute(
        &consent_page,
        &format!(r#"{form_selector} input[name="csrf"]"#),
        "value",
    )
    .expect("the consent page has no token");
    let done = web_form(
        &cookies,
        "/tags/submit",
        &[
            ("csrf", &consent_token),
            ("maintainer", &maintainer),
            ("confirm", "yes"),
            ("certificate", &serde_json::to_string(certificate).unwrap()),
            ("signed", &Value::Array(signed).to_string()),
        ],
    )
    .await;
    assert_eq!(done.status(), StatusCode::OK, "submit refused");
    let done = done.text().await.unwrap();
    assert!(
        done.contains("Your vote was signed and sent"),
        "filters-1 did not accept the vote: {done}"
    );
    assert!(!done.contains("rejected"), "{done}");
    assert!(
        queued(user).await.is_empty(),
        "the submitted tag stays queued"
    );
}

async fn web_search(cookies: &str, token: &str) -> Html {
    let mut url = reqwest::Url::parse(&format!("{}/search", node(1).web())).unwrap();
    url.query_pairs_mut()
        .append_pair("q", token)
        .append_pair("local_only", "true");
    let response = client()
        .get(url)
        .header("cookie", cookies)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    Html::parse_document(&response.text().await.unwrap())
}

fn form_of(page: &Html, id: &str) -> Option<TagForm> {
    let result = Selector::parse(&format!(r#".result[data-page-id="{id}"]"#)).unwrap();
    let forms = Selector::parse(r#"form[action="/tag"]"#).unwrap();
    let belongs = Selector::parse(r#"button[name="action"][value="belongs"]"#).unwrap();
    let field = |form: scraper::ElementRef, name: &str| {
        let input = Selector::parse(&format!(r#"input[name="{name}"]"#)).unwrap();
        form.select(&input)
            .next()
            .and_then(|input| input.value().attr("value"))
            .map(str::to_owned)
    };
    for result in page.select(&result) {
        for form in result.select(&forms) {
            if field(form, "filter").as_deref() != Some(FILTER)
                || form.select(&belongs).next().is_none()
            {
                continue;
            }
            let filter = field(form, "filter")?;
            return Some(TagForm {
                page_id: id.to_owned(),
                token: field(form, "csrf")?,
                url: field(form, "url")?,
                back: field(form, "back")?,
                host_filter: form
                    .value()
                    .attr("data-host-filter")
                    .unwrap_or(&filter)
                    .to_owned(),
                filter,
            });
        }
    }
    None
}

/// The user's queued tags (all maintainers), as the engine lists them.
async fn queued(user: &User) -> Vec<Value> {
    let url = format!("{}/tags/pending?user={}", node(1).engine(), user.name);
    let groups: Value = support::json(client().get(url)).await;
    let tags = groups.as_array().unwrap().iter();
    tags.flat_map(|group| group["tags"].as_array().unwrap().clone())
        .collect()
}

/// One user's held vote sent through the web, as `tagging.js`'s `vote` does: the form's fields
/// with `hold_secs`, and `day`, `certificate` and `signature` of the browser's signing over the
/// host's name of the filter; the CSRF token goes in the `X-CSRF-Token` header, not the body.
async fn web_vote(user: &User, certificate: &Certificate, token: &str, url: &str, carrier: &str) {
    let cookies = web_login(user).await;
    let form = tag_form(&cookies, token, url, carrier).await;
    let day = common::today();
    let signed = Tag {
        id: form.page_id.clone(),
        filter: form.host_filter.clone(),
        direction: TagDirection::Belongs,
        day,
        certificate: None,
        signature: None,
    };
    let signature = signing::sign(&user.key, &signed.signed_bytes());
    let mut body = reqwest::Url::parse("http://form.invalid/").unwrap();
    body.query_pairs_mut()
        .append_pair("url", &form.url)
        .append_pair("filter", &form.filter)
        .append_pair("back", &form.back)
        .append_pair("action", "belongs")
        .append_pair("hold_secs", &HOLD_SECS.to_string())
        .append_pair("day", &day.to_string())
        .append_pair("certificate", &serde_json::to_string(certificate).unwrap())
        .append_pair("signature", &signature);
    let response = client()
        .post(format!("{}/tag", node(1).web()))
        .header("cookie", &cookies)
        .header("x-csrf-token", &form.token)
        .header(
            "content-type",
            "application/x-www-form-urlencoded;charset=UTF-8",
        )
        .body(body.query().unwrap().to_owned())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let text = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "the web refused the vote: {text}");
    assert!(
        headers.contains_key("x-tag-send-at"),
        "not held: {headers:?}"
    );
    assert_eq!(headers["x-tag-consented"], "true");

    // The engine holds it under this user, with the signature the browser made.
    let mine = queued(user).await;
    assert_eq!(
        mine.len(),
        1,
        "the web vote is not queued under {}: {mine:?}",
        user.name
    );
    assert_eq!(mine[0]["id"], form.page_id);
    assert_eq!(
        mine[0]["signature"], signature,
        "queued unsigned or re-signed"
    );
    let sent = eventually_within(SEND_TIMEOUT, || async { pending(user).await.is_empty() }).await;
    assert!(sent, "the engine never sent {}'s held web vote", user.name);
}

async fn eventually_within<F, Fut>(limit: Duration, mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = std::time::Instant::now();
    loop {
        if check().await {
            return true;
        }
        if start.elapsed() > limit {
            return false;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn document(url: &str, text: &str) -> IngestDocument {
    IngestDocument {
        url: url.to_owned(),
        title: "Vote path probe".to_owned(),
        text: text.to_owned(),
        snippet_text: text.to_owned(),
        description: None,
        language: Some(Language::En),
        max_snippet_chars: None,
        crawled_at: 1_761_350_400,
        etag: None,
        last_modified: None,
        links: Vec::new(),
    }
}

/// Text of 40 words holding `token` `times` times: equal length, so BM25 differs by frequency.
fn probe_text(token: &str, times: usize) -> String {
    let mut words = vec![token; times];
    words.resize(40, "filler");
    words.join(" ")
}

async fn ingest(node: &Node, document: &IngestDocument) {
    let url = format!("{}/documents", node.index());
    let status = client()
        .post(url)
        .json(document)
        .send()
        .await
        .unwrap()
        .status();
    assert!(status.is_success(), "node {}: ingest {status}", node.number);
}

async fn index_order(node: &Node, token: &str) -> Vec<String> {
    let mut url = reqwest::Url::parse(&format!("{}/search", node.index())).unwrap();
    url.query_pairs_mut()
        .append_pair("q", token)
        .append_pair("limit", "100");
    let response: SearchResponse = support::json(client().get(url)).await;
    response.results.into_iter().map(|r| r.url).collect()
}

#[tokio::test]
#[ignore = "needs the nodes with filters-1 in probation 0: make feature-test"]
async fn three_browser_votes_make_a_verdict_that_node_1_badges_and_node_2_ranks_down() {
    require_no_probation();
    let run = signing::nonce().to_ascii_lowercase();
    let token = format!("votepath{}", run.replace(['-', '_'], "x"));
    let voted = format!("http://blog.test:29900/vote-path-{run}/voted");
    let plain = format!("http://blog.test:29900/vote-path-{run}/plain");

    // The voted page ranks first by BM25, so a lower rank on node 2 comes from the label.
    for number in [1, 2] {
        ingest(node(number), &document(&voted, &probe_text(&token, 4))).await;
        ingest(node(number), &document(&plain, &probe_text(&token, 3))).await;
    }
    support::searchable(node(1), &token, &voted).await;
    support::searchable(node(2), &token, &voted).await;
    support::searchable(node(2), &token, &plain).await;
    assert_eq!(
        index_order(node(2), &token).await,
        vec![voted.clone(), plain.clone()]
    );

    let users: Vec<User> = (0..3).map(|i| User::new(&format!("vote-{i}"))).collect();
    let mut certificates = Vec::new();
    for user in &users {
        let certificate = register(user).await;
        consent(user, &certificate).await;
        certificates.push(certificate);
    }

    // Two counted votes are below the minimum: the page is not in the next release.
    let id = page_id(&voted);
    for (user, certificate) in users.iter().zip(&certificates).take(2) {
        vote(user, certificate, &voted).await;
    }
    release().await;
    assert!(
        !entries(FILTER).await.contains_key(&id),
        "two votes made a verdict"
    );

    // The third makes a majority of three; it goes through node 1's web, as the browser sends it.
    web_vote(&users[2], &certificates[2], &token, &voted, &plain).await;
    let mut versions = release().await;
    // Only this filter: `pyramid` delegated `slop` to another key, so its new releases never apply.
    versions.retain(|filter, _| filter == FILTER);
    let verdict = eventually(|| async {
        entries(FILTER).await.get(&id).map(String::as_str) == Some("verdict")
    })
    .await;
    assert!(verdict, "no verdict: {:?}", entries(FILTER).await.get(&id));
    engines_have(&versions).await;

    // Node 1 follows `transphobic` as a label filter: the page carries the badge.
    let badged = eventually(|| async {
        let response = node(1).search(&token, &[("local_only", "true")]).await;
        response
            .results
            .iter()
            .any(|r| r.url == voted && r.labels.iter().any(|l| l == FILTER))
    })
    .await;
    assert!(badged, "node 1 does not badge the voted page");

    // Node 2 disfavors it (x0.3): the plain page now ranks above it.
    let turned = eventually(|| async {
        index_order(node(2), &token).await == vec![plain.clone(), voted.clone()]
    })
    .await;
    assert!(
        turned,
        "node 2 order: {:?}",
        index_order(node(2), &token).await
    );
}

#[tokio::test]
#[ignore = "needs the nodes with filters-1 in probation 0: make feature-test"]
async fn three_votes_sent_from_the_consent_page_make_a_verdict() {
    require_no_probation();
    let run = signing::nonce().to_ascii_lowercase();
    let token = format!("pendingpage{}", run.replace(['-', '_'], "x"));
    let url = format!("http://blog.test:29900/vote-path-{run}/pending");
    // The untagged sibling carries the tag form once the voted page shows its label.
    let carrier = format!("http://blog.test:29900/vote-path-{run}/untagged");
    ingest(node(1), &document(&url, &probe_text(&token, 4))).await;
    ingest(node(1), &document(&carrier, &probe_text(&token, 3))).await;
    support::searchable(node(1), &token, &url).await;
    support::searchable(node(1), &token, &carrier).await;

    // Each user goes through the consent page of the web, so each submission carries its own
    // certificate and signature to filters-1.
    for i in 0..3 {
        let user = User::new(&format!("page-{i}"));
        let certificate = register(&user).await;
        page_vote(&user, &certificate, &token, &url, &carrier).await;
    }

    release().await;
    let id = page_id(&url);
    let verdict = eventually(|| async {
        entries(FILTER).await.get(&id).map(String::as_str) == Some("verdict")
    })
    .await;
    assert!(
        verdict,
        "no verdict from three signed submissions: {:?}",
        entries(FILTER).await.get(&id)
    );
}
