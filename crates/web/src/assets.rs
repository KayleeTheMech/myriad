//! The static files, embedded in the binary, and the headers every response carries.

use axum::{
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};

pub(crate) const STYLE_CSS: &str = include_str!("../static/css/style.css");
/// Bulma 1.0.4, `css/bulma.min.css` from the release archive; vendored so that no page loads an
/// asset from outside the service (D0018).
pub(crate) const BULMA_CSS: &str = include_str!("../static/vendor/bulma/bulma.min.css");
/// Lucide 1.62.0 icons as one sprite, a hand-picked subset (D0018); used as
/// `<svg class="lucide"><use href="/static/lucide.svg#name"/></svg>`, same origin under the CSP.
pub(crate) const LUCIDE_SVG: &str = include_str!("../static/vendor/lucide/lucide.svg");

/// The tab icon, linked from the pages and served at `/favicon.ico` for browsers that ask there.
pub(crate) const FAVICON_SVG: &str = include_str!("../static/favicon.svg");

/// The results page's enhancement: tag and allowlist forms sent with `fetch`, tag menus closed on
/// Escape or a click outside. It has no automated test, since the project runs no JavaScript
/// engine (no Node.js); the server side it calls is tested, and every form works without it.
pub(crate) const TAGGING_JS: &str = include_str!("../static/js/tagging.js");
/// Local results first, then the full page swapped in. No automated test either.
pub(crate) const SEARCH_JS: &str = include_str!("../static/js/search.js");
/// The search form's "Ranking": leaves choices that change nothing out of the URL.
pub(crate) const RANKING_JS: &str = include_str!("../static/js/ranking.js");
/// The browser's tagger key (D0076): made, stored, backed up and used to sign submitted tags. No
/// automated test either; `/static/js/vectors.html` checks its tag bytes and signatures against
/// the vectors `common` tests, by hand in a real browser.
pub(crate) const TAGGER_JS: &str = include_str!("../static/js/tagger.js");
/// The display page's live view (D0088): polls `/display/data` and updates the figures
/// in place; without it the page reloads itself every 30 s.
pub(crate) const DISPLAY_JS: &str = include_str!("../static/js/display.js");
/// The filters page's "Subscribe from your node": remembers the visitor's home node and sends the
/// browser there; without it the form subscribes on this node.
pub(crate) const FILTERS_JS: &str = include_str!("../static/js/filters.js");
/// Keeps the dashboard's opened toggles across its reloads (D0086).
pub(crate) const DASHBOARD_JS: &str = include_str!("../static/js/dashboard.js");
/// "Index your webpage": solves the signed challenge in a Web Worker (this file is also the
/// worker). Not tested automatically, like the other scripts; the Rust side verifies the nonce.
pub(crate) const SUBMIT_JS: &str = include_str!("../static/js/submit.js");
pub(crate) const VECTORS_HTML: &str = include_str!("../static/js/vectors.html");
pub(crate) const VECTORS_JS: &str = include_str!("../static/js/vectors.js");
/// Shared with `common::signing`'s tests, so both sides sign the same bytes.
pub(crate) const TAG_VECTORS_JSON: &str = include_str!("../static/tag-vectors.json");

pub(crate) const CSS: &str = "text/css; charset=utf-8";
pub(crate) const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
pub(crate) const HTML: &str = "text/html; charset=utf-8";
pub(crate) const JSON: &str = "application/json";
pub(crate) const SVG: &str = "image/svg+xml";

/// Sent on every response: only files of this service load, so an inline script, style
/// attribute or event handler injected through indexed content does not run. The directives
/// after `style-src` only tighten it: no plugins, no `<base>` that redirects relative URLs, no
/// framing (the tag buttons cannot be clickjacked), forms submit to this service only.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; worker-src 'self'; \
    style-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

pub(crate) async fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, content_type)], body)
}

pub(crate) async fn content_security_policy(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::STYLE_CSS;

    /// The body of the first rule whose selector list contains `selector` inside `media`.
    fn rule_in(media: &str, selector: &str) -> &'static str {
        let start = STYLE_CSS
            .find(media)
            .unwrap_or_else(|| panic!("no {media}"));
        let block = &STYLE_CSS[start..];
        let at = block
            .find(selector)
            .unwrap_or_else(|| panic!("no {selector} in {media}"));
        let body = &block[at..];
        &body[..body.find('}').unwrap()]
    }

    #[test]
    fn the_tag_menu_stays_inside_the_viewport_on_phones() {
        let rule = rule_in("@media (max-width: 767px)", ".tagging .tag-menu");
        assert!(
            rule.contains("left: 0") && rule.contains("right: 0"),
            "{rule}"
        );
        assert!(rule.contains("max-width: none"), "{rule}");
    }

    #[test]
    fn touch_targets_and_small_text_meet_their_minimums() {
        assert!(
            rule_in("@media (max-width: 1023px)", ".checkbox {").contains("min-height: 2.75rem")
        );
        assert!(
            rule_in("@media (max-width: 1023px)", "header.level nav .button").contains("2.75rem")
        );
        assert!(
            rule_in("@media (max-width: 1023px)", ".dashboard-section .button").contains("2.75rem")
        );
        let phones = "@media (max-width: 1023px)";
        for selector in [
            "  .ranking summary {",
            "  .filter-card .criteria summary {",
            "  .keys summary {",
            "  .site-footer a {",
            "  .peers summary {",
            "label.label {",
        ] {
            assert!(
                rule_in(phones, selector).contains("padding-block"),
                "{selector}"
            );
        }
        for selector in [
            "  .ranking .role .radio {",
            "  .copy-locator {",
            "  .subscribe-from-home .button {",
        ] {
            assert!(
                rule_in(phones, selector).contains("min-height: 2.75rem"),
                "{selector}"
            );
        }
        for selector in ["  .toast-send .button", "  .result-title > a {"] {
            assert!(
                rule_in(phones, selector).contains("min-height: 2.75rem"),
                "{selector}"
            );
        }
        // The phone cards drop Bulma's cell borders; the plain `.crawl-table td` lost to them.
        assert!(
            rule_in("@media (max-width: 767px)", "  .table.crawl-table td,").contains("border: 0")
        );
        assert!(rule_in(phones, "  .ranking .role {").contains("gap: 0 "));
        assert!(rule_in(phones, "  .site-footer {").contains("row-gap: 0"));
        assert!(rule_in("/* ==== Base", ".live {").contains("font-size: 0.75rem"));
        assert!(rule_in("/* ==== Filters", "code.locator-text").contains("0.8125rem"));
        // The badge's source suffix and `code` in help lines are 12 px like their parents.
        assert!(rule_in("", "\n.label-source {").contains("font-size: 1em"));
        // Host and page text inline beside ours is bidi-isolated.
        assert!(rule_in("", "\n.label-source {").contains("unicode-bidi: isolate"));
        // The source shows on phones too; a wide badge wraps inside itself.
        assert!(!STYLE_CSS.contains(".label-source {\n    display: none"));
        let wrap = rule_in(
            "@media (max-width: 767px)",
            "  .result-title .badge.filter-label {",
        );
        assert!(wrap.contains("white-space: normal") && wrap.contains("max-width: 100%"));
        assert!(rule_in("", "\n.display .recent-title {").contains("unicode-bidi: isolate"));
        assert!(rule_in("", "\n.help code {").contains("font-size: 1em"));
    }
}
