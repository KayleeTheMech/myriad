//! The filters page: a panel per subscribed filter with the host's text, its key and its locator.

use serde_json::json;

use crate::support::{
    FormBody, HOST_KEY, MAINTAINER, browser, described_filters, element_attrs, fake_engine, fetch,
    spawn, start,
};

/// The stats strip under the title, up to its end.
fn stats_strip(page: &str) -> &str {
    let start = page
        .find(r#"aria-label="This node and its community""#)
        .unwrap_or_else(|| panic!("no stats strip in {page}"));
    let rest = &page[start..];
    &rest[..rest.find("</ul>").unwrap()]
}

#[tokio::test]
async fn the_filters_page_has_a_panel_per_subscribed_filter_and_its_tile_leads_back_to_the_search()
{
    let (web, _) = start().await;
    let home = fetch(format!("{web}/")).await;
    assert_eq!(element_attrs(stats_strip(&home), "a", "href"), ["/filters"]);

    let page = fetch(format!("{web}/filters")).await;
    assert_eq!(element_attrs(stats_strip(&page), "a", "href"), ["/"]);
    // One panel per filter of the engine's `/filters/subscribed`, in its order.
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert_eq!(panels.len(), 2, "{page}");
    let (slop, transphobic) = (panels[0], panels[1]);

    // Title and description are the node's preconfigured text for the filter.
    assert!(slop.contains("Slop"), "{slop}");
    assert!(
        slop.contains("Machine-generated filler, content farms"),
        "{slop}"
    );
    assert!(!slop.contains("Transphobic"), "{slop}");
    assert!(transphobic.contains("Transphobic"), "{transphobic}");
    assert!(
        transphobic.contains("Pages that deny trans people their identity or their rights"),
        "{transphobic}"
    );
    for (panel, usage) in [
        (slop, "blocks pages from the index"),
        (transphobic, "labels results"),
    ] {
        assert!(panel.contains(usage), "{panel}");
        assert!(panel.contains(MAINTAINER), "{panel}");
    }

    // The release line: from the engine's `/filters` where it holds one, else none taken.
    for part in ["released ", "expires in ", "sized for 10 entries"] {
        assert!(slop.contains(part), "{part} in {slop}");
    }
    assert!(
        transphobic.contains("no release taken yet"),
        "{transphobic}"
    );
    assert!(!transphobic.contains("released "), "{transphobic}");
}

#[tokio::test]
async fn a_paused_filter_says_why_on_the_filters_page() {
    let (web, engine) = start().await;
    let reason = "This node does not trust the filter's host at this address now. The subscription is kept <b>";
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "cats", "use": "label", "maintainer": MAINTAINER, "host_key": HOST_KEY,
          "source": "user", "paused": reason },
        { "filter": "dogs", "use": "label", "maintainer": MAINTAINER, "host_key": HOST_KEY,
          "source": "user" },
    ]));
    let page = fetch(format!("{web}/filters")).await;
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert_eq!(panels.len(), 2, "{page}");
    assert!(
        panels[0]
            .contains("<strong>Paused.</strong> This node does not trust the filter&#39;s host"),
        "{}",
        panels[0]
    );
    assert!(
        panels[0].contains("kept &#60;b&#62;."),
        "escaped: {}",
        panels[0]
    );
    assert!(!panels[1].contains("Paused."), "{}", panels[1]);
}

#[tokio::test]
async fn an_outside_filter_says_so_with_the_count_and_the_cap() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "cats", "use": "label", "maintainer": MAINTAINER, "host_key": HOST_KEY,
          "source": "user", "outside": { "used": 2, "cap": 5 } },
        { "filter": "dogs", "use": "label", "maintainer": MAINTAINER, "host_key": HOST_KEY,
          "source": "user" },
    ]));
    let page = fetch(format!("{web}/filters")).await;
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert_eq!(panels.len(), 2, "{page}");
    assert!(
        panels[0].contains("Outside the trusted network.") && panels[0].contains("2 of at most 5"),
        "{}",
        panels[0]
    );
    assert!(
        !panels[1].contains("Outside the trusted network"),
        "{}",
        panels[1]
    );
}

#[tokio::test]
async fn the_filters_page_shows_the_hosts_text_criteria_and_key_fingerprint() {
    let (web, engine) = start().await;
    *engine.filters_answer.lock().unwrap() = Some(described_filters());
    let page = fetch(format!("{web}/filters")).await;
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert_eq!(panels.len(), 2, "{page}");
    let (slop, transphobic) = (panels[0], panels[1]);

    assert!(slop.contains("<h3>Machine &#60;filler&#62;</h3>"), "{slop}");
    // Without the host's description the preset stands in; without criteria no toggle.
    assert!(
        slop.contains("Machine-generated filler, content farms"),
        "{slop}"
    );
    assert!(!slop.contains("What belongs on it"), "{slop}");
    assert!(
        slop.contains(&format!(
            r#"key <span class="fingerprint" title="{HOST_KEY}">Q2F0 c0Fy ZUdy ZWF0</span>"#
        )),
        "{slop}"
    );

    assert!(
        transphobic.contains("Anti-trans pages xxx"),
        "{transphobic}"
    );
    assert!(
        !transphobic.contains("Pages that deny trans people"),
        "{transphobic}"
    );
    let description = transphobic
        .split(r#"<p class="description muted">"#)
        .nth(1)
        .unwrap()
        .split("</p>")
        .next()
        .unwrap();
    assert_eq!(
        description.chars().count(),
        common::FILTER_TEXT_CHARS,
        "{description}"
    );
    assert!(description.ends_with('…'));
    assert!(
        transphobic.contains("<summary>What belongs on it</summary>"),
        "{transphobic}"
    );
    assert!(
        transphobic.contains("Misgendering on purpose belongs; a policy debate does not."),
        "{transphobic}"
    );
    assert!(
        transphobic.contains(r#"<span class="tag is-link badge filter-label">transphobic</span>"#)
    );
    // Each filter's locator, selected whole by a click, with a Copy button the script shows; a
    // label can be subscribed from the visitor's node, or copied and pasted there; a block
    // filter not.
    for (i, name) in ["slop", "transphobic"].into_iter().enumerate() {
        let id = format!("locator-{}", i + 1);
        assert!(
            page.contains(&format!(
                r#"<code class="locator-text" id="{id}">http://filters-1:29175/filters/{name}#key={HOST_KEY}</code>"#
            )),
            "{name}: {page}"
        );
        assert!(
            page.contains(&format!(
                r#"<button class="button is-small is-text copy-locator is-hidden" type="button" data-copy="{id}">Copy</button>"#
            )),
            "{name}: {page}"
        );
    }
    assert!(!slop.contains("Subscribe from your node"), "{slop}");
    assert!(!slop.contains("locator-help"), "{slop}");
    assert!(
        transphobic
            .contains("copy the locator and paste it on that node's <em>Add a filter</em> page"),
        "{transphobic}"
    );
    let form = transphobic
        .split(r#"<form method="get" action="/subscribe""#)
        .nth(1)
        .unwrap();
    assert!(form.contains(r#"name="filter" value="http://filters-1:29175/filters/transphobic""#));
    assert!(form.contains(&format!(r#"name="key" value="{HOST_KEY}""#)));
    // The home node field has no name: without the script nothing of it is sent.
    assert!(
        form.contains(r#"aria-label="Your node's address" data-home>"#),
        "{form}"
    );
    // Plain text, so a bare `127.0.0.1:8082` is not refused before the script adds `http://`.
    assert!(
        form.contains(r#"type="text" inputmode="url""#) && !form.contains(r#"type="url""#),
        "{form}"
    );
    assert!(page.contains(r#"<script type="module" src="/static/js/filters.js"></script>"#));
}

#[tokio::test]
async fn without_the_hosts_metadata_the_presets_and_no_key_show() {
    let (web, _) = start().await;
    let page = fetch(format!("{web}/filters")).await;
    assert!(!page.contains("fingerprint"), "{page}");
    assert!(!page.contains("What belongs on it"), "{page}");
    assert!(page.contains("<h3>Transphobic</h3>"), "{page}");
    // Block filters are configuration (D0058), said on their panel only.
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    assert!(
        panels[0].contains("A block filter is configuration"),
        "{}",
        panels[0]
    );
    assert!(
        !panels[1].contains("A block filter is configuration"),
        "{}",
        panels[1]
    );
    assert!(page.contains(r#"<span class="tag is-danger badge filter-label">transphobic</span>"#));
}

#[tokio::test]
async fn each_locator_is_text_with_a_pointer_to_the_add_a_filter_page_and_no_qr_code() {
    let (web, engine) = start().await;
    let long_host = format!("http://{}.example:29175", "a".repeat(160));
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "cats", "use": "label", "maintainer": "http://filters-2:29175", "host_key": HOST_KEY },
        { "filter": "dogs", "use": "label", "maintainer": long_host, "host_key": HOST_KEY },
    ]));
    let page = fetch(format!("{web}/filters")).await;
    let panels: Vec<&str> = page.split("<section").skip(1).collect();
    let (short, long) = (panels[0], panels[1]);
    assert!(
        short.contains(&format!(
            r#"id="locator-1">http://filters-2:29175/filters/cats#key={HOST_KEY}</code>"#
        )),
        "{short}"
    );
    assert!(
        long.contains(&format!(
            r#"id="locator-2">{long_host}/filters/dogs#key={HOST_KEY}</code>"#
        )),
        "{long}"
    );
    for panel in [short, long] {
        assert!(
            panel.contains(r#"<a href="/subscribe">this node's</a>"#),
            "{panel}"
        );
    }
    assert!(!page.contains("locator-qr"), "{page}");
    assert!(!page.contains("<svg class=\"qr\""), "{page}");
}

#[tokio::test]
async fn with_a_public_address_the_add_a_filter_page_opens_a_filters_address_from_a_scan() {
    let (url, crawler, engine) = fake_engine().await;
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "cats", "use": "label", "maintainer": "http://filters-2:29175", "host_key": HOST_KEY },
    ]));
    let config = web::Config {
        public_url: Some("http://151.217.0.7:8080/".to_owned()),
        ..web::Config::new(&url, &crawler)
    };
    let web = spawn(web::app(&config, None).unwrap()).await;
    let page = fetch(format!("{web}/filters")).await;
    assert!(!page.contains("QR code"), "{page}");
    assert!(
        page.contains(&format!(
            r#"<code class="locator-text" id="locator-1">http://filters-2:29175/filters/cats#key={HOST_KEY}</code>"#
        )),
        "{page}"
    );
    // That page shows the filter's address in the overlay (here with the plain parameters a
    // scan sends); one press of "Show the filter" previews it.
    let opened = fetch(format!(
        "{web}/subscribe?filter=http%3A%2F%2Ffilters-2%3A29175%2Ffilters%2Fcats&key={HOST_KEY}"
    ))
    .await;
    assert!(!opened.contains("subscribe-preview"), "{opened}");
    let show = opened
        .split(r#"<form method="post" action="/subscribe/show" class="inline show-filter">"#)
        .nth(1)
        .unwrap_or_else(|| panic!("no Show the filter in {opened}"));
    let show = show.split("</form>").next().unwrap();
    let fields: Vec<(&str, &str)> = ["csrf", "filter", "key"]
        .into_iter()
        .map(|name| {
            let value = show
                .split(&format!(r#"name="{name}" value=""#))
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap();
            (name, value)
        })
        .collect();
    let shown = browser()
        .post(format!("{web}/subscribe/show"))
        .form(&fields)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(shown.contains("subscribe-preview"), "{shown}");
}

/// A hosted node's own filters: the engine names their public address (`MYRIAD_PUBLIC_FILTERS_URL`)
/// beside the internal maintainer, and every place others copy from shows the public one.
#[tokio::test]
async fn a_hosted_nodes_own_filters_show_their_public_address() {
    let (url, crawler, engine) = fake_engine().await;
    let public = "https://node.example.org:29175";
    *engine.filters_answer.lock().unwrap() = Some(json!([
        { "filter": "cats", "use": "label", "maintainer": MAINTAINER,
          "url": format!("{public}/filters/cats"), "host_key": HOST_KEY },
    ]));
    let config = web::Config {
        public_url: Some("http://151.217.0.7:8080/".to_owned()),
        ..web::Config::new(&url, &crawler)
    };
    let web = spawn(web::app(&config, None).unwrap()).await;
    let page = fetch(format!("{web}/filters")).await;
    assert!(!page.contains(MAINTAINER), "{page}");
    assert!(
        page.contains(&format!(r#"hosted by <span class="url">{public}</span>"#)),
        "{page}"
    );
    assert!(
        page.contains(&format!(
            r#"<code class="locator-text" id="locator-1">{public}/filters/cats#key={HOST_KEY}</code>"#
        )),
        "{page}"
    );
    assert!(
        page.contains(&format!(r#"name="filter" value="{public}/filters/cats""#)),
        "{page}"
    );
}
