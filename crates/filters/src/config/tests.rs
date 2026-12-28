use std::num::NonZeroU32;

use common::test_support::{check_default_file, check_unknown_key};
use serde_json::json;

use super::*;
use crate::testutil::{meta_file, node, public};

const DEFAULT_FILE: &str = include_str!("../../../../config/filters.toml");

#[test]
fn config_defaults_follow_adr_0013() {
    let config = Config::from_vars(|_| None).unwrap();
    assert_eq!(config.maintainer_bind, "127.0.0.1:29176");
    assert_eq!(
        config.filters,
        [
            ("slop".to_owned(), common::Tier::Block),
            ("useful".to_owned(), common::Tier::Label),
            ("transphobic".to_owned(), common::Tier::Label),
            ("trans-friendly".to_owned(), common::Tier::Label),
        ]
    );
    assert!(config.accepted_issuers.is_empty());
    assert_eq!(
        config.rate_per_ip,
        governor::Quota::per_second(NonZeroU32::new(2).unwrap())
            .allow_burst(NonZeroU32::new(20).unwrap())
    );
    assert!(config.trusted_proxies.is_empty());
    assert_eq!(config.connections_per_address, 32);
    assert_eq!(
        (
            config.domain_cap,
            config.probation_days,
            config.review_after_reports
        ),
        (50, 7, 3)
    );
    assert_eq!(
        (
            config.verdict_min_votes,
            config.cull_min_pages,
            config.cull_min_taggers
        ),
        (3, 100, 3)
    );
    assert_eq!(
        (config.cull_slop_share, config.cull_useful_max),
        (0.99, 0.01)
    );
    assert!(!config.cull_wilson);
    assert_eq!(config.votes_per_issuer, 1, "D0055");
    assert_eq!(config.release_interval, Duration::from_secs(3_600));
    assert_eq!(config.release_ttl_secs, 604_800);
    assert_eq!(config.label_cap, 2_000_000);
}

#[test]
fn invalid_config_names_the_variable() {
    for (name, value) in [
        ("MYRIAD_FILTERS", "slop"),
        ("MYRIAD_FILTERS", "slop huge"),
        ("MYRIAD_FILTERS", "Slop block"),
        ("MYRIAD_FILTERS", "slop-reference label"),
        ("MYRIAD_FILTERS", "slop block,slop label"),
        ("MYRIAD_PEERS", "http://a:29174 high"),
        ("MYRIAD_PEERS", "http://a:29174 medium"),
        ("MYRIAD_MAINTAINER_NODE_KEY", "nokey"),
        ("MYRIAD_TAG_RATE_PER_IP", "0,5"),
        ("MYRIAD_TRUSTED_PROXIES", "caddy"),
        ("MYRIAD_CONNECTIONS_PER_ADDRESS", "0"),
        ("MYRIAD_CONNECTIONS_PER_ADDRESS", "513"),
        ("MYRIAD_TAG_DOMAIN_CAP", "-1"),
        ("MYRIAD_REVIEW_AFTER_REPORTS", "0"),
        ("MYRIAD_CULL_SLOP_SHARE", "1.5"),
        ("MYRIAD_CULL_WILSON", "yes"),
        ("MYRIAD_RELEASE_INTERVAL_SECS", "0"),
        ("MYRIAD_ROOT_POLL_SECS", "0"),
        ("MYRIAD_HOLDER_SILENCE_SECS", "0"),
        ("MYRIAD_VOTES_PER_ISSUER", "0"),
        ("MYRIAD_LABEL_TIER_MAX_BYTES", "big"),
    ] {
        let err = Config::from_vars(|var| (var == name).then(|| value.to_owned()))
            .err()
            .unwrap_or_else(|| panic!("{name}={value} accepted"));
        assert!(err.starts_with(name), "{err}");
    }
    let peers = format!(
        "http://a:29174 high {},http://b:29174 low",
        public(&node(2))
    );
    let config = Config::from_vars(|var| (var == "MYRIAD_PEERS").then(|| peers.clone())).unwrap();
    assert_eq!(config.accepted_issuers.len(), 1);
}

/// Compose gives filters-1 engine-1's `MYRIAD_PEERS`, so every form the engine takes must start the
/// service; only `high` keys become accepted issuers.
#[test]
fn peers_take_the_engines_forms_and_accept_only_high_keys() {
    let peers = format!(
        "http://a:29174 high {}, http://b:29174 low {}, http://c:29174 low, http://d:29174 community",
        public(&node(2)),
        public(&node(3))
    );
    let config = Config::from_vars(|var| (var == "MYRIAD_PEERS").then(|| peers.clone())).unwrap();
    assert_eq!(
        config.accepted_issuers,
        HashSet::from([public(&node(2))]),
        "{peers}"
    );
    let community = Config::from_vars(|var| {
        (var == "MYRIAD_PEERS").then(|| "http://engine-2:29174 community".to_owned())
    })
    .unwrap();
    assert!(community.accepted_issuers.is_empty());
}

#[test]
fn revocations_need_a_root() {
    let err = Config::from_vars(|name| {
        (name == "MYRIAD_REVOCATIONS_URL").then(|| "http://engine-1:29173/revocations".to_owned())
    })
    .unwrap_err();
    assert!(err.starts_with("MYRIAD_REVOCATIONS_URL"), "{err}");
    for (name, value) in [
        ("MYRIAD_ROOT", "http://a.test"),
        ("MYRIAD_ROOT_POLL_SECS", "0"),
    ] {
        let err = Config::from_vars(|var| (var == name).then(|| value.to_owned())).unwrap_err();
        assert!(err.starts_with(name), "{err}");
    }
}

#[test]
fn the_removed_evidence_index_variable_fails_naming_its_successor() {
    let err = Config::from_vars(|name| {
        (name == "MYRIAD_EVIDENCE_INDEX_URL").then(|| "http://index-1:29171".to_owned())
    })
    .unwrap_err();
    assert!(
        err.starts_with("MYRIAD_EVIDENCE_INDEX_URL") && err.contains("MYRIAD_EVIDENCE_ENGINE_URL"),
        "{err}"
    );
    // Blank, it asked for no check before either.
    Config::from_vars(|name| (name == "MYRIAD_EVIDENCE_INDEX_URL").then(String::new)).unwrap();
}

/// Each row sets variables and names the one that must be refused, if any.
#[test]
fn every_switch_minimum_and_shared_setting_takes_the_values_it_takes_today() {
    let check = |vars: &[(&str, &str)], refused: Option<&str>| {
        let result = Config::from_vars(|asked| {
            vars.iter()
                .find(|(name, _)| *name == asked)
                .map(|(_, value)| (*value).to_owned())
        });
        match (result, refused) {
            (Ok(_), None) => {}
            (Err(err), Some(name)) => assert!(err.starts_with(name), "{vars:?}: {err}"),
            (Ok(_), Some(_)) => panic!("{vars:?} accepted"),
            (Err(err), None) => panic!("{vars:?} refused: {err}"),
        }
    };
    for (value, refused) in [
        ("true", false),
        ("false", false),
        ("", false),
        (" true ", false),
        ("1", false),
        ("0", false),
        ("yes", true),
    ] {
        let name = "MYRIAD_CULL_WILSON";
        check(&[(name, value)], refused.then_some(name));
    }
    let proxy = ("MYRIAD_TRUSTED_PROXIES", "10.0.0.1");
    for (value, refused) in [
        ("true", false),
        ("false", false),
        ("", false),
        ("1", false),
        ("0", false),
        ("yes", true),
    ] {
        let name = "MYRIAD_REQUIRE_PROXY";
        check(&[(name, value), proxy], refused.then_some(name));
    }
    check(
        &[("MYRIAD_REQUIRE_PROXY", "true")],
        Some("MYRIAD_REQUIRE_PROXY"),
    );
    // At least 1; a blank value is unset, and numbers are trimmed.
    for name in [
        "MYRIAD_RELEASE_INTERVAL_SECS",
        "MYRIAD_ROOT_POLL_SECS",
        "MYRIAD_HOLDER_SILENCE_SECS",
        "MYRIAD_REVIEW_AFTER_REPORTS",
        "MYRIAD_VERDICT_MIN_VOTES",
        "MYRIAD_VOTES_PER_ISSUER",
        "MYRIAD_CULL_MIN_PAGES",
        "MYRIAD_CULL_MIN_TAGGERS",
    ] {
        check(&[(name, "0")], Some(name));
        check(&[(name, "1")], None);
        check(&[(name, " 2 ")], None);
        check(&[(name, "-1")], Some(name));
        check(&[(name, "")], None);
    }
    for name in [
        "MYRIAD_TAG_DOMAIN_CAP",
        "MYRIAD_RELEASE_TTL_SECS",
        "MYRIAD_TAG_PROBATION_DAYS",
    ] {
        check(&[(name, "0")], None);
        check(&[(name, "x")], Some(name));
    }
    // A probation is 0 to 14 days, as in the web (D0054).
    check(&[("MYRIAD_TAG_PROBATION_DAYS", "14")], None);
    for days in ["15", "3651", "4294967295"] {
        check(
            &[("MYRIAD_TAG_PROBATION_DAYS", days)],
            Some("MYRIAD_TAG_PROBATION_DAYS"),
        );
    }
    check(
        &[("MYRIAD_TAG_PROBATION_DAYS", "-1")],
        Some("MYRIAD_TAG_PROBATION_DAYS"),
    );
    for name in ["MYRIAD_CULL_SLOP_SHARE", "MYRIAD_CULL_USEFUL_MAX"] {
        check(&[(name, "0")], None);
        check(&[(name, "1")], None);
        check(&[(name, "1.1")], Some(name));
        check(&[(name, "-0.1")], Some(name));
    }
    let name = "MYRIAD_CONNECTIONS_PER_ADDRESS";
    check(&[(name, "0")], Some(name));
    check(&[(name, "512")], None);
    check(&[(name, "513")], Some(name));
    let name = "MYRIAD_TAG_RATE_PER_IP";
    check(&[(name, "2,20")], None);
    check(&[(name, "2")], Some(name));
    check(&[(name, "0,5")], Some(name));
    check(&[(name, "")], None);
}

#[test]
fn the_default_file_holds_the_built_in_defaults_and_names_every_setting() {
    // The removed `MYRIAD_EVIDENCE_INDEX_URL` is read only to be refused.
    check_default_file(
        DEFAULT_FILE,
        "config/filters.toml",
        &[],
        &["MYRIAD_EVIDENCE_INDEX_URL"],
        &|var| Config::from_vars(var),
    );
}

#[test]
fn an_unknown_file_key_fails_naming_it_and_a_variable_beats_the_file() {
    check_unknown_key("verdict_min_vote = 5\n", "verdict_min_vote", &|var| {
        Config::from_vars(var)
    });

    let settings = common::config::Settings::parse(
        "verdict_min_votes = 5\ncull_wilson = true\nfilters = [\"slop block\", \"useful label\"]\n",
    )
    .unwrap();
    let file = |name: &str| settings.file_value(name).map(str::to_owned);
    let config = Config::from_vars(file).unwrap();
    assert_eq!(config.verdict_min_votes, 5);
    assert!(config.cull_wilson);
    assert_eq!(
        config.filters,
        [
            ("slop".to_owned(), common::Tier::Block),
            ("useful".to_owned(), common::Tier::Label)
        ]
    );
    let variable = |name: &str| match name {
        "MYRIAD_VERDICT_MIN_VOTES" => Some("7".to_owned()),
        "MYRIAD_CULL_WILSON" => Some("false".to_owned()),
        name => file(name),
    };
    let config = Config::from_vars(variable).unwrap();
    assert_eq!((config.verdict_min_votes, config.cull_wilson), (7, false));
}

#[test]
fn a_bad_metadata_file_stops_startup_naming_the_file_and_the_entry() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(common::FILTER_TITLE_CHARS + 1);
    let text = "y".repeat(common::FILTER_TEXT_CHARS + 1);
    for (n, (body, names)) in [
        (json!([{ "name": "unknown" }]), "unknown"),
        (json!([{ "name": "slop", "tone": "pink" }]), "slop"),
        (json!([{ "name": "slop", "title": long }]), "slop"),
        (json!([{ "name": "useful", "criteria": text }]), "useful"),
        (json!([{ "name": "slop" }, { "name": "slop" }]), "slop"),
        (json!([{ "name": "slop", "colour": "red" }]), "colour"),
        (json!({ "name": "slop" }), "meta-6.json"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.path().join(format!("meta-{n}.json"));
        std::fs::write(&path, body.to_string()).unwrap();
        let path = path.display().to_string();
        let err = Config::from_vars(|name| (name == "MYRIAD_FILTERS_META").then(|| path.clone()))
            .unwrap_err();
        assert!(
            err.starts_with("MYRIAD_FILTERS_META") && err.contains(&path) && err.contains(names),
            "{n}: {err}"
        );
    }
    let missing = dir.path().join("missing.json").display().to_string();
    let err = Config::from_vars(|name| (name == "MYRIAD_FILTERS_META").then(|| missing.clone()))
        .unwrap_err();
    assert!(err.contains("missing.json"), "{err}");
    let repository = meta_file();
    let config =
        Config::from_vars(|name| (name == "MYRIAD_FILTERS_META").then(|| repository.clone()))
            .unwrap();
    assert_eq!(config.filters_meta.len(), 4);
}
