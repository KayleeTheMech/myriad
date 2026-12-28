//! Rules every page keeps: no inline script, style or handler, no asset from outside the service,
//! and no shared cache for a page that holds a visitor's own content.

use std::sync::atomic::Ordering;

use crate::support::{
    FormBody, MAINTAINER, PAGE, Shared, assert_scripts_are_files_under_static, browser, by_script,
    element_attrs, fetch, forms_to, logged_in, maintainer_pages, pending_group, post_forms,
    results_page, start, text, with_field,
};

/// Every kind of HTML the web serves: each page, the notice page, a result fragment, the
/// maintainer's login and dashboard, the peers and display pages, and the static vectors page.
async fn every_page(web: &str, engine: &Shared) -> Vec<String> {
    *engine.pending.lock().unwrap() = vec![pending_group(false)];
    engine.key_storage.store(true, Ordering::SeqCst);
    let fragment_url = format!("{web}/tags/consent?maintainer={MAINTAINER}");
    let consent_fragment = fetch(fragment_url).await;
    // The same form without its confirmation: the consent page.
    let form = post_forms(&consent_fragment).remove(0);
    let consent = text(
        browser()
            .post(format!("{web}/tags/submit"))
            .form(&with_field(form.fields(None), "confirm", ""))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(consent.contains("Submit tags to"), "{consent}");
    let notice = text(
        browser()
            .post(format!("{web}/tag"))
            .form(&[("url", PAGE), ("filter", "slop"), ("action", "belongs")])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(notice.contains("did not come from this site"), "{notice}");
    let results = results_page(web).await;
    let allow = forms_to(&post_forms(&results), "/allowlist")[0].fields(None);
    let fragment = text(by_script(web, "/allowlist", &allow).await).await;
    assert!(fragment.contains("Blocked story"), "{fragment}");
    let (login, dashboard) = maintainer_pages(web).await;
    vec![
        login,
        dashboard,
        fetch(format!("{web}/")).await,
        results,
        fetch(format!("{web}/account")).await,
        fetch(format!("{web}/filters")).await,
        fetch(format!("{web}/peers")).await,
        fetch(format!("{web}/display")).await,
        fetch(format!(
            "{web}/subscribe?filter=http%3A%2F%2Ffilters-2%3A29175%2Ffilters%2Fcats%23key%3DK"
        ))
        .await,
        consent_fragment,
        consent,
        notice,
        fragment,
        fetch(format!("{web}/static/js/vectors.html")).await,
    ]
}

/// Whether `reference` leaves the service: an absolute or a protocol-relative URL.
fn is_outside(reference: &str) -> bool {
    let reference = reference
        .trim()
        .trim_matches(['"', '\''])
        .to_ascii_lowercase();
    reference.starts_with("http://")
        || reference.starts_with("https://")
        || reference.starts_with("//")
}

/// The arguments of every `@import` and `url(` in `css`.
fn css_references(css: &str) -> Vec<String> {
    let mut references = Vec::new();
    for (marker, end) in [("@import", ';'), ("url(", ')')] {
        for rest in css.split(marker).skip(1) {
            let argument = rest.split(end).next().unwrap();
            references.push(argument.trim_start_matches(" url(").to_owned());
        }
    }
    references
}

#[tokio::test]
async fn no_served_html_has_an_inline_script_style_or_event_handler() {
    let (web, engine) = start().await;
    for page in every_page(&web, &engine).await {
        assert_scripts_are_files_under_static(&page);
        assert!(!page.contains("<style"), "{page}");
        for element in page.split('<').skip(1) {
            let tag = element.split('>').next().unwrap();
            // Attribute values are escaped, so a quote inside one cannot start an attribute.
            let attributes = tag.split_whitespace().skip(1);
            for attribute in attributes.filter(|a| a.contains('=')) {
                let name = attribute.split('=').next().unwrap().to_ascii_lowercase();
                assert!(name != "style" && !name.starts_with("on"), "<{tag}>");
            }
        }
    }
}

#[tokio::test]
async fn no_page_or_stylesheet_loads_an_asset_from_outside_the_service() {
    let (web, engine) = start().await;
    let pages = every_page(&web, &engine).await;

    let mut stylesheets = Vec::new();
    for page in &pages {
        let mut assets = element_attrs(page, "link", "href");
        assets.extend(element_attrs(page, "script", "src"));
        assets.extend(element_attrs(page, "img", "src"));
        assets.extend(css_references(page));
        assert!(
            !assets.iter().any(|a| is_outside(a)),
            "{assets:?} in {page}"
        );
        stylesheets.extend(element_attrs(page, "link", "href"));
    }
    stylesheets.sort();
    stylesheets.dedup();
    assert_eq!(
        stylesheets,
        [
            "/static/css/style.css",
            "/static/favicon.svg",
            "/static/vendor/bulma/bulma.min.css"
        ]
    );
    for stylesheet in stylesheets {
        let css = fetch(format!("{web}{stylesheet}")).await;
        let references = css_references(&css);
        assert!(
            !references.iter().any(|r| is_outside(r)),
            "{stylesheet}: {references:?}"
        );
    }
}

#[tokio::test]
async fn pages_with_a_session_or_the_visitors_own_content_are_not_cached() {
    let (web, _) = start().await;
    for path in ["/tags/queue", "/account", "/subscribe"] {
        let response = browser().get(format!("{web}{path}")).send().await.unwrap();
        assert_eq!(
            response.headers()["cache-control"],
            "private, no-store",
            "{path}"
        );
    }
    // Public pages without a session stay cacheable; with one every page is private.
    let response = browser()
        .get(format!("{web}/filters"))
        .send()
        .await
        .unwrap();
    assert!(response.headers().get("cache-control").is_none());
    let user = logged_in(&web).await;
    for path in ["/", "/filters", "/search?q=story", "/peers"] {
        let response = user.get(format!("{web}{path}")).send().await.unwrap();
        assert_eq!(
            response.headers()["cache-control"],
            "private, no-store",
            "{path}"
        );
    }
    let response = user
        .get(format!("{web}/static/css/style.css"))
        .send()
        .await
        .unwrap();
    assert!(response.headers().get("cache-control").is_none());
}

#[tokio::test]
async fn the_pages_link_a_favicon_and_favicon_ico_answers_with_it() {
    let (web, _engine) = start().await;
    for path in ["/", "/display"] {
        let page = fetch(format!("{web}{path}")).await;
        assert!(
            page.contains(r#"<link rel="icon" href="/static/favicon.svg""#),
            "{path}"
        );
    }
    for path in ["/static/favicon.svg", "/favicon.ico"] {
        let response = browser().get(format!("{web}{path}")).send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(
            response.headers()["content-type"],
            "image/svg+xml",
            "{path}"
        );
        assert!(text(response).await.starts_with("<svg"), "{path}");
    }
}
