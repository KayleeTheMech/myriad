//! The front page and the results page: badges, the tag forms they carry, the low-trust section
//! and the per-search ranking.

use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use tokio::net::TcpListener;

use crate::support::{
    FormBody, MAINTAINER, PAGE, assert_scripts_are_files_under_static, browser, by_script,
    described_filters, element_attrs, fake_engine, fetch, forms_to, post_forms, results_page,
    start, tag_form_for, text,
};

#[tokio::test]
async fn badges_tag_forms_and_the_low_trust_section_render_without_script() {
    let (web, _) = start().await;
    let page = results_page(&web).await;
    assert_scripts_are_files_under_static(&page);

    // The fake engine sends no tone, so the preconfigured red of the filter applies; the label
    // opens its own menu.
    assert!(
        page.contains(
            r#"<details class="label-menu">
      <summary class="tag is-danger badge filter-label" title="Transphobic">transphobic</summary>"#
        ),
        "{page}"
    );
    assert!(
        page.contains(r#"<span class="tag is-dark badge blocked">locally blocked</span>"#),
        "{page}"
    );
    // Once, for the one result whose favor the slop penalty cancelled.
    assert_eq!(page.matches("host penalized locally for slop").count(), 1);
    assert!(
        page.contains("No page has all words; showing pages with any of them."),
        "{page}"
    );

    // One form per result and subscribed filter with exactly the contract's fields, none for the
    // javascript: result. One action per label (D0079): a carried label says it is wrong, a
    // missing one that it belongs; no "undo" without a tag of this browser.
    let forms = post_forms(&page);
    let belongs = [("action".to_owned(), "belongs".to_owned())];
    let wrong = [("action".to_owned(), "does_not_belong".to_owned())];
    for (url, filter, buttons) in [
        (PAGE, "transphobic", &wrong),
        (PAGE, "slop", &belongs),
        ("https://blocked.test/page", "slop", &belongs),
        ("https://blocked.test/page", "transphobic", &belongs),
        ("https://low.test/page", "slop", &belongs),
        ("https://low.test/page", "transphobic", &belongs),
    ] {
        let form = tag_form_for(&forms, url, filter);
        assert_eq!(form.hidden_names(), ["csrf", "url", "filter", "back"]);
        assert_eq!(form.buttons, buttons, "{url} {filter}");
    }
    assert_eq!(forms_to(&forms, "/tag").len(), 6, "{page}");
    assert!(page.contains("block, http://filters-1:29175"), "{page}");
    assert!(page.contains("label, http://filters-1:29175"), "{page}");
    // The id the browser signs, and what the script needs to sign and send.
    assert!(
        page.contains(r#"<div class="result block" data-page-id="page:news.test/story">"#),
        "{page}"
    );
    assert!(
        page.contains(
            r#"data-maintainer="http://filters-1:29175" data-maintainer-shown="http://filters-1:29175" data-title="Transphobic""#
        ),
        "{page}"
    );
    assert_eq!(
        element_attrs(&page, "div", "data-issuer-key"),
        ["ISSUERKEY"]
    );
    assert_eq!(element_attrs(&page, "div", "data-submit-token").len(), 1);

    // The low-trust pages sit in their own marked section below the merged results.
    let section = page
        .find(r#"<section class="low-trust">"#)
        .expect("low-trust section");
    assert!(page[section..].contains("<h2>Low trust</h2>"));
    assert!(page[section..].contains("Low trust story"));
    assert!(page[..section].contains("Labelled story"));
    assert!(!page[..section].contains("Low trust story"));

    // Only the blocked result has an allowlist form.
    let allow = forms_to(&forms, "/allowlist");
    assert_eq!(allow.len(), 1);
    assert_eq!(allow[0].hidden_names(), ["csrf", "url", "back"]);
    assert_eq!(allow[0].hidden("url"), "https://blocked.test/page");
}

#[tokio::test]
async fn the_hosts_tone_and_title_replace_the_presets_on_the_results_page() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(described_filters());
    let page = results_page(&web).await;
    // The host's purple, not the preset red; the title cut to 80 characters with an ellipsis.
    let title = format!("Anti-trans pages {}…", "x".repeat(62));
    assert_eq!(title.chars().count(), common::FILTER_TITLE_CHARS);
    assert!(
        page.contains(&format!(
            r#"<summary class="tag is-link badge filter-label" title="{title}">transphobic</summary>"#
        )),
        "{page}"
    );
    // A tone outside the fixed set reads as grey; the title is escaped.
    assert!(
        page.contains(r#"<span class="tag badge filter-label">slop</span>"#),
        "{page}"
    );
    assert!(
        page.contains(r#"title="Machine &#60;filler&#62;""#),
        "{page}"
    );
    assert!(!page.contains("<filler>"), "{page}");
}

/// A hosted node's own filters: the tag forms keep the internal maintainer the engine matches on
/// and carry the public address for the toast; the Tag menu shows only the public one.
#[tokio::test]
async fn tag_forms_keep_the_internal_maintainer_and_show_the_public_address() {
    let (web, engine) = start().await;
    let public = "https://node.example.org:29175";
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "slop", "use": "block", "maintainer": MAINTAINER,
          "url": format!("{public}/filters/slop") },
        { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER,
          "url": format!("{public}/filters/transphobic") },
    ]));
    let page = results_page(&web).await;
    let shown = format!(r#"data-maintainer="{MAINTAINER}" data-maintainer-shown="{public}""#);
    assert!(page.matches(&shown).count() >= 2, "{page}");
    assert!(page.contains(&format!("block, {public}</small>")), "{page}");
    assert!(!page.contains(&format!(", {MAINTAINER}</small>")), "{page}");
}

/// The engine's `GET /filters/subscribed` with two choosable filters (item 7 slice B).
#[tokio::test]
async fn a_source_in_the_filters_title_shows_on_the_badge_and_none_adds_nothing() {
    let (web, engine) = start().await;
    let with_source = |title: &str| {
        json!([{ "filter": "transphobic", "use": "label", "maintainer": MAINTAINER,
                 "title": title, "tone": "red" }])
    };

    *engine.filters_answer.lock().unwrap() = Some(with_source("Transphobic (Shinigami Eyes)"));
    let page = results_page(&web).await;
    assert!(
        page.contains(
            r#"title="Transphobic (Shinigami Eyes)">transphobic<span class="label-source">Shinigami Eyes</span></summary>"#
        ),
        "{page}"
    );

    // A long source is cut for the badge; the hover title keeps it whole.
    *engine.filters_answer.lock().unwrap() =
        Some(with_source("Transphobic (A very long source name indeed)"));
    let page = results_page(&web).await;
    assert!(
        page.contains(r#"<span class="label-source">A very long source …</span>"#),
        "{page}"
    );

    // No parenthesis, or an empty one: the badge is the label alone.
    for title in ["Transphobic", "Transphobic ()", "Transphobic (open"] {
        *engine.filters_answer.lock().unwrap() = Some(with_source(title));
        let page = results_page(&web).await;
        assert!(!page.contains("label-source\">"), "{title}: {page}");
        assert!(page.contains(">transphobic</summary>"), "{title}: {page}");
    }
}

/// The `href` of the pager's link with `rel`, if the page has one.
fn pager_link(page: &str, rel: &str) -> Option<String> {
    let nav = page.split(r#"<nav class="pager""#).nth(1)?;
    let nav = nav.split("</nav>").next()?;
    let link = nav
        .split("<a ")
        .find(|a| a.contains(&format!(r#"rel="{rel}""#)))?;
    let href = link.split(r#"href=""#).nth(1)?.split('"').next()?;
    Some(href.replace("&amp;", "&").replace("&#38;", "&"))
}

#[tokio::test]
async fn page_links_show_where_there_is_a_neighbour_and_say_the_page() {
    let (web, engine) = start().await;
    // Three pages. The first has Next only, a middle one both, the last Previous only.
    let first = fetch(format!("{web}/search?q=paged")).await;
    assert_eq!(pager_link(&first, "prev"), None);
    assert_eq!(
        pager_link(&first, "next").as_deref(),
        Some("/search?q=paged&local_only=false&low_trust=false&page=2")
    );
    assert!(first.contains("Page 1"), "{first}");
    // No `page` goes to the engine for the first page, as before.
    assert!(!engine.searches.lock().unwrap()[0].contains("page="));

    let middle = fetch(format!("{web}/search?q=paged&page=2")).await;
    assert!(engine.searches.lock().unwrap()[1].contains("page=2"));
    assert_eq!(
        pager_link(&middle, "prev").as_deref(),
        Some("/search?q=paged&local_only=false&low_trust=false")
    );
    assert_eq!(
        pager_link(&middle, "next").as_deref(),
        Some("/search?q=paged&local_only=false&low_trust=false&page=3")
    );
    assert!(middle.contains("Page 2"), "{middle}");

    let last = fetch(format!("{web}/search?q=paged&page=3")).await;
    assert_eq!(
        pager_link(&last, "prev").as_deref(),
        Some("/search?q=paged&local_only=false&low_trust=false&page=2")
    );
    assert_eq!(pager_link(&last, "next"), None);
    assert!(last.contains("Page 3"), "{last}");

    // One page of results: no pager at all.
    let single = fetch(format!("{web}/search?q=story")).await;
    assert!(!single.contains(r#"class="pager""#), "{single}");
}

#[tokio::test]
async fn page_links_keep_the_query_every_switch_and_the_ranking() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(choosable_filters());
    let page = fetch(format!(
        "{web}/search?q=paged&local_only=true&low_trust=false&submitted=1\
         &role-transphobic=none&role-useful=favor&page=2"
    ))
    .await;
    for rel in ["prev", "next"] {
        let link = pager_link(&page, rel).unwrap();
        for kept in [
            "q=paged",
            "local_only=true",
            "low_trust=false",
            "submitted=1",
            "role-transphobic=none",
            "role-useful=favor",
        ] {
            assert!(link.contains(kept), "{rel}: {kept} missing in {link}");
        }
    }
    assert!(pager_link(&page, "next").unwrap().ends_with("&page=3"));
    assert!(!pager_link(&page, "prev").unwrap().contains("page="));
}

#[tokio::test]
async fn a_bad_page_is_the_first_and_tag_forms_return_to_the_page_they_are_on() {
    let (web, engine) = start().await;
    for bad in ["0", "-1", "abc", "", "99999999999999999999"] {
        let page = fetch(format!("{web}/search?q=paged&page={bad}")).await;
        assert!(page.contains("Page 1"), "{bad}: {page}");
        assert!(
            !engine
                .searches
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .contains("page="),
            "{bad}"
        );
    }
    // A form on page 2 comes back to page 2; on page 1 the back path has no page.
    let second = fetch(format!("{web}/search?q=paged&page=2")).await;
    let forms = post_forms(&second);
    let form = tag_form_for(&forms, PAGE, "slop");
    assert!(
        form.hidden("back").ends_with("&page=2"),
        "{}",
        form.hidden("back")
    );
    let first = fetch(format!("{web}/search?q=paged")).await;
    let forms = post_forms(&first);
    let back = tag_form_for(&forms, PAGE, "slop").hidden("back");
    assert!(!back.contains("page="), "{back}");

    // The script's re-search of the voted result asks for the same page.
    let fields = form.fields(Some(("action", "belongs")));
    let response = by_script(&web, "/tag", &fields).await;
    assert!(response.status().is_success());
    let again = engine.searches.lock().unwrap().last().unwrap().clone();
    assert!(again.contains("page=2"), "{again}");
    // Without the script the redirect keeps the page.
    let response = browser()
        .post(format!("{web}/tag"))
        .form(&fields)
        .send()
        .await
        .unwrap();
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    assert!(location.contains("&page=2&tagged="), "{location}");
}

fn choosable_filters() -> Value {
    json!([
        { "filter": "slop", "use": "block", "maintainer": MAINTAINER },
        { "filter": "transphobic", "use": "label", "maintainer": MAINTAINER,
          "default_role": "disfavor" },
        { "filter": "useful", "use": "label", "maintainer": MAINTAINER },
    ])
}

/// The radio checked in `page` for `filter`.
fn checked_role(page: &str, filter: &str) -> String {
    let name = format!(r#"name="role-{filter}" value=""#);
    page.split("<input ")
        .filter(|input| input.contains(&name))
        .find(|input| input.split('>').next().unwrap().contains(" checked"))
        .map(|input| {
            input
                .split(&name)
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_owned()
        })
        .unwrap_or_else(|| panic!("no checked role for {filter} in {page}"))
}

#[tokio::test]
async fn the_ranking_radios_start_at_each_filters_default_and_send_nothing_until_chosen() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(choosable_filters());
    for page in [fetch(format!("{web}/")).await, results_page(&web).await] {
        assert!(page.contains("<summary>Ranking</summary>"), "{page}");
        assert!(!page.contains(r#"<details class="ranking" open"#), "{page}");
        assert_eq!(checked_role(&page, "transphobic"), "disfavor");
        assert_eq!(checked_role(&page, "useful"), "none");
        // A block filter gets no radios.
        assert!(!page.contains("role-slop"), "{page}");
    }
    // The plain link sent no role, so the engine's defaults applied.
    let searched = engine.searches.lock().unwrap()[0].clone();
    assert!(!searched.contains("favor"), "{searched}");

    // Without choosable filters the toggle is not shown.
    *engine.filters_answer.lock().unwrap() =
        Some(json!([{ "filter": "slop", "use": "block", "maintainer": MAINTAINER }]));
    assert!(!results_page(&web).await.contains("Ranking"));
}

#[tokio::test]
async fn a_chosen_ranking_reaches_the_engine_and_stays_with_the_page_and_its_tag_forms() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(choosable_filters());
    let page = fetch(format!(
        "{web}/search?q=story&submitted=1&role-transphobic=none&role-useful=favor"
    ))
    .await;
    let searched = engine.searches.lock().unwrap().last().unwrap().clone();
    assert!(searched.ends_with("&favor=useful&disfavor="), "{searched}");
    assert_eq!(checked_role(&page, "transphobic"), "none");
    assert_eq!(checked_role(&page, "useful"), "favor");
    // The tag forms return to this choice, and the script's re-search asks the engine the same.
    let forms = post_forms(&page);
    let form = tag_form_for(&forms, PAGE, "slop");
    let back = form.hidden("back");
    assert!(
        back.contains("role-transphobic=none&role-useful=favor"),
        "{back}"
    );
    let response = by_script(&web, "/tag", &form.fields(Some(("action", "belongs")))).await;
    assert!(response.status().is_success());
    let again = engine.searches.lock().unwrap().last().unwrap().clone();
    assert!(again.ends_with("&favor=useful&disfavor="), "{again}");
}

#[tokio::test]
async fn an_engine_refusal_of_the_ranking_shows_as_a_notice() {
    // Without the filters the web cannot tell an unknown name, so the engine's refusal shows.
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(json!([]));
    let response = browser()
        .get(format!("{web}/search?q=story&role-unknown=favor"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let page = text(response).await;
    assert!(
        page.contains("The search engine refused the search: favor: unknown filter unknown."),
        "{page}"
    );
}

#[tokio::test]
async fn the_peers_results_show_with_a_notice_when_the_nodes_own_index_gave_none() {
    let (web, _) = start().await;
    for (query, notice) in [
        ("index-busy", "The index of this node is busy or failed;"),
        (
            "index-slow",
            "The index of this node did not answer in time;",
        ),
    ] {
        let response = browser()
            .get(format!("{web}/search?q={query}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let page = text(response).await;
        assert!(page.contains(notice), "{page}");
        assert!(
            page.contains("these results come from its peers only."),
            "{page}"
        );
        assert!(page.contains("Labelled story"), "{page}");
    }
    let page = results_page(&web).await;
    assert!(!page.contains("local-index"), "{page}");
}

#[tokio::test]
async fn a_linked_search_naming_a_filter_this_node_does_not_offer_runs_without_it_and_says_so() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(choosable_filters());
    let response = browser()
        .get(format!(
            "{web}/search?q=story&role-unknown=favor&role-useful=favor&role-transphobic=none"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let page = text(response).await;
    assert!(
        page.contains(
            "This search's link chose filters this node does not offer you, so it ranked \
             without them: unknown."
        ),
        "{page}"
    );
    assert!(page.contains("Labelled story"), "{page}");
    // The known choices went to the engine, the unknown one not; the page keeps them.
    let sent = engine.searches.lock().unwrap().last().unwrap().clone();
    assert!(sent.contains("favor=useful&disfavor="), "{sent}");
    assert!(!sent.contains("unknown"), "{sent}");
    assert_eq!(checked_role(&page, "useful"), "favor");
    assert_eq!(checked_role(&page, "transphobic"), "none");
    assert!(!page.contains("role-unknown"), "{page}");
}

#[tokio::test]
async fn searches_are_limited_per_client_address_and_the_display_is_not_counted() {
    let (url, crawler, engine) = fake_engine().await;
    let config = web::Config {
        trusted_proxies: common::limits::parse_trusted_proxies("127.0.0.1").unwrap(),
        // One every 10 s after a burst of two.
        search_per_minute: 6,
        ..web::Config::new(&url, &crawler)
    };
    let router = web::app(&config, None).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, service).await.unwrap()
    });
    let search = async |client: &str| {
        browser()
            .get(format!("{web}/search?q=story"))
            .header("x-forwarded-for", client)
            .send()
            .await
            .unwrap()
    };
    let mut passed = 0;
    let refused = loop {
        let response = search("203.0.113.9").await;
        if response.status() != 200 {
            break response;
        }
        passed += 1;
        assert!(passed <= 10, "no limit");
    };
    assert!((2..=3).contains(&passed), "{passed}");
    assert_eq!(refused.status(), 429);
    let body = text(refused).await;
    assert!(body.contains("Too many searches from this address"));
    // The form comes back refilled; a followed link's switches stay the node's defaults.
    assert!(body.contains(r#"value="story""#), "{body}");
    assert!(!body.contains(r#"name="submitted""#), "{body}");
    // Refused before the engine, its defaults included.
    assert_eq!(engine.searches.lock().unwrap().len(), passed);
    let defaults = engine.defaults.load(Ordering::SeqCst);
    let refused = browser()
        .get(format!("{web}/search?q=story&submitted=1&local_only=on"))
        .header("x-forwarded-for", "203.0.113.9")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 429);
    let body = text(refused).await;
    assert_eq!(engine.defaults.load(Ordering::SeqCst), defaults);
    // A submitted form comes back as sent: its switches and its "submitted" mark.
    assert!(body.contains(r#"name="submitted""#), "{body}");
    assert!(
        body.contains(r#"name="local_only" value="on" checked"#),
        "{body}"
    );
    assert!(
        !body.contains(r#"name="low_trust" value="on" checked"#),
        "{body}"
    );
    // Another client has its own budget; the front page and the display are not searches.
    assert_eq!(search("198.51.100.1").await.status(), 200);
    for path in ["/", "/display", "/display/data"] {
        let response = browser()
            .get(format!("{web}{path}"))
            .header("x-forwarded-for", "203.0.113.9")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{path}");
    }
}

#[tokio::test]
async fn a_search_from_the_script_shows_local_results_and_marks_the_full_page_as_a_follow_up() {
    let (web, engine) = start().await;
    let last = || engine.searches.lock().unwrap().last().cloned().unwrap();

    let page = fetch(format!("{web}/search?q=story&first=local")).await;
    assert!(last().contains("local_only=true"), "{}", last());
    assert!(!last().contains("follow_up"), "{}", last());
    assert!(page.contains("data-search-waiting"), "{page}");
    // The visitor's own choice stays in the form and in every link and return path.
    assert!(!page.contains("local_only=true"), "{page}");
    // Only the return path of a vote says that the page still waits.
    let forms = post_forms(&page);
    let form = forms_to(&forms, "/tag")[0];
    let back = form.hidden("back");
    assert!(back.ends_with("&first=local"), "{back}");
    assert_eq!(page.matches("first=local").count(), forms.len(), "{page}");
    assert!(!page.contains("peer-node"), "{page}");
    // A vote meanwhile reads the local results again, without waiting or counting a search.
    let response = by_script(&web, "/tag", &form.fields(Some(("action", "belongs")))).await;
    assert!(response.status().is_success());
    assert!(last().contains("local_only=true"), "{}", last());
    assert!(last().contains("follow_up=true"), "{}", last());

    let page = fetch(format!("{web}/search?q=story&first=peers")).await;
    assert!(last().contains("follow_up=true"), "{}", last());
    assert!(!last().contains("local_only=true"), "{}", last());
    assert!(!page.contains("data-search-waiting"), "{page}");

    // Nothing to show ahead of the peers, or not a first page: the page is the ordinary one.
    for query in [
        "q=story&first=local&local_only=on",
        "q=story&first=local&page=2",
    ] {
        let page = fetch(format!("{web}/search?{query}")).await;
        assert!(!page.contains("data-search-waiting"), "{query}: {page}");
    }
    let request = browser()
        .get(format!("{web}/search?q=story&first=local"))
        .header("Sec-Fetch-Site", "cross-site");
    let page = text(request.send().await.unwrap()).await;
    assert!(!page.contains("data-search-waiting"), "{page}");
}
