//! The queue of tags waiting to be sent: the votes that send themselves, the consent page and
//! dialog, the batch queue and the submission with the browser's signatures.

use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::support::{
    COOKIE, FormBody, MAINTAINER, PAGE, assert_scripts_are_files_under_static, browser,
    certificate, fetch, lines, pending_group, post_forms, posts, queued, results_page, start,
    start_probation, submit_form, tag_form_for, text, visitor_id, with_field,
};

/// The fields of a submission of `maintainer`'s tags as the consent content's form carries
/// them, `confirm` included.
async fn submit_fields(web: &str, maintainer: &str) -> Vec<(String, String)> {
    submit_form(web, maintainer).await.fields(None)
}

/// Submits the consented group's tags, signed or not, and returns the page that answers.
async fn submitted_page(web: &str, engine: &crate::support::Shared, signed: bool) -> String {
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let mut fields = submit_fields(web, MAINTAINER).await;
    if signed {
        let (certificate, signed) = browser_signatures();
        fields = with_field(fields, "certificate", &certificate.to_string());
        fields = with_field(fields, "signed", &signed.to_string());
    }
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    text(response).await
}

fn notice(page: &str) -> String {
    let start = page.split(r#"notice">"#).nth(1).expect("an outcome notice");
    start.split("</p>").next().unwrap().to_owned()
}

/// The consent page a first submission to `maintainer` leads to: the form without its `confirm`.
async fn consent_page(web: &str, maintainer: &str) -> String {
    let fields = submit_fields(web, maintainer).await;
    text(
        browser()
            .post(format!("{web}/tags/submit"))
            .form(&with_field(fields, "confirm", ""))
            .send()
            .await
            .unwrap(),
    )
    .await
}

/// What `static/js/tagger.js` fills into a signing form's hidden fields.
fn browser_signatures() -> (Value, Value) {
    let signed = json!([
        { "id": "page:news.test/story", "filter": "transphobic", "direction": "belongs",
          "day": 20_400, "signature": "SIG1" },
        { "id": "domain:blocked.test", "filter": "slop", "direction": "does_not_belong",
          "day": 20_400, "signature": "SIG2" },
    ]);
    (certificate(), signed)
}

#[tokio::test]
async fn a_vote_without_script_is_held_so_the_engine_sends_it_and_one_by_script_is_not_held_here() {
    let (web, engine) = start().await;
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "transphobic");

    for action in ["belongs", "does_not_belong", "untag"] {
        let response = browser()
            .post(format!("{web}/tag"))
            .form(&form.fields(Some(("action", action))))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303, "{action}");
    }
    let sent: Vec<Value> = posts(&engine).into_iter().map(|(_, body)| body).collect();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|body| body["hold_secs"] == 15), "{sent:?}");

    // The script asks for its own hold (or none, in batch mode).
    engine.posts.lock().unwrap().clear();
    let fields = form.fields(Some(("action", "belongs")));
    let response = crate::support::by_script(&web, "/tag", &fields).await;
    assert_eq!(response.status(), 200);
    assert!(posts(&engine)[0].1.get("hold_secs").is_none());
}

#[tokio::test]
async fn a_first_vote_without_script_or_consent_lands_on_the_consent_page() {
    let (web, engine) = start().await;
    *engine.tag_answer.lock().unwrap() = Some(json!({ "consented": false }));
    *engine.pending.lock().unwrap() = vec![pending_group(false)];
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "transphobic");

    let response = browser()
        .post(format!("{web}/tag"))
        .form(&form.fields(Some(("action", "belongs"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let consent = text(response).await;
    assert!(
        consent.contains(&format!("Submit tags to {MAINTAINER}")),
        "{consent}"
    );
    assert!(consent.contains("Nothing has been sent yet"), "{consent}");
    assert!(consent.contains("page:news.test/story"), "{consent}");
    let confirm = &post_forms(&consent)[0];
    assert_eq!(confirm.action, "/tags/submit");
    assert_eq!(confirm.hidden("confirm"), "yes");
    // Only the vote itself reached the engine.
    assert_eq!(posts(&engine).len(), 1);
    assert_eq!(posts(&engine)[0].0, "/tags");

    // An undo needs no consent, and a consented maintainer needs no page.
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&form.fields(Some(("action", "untag"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    *engine.tag_answer.lock().unwrap() = None;
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&form.fields(Some(("action", "belongs"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
}

#[tokio::test]
async fn the_page_of_pending_tags_is_gone_and_old_bookmarks_land_on_the_search() {
    let (web, _engine) = start().await;
    for path in ["/tags", "/tags?accepted=2&rejected=1&signed=no"] {
        let response = browser().get(format!("{web}{path}")).send().await.unwrap();
        assert_eq!(response.status(), 303, "{path}");
        assert_eq!(response.headers()["location"], "/");
    }
    assert!(!fetch(format!("{web}/")).await.contains("Pending tags"));
}

#[tokio::test]
async fn the_consent_page_comes_before_the_first_submission() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(false)];
    let browser = browser();

    // Posting the form without its confirmation shows what would be sent and to whom, and
    // sends nothing.
    let consent = consent_page(&web, MAINTAINER).await;
    assert_eq!(posts(&engine), []);
    assert!(
        consent.contains(&format!("Submit tags to {MAINTAINER}")),
        "{consent}"
    );
    for expected in [
        "page:news.test/story",
        "domain:blocked.test",
        "filter transphobic, belongs, day 20000 (2024-10-04)",
        "filter slop, does not belong, day 20001 (2024-10-05)",
        "no search terms",
    ] {
        assert!(
            consent.contains(expected),
            "{expected} missing in {consent}"
        );
    }
    let confirm = &post_forms(&consent)[0];
    assert_eq!(confirm.action, "/tags/submit");
    assert_eq!(
        confirm.hidden_names(),
        ["csrf", "maintainer", "confirm", "certificate", "signed"]
    );

    // Only the confirmation submits; the engine gets exactly the maintainer.
    let response = browser
        .post(format!("{web}/tags/submit"))
        .form(&confirm.fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        posts(&engine),
        [(
            "/tags/submit".to_owned(),
            json!({ "maintainer": MAINTAINER })
        )]
    );
    let after = text(response).await;
    assert!(
        after.contains("Sent as an anonymous report. Register with an invite to vote."),
        "{after}"
    );
}

#[tokio::test]
async fn without_script_the_consent_page_says_the_tags_go_out_as_anonymous_reports() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(false)];
    let consent = consent_page(&web, MAINTAINER).await;
    assert!(
        consent.contains("<p data-anonymous>The tags are sent without a certificate and count as anonymous reports."),
        "{consent}"
    );
    // The script shows the browser's certificate in place of that line.
    assert!(
        consent.contains(r#"<div class="is-hidden" data-signed>"#),
        "{consent}"
    );
    assert_scripts_are_files_under_static(&consent);
    assert!(consent.contains(r#"<script type="module" src="/static/js/tagger.js"></script>"#));
}

#[tokio::test]
async fn the_consent_pages_carry_each_tags_wire_fields() {
    let (web, engine) = start().await;
    let mut other = pending_group(false);
    other["maintainer"] = json!("http://filters-2:29175");
    *engine.pending.lock().unwrap() = vec![pending_group(true), other];
    let wire = [
        r#"<li data-id="page:news.test/story" data-filter="transphobic" data-host-filter="transphobic" data-direction="belongs" data-day="20000">"#,
        r#"<li data-id="domain:blocked.test" data-filter="slop" data-host-filter="slop" data-direction="does_not_belong" data-day="20001">"#,
    ];

    // This node's issuer key only: the script signs with a key this node certified.
    let consent = consent_page(&web, "http://filters-2:29175").await;
    for item in wire {
        assert!(consent.contains(item), "{item} in {consent}");
    }
    assert!(
        consent.contains(r#"class="inline" data-issuer-key="ISSUERKEY" data-sign>"#),
        "{consent}"
    );
    assert_eq!(posts(&engine), []);
}

#[tokio::test]
async fn without_an_answer_to_get_users_the_consent_page_says_so_and_disables_submitting() {
    let (web, engine) = start().await;
    engine.users_down.store(true, Ordering::SeqCst);
    let mut other = pending_group(false);
    other["maintainer"] = json!("http://filters-2:29175");
    *engine.pending.lock().unwrap() = vec![pending_group(true), other];

    // A transient engine error, not "no key": nothing is sent anonymous without the tagger seeing it.
    let down = "The search engine did not answer";
    let consent = consent_page(&web, "http://filters-2:29175").await;
    assert!(consent.contains(down), "{consent}");
    assert!(!consent.contains("data-issuer-key"), "{consent}");
    assert!(
        consent.contains(r#"type="submit" disabled>Confirm and submit"#),
        "{consent}"
    );

    // Once the engine answers again, the button is back.
    engine.users_down.store(false, Ordering::SeqCst);
    let consent = consent_page(&web, "http://filters-2:29175").await;
    assert!(!consent.contains(down), "{consent}");
    assert!(!consent.contains("disabled"), "{consent}");
}

#[tokio::test]
async fn a_queue_over_a_hundred_tags_offers_the_first_hundred_and_says_the_rest_follow() {
    let (web, engine) = start().await;
    let tags: Vec<Value> = (0..150)
        .map(|i| json!({ "id": format!("page:news.test/{i}"), "filter": "slop", "direction": "belongs", "day": 20_000 }))
        .collect();
    let mut first = pending_group(false);
    first["tags"] = json!(tags);
    *engine.pending.lock().unwrap() = vec![first];

    let consent = consent_page(&web, MAINTAINER).await;
    assert_eq!(consent.matches("<li data-id=").count(), 100, "{consent}");
    assert!(consent.contains("page:news.test/99\""), "{consent}");
    assert!(!consent.contains("page:news.test/100\""), "{consent}");
    assert!(
        consent.contains("the first 100 queued tags; the other 50 follow"),
        "{consent}"
    );
}

#[tokio::test]
async fn a_submit_with_browser_signatures_forwards_certificate_and_signatures_unchanged() {
    let (web, engine) = start().await;
    let (certificate, signed) = browser_signatures();
    let expected = (
        "/tags/submit".to_owned(),
        json!({ "maintainer": MAINTAINER, "certificate": certificate, "signed": signed }),
    );

    // A maintainer consented to: submitted at once.
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let fields = submit_fields(&web, MAINTAINER).await;
    let fields = with_field(fields, "certificate", &certificate.to_string());
    let fields = with_field(fields, "signed", &signed.to_string());
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(posts(&engine), std::slice::from_ref(&expected));

    // A first submission: from the consent page's confirmation.
    *engine.pending.lock().unwrap() = vec![pending_group(false)];
    let consent = consent_page(&web, MAINTAINER).await;
    let fields = post_forms(&consent)[0].fields(None);
    let fields = with_field(fields, "certificate", &certificate.to_string());
    let fields = with_field(fields, "signed", &signed.to_string());
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(posts(&engine), [expected.clone(), expected]);
}

#[tokio::test]
async fn a_submit_without_script_fields_sends_only_the_maintainer() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    // As a browser without the script, or without a key, sends it: both fields empty.
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&submit_fields(&web, MAINTAINER).await)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        posts(&engine),
        [(
            "/tags/submit".to_owned(),
            json!({ "maintainer": MAINTAINER })
        )]
    );
}

#[tokio::test]
async fn a_signed_submission_says_it_was_sent_and_when_it_counts_as_a_vote() {
    let (web, engine) = start_probation(7).await;
    let page = submitted_page(&web, &engine, true).await;
    assert_eq!(
        notice(&page),
        "Your vote was signed and sent. It counts as a report for the first 7 days, then as a vote. \
         The maintainer rejected 1, for example for a replaced certificate; they are not queued any more."
    );

    let (web, engine) = start_probation(1).await;
    let page = submitted_page(&web, &engine, true).await;
    assert!(notice(&page).contains("first 1 day, then"), "{page}");

    let (web, engine) = start_probation(0).await;
    let page = submitted_page(&web, &engine, true).await;
    assert!(
        notice(&page).starts_with("Your vote was signed and sent. It counts as a vote now."),
        "{page}"
    );

    // No setting: the facts the node knows, and no claim about when it counts.
    let (web, engine) = start().await;
    let page = submitted_page(&web, &engine, true).await;
    assert!(
        notice(&page).starts_with("Your vote was signed and sent. The maintainer rejected 1"),
        "{page}"
    );
}

#[tokio::test]
async fn a_submission_without_script_or_key_says_it_went_as_an_anonymous_report() {
    // The probation does not matter to a report, so it is not mentioned.
    let (web, engine) = start_probation(7).await;
    let page = submitted_page(&web, &engine, false).await;
    let text = notice(&page);
    assert!(
        text.starts_with("Sent as an anonymous report. Register with an invite to vote."),
        "{text}"
    );
    assert!(!text.contains("7 days"), "{text}");
}

#[tokio::test]
async fn the_page_after_a_submission_says_nothing_was_taken_when_the_maintainer_took_none() {
    let (web, engine) = start().await;
    *engine.submit_answer.lock().unwrap() = Some(json!({ "accepted": 0, "rejected": 2 }));
    let page = submitted_page(&web, &engine, true).await;
    assert!(
        notice(&page).starts_with("Nothing was taken by the maintainer. The maintainer rejected 2"),
        "{page}"
    );
    assert!(page.contains("is-warning notice"), "{page}");
}

#[tokio::test]
async fn the_scripts_send_gets_the_counts_as_json() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let fields = submit_fields(&web, MAINTAINER).await;
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .header("accept", "text/plain")
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let done: Value = response.json().await.unwrap();
    assert_eq!(
        done,
        json!({ "accepted": 2, "rejected": 1, "signed": false })
    );
}

#[tokio::test]
async fn an_engine_refusal_of_a_submit_comes_back_as_marked_plain_text_for_the_scripts_send() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    *engine.submit_failure.lock().unwrap() = Some((
        axum::http::StatusCode::FORBIDDEN,
        "certificate: not the active one of a user",
    ));
    let fields = submit_fields(&web, MAINTAINER).await;
    let post = async |accept: Option<&str>| {
        let mut request = browser().post(format!("{web}/tags/submit")).form(&fields);
        if let Some(accept) = accept {
            request = request.header("accept", accept);
        }
        request.send().await.unwrap()
    };
    let response = post(Some("text/plain")).await;
    assert_eq!(response.status(), 403);
    assert_eq!(response.headers()["x-engine-refusal"], "1");
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
    assert_eq!(
        text(response).await,
        "certificate: not the active one of a user"
    );
    // A form without the header still gets the notice page.
    let response = post(None).await;
    assert_eq!(response.status(), 403);
    assert!(response.headers().get("x-engine-refusal").is_none());
}

#[tokio::test]
async fn the_write_limit_answers_the_scripts_send_in_plain_text() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    // A refusal leaves the queue as it is, so every Send finds the group again.
    *engine.submit_failure.lock().unwrap() = Some((axum::http::StatusCode::FORBIDDEN, "refused"));
    let fields = submit_fields(&web, MAINTAINER).await;
    let mut sent = 0;
    let refused = loop {
        let response = browser()
            .post(format!("{web}/tags/submit"))
            .header("accept", "text/plain")
            .form(&fields)
            .send()
            .await
            .unwrap();
        if response.status() != 403 {
            break response;
        }
        sent += 1;
        assert!(sent <= 100, "no limit");
    };
    assert_eq!(refused.status(), 429);
    assert!(refused.headers().get("x-engine-refusal").is_none());
    // The toast shows the body as it is: a notice page would show as HTML source.
    assert!(
        refused.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert!(text(refused).await.starts_with("Too many tag actions"));
}

#[tokio::test]
async fn a_submit_with_one_script_field_or_malformed_json_is_refused_and_nothing_is_sent() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let fields = submit_fields(&web, MAINTAINER).await;
    let (certificate, signed) = browser_signatures();
    let (certificate, signed) = (certificate.to_string(), signed.to_string());
    for (certificate, signed) in [
        (certificate.as_str(), ""),
        ("", signed.as_str()),
        ("{not json", signed.as_str()),
        (certificate.as_str(), "[1, 2"),
        // Swapped: the certificate must be an object and the signed tags an array.
        (signed.as_str(), certificate.as_str()),
    ] {
        let fields = with_field(fields.clone(), "certificate", certificate);
        let fields = with_field(fields, "signed", signed);
        let response = browser()
            .post(format!("{web}/tags/submit"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{certificate} {signed}");
        assert!(text(response).await.contains("signed tags are incomplete"));
    }
    assert_eq!(posts(&engine), []);
}

#[tokio::test]
async fn a_maintainer_already_consented_to_is_submitted_without_the_page() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let fields = submit_fields(&web, MAINTAINER).await;
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(posts(&engine).len(), 1);

    // A maintainer with nothing pending is refused without calling the engine.
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let csrf = &fields.iter().find(|(name, _)| name == "csrf").unwrap().1;
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&[
            ("csrf", csrf.clone()),
            ("maintainer", "http://other:29175".to_owned()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn the_consent_fragment_is_the_consent_pages_content_alone() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(false)];
    let mut url = reqwest::Url::parse(&format!("{web}/tags/consent")).unwrap();
    url.query_pairs_mut().append_pair("maintainer", MAINTAINER);
    let response = browser().get(url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let fragment = text(response).await;
    assert!(!fragment.contains("<html"), "{fragment}");
    assert!(fragment.contains("a one-time consent"), "{fragment}");
    let forms = post_forms(&fragment);
    assert_eq!(forms.len(), 1, "{fragment}");
    assert_eq!(forms[0].action, "/tags/submit");
    assert_eq!(forms[0].hidden("confirm"), "yes");
    assert_eq!(forms[0].hidden("maintainer"), MAINTAINER);
    assert_eq!(fragment.matches("<li data-id=").count(), 2, "{fragment}");
    // The page renders the same content.
    let page = consent_page(&web, MAINTAINER).await;
    assert!(
        lines(&page).contains(&lines(&fragment)),
        "{fragment}\nnot in\n{page}"
    );

    // Its form submits as the page's does.
    let response = browser()
        .post(format!("{web}/tags/submit"))
        .form(&forms[0].fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    let mut unknown = reqwest::Url::parse(&format!("{web}/tags/consent")).unwrap();
    unknown
        .query_pairs_mut()
        .append_pair("maintainer", "http://other:29175");
    assert_eq!(browser().get(unknown).send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn signed_tags_are_listed_but_never_signed_again() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![json!({
        "maintainer": MAINTAINER, "consented": false,
        "tags": [
            queued("page:news.test/story", "transphobic", "belongs", true, Some(4_000_000_000)),
            queued("page:low.test/page", "slop", "belongs", false, None),
        ],
    })];
    let consent = consent_page(&web, MAINTAINER).await;
    // Only the unsigned tag carries the fields the script signs.
    assert_eq!(consent.matches("<li data-id=").count(), 1, "{consent}");
    assert!(
        consent.contains(r#"<li data-id="page:low.test/page""#),
        "{consent}"
    );
    assert!(consent.contains(r#"<li class="signed">"#), "{consent}");
    assert!(consent.contains("signed when tagged"), "{consent}");
}

#[tokio::test]
async fn the_queue_route_answers_this_browsers_queue_without_signatures() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![json!({
        "maintainer": MAINTAINER, "consented": true,
        "tags": [
            queued("page:news.test/story", "transphobic", "belongs", true, Some(1_761_650_015)),
            queued("page:low.test/page", "slop", "does_not_belong", false, None),
        ],
    })];
    let response = browser()
        .get(format!("{web}/tags/queue"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let queue: Value = response.json().await.unwrap();
    assert_eq!(
        queue,
        json!([{
            "maintainer": MAINTAINER, "maintainer_shown": MAINTAINER, "consented": true,
            "tags": [
                { "id": "page:news.test/story", "filter": "transphobic", "host_filter": "transphobic",
                  "direction": "belongs", "signed": true, "send_at": 1_761_650_015 },
                { "id": "page:low.test/page", "filter": "slop", "host_filter": "slop",
                  "direction": "does_not_belong", "signed": false, "send_at": null },
            ],
        }])
    );
    assert_eq!(
        engine.callers.lock().unwrap().as_slice(),
        [visitor_id(COOKIE)]
    );
}

/// A hosted node's own filters have the internal maintainer address, which stays the key; the
/// pages and the queue's JSON tell a person the public address.
#[tokio::test]
async fn a_hosted_nodes_consent_pages_show_the_public_address_and_submit_the_internal_one() {
    let (web, engine) = start().await;
    let public = "https://node.example.org:29175";
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "slop", "use": "block", "maintainer": MAINTAINER,
          "url": format!("{public}/filters/slop") },
        { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER,
          "url": format!("{public}/filters/transphobic") },
    ]));
    *engine.pending.lock().unwrap() = vec![pending_group(false)];

    let consent = consent_page(&web, MAINTAINER).await;
    assert!(
        consent.contains(&format!("Submit tags to {public}")),
        "{consent}"
    );
    assert!(
        consent.contains(&format!("sends exactly this to {public},")),
        "{consent}"
    );
    assert!(!consent.contains(&format!("to {MAINTAINER}")), "{consent}");
    assert_eq!(post_forms(&consent)[0].hidden("maintainer"), MAINTAINER);

    let mut url = reqwest::Url::parse(&format!("{web}/tags/consent")).unwrap();
    url.query_pairs_mut().append_pair("maintainer", MAINTAINER);
    let fragment = text(browser().get(url).send().await.unwrap()).await;
    assert!(
        fragment.contains(&format!("sends exactly this to {public},")),
        "{fragment}"
    );
    assert!(
        fragment.contains(&format!(r#"data-maintainer="{MAINTAINER}""#)),
        "{fragment}"
    );

    let queue: Value = browser()
        .get(format!("{web}/tags/queue"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queue[0]["maintainer"], MAINTAINER);
    assert_eq!(queue[0]["maintainer_shown"], public);
}
