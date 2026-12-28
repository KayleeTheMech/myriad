//! The tag and allowlist forms of a result: the plain forms with their redirect, the script's
//! requests with their fragment answers, the CSRF check, the visitor cookie, the limits and how
//! the engine is told who is tagging.

use axum::http::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::support::{
    COOKIE, Form, FormBody, HOST_KEY, MAINTAINER, OTHER_COOKIE, PAGE, browser, browser_with,
    by_script, certificate, consent_fragment, fake_engine, fetch, forms_to, lines, pending_group,
    post_forms, posts, queued, results_page, start, start_answering, start_with, submit_form,
    tag_form_for, text, visitor_id, with_field, with_header,
};

const SECOND_HOST: &str = "AbCd1234XyZw5678QrSt";

/// The cookie a new visitor gets, split into `name=value` and its attributes.
async fn new_visitor(web: &str) -> (String, String, String) {
    let response = browser_with(None)
        .get(format!("{web}/search?q=story"))
        .send()
        .await
        .unwrap();
    let set_cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .to_owned();
    let (cookie, attributes) = set_cookie.split_once("; ").unwrap();
    (
        cookie.to_owned(),
        attributes.to_owned(),
        text(response).await,
    )
}

/// Two hosts' `transphobic`: the second one under the node name `transphobic@AbCd1234`
/// (item 7 slice C).
fn two_hosts_filters() -> Value {
    json!([
        { "filter": "slop", "use": "block", "maintainer": MAINTAINER },
        { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER, "host_key": HOST_KEY },
        { "filter": "transphobic@AbCd1234", "host_filter": "transphobic", "use": "label",
          "maintainer": "http://filters-2:29175", "host_key": SECOND_HOST },
    ])
}

#[tokio::test]
async fn a_tag_round_trips_through_post_redirect_get() {
    let (web, engine) = start().await;
    let browser = browser();
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "transphobic");

    let response = browser
        .post(format!("{web}{}", form.action))
        .form(&form.fields(Some(("action", "does_not_belong"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    // The back path, with the vote's marks (filter, page id, action) for the confirmation.
    assert_eq!(
        location,
        format!(
            "{}&tagged=transphobic&tagged_id=page%3Anews.test%2Fstory&tagged_action=does_not_belong",
            form.hidden("back")
        )
    );
    assert!(
        form.hidden("back")
            .starts_with("/search?q=story&local_only=false&low_trust=false")
    );
    assert_eq!(
        posts(&engine),
        [(
            "/tags".to_owned(),
            json!({ "url": PAGE, "filter": "transphobic", "action": "does_not_belong", "hold_secs": 15 })
        )]
    );
    // Without the script's header the answer is the redirect alone; the search waits for it.
    assert_eq!(engine.searches.lock().unwrap().len(), 1);

    // The redirect lands on the results page again, with its forms.
    let landed = fetch(format!("{web}{location}")).await;
    assert!(landed.contains("Labelled story"));

    for action in ["belongs", "untag"] {
        let response = browser
            .post(format!("{web}/tag"))
            .form(&form.fields(Some(("action", action))))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303);
    }
    let sent: Vec<Value> = posts(&engine).into_iter().map(|(_, body)| body).collect();
    assert_eq!(sent[1]["action"], "belongs");
    assert_eq!(sent[2]["action"], "untag");
}

/// The tag form's opening tag for `filter` on `PAGE`.
fn tag_form_opening<'a>(page: &'a str, filter: &str) -> &'a str {
    page.split("<form ")
        .find(|form| {
            form.contains(&format!(r#"name="filter" value="{filter}""#)) && form.contains(PAGE)
        })
        .unwrap_or_else(|| panic!("no tag form for {filter}"))
        .split('>')
        .next()
        .unwrap()
}

#[tokio::test]
async fn a_tag_on_a_block_or_favored_filter_says_what_it_does_with_and_without_the_script() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "slop", "use": "block", "maintainer": MAINTAINER },
        { "filter": "useful", "use": "label", "default_role": "favor", "maintainer": MAINTAINER },
        { "filter": "boring", "use": "label", "default_role": "disfavor", "maintainer": MAINTAINER },
        { "filter": "notes", "use": "label", "maintainer": MAINTAINER },
        { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER },
    ]));
    let page = results_page(&web).await;
    // The script reads the line from the form; a label filter without a default role has none.
    for (filter, line) in [
        ("slop", Some("slop: hidden in results from peers")),
        ("useful", Some("useful: ranked higher by default")),
        ("boring", Some("boring: ranked lower by default")),
        ("notes", None),
    ] {
        let opening = tag_form_opening(&page, filter);
        match line {
            Some(line) => assert!(
                opening.contains(&format!(r#"data-effect="{line}""#)),
                "{opening}"
            ),
            None => assert!(!opening.contains("data-effect"), "{opening}"),
        }
    }
    // Without the script: the redirect names the filter and the page shows the line once.
    let forms = post_forms(&page);
    let browser = browser();
    for (filter, line) in [
        ("slop", "slop: hidden in results from peers"),
        ("useful", "useful: ranked higher by default"),
    ] {
        let form = tag_form_for(&forms, PAGE, filter);
        let response = browser
            .post(format!("{web}/tag"))
            .form(&form.fields(Some(("action", "belongs"))))
            .send()
            .await
            .unwrap();
        let location = response.headers()["location"].to_str().unwrap().to_owned();
        assert_eq!(
            location,
            format!(
                "/search?q=story&local_only=false&low_trust=false&tagged={filter}\
                 &tagged_id=page%3Anews.test%2Fstory&tagged_action=belongs"
            )
        );
        let landed = fetch(format!("{web}{location}")).await;
        let notice = format!(r#"<p class="notification is-info tag-effect">{line}</p>"#);
        assert_eq!(landed.matches(&notice).count(), 1, "{landed}");
        // The forms on the page return to the search without the marker.
        assert!(!landed.contains("tagged="), "{landed}");
    }
    // An undo, a label filter and an unknown filter say nothing.
    for (filter, action) in [("slop", "untag"), ("transphobic", "belongs")] {
        let form = tag_form_for(&forms, PAGE, filter);
        let response = browser
            .post(format!("{web}/tag"))
            .form(&form.fields(Some(("action", action))))
            .send()
            .await
            .unwrap();
        let location = response.headers()["location"].to_str().unwrap().to_owned();
        let landed = fetch(format!("{web}{location}")).await;
        assert!(
            !landed.contains("tag-effect"),
            "{filter} {action}: {landed}"
        );
    }
    let landed = fetch(format!("{web}/search?q=story&tagged=nothing")).await;
    assert!(!landed.contains("tag-effect"), "{landed}");
}

/// The first tag form of the result of `url`, as its opening tag.
fn form_opening_of<'a>(page: &'a str, url: &str) -> &'a str {
    page.split("<form ")
        .find(|form| {
            form.contains(r#"action="/tag""#)
                && form.contains(&format!(r#"name="url" value="{url}""#))
        })
        .unwrap_or_else(|| panic!("no tag form for {url}"))
        .split('>')
        .next()
        .unwrap()
}

#[tokio::test]
async fn both_tag_forms_carry_the_pages_title_escaped_cut_and_with_the_host_as_fallback() {
    let (web, _engine) = start().await;
    let page = fetch(format!("{web}/search?q=odd-titles")).await;
    let markup = form_opening_of(&page, "https://odd.test/markup");
    assert!(
        markup.contains(
            r#"data-page-title="&#60;script&#62;alert(1)&#60;/script&#62; &#38; &#34;q&#34;""#
        ),
        "{markup}"
    );
    assert!(!page.contains("<script>alert(1)"), "{page}");
    // About 80 characters, then an ellipsis.
    let long = form_opening_of(&page, "https://odd.test/long");
    let title = long.split(r#"data-page-title=""#).nth(1).unwrap();
    let title = title.split('"').next().unwrap();
    assert_eq!(title.chars().count(), 81, "{title}");
    assert!(title.starts_with("long title long title") && title.ends_with("lon…"));
    // No title: the URL's host.
    let none = form_opening_of(&page, "https://odd.test/none");
    assert!(none.contains(r#"data-page-title="odd.test""#), "{none}");

    // The label menu's form (a carried label) names the page as well.
    let results = results_page(&web).await;
    let own = tag_form_opening(&results, "transphobic");
    assert!(own.contains(r#"data-page-title="Labelled story""#), "{own}");
    let missing = tag_form_opening(&results, "slop");
    assert!(
        missing.contains(r#"data-page-title="Labelled story""#),
        "{missing}"
    );
}

#[tokio::test]
async fn without_the_script_the_confirmation_names_the_page_for_each_direction() {
    let (web, _engine) = start().await;
    let forms = post_forms(&results_page(&web).await);
    let browser = browser();
    for (filter, action, words) in [
        ("slop", "belongs", "you voted that it belongs to"),
        ("transphobic", "does_not_belong", "is wrong for it"),
        ("slop", "untag", "your vote on"),
    ] {
        let form = tag_form_for(&forms, PAGE, filter);
        let response = browser
            .post(format!("{web}/tag"))
            .form(&form.fields(Some(("action", action))))
            .send()
            .await
            .unwrap();
        let location = response.headers()["location"].to_str().unwrap().to_owned();
        let landed = fetch(format!("{web}{location}")).await;
        let confirmation = landed
            .split(r#"tag-confirmation"><bdi>"#)
            .nth(1)
            .unwrap_or_else(|| panic!("{action}: no confirmation in {landed}"));
        let confirmation = confirmation.split("</bdi>").next().unwrap();
        assert!(
            confirmation.starts_with("Labelled story: "),
            "{action}: {confirmation}"
        );
        assert!(confirmation.contains(words), "{action}: {confirmation}");
    }
    // A page the results no longer hold is named by its id; an unknown action says nothing.
    let landed = fetch(format!(
        "{web}/search?q=story&tagged=slop&tagged_id=page%3Agone.test%2F&tagged_action=belongs"
    ))
    .await;
    assert!(landed.contains("page:gone.test/: you voted"), "{landed}");
    let landed = fetch(format!(
        "{web}/search?q=story&tagged=slop&tagged_id=page%3Agone.test%2F&tagged_action=nope"
    ))
    .await;
    assert!(!landed.contains("tag-confirmation"), "{landed}");
}

#[tokio::test]
async fn the_script_shows_the_forms_effect_line_in_its_toast_and_the_notice_style_exists() {
    let script = include_str!("../../static/js/tagging.js");
    assert!(script.contains("form.dataset.effect"));
    assert!(script.contains("toast-effect"));
    // The page voted on is its own line above the vote, from the form and for queued votes.
    assert!(script.contains("form.dataset.pageTitle"));
    assert!(script.contains("toast-page"));
    assert!(script.contains("form?.dataset.pageTitle || tag.id"));
}

#[tokio::test]
async fn the_tag_form_of_the_longest_query_fits_the_body_limit_and_a_larger_body_is_413() {
    let (web, engine) = start().await;
    let browser = browser();
    // 8,192 bytes, each percent-encoded in `back` and again in the form body.
    let mut url = reqwest::Url::parse(&format!("{web}/search")).unwrap();
    url.query_pairs_mut().append_pair("q", &"ä".repeat(4096));
    let page = fetch(url.to_string()).await;
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "transphobic");
    let fields = form.fields(Some(("action", "belongs")));
    let response = browser
        .post(format!("{web}/tag"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(posts(&engine).len(), 1);

    let mut padded = fields.clone();
    padded.push(("pad".to_owned(), "a".repeat(web::MAX_FORM_BYTES)));
    let response = browser
        .post(format!("{web}/tag"))
        .form(&padded)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    assert_eq!(posts(&engine).len(), 1, "refused before the handler");
}

#[tokio::test]
async fn a_missing_or_wrong_csrf_token_is_refused_and_nothing_reaches_the_engine() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let browser = browser();
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let tag = tag_form_for(&forms, PAGE, "slop");
    let allow = forms_to(&forms, "/allowlist")[0];
    let submit = &submit_form(&web, MAINTAINER).await;

    let with = |form: &Form, token: Option<&str>, extra: &[(&str, &str)]| {
        let mut fields: Vec<(String, String)> = form
            .hidden
            .iter()
            .filter(|(n, _)| n != "csrf")
            .cloned()
            .collect();
        fields.extend(token.map(|t| ("csrf".to_owned(), t.to_owned())));
        fields.extend(
            extra
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned())),
        );
        (form.action.clone(), fields)
    };
    let tokens = [
        tag.hidden("csrf"),
        allow.hidden("csrf"),
        submit.hidden("csrf"),
    ];
    let mut attempts = Vec::new();
    for (form, extra) in [
        (tag, vec![("action", "belongs")]),
        (allow, vec![]),
        (submit, vec![]),
    ] {
        attempts.push(with(form, None, &extra));
        attempts.push(with(form, Some(""), &extra));
        attempts.push(with(form, Some("not-a-token"), &extra));
        // A real token, made for another form: refused too.
        for other in &tokens {
            if *other != form.hidden("csrf") {
                attempts.push(with(form, Some(other), &extra));
            }
        }
    }
    for (action, fields) in attempts {
        let response = browser
            .post(format!("{web}{action}"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{action} {fields:?}");
        assert!(
            text(response)
                .await
                .contains("expired or did not come from this site")
        );
    }
    // A body that is no form at all never gets as far as the engine either.
    let response = browser
        .post(format!("{web}/tag"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    assert_eq!(posts(&engine), []);

    // The matching tokens work.
    let response = browser
        .post(format!("{web}/tag"))
        .form(&tag.fields(Some(("action", "belongs"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn a_token_is_refused_from_another_visitor_and_without_the_cookie() {
    let (web, engine) = start().await;
    let forms = post_forms(&results_page(&web).await);
    let fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    for cookie in [Some(OTHER_COOKIE), None] {
        let response = browser_with(cookie)
            .post(format!("{web}/tag"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403, "{cookie:?}");
        // The other cookie is well formed, so it is kept; a browser without one gets one.
        assert_eq!(
            response.headers().contains_key("set-cookie"),
            cookie.is_none(),
            "{cookie:?}"
        );
    }
    assert_eq!(posts(&engine), []);

    let response = browser()
        .post(format!("{web}/tag"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn a_new_visitor_gets_its_own_cookie_and_its_forms_hold_with_it_only() {
    let (web, engine) = start().await;
    let (cookie, attributes, page) = new_visitor(&web).await;
    assert!(cookie.starts_with("myriad-visitor="), "{cookie}");
    assert_eq!(attributes, "Path=/; HttpOnly; SameSite=Strict");
    let (second, _, _) = new_visitor(&web).await;
    assert_ne!(cookie, second);

    let forms = post_forms(&page);
    let fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    for (cookie, status) in [(&second, 403), (&cookie, 303)] {
        let response = browser_with(Some(cookie))
            .post(format!("{web}/tag"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{cookie}");
        assert!(!response.headers().contains_key("set-cookie"));
    }
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn over_https_the_cookie_is_secure_and_only_the_prefixed_name_counts() {
    let (web, engine) = start_with(true).await;
    let (cookie, attributes, page) = new_visitor(&web).await;
    assert!(cookie.starts_with("__Host-myriad-visitor="), "{cookie}");
    assert_eq!(attributes, "Path=/; HttpOnly; SameSite=Strict; Secure");

    let forms = post_forms(&page);
    let fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    // The same value under the unprefixed name, as a sibling host could set it, is not read.
    let unprefixed = cookie.trim_start_matches("__Host-");
    for (cookie, status) in [(unprefixed, 403), (cookie.as_str(), 303)] {
        let response = browser_with(Some(cookie))
            .post(format!("{web}/tag"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{cookie}");
    }
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn the_allowlist_action_posts_the_url_and_returns_to_the_results() {
    let (web, engine) = start().await;
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let form = forms_to(&forms, "/allowlist")[0];
    let response = browser()
        .post(format!("{web}/allowlist"))
        .form(&form.fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(
        response.headers()["location"],
        "/search?q=story&local_only=false&low_trust=false"
    );
    assert_eq!(
        posts(&engine),
        [(
            "/allowlist".to_owned(),
            json!({ "url": "https://blocked.test/page" })
        )]
    );
}

#[tokio::test]
async fn a_tag_sent_by_the_script_answers_with_the_result_as_the_reloaded_page_shows_it() {
    let (web, engine) = start().await;
    let forms = post_forms(&results_page(&web).await);
    let form = tag_form_for(&forms, "https://low.test/page", "transphobic");
    let response = by_script(&web, "/tag", &form.fields(Some(("action", "belongs")))).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    // The engine's answer: no hold asked, consent given.
    assert!(response.headers().get("x-tag-send-at").is_none());
    assert_eq!(response.headers()["x-tag-consented"], "true");
    let fragment = text(response).await;
    assert!(
        fragment
            .trim_start()
            .starts_with(r#"<div class="result block" data-page-id="page:low.test/page">"#),
        "{fragment}"
    );
    assert!(
        fragment.contains(
            r#"<summary class="tag is-danger badge filter-label" title="Transphobic">transphobic</summary>"#
        ),
        "{fragment}"
    );
    assert!(fragment.contains("Low trust story"), "{fragment}");
    assert!(!fragment.contains("Labelled story"), "{fragment}");
    assert!(!fragment.contains("<html"), "{fragment}");
    assert_eq!(
        posts(&engine),
        [(
            "/tags".to_owned(),
            json!({ "url": "https://low.test/page", "filter": "transphobic", "action": "belongs" })
        )]
    );
    // The search ran again with the switches of the page the form came from.
    assert_eq!(
        engine.searches.lock().unwrap()[1],
        "q=story&local_only=false&low_trust=false"
    );
    let reloaded = results_page(&web).await;
    assert!(
        lines(&reloaded).contains(&lines(&fragment)),
        "{fragment}\nis not part of\n{reloaded}"
    );
}

#[tokio::test]
async fn allow_this_page_sent_by_the_script_answers_with_the_result_no_longer_blocked() {
    let (web, engine) = start().await;
    let forms = post_forms(&results_page(&web).await);
    let allow = forms_to(&forms, "/allowlist")[0].fields(None);
    let response = by_script(&web, "/allowlist", &allow).await;
    assert_eq!(response.status(), 200);
    let fragment = text(response).await;
    assert!(fragment.contains("Blocked story"), "{fragment}");
    assert!(!fragment.contains("locally blocked"), "{fragment}");
    let forms = post_forms(&fragment);
    assert!(forms_to(&forms, "/allowlist").is_empty(), "{fragment}");
    assert_eq!(forms_to(&forms, "/tag").len(), 2, "{fragment}");
    assert_eq!(
        posts(&engine),
        [(
            "/allowlist".to_owned(),
            json!({ "url": "https://blocked.test/page" })
        )]
    );
    let reloaded = results_page(&web).await;
    assert!(
        lines(&reloaded).contains(&lines(&fragment)),
        "{fragment}\nis not part of\n{reloaded}"
    );
}

#[tokio::test]
async fn a_result_a_script_tag_removes_from_the_page_answers_no_content() {
    let (web, _) = start().await;
    let forms = post_forms(&results_page(&web).await);
    // A low-trust peer's page that a block filter holds is dropped.
    let form = tag_form_for(&forms, "https://low.test/page", "slop");
    let response = by_script(&web, "/tag", &form.fields(Some(("action", "belongs")))).await;
    assert_eq!(response.status(), 204);
    assert_eq!(text(response).await, "");
    assert!(!results_page(&web).await.contains("Low trust story"));
}

#[tokio::test]
async fn a_script_request_with_a_missing_or_wrong_header_token_is_refused_and_nothing_reaches_the_engine()
 {
    let (web, engine) = start().await;
    let forms = post_forms(&results_page(&web).await);
    let tag = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    let allow = forms_to(&forms, "/allowlist")[0].fields(None);
    let token = |fields: &[(String, String)]| {
        let csrf = fields.iter().find(|(name, _)| name == "csrf").unwrap();
        csrf.1.clone()
    };
    let (tag_token, allow_token) = (token(&tag), token(&allow));
    for (action, fields, other) in [
        ("/tag", &tag, &allow_token),
        ("/allowlist", &allow, &tag_token),
    ] {
        // The body keeps the form's valid token: once the header is sent, only the header counts.
        for header in ["", "not-a-token", other.as_str()] {
            let response = with_header(&web, action, fields, header).await;
            assert_eq!(response.status(), 403, "{action} {header:?}");
            assert!(
                text(response)
                    .await
                    .contains("expired or did not come from this site")
            );
        }
    }
    assert_eq!(posts(&engine), []);
    assert_eq!(engine.searches.lock().unwrap().len(), 1, "searched again");

    for (action, fields) in [("/tag", &tag), ("/allowlist", &allow)] {
        let response = by_script(&web, action, fields).await;
        assert_eq!(response.status(), 200, "{action}");
    }
    assert_eq!(posts(&engine).len(), 2);
}

#[tokio::test]
async fn a_script_action_from_a_page_that_is_no_results_page_gets_the_plain_redirect() {
    let (web, engine) = start().await;
    let forms = post_forms(&results_page(&web).await);
    let mut fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    for (back, location) in [
        ("/tags", "/tags"),
        ("/search", "/search"),
        ("//evil.test/search?q=story", "/"),
    ] {
        fields.retain(|(name, _)| name != "back");
        fields.push(("back".to_owned(), back.to_owned()));
        let response = by_script(&web, "/tag", &fields).await;
        assert_eq!(response.status(), 303, "{back}");
        assert_eq!(response.headers()["location"], location, "{back}");
    }
    assert_eq!(posts(&engine).len(), 3);
    assert_eq!(engine.searches.lock().unwrap().len(), 1, "searched again");
}

#[tokio::test]
async fn a_redirect_goes_to_a_local_path_only() {
    let (web, _) = start().await;
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "slop");
    for back in [
        "//evil.test/",
        "https://evil.test/",
        "/\\evil.test",
        "/x\r\nSet-Cookie: a=b",
        "",
    ] {
        let mut fields = form.fields(Some(("action", "belongs")));
        fields.retain(|(n, _)| n != "back");
        fields.push(("back".to_owned(), back.to_owned()));
        let response = browser()
            .post(format!("{web}/tag"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 303, "{back:?}");
        assert_eq!(response.headers()["location"], "/", "{back:?}");
    }
}

#[tokio::test]
async fn engine_refusals_render_a_page_and_incomplete_forms_never_reach_the_engine() {
    let (web, engine) = start().await;
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "slop");

    *engine.tag_failure.lock().unwrap() = Some((StatusCode::BAD_REQUEST, "not a page URL"));
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&form.fields(Some(("action", "belongs"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body = text(response).await;
    assert!(body.contains("not a page URL"), "{body}");
    assert!(
        !body.contains(PAGE),
        "the page does not echo the tag's URL: {body}"
    );

    *engine.tag_failure.lock().unwrap() = Some((StatusCode::INTERNAL_SERVER_ERROR, "boom detail"));
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&form.fields(Some(("action", "belongs"))))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    // Any non-2xx shows the engine's message, with a 5xx as 502.
    assert!(text(response).await.contains("boom detail"));

    let before = posts(&engine).len();
    for action in ["", "delete", "BELONGS"] {
        let response = browser()
            .post(format!("{web}/tag"))
            .form(&form.fields(Some(("action", action))))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{action:?}");
    }
    assert_eq!(posts(&engine).len(), before);
}

#[tokio::test]
async fn this_browsers_own_tags_offer_undo_on_their_label_and_in_the_menu() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![json!({
        "maintainer": MAINTAINER, "consented": true,
        "tags": [
            queued("page:news.test/story", "transphobic", "belongs", true, Some(4_000_000_000)),
            queued("page:low.test/page", "slop", "does_not_belong", false, None),
        ],
    })];
    let forms = post_forms(&results_page(&web).await);
    let with_undo = |action: &str| {
        vec![
            ("action".to_owned(), action.to_owned()),
            ("action".to_owned(), "untag".to_owned()),
        ]
    };
    // A carried label: "this label is wrong" and "undo".
    assert_eq!(
        tag_form_for(&forms, PAGE, "transphobic").buttons,
        with_undo("does_not_belong")
    );
    // A label the tag took away: "belongs" again, or "undo".
    assert_eq!(
        tag_form_for(&forms, "https://low.test/page", "slop").buttons,
        with_undo("belongs")
    );
    // Others have no undo.
    assert_eq!(
        tag_form_for(&forms, "https://low.test/page", "transphobic").buttons,
        [("action".to_owned(), "belongs".to_owned())]
    );
}

#[tokio::test]
async fn the_scripts_answer_carries_the_configured_probation_for_its_toast() {
    for (web, engine, expected) in [
        {
            let (web, engine) = crate::support::start_probation(7).await;
            (web, engine, Some("7"))
        },
        {
            let (web, engine) = start().await;
            (web, engine, None)
        },
    ] {
        let _ = engine;
        let forms = post_forms(&results_page(&web).await);
        let form = tag_form_for(&forms, "https://low.test/page", "transphobic");
        let mut fields = form.fields(Some(("action", "belongs")));
        fields.push(("hold_secs".to_owned(), "15".to_owned()));
        let response = by_script(&web, "/tag", &fields).await;
        assert_eq!(response.status(), 200);
        let header = response.headers().get("x-tag-probation-days");
        assert_eq!(header.map(|value| value.to_str().unwrap()), expected);
    }
}

#[tokio::test]
async fn the_scripts_hold_and_signature_reach_the_engine_and_its_answer_comes_back_in_headers() {
    let (web, engine) = start().await;
    *engine.tag_answer.lock().unwrap() =
        Some(json!({ "send_at": 1_761_650_015, "consented": false }));
    let forms = post_forms(&results_page(&web).await);
    let form = tag_form_for(&forms, "https://low.test/page", "transphobic");
    let mut fields = form.fields(Some(("action", "belongs")));
    for (name, value) in [
        ("hold_secs", "15".to_owned()),
        ("day", "20400".to_owned()),
        ("certificate", certificate().to_string()),
        ("signature", "TAGSIG".to_owned()),
    ] {
        fields.push((name.to_owned(), value));
    }
    let response = by_script(&web, "/tag", &fields).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-tag-send-at"], "1761650015");
    assert_eq!(response.headers()["x-tag-consented"], "false");
    assert_eq!(
        posts(&engine),
        [(
            "/tags".to_owned(),
            json!({
                "url": "https://low.test/page", "filter": "transphobic", "action": "belongs",
                "hold_secs": 15, "day": 20_400, "certificate": certificate(), "signature": "TAGSIG",
            })
        )]
    );

    // A plain form's extra fields are not the script's: they are dropped, and the web asks for
    // the hold itself.
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(
        posts(&engine)[1].1,
        json!({
            "url": "https://low.test/page", "filter": "transphobic", "action": "belongs",
            "hold_secs": 15,
        })
    );

    // Malformed or partial script fields reach no engine.
    let base = form.fields(Some(("action", "belongs")));
    let with = |extra: &[(&str, &str)]| {
        let mut fields = base.clone();
        fields.extend(
            extra
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned())),
        );
        fields
    };
    for bad in [
        with(&[("hold_secs", "301")]),
        with(&[("hold_secs", "soon")]),
        with(&[("day", "20400"), ("signature", "TAGSIG")]),
        with(&[
            ("day", "20400"),
            ("certificate", "[]"),
            ("signature", "TAGSIG"),
        ]),
        with(&[("day", "x"), ("certificate", "{}"), ("signature", "TAGSIG")]),
    ] {
        let response = by_script(&web, "/tag", &bad).await;
        assert_eq!(response.status(), 400, "{bad:?}");
    }
    let mut untag = form.fields(Some(("action", "untag")));
    untag.extend([
        ("day".to_owned(), "20400".to_owned()),
        ("certificate".to_owned(), "{}".to_owned()),
        ("signature".to_owned(), "S".to_owned()),
    ]);
    assert_eq!(by_script(&web, "/tag", &untag).await.status(), 400);
    assert_eq!(posts(&engine).len(), 2);
}

#[tokio::test]
async fn an_engine_refusal_of_a_scripts_vote_comes_back_as_marked_plain_text() {
    let (web, engine) = start().await;
    *engine.tag_failure.lock().unwrap() = Some((
        StatusCode::FORBIDDEN,
        "certificate: not the active one of a user",
    ));
    let forms = post_forms(&results_page(&web).await);
    let fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    // The script gets the engine's status and reason, marked as the engine's.
    let response = by_script(&web, "/tag", &fields).await;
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
    // The web's own refusal (a wrong token) carries no marker.
    let mut wrong = fields.clone();
    wrong.retain(|(name, _)| name != "csrf");
    wrong.push(("csrf".to_owned(), "wrong".to_owned()));
    let response = by_script(&web, "/tag", &wrong).await;
    assert_eq!(response.status(), 403);
    assert!(response.headers().get("x-engine-refusal").is_none());
    // The plain form still gets the notice page.
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(response.headers().get("x-engine-refusal").is_none());
    assert!(
        text(response)
            .await
            .contains("certificate: not the active one of a user")
    );
}

#[tokio::test]
async fn a_second_hosts_filter_is_used_by_its_node_name_signed_by_its_host_name_and_titled_by_its_key()
 {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(two_hosts_filters());
    let page = results_page(&web).await;
    let forms = post_forms(&page);
    // The node name in the form; the host's name for the script to sign.
    let second = tag_form_for(&forms, PAGE, "transphobic@AbCd1234");
    assert_eq!(second.hidden("filter"), "transphobic@AbCd1234");
    let opening = page
        .split("<form ")
        .find(|form| form.contains(r#"value="transphobic@AbCd1234""#) && form.contains(PAGE))
        .unwrap()
        .split('>')
        .next()
        .unwrap();
    assert!(
        opening.contains(r#"data-host-filter="transphobic""#),
        "{opening}"
    );
    assert!(
        opening.contains(r#"data-title="transphobic, hosted by key AbCd 1234 XyZw 5678…""#),
        "{opening}"
    );
    // The first host's filter is signed by its own name.
    let first = page
        .split("<form ")
        .find(|form| form.contains(r#"name="filter" value="transphobic""#) && form.contains(PAGE))
        .unwrap();
    assert!(
        first.contains(r#"data-host-filter="transphobic""#),
        "{first}"
    );
    // The ranking radios use the node name.
    assert!(
        page.contains(r#"name="role-transphobic@AbCd1234" value="none" checked"#),
        "{page}"
    );

    // Queued under the node name, signed over the host's.
    *engine.pending.lock().unwrap() = vec![json!({
        "maintainer": "http://filters-2:29175", "consented": true,
        "tags": [queued("page:news.test/story", "transphobic@AbCd1234", "belongs", false, None)],
    })];
    let fragment = consent_fragment(&web, "http://filters-2:29175").await;
    assert!(
        fragment.contains(r#"<li data-id="page:news.test/story" data-filter="transphobic@AbCd1234" data-host-filter="transphobic""#),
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
    assert_eq!(queue[0]["tags"][0]["filter"], "transphobic@AbCd1234");
    assert_eq!(queue[0]["tags"][0]["host_filter"], "transphobic");
}

#[tokio::test]
async fn tag_actions_are_limited_per_client_address_and_only_what_reaches_the_engine_counts() {
    let (url, crawler, engine) = fake_engine().await;
    let trusted = common::limits::parse_trusted_proxies("127.0.0.1").unwrap();
    let config = web::Config {
        trusted_proxies: trusted,
        ..web::Config::new(&url, &crawler)
    };
    let router = web::app(&config, None).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap()
    });
    let forms = post_forms(&results_page(&web).await);
    let fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    // As the TLS proxy forwards two visitors.
    let tag = async |client: &str, script: bool| {
        if script {
            let token = fields
                .iter()
                .find(|(name, _)| name == "csrf")
                .unwrap()
                .1
                .clone();
            let body: Vec<(String, String)> = fields
                .iter()
                .filter(|(name, _)| name != "csrf")
                .cloned()
                .collect();
            browser()
                .post(format!("{web}/tag"))
                .header("x-forwarded-for", client)
                .header("x-csrf-token", token)
                .form(&body)
                .send()
                .await
                .unwrap()
        } else {
            browser()
                .post(format!("{web}/tag"))
                .header("x-forwarded-for", client)
                .form(&fields)
                .send()
                .await
                .unwrap()
        }
    };
    // A refused token does not count.
    for _ in 0..5 {
        let response = browser()
            .post(format!("{web}/tag"))
            .header("x-forwarded-for", "203.0.113.9")
            .form(&with_field(fields.clone(), "csrf", "wrong"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
    }
    // A burst of ten, then refused before the engine. One more action is earned every 2 s, so
    // a slow run may pass a few more: the bound follows the time the run took, not a guess.
    let started = std::time::Instant::now();
    let mut passed = 0;
    let refused = loop {
        let response = tag("203.0.113.9", false).await;
        if response.status() != 303 {
            break response;
        }
        passed += 1;
        assert!(passed <= 100, "no limit");
    };
    let earned = usize::try_from(started.elapsed().as_secs() / 2).unwrap() + 1;
    assert!(
        (10..=10 + earned).contains(&passed),
        "{passed} in {:?}",
        started.elapsed()
    );
    assert_eq!(refused.status(), 429);
    assert!(
        text(refused)
            .await
            .contains("Too many tag actions from this address")
    );
    // The script's refusal is plain text for its toast.
    let mut script_passed = 0;
    let refused = loop {
        let response = tag("203.0.113.9", true).await;
        if response.status() != 200 {
            break response;
        }
        script_passed += 1;
        assert!(script_passed <= 100, "no limit");
    };
    assert_eq!(refused.status(), 429);
    assert!(refused.headers().get("x-engine-refusal").is_none());
    assert!(text(refused).await.starts_with("Too many tag actions"));
    assert_eq!(posts(&engine).len(), passed + script_passed);
    // Another client has its own budget.
    assert_eq!(tag("198.51.100.1", false).await.status(), 303);
    assert_eq!(posts(&engine).len(), passed + script_passed + 1);
}

#[tokio::test]
async fn the_write_limit_trips_at_the_configured_rate() {
    let (url, crawler, engine) = fake_engine().await;
    let config = web::Config {
        // One every 10 s after a burst of two.
        write_per_minute: 6,
        ..web::Config::new(&url, &crawler)
    };
    let router = web::app(&config, None).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap()
    });
    let forms = post_forms(&results_page(&web).await);
    let fields = tag_form_for(&forms, PAGE, "slop").fields(Some(("action", "belongs")));
    let mut passed = 0;
    let refused = loop {
        let response = browser()
            .post(format!("{web}/tag"))
            .form(&fields)
            .send()
            .await
            .unwrap();
        if response.status() != 303 {
            break response;
        }
        passed += 1;
        assert!(passed <= 10, "no limit");
    };
    assert!((2..=3).contains(&passed), "{passed}");
    assert_eq!(refused.status(), 429);
    assert_eq!(posts(&engine).len(), passed);
}

#[tokio::test]
async fn a_page_opened_by_an_allowed_lan_name_tags_with_its_token_as_on_localhost() {
    let hosts = common::local_host::parse_allowed_hosts(Some("151.217.0.7")).unwrap();
    let (web, engine) = start_answering(false, hosts).await;
    let lan = |request: reqwest::RequestBuilder| {
        request
            .header("host", "151.217.0.7:8080")
            .header("sec-fetch-site", "same-origin")
    };
    let page = text(
        lan(browser().get(format!("{web}/search?q=story")))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let fields = tag_form_for(&post_forms(&page), PAGE, "slop").fields(Some(("action", "belongs")));
    let response = lan(browser().post(format!("{web}/tag")))
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(posts(&engine).len(), 1);
    // The redirect is a local path, so it stays on the name the visitor used.
    assert!(
        response.headers()["location"]
            .to_str()
            .unwrap()
            .starts_with("/search?")
    );

    // Without the visitor cookie the token is refused, whatever name the request uses.
    let response = browser_with(None)
        .post(format!("{web}/tag"))
        .header("host", "151.217.0.7:8080")
        .form(&fields)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(posts(&engine).len(), 1);
}

#[tokio::test]
async fn every_tag_route_names_the_visitor_by_a_hash_of_its_cookie_never_the_cookie() {
    let (web, engine) = start().await;
    *engine.pending.lock().unwrap() = vec![pending_group(true)];
    let page = results_page(&web).await;
    let tag = tag_form_for(&post_forms(&page), PAGE, "slop").fields(Some(("action", "belongs")));
    let tagged = browser()
        .post(format!("{web}/tag"))
        .form(&tag)
        .send()
        .await
        .unwrap();
    assert_eq!(tagged.status(), 303);
    let submitted = browser()
        .post(format!("{web}/tags/submit"))
        .form(&submit_form(&web, MAINTAINER).await.fields(None))
        .send()
        .await
        .unwrap();
    assert_eq!(submitted.status(), 200);
    let expected = visitor_id(COOKIE);
    assert_eq!(expected.len(), 43);
    // GET /tags/pending for the results page's own tags, POST /tags, GET /tags/pending twice
    // (the consent content, the submission), POST /tags/submit.
    let callers = engine.callers.lock().unwrap().clone();
    assert_eq!(callers.len(), 5, "{callers:?}");
    for caller in callers {
        assert_eq!(caller, expected);
        assert!(!COOKIE.contains(&caller));
    }

    // Another visitor is another caller.
    let (other_cookie, _, _) = new_visitor(&web).await;
    let before = engine.callers.lock().unwrap().len();
    text(
        browser_with(Some(&other_cookie))
            .get(format!("{web}/tags/queue"))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let callers = engine.callers.lock().unwrap();
    assert_eq!(callers.len(), before + 1);
    assert_ne!(callers[before], expected);
}
