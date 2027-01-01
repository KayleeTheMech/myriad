use std::collections::HashMap;

use common::test_support::check_default_file;

use super::*;
use crate::crawl::{KIB, MAX_PAGE_BYTES};
use crate::testutil::config_from;

#[test]
fn unset_and_empty_variables_keep_the_defaults() {
    for config in [
        config_from(&[]).unwrap(),
        config_from(&[
            ("MYRIAD_PUBLIC_WORKERS", " "),
            ("MYRIAD_MAX_DEPTH", ""),
            ("MYRIAD_MAX_SITE_HOPS", ""),
        ])
        .unwrap(),
    ] {
        assert_eq!(config.bandwidth_kib_per_sec.get(), 256);
        assert_eq!(config.host_interval, Duration::from_secs(1));
        assert_eq!(config.max_crawl_delay, Duration::from_secs(60));
        // An unconfigured crawler is bounded for the real web.
        assert_eq!(config.max_pages_per_host, Some(50_000));
        assert_eq!(config.max_pages_per_domain, None);
        assert_eq!(config.max_pages_per_volunteered_domain, Some(500));
        assert_eq!(config.max_depth, Some(5));
        assert_eq!(config.max_site_hops, None);
        assert_eq!(config.max_hosts.get(), 100_000);
        assert_eq!(config.max_queued_links.get(), 100_000);
        assert_eq!(config.max_seen_links.get(), 1_000_000);
        assert_eq!(config.robots_cache_origins.get(), 1_000);
        assert_eq!(config.max_nesting.get(), 512);
        assert!(config.crawl_pdf);
        assert_eq!(config.server_timeout, Duration::from_secs(60));
        assert_eq!(config.fetch_timeout, Duration::from_secs(90));
        assert_eq!(config.public_workers.get(), 8);
        assert_eq!(config.private_workers.get(), 1);
        let ranges = &config.ranges;
        assert!(ranges.local.is_empty() && ranges.allow.is_empty() && ranges.deny.is_empty());
        assert_eq!(config.user_agent, "MyriadNode/0.1");
    }
}

#[test]
fn every_variable_is_read() {
    let config = config_from(&[
        ("MYRIAD_HOST_INTERVAL_MS", "0"),
        ("MYRIAD_MAX_CRAWL_DELAY_SECS", "0"),
        ("MYRIAD_MAX_PAGES_PER_HOST", "200"),
        ("MYRIAD_MAX_PAGES_PER_DOMAIN", "500"),
        ("MYRIAD_MAX_PAGES_PER_VOLUNTEERED_DOMAIN", "21"),
        ("MYRIAD_MAX_DEPTH", "0"),
        ("MYRIAD_MAX_SITE_HOPS", "2"),
        ("MYRIAD_MAX_HOSTS", "11"),
        ("MYRIAD_MAX_QUEUED_LINKS", "12"),
        ("MYRIAD_MAX_SEEN_LINKS", "13"),
        ("MYRIAD_ROBOTS_CACHE_ORIGINS", "14"),
        ("MYRIAD_MAX_NESTING", "15"),
        ("MYRIAD_MAX_PDF_BYTES", "16"),
        ("MYRIAD_PDF_PARSE_SECS", "17"),
        ("MYRIAD_SERVER_TIMEOUT_SECS", "5"),
        ("MYRIAD_FETCH_TIMEOUT_SECS", "7"),
        ("MYRIAD_PUBLIC_WORKERS", "3"),
        ("MYRIAD_PRIVATE_WORKERS", "2"),
        ("MYRIAD_BANDWIDTH_KBPS", "64"),
        (
            "MYRIAD_LOCAL_CIDRS",
            "10.99.0.0/24, 192.168.7.0/24,fd00:99::/48",
        ),
        ("MYRIAD_ALLOW_CIDRS", "151.216.0.0/16, 2001:67c:20a1::/48"),
        ("MYRIAD_DENY_CIDRS", "198.51.100.0/24"),
        ("MYRIAD_IP_ALLOWLIST", "8.8.8.8"),
        ("MYRIAD_CRAWLER_CONTACT", "https://example.org/crawler"),
    ])
    .unwrap();
    assert_eq!(
        config.user_agent,
        "MyriadNode/0.1 (+https://example.org/crawler)"
    );
    assert_eq!(config.host_interval, Duration::ZERO);
    assert_eq!(config.max_crawl_delay, Duration::ZERO);
    assert_eq!(config.max_pages_per_host, Some(200));
    assert_eq!(config.max_pages_per_domain, Some(500));
    assert_eq!(config.max_pages_per_volunteered_domain, Some(21));
    assert_eq!(config.max_depth, Some(0));
    assert_eq!(config.max_site_hops, Some(2));
    assert_eq!(config.max_hosts.get(), 11);
    assert_eq!(config.max_queued_links.get(), 12);
    assert_eq!(config.max_seen_links.get(), 13);
    assert_eq!(config.robots_cache_origins.get(), 14);
    assert_eq!(config.max_nesting.get(), 15);
    assert_eq!(config.max_pdf_bytes.get(), 16);
    assert_eq!(config.pdf_timeout, Duration::from_secs(17));
    assert_eq!(config.server_timeout, Duration::from_secs(5));
    assert_eq!(config.fetch_timeout, Duration::from_secs(7));
    assert_eq!(config.public_workers.get(), 3);
    assert_eq!(config.private_workers.get(), 2);
    assert_eq!(config.bandwidth_kib_per_sec.get(), 64);
    let shown = |list: &[Cidr]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        shown(&config.ranges.local),
        ["10.99.0.0/24", "192.168.7.0/24", "fd00:99::/48"]
    );
    assert_eq!(
        shown(&config.ranges.allow),
        ["151.216.0.0/16", "2001:67c:20a1::/48"]
    );
    assert_eq!(shown(&config.ranges.deny), ["198.51.100.0/24"]);
    assert_eq!(config.ip_allowlist, ["8.8.8.8".parse::<IpAddr>().unwrap()]);
}

#[test]
fn unlimited_lifts_the_depth_and_page_limits_and_zero_depth_stays_seeds_only() {
    let config = config_from(&[
        ("MYRIAD_MAX_DEPTH", " unlimited"),
        ("MYRIAD_MAX_PAGES_PER_HOST", "unlimited"),
        ("MYRIAD_MAX_PAGES_PER_DOMAIN", "unlimited "),
    ])
    .unwrap();
    assert_eq!(config.max_depth, None);
    assert_eq!(config.max_pages_per_host, None);
    assert_eq!(config.max_pages_per_domain, None);
    // Only these three limits take the word; the others stay positive numbers.
    assert_eq!(config.max_hosts.get(), 100_000);
    assert!(config_from(&[("MYRIAD_MAX_HOSTS", "unlimited")]).is_err());
    assert_eq!(
        config_from(&[("MYRIAD_MAX_DEPTH", "0")]).unwrap().max_depth,
        Some(0)
    );
    let settings = common::config::Settings::parse(
        "max_depth = \"unlimited\"\nmax_pages_per_domain = \"unlimited\"\n",
    )
    .unwrap();
    let from_file = super::config(|name| settings.var(name)).unwrap();
    assert_eq!(
        (from_file.max_depth, from_file.max_pages_per_domain),
        (None, None)
    );
    assert_eq!(from_file.max_pages_per_host, Some(50_000));
}

#[test]
fn invalid_values_fail_at_startup() {
    for (name, value) in [
        ("MYRIAD_PUBLIC_WORKERS", "0"),
        ("MYRIAD_PRIVATE_WORKERS", "0"),
        ("MYRIAD_PUBLIC_WORKERS", "-1"),
        ("MYRIAD_MAX_PAGES_PER_HOST", "0"),
        ("MYRIAD_MAX_PAGES_PER_DOMAIN", "0"),
        ("MYRIAD_MAX_PAGES_PER_HOST", "many"),
        ("MYRIAD_MAX_DEPTH", "-1"),
        ("MYRIAD_SERVER_TIMEOUT_SECS", "0"),
        ("MYRIAD_FETCH_TIMEOUT_SECS", "1.5"),
        ("MYRIAD_HOST_INTERVAL_MS", "-5"),
        ("MYRIAD_MAX_CRAWL_DELAY_SECS", "-1"),
        ("MYRIAD_MAX_CRAWL_DELAY_SECS", "1.5"),
        ("MYRIAD_BANDWIDTH_KBPS", "0"),
        ("MYRIAD_MAX_HOSTS", "0"),
        ("MYRIAD_MAX_QUEUED_LINKS", "0"),
        ("MYRIAD_MAX_SEEN_LINKS", "none"),
        ("MYRIAD_ROBOTS_CACHE_ORIGINS", "0"),
        ("MYRIAD_MAX_NESTING", "0"),
        ("MYRIAD_MAX_PDF_BYTES", "0"),
        ("MYRIAD_PDF_PARSE_SECS", "0"),
        ("MYRIAD_CRAWLER_CONTACT", "a\r\nX-Injected: 1"),
    ] {
        let err = config_from(&[(name, value)]).unwrap_err();
        assert!(err.contains(name), "{err}");
    }
}

#[test]
fn crawl_preferences_and_enrichment_are_read() {
    let defaults = config_from(&[]).unwrap();
    assert!(defaults.allow_domains.is_empty() && defaults.deny_domains.is_empty());
    assert!(defaults.languages.is_empty());
    assert!(!defaults.enrich_from_peers);
    let config = config_from(&[
        (
            "MYRIAD_ALLOW_DOMAINS",
            "example.org, blog.test,127.0.0.1,nas,localhost",
        ),
        ("MYRIAD_DENY_DOMAINS", "slop-a.test"),
        ("MYRIAD_LANGUAGES", " de,other "),
        ("MYRIAD_ENRICH_FROM_PEERS", "true"),
    ])
    .unwrap();
    let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
    assert_eq!(
        config.allow_domains,
        set(&["example.org", "blog.test", "127.0.0.1", "nas", "localhost"])
    );
    assert_eq!(config.deny_domains, set(&["slop-a.test"]));
    assert_eq!(config.languages, [Some(Language::De), None]);
    assert!(config.enrich_from_peers);
    let off = config_from(&[("MYRIAD_ENRICH_FROM_PEERS", "false")]).unwrap();
    assert!(!off.enrich_from_peers);
}

#[test]
fn invalid_crawl_preferences_fail_at_startup() {
    for (name, value) in [
        // A host name, not its domain id.
        ("MYRIAD_ALLOW_DOMAINS", "www.example.org"),
        ("MYRIAD_DENY_DOMAINS", "de.wikipedia.test"),
        // Public suffixes have no domain id.
        ("MYRIAD_DENY_DOMAINS", "co.uk"),
        ("MYRIAD_ALLOW_DOMAINS", "github.io"),
        ("MYRIAD_ALLOW_DOMAINS", "Example.org"),
        ("MYRIAD_DENY_DOMAINS", "example.org,not a domain"),
        ("MYRIAD_DENY_DOMAINS", "http://example.org/"),
        // Single-label names are written as the URL crate writes hosts: lowercase.
        ("MYRIAD_ALLOW_DOMAINS", "NAS"),
        ("MYRIAD_ALLOW_DOMAINS", "nas:5000"),
        ("MYRIAD_LANGUAGES", "es"),
        ("MYRIAD_LANGUAGES", "en,EN"),
        ("MYRIAD_LANGUAGES", "en de"),
        ("MYRIAD_ENRICH_FROM_PEERS", "yes"),
        ("MYRIAD_ENRICH_FROM_PEERS", "on"),
    ] {
        let err = config_from(&[(name, value)]).unwrap_err();
        assert!(err.contains(name), "{err}");
    }
}

#[test]
fn time_limits_whose_deadline_overflows_fail_at_startup() {
    let max = u64::MAX.to_string();
    for name in ["MYRIAD_FETCH_TIMEOUT_SECS", "MYRIAD_SERVER_TIMEOUT_SECS"] {
        let err = config_from(&[(name, &max)]).unwrap_err();
        assert!(err.contains(name) && err.contains(&max), "{err}");
        // A century still fits.
        assert!(config_from(&[(name, "3155760000")]).is_ok());
    }
}

#[test]
fn invalid_address_ranges_fail_at_startup_naming_the_variable() {
    for (name, value) in [
        ("MYRIAD_LOCAL_CIDRS", "127.0.0.0/8"),
        ("MYRIAD_LOCAL_CIDRS", "169.254.169.254/32"),
        ("MYRIAD_LOCAL_CIDRS", "169.254.0.0/16"),
        ("MYRIAD_LOCAL_CIDRS", "8.8.8.0/24"),
        ("MYRIAD_LOCAL_CIDRS", "fd00::/8"),
        ("MYRIAD_LOCAL_CIDRS", "fe80::/64"),
        ("MYRIAD_LOCAL_CIDRS", "10.0.0.0/8"),
        ("MYRIAD_LOCAL_CIDRS", "172.16.0.0/12"),
        ("MYRIAD_LOCAL_CIDRS", "10.99.0.0/24,10.0.0.0/15"),
        ("MYRIAD_LOCAL_CIDRS", "10.99.0.0"),
        ("MYRIAD_ALLOW_CIDRS", "151.216.0.1/16"),
        ("MYRIAD_ALLOW_CIDRS", "not a range"),
        ("MYRIAD_DENY_CIDRS", "198.51.100.0/33"),
        ("MYRIAD_DENY_CIDRS", "::ffff:198.51.100.0/120"),
        ("MYRIAD_DENY_CIDRS_FILE", "/nonexistent/deny.txt"),
    ] {
        let err = config_from(&[(name, value)]).unwrap_err();
        assert!(err.contains(name), "{err}");
    }
}

#[test]
fn a_range_variable_set_without_a_range_fails_at_startup_and_a_blank_one_is_unset() {
    for name in [
        "MYRIAD_LOCAL_CIDRS",
        "MYRIAD_ALLOW_CIDRS",
        "MYRIAD_DENY_CIDRS",
    ] {
        for value in [",", " , ,"] {
            let err = config_from(&[(name, value)]).unwrap_err();
            assert!(
                err.contains(name) && err.contains("no address range"),
                "{err}"
            );
        }
        for value in ["", "  "] {
            let config = config_from(&[(name, value)]).unwrap();
            assert!(config.ranges.local.is_empty(), "{name}={value:?}");
            assert!(config.ranges.allow.is_empty(), "{name}={value:?}");
            assert!(config.ranges.deny.is_empty(), "{name}={value:?}");
        }
    }
}

/// `settings`' file value of each name read, recorded as read, with `vars` over it.
fn from_file<'a>(
    settings: &'a common::config::Settings,
    vars: &'a [(&str, &str)],
) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        settings.var(name);
        let var = vars.iter().find(|(n, _)| *n == name).map(|(_, v)| v);
        var.map(|v| v.to_string())
            .or_else(|| settings.file_value(name).map(str::to_owned))
    }
}

#[test]
fn the_default_file_holds_the_built_in_defaults_and_every_key_is_known() {
    let text = include_str!("../../../../config/crawler.toml");
    check_default_file(
        text,
        "config/crawler.toml",
        &[("MYRIAD_ENGINE_URL", "http://engine:29173")],
        // Read only to be refused.
        &["MYRIAD_TESTBED_CIDRS"],
        &|var| startup(var),
    );
    // The engine settings are known keys even while no engine is named.
    let with_engine =
        common::config::Settings::parse(&format!("{text}\nengine_url = \"http://engine:29173\"\n"))
            .unwrap();
    let filters = startup(from_file(&with_engine, &[]))
        .unwrap()
        .filters
        .unwrap();
    assert_eq!(filters.every, Duration::from_secs(60));
    with_engine.check_unknown().unwrap();
}

#[test]
fn a_scan_rate_or_filter_wait_the_timers_cannot_hold_fails_at_startup() {
    assert_eq!(
        config_from(&[("MYRIAD_SCAN_RATE", "1000")])
            .unwrap()
            .scan_rate
            .get(),
        1_000
    );
    for rate in ["1001", "2000000000", "4294967295"] {
        let err = config_from(&[("MYRIAD_SCAN_RATE", rate)]).unwrap_err();
        assert!(
            err.contains("MYRIAD_SCAN_RATE") && err.contains("1000"),
            "{err}"
        );
    }
    let with_engine = |wait: &str| {
        let vars = HashMap::from([
            ("MYRIAD_ENGINE_URL", "http://engine-1:29173".to_owned()),
            ("MYRIAD_FILTER_WAIT_SECS", wait.to_owned()),
        ]);
        startup(|name| vars.get(name).cloned())
    };
    let max = u64::MAX.to_string();
    let err = with_engine(&max).unwrap_err();
    assert!(err.contains("MYRIAD_FILTER_WAIT_SECS"), "{err}");
    // A century still fits.
    let filters = with_engine("3155760000").unwrap().filters.unwrap();
    assert_eq!(filters.wait, Duration::from_secs(3_155_760_000));
}

#[test]
fn the_congress_role_files_hold_known_keys_and_pace_each_role() {
    let role = |text: &str| {
        let settings = common::config::Settings::parse(text).unwrap();
        let config = config(from_file(&settings, &[])).unwrap();
        settings.check_unknown().unwrap();
        config
    };
    let strong = role(include_str!(
        "../../../../config/congress/strong/crawler.toml"
    ));
    let pi = role(include_str!("../../../../config/congress/pi/crawler.toml"));
    // 1 MiB/s on the strong node, the per-host wait at its default.
    assert_eq!(strong.bandwidth_kib_per_sec.get(), 1024);
    assert_eq!(strong.host_interval, Duration::from_secs(1));
    assert_eq!(strong.revisit_interval, Some(Duration::from_secs(28_800)));
    assert_eq!(pi.revisit_interval, Some(Duration::from_secs(86_400)));
    assert!(pi.bandwidth_kib_per_sec < strong.bandwidth_kib_per_sec);
    // The Pi has no memory for PDF parses (D0034).
    assert!(strong.crawl_pdf && !pi.crawl_pdf);
    for config in [&strong, &pi] {
        assert!(config.accept_unverified_tls);
        // The site's values stay variables.
        assert!(config.ranges.allow.is_empty() && config.ranges.scan.is_empty());
        // A 2 MiB page fits the fetch time limit at one worker's share of the bandwidth.
        let workers = config.public_workers.get() + config.private_workers.get();
        let share = f64::from(config.bandwidth_kib_per_sec.get()) / workers as f64;
        let needed = (MAX_PAGE_BYTES / KIB) as f64 / share;
        assert!(needed <= config.fetch_timeout.as_secs_f64(), "{needed}");
    }
}

#[test]
fn an_unknown_key_fails_naming_it_and_a_variable_beats_the_file() {
    let settings = common::config::Settings::parse(
        "max_hosts = 7\nmax_hots = 8\nseeds = [\"http://a.test/\", \"http://b.test/\"]\n",
    )
    .unwrap();
    let started = startup(from_file(&settings, &[("MYRIAD_MAX_HOSTS", "9")])).unwrap();
    assert_eq!(started.config.max_hosts.get(), 9);
    assert_eq!(
        started.seeds,
        [
            url::Url::parse("http://a.test/").unwrap(),
            url::Url::parse("http://b.test/").unwrap()
        ]
    );
    let err = settings.check_unknown().unwrap_err();
    assert!(
        err.contains("max_hots") && !err.contains("max_hosts"),
        "{err}"
    );
    // Booleans as the file writes them.
    for (value, on) in [("true", true), ("false", false)] {
        let settings = common::config::Settings::parse(&format!(
            "accept_unverified_tls = {value}\nenrich_from_peers = {value}\n"
        ))
        .unwrap();
        let config = startup(from_file(&settings, &[])).unwrap().config;
        assert_eq!(config.accept_unverified_tls, on);
        assert_eq!(config.enrich_from_peers, on);
        let settings = common::config::Settings::parse(&format!("crawl_pdf = {value}\n")).unwrap();
        let config = startup(from_file(&settings, &[])).unwrap().config;
        assert_eq!(config.crawl_pdf, on);
    }
}

#[test]
fn crawl_pdf_is_read_from_the_variable_and_a_bad_value_fails() {
    for (value, on) in [
        ("0", false),
        ("false", false),
        ("1", true),
        (" true ", true),
    ] {
        assert_eq!(
            config_from(&[("MYRIAD_CRAWL_PDF", value)])
                .unwrap()
                .crawl_pdf,
            on
        );
    }
    let err = config_from(&[("MYRIAD_CRAWL_PDF", "off")]).unwrap_err();
    assert!(err.contains("MYRIAD_CRAWL_PDF"), "{err}");
    // The variable beats the file.
    let settings = common::config::Settings::parse("crawl_pdf = false\n").unwrap();
    let config = config(from_file(&settings, &[("MYRIAD_CRAWL_PDF", "true")])).unwrap();
    assert!(config.crawl_pdf);
}

/// Each row sets one variable and says whether it must be refused; a refusal names the variable.
#[test]
fn every_switch_minimum_and_shared_setting_takes_the_values_it_takes_today() {
    let check = |name: &str, value: &str, refused: bool| match config_from(&[(name, value)]) {
        Ok(_) => assert!(!refused, "{name}={value:?} accepted"),
        Err(err) => {
            assert!(refused, "{name}={value:?} refused: {err}");
            assert!(err.starts_with(name), "{err}");
        }
    };
    let huge = u64::MAX.to_string();
    for name in ["MYRIAD_CRAWL_PDF", "MYRIAD_ACCEPT_UNVERIFIED_TLS"] {
        for (value, refused) in [
            ("0", false),
            ("1", false),
            ("true", false),
            ("false", false),
            (" true ", false),
            (" ", false),
            ("yes", true),
            ("TRUE", true),
        ] {
            check(name, value, refused);
        }
    }
    for (value, refused) in [
        ("true", false),
        ("false", false),
        (" true ", false),
        (" ", false),
        ("1", false),
        ("0", false),
        ("yes", true),
    ] {
        check("MYRIAD_ENRICH_FROM_PEERS", value, refused);
    }
    // Seconds from 1 that the clock can hold; blank is unset, numbers are trimmed.
    for name in [
        "MYRIAD_SCAN_INTERVAL_S",
        "MYRIAD_PDF_PARSE_SECS",
        "MYRIAD_SERVER_TIMEOUT_SECS",
        "MYRIAD_FETCH_TIMEOUT_SECS",
    ] {
        check(name, "0", true);
        check(name, "1", false);
        check(name, " 2 ", false);
        check(name, "-1", true);
        check(name, "x", true);
        check(name, " ", false);
        check(name, &huge, true);
    }
    for name in ["MYRIAD_MAX_PAGES_PER_HOST", "MYRIAD_MAX_PAGES_PER_DOMAIN"] {
        check(name, "0", true);
        check(name, "1", false);
        check(name, "unlimited", false);
        check(name, "many", true);
    }
    for name in ["MYRIAD_MAX_DEPTH", "MYRIAD_MAX_SITE_HOPS"] {
        check(name, "0", false);
        check(name, "unlimited", false);
        check(name, "-1", true);
        check(name, "deep", true);
    }
    for name in [
        "MYRIAD_MAX_HOSTS",
        "MYRIAD_MAX_QUEUED_LINKS",
        "MYRIAD_MAX_SEEN_LINKS",
        "MYRIAD_ROBOTS_CACHE_ORIGINS",
        "MYRIAD_MAX_NESTING",
        "MYRIAD_MAX_PDF_BYTES",
        "MYRIAD_PUBLIC_WORKERS",
        "MYRIAD_PRIVATE_WORKERS",
        "MYRIAD_MAX_VOLUNTEERED_SEEDS",
    ] {
        check(name, "0", true);
        check(name, "1", false);
        check(name, " 2 ", false);
        check(name, "-1", true);
        check(name, "x", true);
    }
    for name in [
        "MYRIAD_REVISIT_INTERVAL_S",
        "MYRIAD_HOST_INTERVAL_MS",
        "MYRIAD_MAX_CRAWL_DELAY_SECS",
    ] {
        check(name, "0", false);
        check(name, "x", true);
    }
    check("MYRIAD_REVISIT_INTERVAL_S", &huge, true);
    check("MYRIAD_MAX_CRAWL_DELAY_SECS", &huge, true);
    check("MYRIAD_SCAN_RATE", "0", true);
    check("MYRIAD_SCAN_RATE", "1000", false);
    check("MYRIAD_SCAN_RATE", "1001", true);
    for name in ["MYRIAD_BANDWIDTH_KBPS", "MYRIAD_SHARE_MAX_INDEX_PAGES"] {
        check(name, "0", true);
        check(name, "1", false);
        check(name, "x", true);
    }
}

#[test]
fn the_old_testbed_variable_fails_at_startup() {
    let err = config_from(&[("MYRIAD_TESTBED_CIDRS", "10.99.0.0/24")]).unwrap_err();
    assert!(err.contains("MYRIAD_LOCAL_CIDRS"), "{err}");
}

#[test]
fn the_deny_file_adds_one_range_per_line_and_skips_comments_and_blank_lines() {
    let path = std::env::temp_dir().join(format!("myriad-deny-{}.txt", std::process::id()));
    std::fs::write(
        &path,
        "# feed of 2026-10-26\n\n203.0.113.0/24\n  2001:db8::/32  # documentation\n",
    )
    .unwrap();
    let path_var = path.to_str().unwrap();
    let config = config_from(&[
        ("MYRIAD_DENY_CIDRS", "198.51.100.0/24"),
        ("MYRIAD_DENY_CIDRS_FILE", path_var),
    ])
    .unwrap();
    let deny: Vec<String> = config.ranges.deny.iter().map(ToString::to_string).collect();
    assert_eq!(deny, ["198.51.100.0/24", "203.0.113.0/24", "2001:db8::/32"]);

    std::fs::write(&path, "203.0.113.0/24\n\n203.0.113.1/24\n").unwrap();
    let err = config_from(&[("MYRIAD_DENY_CIDRS_FILE", path_var)]).unwrap_err();
    std::fs::remove_file(&path).unwrap();
    assert!(err.contains("MYRIAD_DENY_CIDRS_FILE: line 3"), "{err}");
}

#[test]
fn a_spamhaus_drop_style_file_with_semicolon_comments_and_bare_addresses_loads_unchanged() {
    let text = "; Spamhaus DROP List 2026/10/27 - (c) 2026 The Spamhaus Project\n\
                ; Last-Modified: Tue, 27 Oct 2026 12:00:00 GMT\n\
                1.10.16.0/20 ; SBL256894\n\
                203.0.113.7 ; a single address\n\
                2001:db8::1\n\
                2001:db8:1::/48;SBL1\n\
                198.51.100.0/24 # hash comments still work\n";
    let ranges = range_lines("MYRIAD_DENY_CIDRS_FILE", text).unwrap();
    let shown: Vec<String> = ranges.iter().map(ToString::to_string).collect();
    assert_eq!(
        shown,
        [
            "1.10.16.0/20",
            "203.0.113.7/32",
            "2001:db8::1/128",
            "2001:db8:1::/48",
            "198.51.100.0/24"
        ]
    );
    assert!(ranges[1].contains("203.0.113.7".parse().unwrap()));
    assert!(!ranges[1].contains("203.0.113.8".parse().unwrap()));
    for (line, bad) in [
        ("203.0.113.256 ; SBL2", "line 1"),
        ("; header\n::ffff:203.0.113.7", "line 2"),
        ("1.2.3.4 5.6.7.8", "line 1"),
    ] {
        let err = range_lines("MYRIAD_DENY_CIDRS_FILE", line).unwrap_err();
        assert!(
            err.contains(&format!("MYRIAD_DENY_CIDRS_FILE: {bad}")),
            "{err}"
        );
    }
    assert!(
        range_lines("MYRIAD_DENY_CIDRS_FILE", "; only comments\n;\n")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_seed_scan_is_off_by_default_and_read_with_its_ports_rate_and_interval() {
    let defaults = config_from(&[]).unwrap();
    assert!(defaults.ranges.scan.is_empty());
    assert_eq!(defaults.scan_ports, [80, 443]);
    assert_eq!(defaults.scan_rate.get(), 20);
    assert_eq!(defaults.scan_interval, Duration::from_secs(21_600));
    let config = config_from(&[
        ("MYRIAD_ALLOW_CIDRS", "151.216.0.0/16"),
        ("MYRIAD_SCAN_CIDRS", "151.216.0.0/16"),
        ("MYRIAD_SCAN_PORTS", "80, 8080"),
        ("MYRIAD_SCAN_RATE", "5"),
        ("MYRIAD_SCAN_INTERVAL_S", "600"),
    ])
    .unwrap();
    let shown: Vec<String> = config.ranges.scan.iter().map(ToString::to_string).collect();
    assert_eq!(shown, ["151.216.0.0/16"]);
    assert_eq!(config.scan_ports, [80, 8080]);
    assert_eq!(config.scan_rate.get(), 5);
    assert_eq!(config.scan_interval, Duration::from_secs(600));
}

#[test]
fn a_scan_outside_the_allow_ranges_over_a_deny_range_of_ipv6_or_too_large_fails_at_startup() {
    let allow = (
        "MYRIAD_ALLOW_CIDRS",
        "151.216.0.0/16, 2001:67c:20a1::/48, 10.0.0.0/8",
    );
    for (vars, why) in [
        (
            vec![("MYRIAD_SCAN_CIDRS", "151.216.0.0/16")],
            "MYRIAD_ALLOW_CIDRS",
        ),
        (
            vec![allow, ("MYRIAD_SCAN_CIDRS", "151.0.0.0/8")],
            "not inside",
        ),
        (
            vec![allow, ("MYRIAD_SCAN_CIDRS", "151.217.0.0/24")],
            "not inside",
        ),
        (
            vec![allow, ("MYRIAD_SCAN_CIDRS", "2001:67c:20a1::/64")],
            "IPv6",
        ),
        (
            vec![
                allow,
                ("MYRIAD_SCAN_CIDRS", "151.216.0.0/16"),
                ("MYRIAD_DENY_CIDRS", "151.216.66.0/24"),
            ],
            "overlaps 151.216.66.0/24",
        ),
        // Two million addresses, above the default bound of a /12.
        (
            vec![allow, ("MYRIAD_SCAN_CIDRS", "10.0.0.0/11")],
            "MYRIAD_SCAN_MAX_ADDRESSES",
        ),
        (
            vec![
                allow,
                ("MYRIAD_SCAN_CIDRS", "151.216.0.0/16"),
                ("MYRIAD_SCAN_MAX_ADDRESSES", "65535"),
            ],
            "65536 addresses",
        ),
        (vec![allow, ("MYRIAD_SCAN_CIDRS", ",")], "no address range"),
        (vec![("MYRIAD_SCAN_PORTS", "80,0")], "MYRIAD_SCAN_PORTS"),
        (vec![("MYRIAD_SCAN_PORTS", "http")], "MYRIAD_SCAN_PORTS"),
        (vec![("MYRIAD_SCAN_RATE", "0")], "MYRIAD_SCAN_RATE"),
        (
            vec![("MYRIAD_SCAN_INTERVAL_S", "0")],
            "MYRIAD_SCAN_INTERVAL_S",
        ),
    ] {
        let err = config_from(&vars).unwrap_err();
        assert!(
            err.contains("MYRIAD_SCAN") && err.contains(why),
            "{vars:?}: {err}"
        );
    }
    // A /12 is the default bound and passes.
    assert!(config_from(&[allow, ("MYRIAD_SCAN_CIDRS", "10.0.0.0/12")]).is_ok());
}

#[test]
fn shared_seeds_need_the_engine_and_skip_what_an_offer_would_refuse() {
    let shared = "https://de.wikipedia.org/wiki/Hauptseite, ftp://x.test/, https://reddit.com/";
    let vars = |engine: bool| {
        let mut vars = HashMap::from([
            ("MYRIAD_SHARED_SEEDS", shared.to_owned()),
            ("MYRIAD_SHARE_MAX_INDEX_PAGES", "50000".to_owned()),
        ]);
        if engine {
            vars.insert("MYRIAD_ENGINE_URL", "http://engine-1:29173".to_owned());
        }
        vars
    };
    let without = vars(false);
    let err = startup(|name| without.get(name).cloned()).unwrap_err();
    assert!(err.contains("MYRIAD_ENGINE_URL"), "{err}");
    let with = vars(true);
    let config = startup(|name| with.get(name).cloned()).unwrap().config;
    let seeds: Vec<&str> = config.shared_seeds.iter().map(Url::as_str).collect();
    assert_eq!(
        seeds,
        [
            "https://de.wikipedia.org/wiki/Hauptseite",
            "https://reddit.com/"
        ]
    );
    assert_eq!(config.share_max_index_pages, Some(50_000));
    assert!(config_from(&[("MYRIAD_SHARE_MAX_INDEX_PAGES", "0")]).is_err());
    assert!(config_from(&[]).unwrap().shared_seeds.is_empty());
}

/// A seed whose normalized form is over the bound would make the engine refuse every offer.
#[test]
fn a_shared_seed_that_normalizes_over_the_bound_is_skipped() {
    // Each `é` is 2 bytes raw and 6 as `%C3%A9`.
    let long = format!("https://a.test/{}", "é".repeat(500));
    assert!(long.len() <= common::shares::MAX_SEED_BYTES);
    let ok = "https://b.test/";
    let seeds = format!("{long}, {ok}");
    let config = config_from(&[("MYRIAD_SHARED_SEEDS", seeds.as_str())]).unwrap();
    let seeds: Vec<&str> = config.shared_seeds.iter().map(Url::as_str).collect();
    assert_eq!(seeds, [ok]);
}

fn started_with(name: &'static str, value: &'static str) -> Result<super::Startup, String> {
    startup(move |var| (var == name).then(|| value.to_owned()))
}

#[test]
fn host_only_seeds_become_https_urls_with_an_http_fallback_beside_full_urls() {
    let started = started_with(
        "MYRIAD_SEEDS",
        "de.wikipedia.org, spiegel.de:8080, 127.0.0.1, localhost, https://a.test/x, [::1]:9",
    )
    .unwrap();
    let pairs: Vec<[&str; 2]> = started
        .host_seeds
        .iter()
        .map(|[https, http]| [https.as_str(), http.as_str()])
        .collect();
    assert_eq!(
        pairs,
        [
            ["https://de.wikipedia.org/", "http://de.wikipedia.org/"],
            ["https://spiegel.de:8080/", "http://spiegel.de:8080/"],
            ["https://127.0.0.1/", "http://127.0.0.1/"],
            ["https://localhost/", "http://localhost/"],
            ["https://[::1]:9/", "http://[::1]:9/"],
        ]
    );
    let urls: Vec<&str> = started.seeds.iter().map(Url::as_str).collect();
    assert_eq!(urls, ["https://a.test/x"]);
}

#[test]
fn an_invalid_seed_is_skipped_while_a_valid_one_remains() {
    let started = started_with("MYRIAD_SEEDS", "a b, ftp://x.test/, spiegel.de").unwrap();
    assert!(started.seeds.is_empty());
    assert_eq!(started.host_seeds.len(), 1);
}

#[test]
fn seeds_that_are_all_invalid_fail_at_startup_naming_each_entry_and_why() {
    let err = started_with(
        "MYRIAD_SEEDS",
        "ftp://x.test/, https://user:pw@a.test/, a b, de.wikipedia.org/wiki",
    )
    .unwrap_err();
    assert!(err.starts_with("MYRIAD_SEEDS holds no valid seed"), "{err}");
    for part in [
        "\"ftp://x.test/\": scheme ftp is not crawled",
        "\"https://a.test/\": credentials",
        "\"a b\": not a host name",
        "\"de.wikipedia.org/wiki\": not a host name",
    ] {
        assert!(err.contains(part), "{part} missing from {err}");
    }
    // The user name and password never reach the error or the log.
    assert!(!err.contains("pw"), "{err}");
    // Host names are not private seeds.
    let err = started_with("MYRIAD_PRIVATE_SEEDS", "printer.local").unwrap_err();
    assert!(
        err.contains("MYRIAD_PRIVATE_SEEDS holds no valid seed"),
        "{err}"
    );
}

#[test]
fn no_seeds_configured_still_starts() {
    for value in ["", " , "] {
        let started = started_with("MYRIAD_SEEDS", value).unwrap();
        assert!(started.seeds.is_empty() && started.host_seeds.is_empty());
    }
    let started = startup(|_| None).unwrap();
    assert!(started.seeds.is_empty() && started.host_seeds.is_empty());
}
