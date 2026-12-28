//! Fetched content never causes a panic (D0010).

use proptest::prelude::*;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue, LOCATION};
use texting_robots::Robot;

use super::*;
use crate::crawl::fetch::location;
use crate::net::ROBOTS_TOKEN;

/// robots.txt lines, valid or not: group and rule keys with patterns using `*`, `$` and
/// percent escapes, and arbitrary lines.
fn robots_line() -> impl Strategy<Value = String> {
    prop_oneof![
        "(?i)(user-agent|allow|disallow|crawl-delay|sitemap) ?: ?[*$%/a-zA-Z0-9?=&.-]{0,30}( ?#.*)?",
        "user-agent: (MyriadNode|\\*|[a-z-]{0,12})",
        "\\PC{0,60}",
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn robots_txt_parsing_of_random_bytes_never_panics(
        body in prop::collection::vec(any::<u8>(), 0..2048),
        path in "\\PC{0,64}",
    ) {
        if let Ok(robot) = Robot::new(ROBOTS_TOKEN, &body) {
            robot.allowed(&format!("http://example.test/{path}"));
        }
    }

    #[test]
    fn robots_txt_parsing_of_random_rules_never_panics(
        lines in prop::collection::vec(robots_line(), 0..24),
        eol in prop::sample::select(vec!["\n", "\r\n", "\r"]),
        path in "/[*$%/a-zA-Z0-9?=&.-]{0,40}",
    ) {
        if let Ok(robot) = Robot::new(ROBOTS_TOKEN, lines.join(eol).as_bytes()) {
            robot.allowed(&format!("http://example.test{path}"));
        }
    }

    #[test]
    fn location_handling_never_panics(
        value in prop_oneof![
            prop::collection::vec(any::<u8>(), 0..300),
            "(https?:|//|/|\\.\\./|\\?|#|[a-z]+:)?[ -~]{0,100}".prop_map(String::into_bytes),
            "https?://[a-zA-Z0-9.%\\[\\]:@_~-]{0,60}".prop_map(String::into_bytes),
        ],
        base in "/[a-z/.]{0,20}",
    ) {
        let base = url(&format!("http://example.test{base}"));
        let Ok(value) = HeaderValue::from_bytes(&value) else {
            return Ok(());
        };
        let headers = HeaderMap::from_iter([(LOCATION, value)]);
        if let Some(next) = location(&base, &headers) {
            prop_assert!(next.fragment().is_none(), "{next}");
            let _ = common::canonical_page_id(next.as_str());
            // Called under the counts lock, where a panic would poison it.
            domain_key(next.host_str().unwrap_or_default());
            let _ = net::check_url(
                &next,
                Scope::Public,
                &[],
                &Ranges::default(),
                &RefusalCounts::default(),
            );
            stays_in_scope(&next, Scope::Private, &HashSet::from(["example.test".into()]));
        }
    }

    #[test]
    fn content_type_check_never_panics(
        value in prop_oneof![
            prop::collection::vec(any::<u8>(), 0..200),
            "(?i) *(text/html|application/xhtml\\+xml|text/plain)[ -~]{0,40}".prop_map(String::into_bytes),
        ],
    ) {
        if let Ok(value) = HeaderValue::from_bytes(&value) {
            is_html(&HeaderMap::from_iter([(CONTENT_TYPE, value)]));
        }
    }
}
