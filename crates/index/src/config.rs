//! The index's settings, read from the `MYRIAD_*` variables and the configuration file.

use std::path::PathBuf;
use std::time::Duration;

use common::config::Vars;
use common::snippet;
use common::subscription::{self, EngineFilters};

use crate::ranking;

/// Longest time an ingested page waits for its commit; a commit is an fsync and a new segment.
const DEFAULT_COMMIT_INTERVAL_MS: u64 = 2_000;
/// Pending pages that commit before the interval is up, so a fast crawl's batches stay small.
const DEFAULT_COMMIT_PAGES: usize = 100;
/// Link targets kept in memory for the link signals, at most about 600 bytes each.
const DEFAULT_LINK_TARGETS: usize = 50_000;
/// Searches at once: a search is a few milliseconds of one core, so this keeps a Pi's cores busy
/// without a burst of thousands of blocking tasks.
const DEFAULT_MAX_SEARCHES: usize = 32;
/// The shares of the slots that can be reserved for local searches.
const RESERVE_STEPS: [(&str, usize); 6] = [
    ("0", 0),
    ("20", 20),
    ("40", 40),
    ("60", 60),
    ("80", 80),
    ("100", 100),
];

/// The index's settings, from the `MYRIAD_*` variables and the configuration file (D0090).
#[derive(Debug, PartialEq)]
pub(crate) struct Config {
    /// `MYRIAD_DATA_DIR`: the two indexes and `slop-counts.json`.
    pub(crate) data_dir: PathBuf,
    /// `MYRIAD_BIND`.
    pub(crate) bind: String,
    /// `MYRIAD_SNIPPET_MAX_CHARS`.
    pub(crate) snippet_cap: usize,
    /// `MYRIAD_INDEX_COMMIT_PAGES`.
    pub(crate) commit_pages: usize,
    /// `MYRIAD_INDEX_COMMIT_INTERVAL_MS`, above 0.
    pub(crate) commit_interval: Duration,
    /// Favor, disfavor and adjacency penalty (`ranking::multipliers`).
    pub(crate) multipliers: (f32, f32, f32),
    /// `MYRIAD_ENGINE_URL` and its poll settings; none without an engine.
    pub(crate) filters: Option<EngineFilters>,
    /// `MYRIAD_ANCHOR_TEXT` (false): links' words searchable for their targets (D0042).
    pub(crate) anchor_text: bool,
    /// `MYRIAD_LINKING_HOSTS_BOOST` (0, off): `w` of the factor `1 + w · ln(1 + linking hosts)`.
    pub(crate) linking_hosts_boost: f32,
    /// `MYRIAD_LINK_TARGETS`: pages whose links are counted while either signal is on.
    pub(crate) link_targets: usize,
    /// `MYRIAD_DID_YOU_MEAN` (true): a search with few results carries a corrected query from the
    /// term dictionary (D0042).
    pub(crate) did_you_mean: bool,
    /// `MYRIAD_URL_WORDS` (false): the words of a page's host and path are searchable for it.
    pub(crate) url_words: bool,
    /// `MYRIAD_INDEX_MAX_SEARCHES`, from 1: searches running at once; more get a 503.
    pub(crate) max_searches: usize,
    /// `MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT` (0): the share of the slots only this node's own
    /// private searches may use; one of `RESERVE_STEPS`.
    pub(crate) local_search_reserve_percent: usize,
    /// `MYRIAD_DISK_WARN_BYTES` (2 GB): the index logs a warning once its data directory has less
    /// free than this; the web's dashboard reads the same setting.
    pub(crate) disk_warn_bytes: u64,
}

impl Config {
    /// An invalid value is an error naming its variable.
    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let v = Vars::new(&var);
        Ok(Config {
            data_dir: PathBuf::from(v.text("MYRIAD_DATA_DIR", "data")),
            bind: v.text("MYRIAD_BIND", "0.0.0.0:29171"),
            snippet_cap: v.number("MYRIAD_SNIPPET_MAX_CHARS", snippet::DEFAULT_MAX_CHARS)?,
            commit_pages: v.number("MYRIAD_INDEX_COMMIT_PAGES", DEFAULT_COMMIT_PAGES)?,
            commit_interval: v.millis(
                "MYRIAD_INDEX_COMMIT_INTERVAL_MS",
                DEFAULT_COMMIT_INTERVAL_MS,
                1,
            )?,
            multipliers: ranking::multipliers(&var)?,
            filters: subscription::engine_filters(&var)?,
            anchor_text: v.switch("MYRIAD_ANCHOR_TEXT", false)?,
            did_you_mean: v.switch("MYRIAD_DID_YOU_MEAN", true)?,
            url_words: v.switch("MYRIAD_URL_WORDS", false)?,
            linking_hosts_boost: v.float(
                "MYRIAD_LINKING_HOSTS_BOOST",
                0.0,
                "a number from 0 to 1",
                |boost| (0.0..=1.0).contains(&boost),
            )? as f32,
            link_targets: v.number("MYRIAD_LINK_TARGETS", DEFAULT_LINK_TARGETS)?,
            max_searches: v.at_least("MYRIAD_INDEX_MAX_SEARCHES", DEFAULT_MAX_SEARCHES, 1)?,
            local_search_reserve_percent: v.one_of(
                "MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT",
                0,
                &RESERVE_STEPS,
            )?,
            disk_warn_bytes: v
                .number("MYRIAD_DISK_WARN_BYTES", common::disk::DEFAULT_WARN_BYTES)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use common::test_support::{check_default_file, check_unknown_key};

    use super::*;

    const DEFAULT_FILE: &str = include_str!("../../../config/index.toml");

    #[test]
    fn the_default_file_holds_the_built_in_defaults_and_names_every_setting() {
        // The engine's settings are read only with an engine.
        check_default_file(
            DEFAULT_FILE,
            "config/index.toml",
            &[("MYRIAD_ENGINE_URL", "http://engine.test")],
            &[],
            &|var| Config::from_vars(var),
        );
    }

    #[test]
    fn the_link_signals_are_off_and_did_you_mean_on_by_default_and_bad_values_fail_naming_their_variable()
     {
        let defaults = Config::from_vars(|_| None).unwrap();
        assert!(!defaults.anchor_text);
        assert!(defaults.did_you_mean);
        assert!(!defaults.url_words);
        let on = |value: &str| {
            Config::from_vars(|n| (n == "MYRIAD_URL_WORDS").then(|| value.to_owned()))
        };
        assert!(on("true").unwrap().url_words);
        assert!(on("2").unwrap_err().contains("MYRIAD_URL_WORDS"));
        let on = |value: &str| {
            Config::from_vars(|n| (n == "MYRIAD_DID_YOU_MEAN").then(|| value.to_owned()))
        };
        assert!(on("1").unwrap().did_you_mean);
        assert!(!on("false").unwrap().did_you_mean);
        assert!(on("maybe").unwrap_err().contains("MYRIAD_DID_YOU_MEAN"));
        assert_eq!(defaults.linking_hosts_boost, 0.0);
        let on = Config::from_vars(|name| match name {
            "MYRIAD_ANCHOR_TEXT" => Some("true".into()),
            "MYRIAD_LINKING_HOSTS_BOOST" => Some("0.1".into()),
            "MYRIAD_LINK_TARGETS" => Some("7".into()),
            _ => None,
        })
        .unwrap();
        assert!(on.anchor_text);
        assert_eq!((on.linking_hosts_boost, on.link_targets), (0.1, 7));
        for (name, value) in [
            ("MYRIAD_ANCHOR_TEXT", "yes"),
            ("MYRIAD_LINKING_HOSTS_BOOST", "2"),
            ("MYRIAD_LINKING_HOSTS_BOOST", "-0.1"),
            ("MYRIAD_LINKING_HOSTS_BOOST", "NaN"),
            ("MYRIAD_LINK_TARGETS", "many"),
        ] {
            let err = Config::from_vars(|n| (n == name).then(|| value.to_owned())).unwrap_err();
            assert!(err.contains(name), "{err}");
        }
    }

    #[test]
    fn the_local_search_reserve_takes_only_steps_of_20_and_fails_naming_the_variable() {
        let with = |value: &str| {
            Config::from_vars(|n| {
                (n == "MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT").then(|| value.into())
            })
        };
        assert_eq!(
            Config::from_vars(|_| None)
                .unwrap()
                .local_search_reserve_percent,
            0
        );
        for step in [0, 20, 40, 60, 80, 100] {
            let config = with(&step.to_string()).unwrap();
            assert_eq!(config.local_search_reserve_percent, step);
        }
        // A blank value is unset: the default.
        assert_eq!(with("").unwrap().local_search_reserve_percent, 0);
        for bad in ["10", "101", "-20", "half"] {
            let err = with(bad).unwrap_err();
            assert!(err.contains("MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT"), "{err}");
        }
        assert!(with("30").unwrap_err().contains("0, 20, 40, 60, 80 or 100"));
    }

    #[test]
    fn an_unknown_file_key_fails_naming_it_and_a_variable_beats_the_file() {
        check_unknown_key("index_commit_page = 5\n", "index_commit_page", &|var| {
            Config::from_vars(var)
        });

        let settings = common::config::Settings::parse(
            "index_commit_pages = 5\nadjacency_penalty = 0.25\nengine_url = \"http://e.test/\"\n",
        )
        .unwrap();
        let file = |name: &str| settings.file_value(name).map(str::to_owned);
        let config = Config::from_vars(file).unwrap();
        assert_eq!(config.commit_pages, 5);
        assert_eq!(config.multipliers, (1.5, 0.3, 0.25));
        assert_eq!(config.filters.unwrap().url, "http://e.test");
        let variable = |name: &str| match name {
            "MYRIAD_INDEX_COMMIT_PAGES" => Some("7".to_owned()),
            name => file(name),
        };
        assert_eq!(Config::from_vars(variable).unwrap().commit_pages, 7);
        let zero = |name: &str| (name == "MYRIAD_INDEX_COMMIT_INTERVAL_MS").then(|| "0".to_owned());
        let err = Config::from_vars(zero).unwrap_err();
        assert!(err.contains("MYRIAD_INDEX_COMMIT_INTERVAL_MS"), "{err}");
    }

    /// Each row sets one variable: (variable, value, accepted). A refusal names the variable.
    #[test]
    fn every_switch_minimum_and_shared_setting_takes_the_values_it_takes_today() {
        let mut table = vec![
            ("MYRIAD_INDEX_COMMIT_INTERVAL_MS", "0", false),
            ("MYRIAD_INDEX_COMMIT_INTERVAL_MS", "1", true),
            ("MYRIAD_INDEX_MAX_SEARCHES", "0", false),
            ("MYRIAD_INDEX_MAX_SEARCHES", "1", true),
            ("MYRIAD_INDEX_COMMIT_PAGES", "0", true),
            ("MYRIAD_INDEX_COMMIT_PAGES", "x", false),
            ("MYRIAD_LINK_TARGETS", "0", true),
            ("MYRIAD_SNIPPET_MAX_CHARS", "0", true),
            ("MYRIAD_SNIPPET_MAX_CHARS", "x", false),
            ("MYRIAD_DISK_WARN_BYTES", "0", true),
            ("MYRIAD_DISK_WARN_BYTES", "2GB", false),
            ("MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT", "20", true),
            ("MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT", "10", false),
            ("MYRIAD_LINKING_HOSTS_BOOST", "1", true),
            ("MYRIAD_LINKING_HOSTS_BOOST", "1.5", false),
            ("MYRIAD_FAVOR_MULTIPLIER", "2", true),
            ("MYRIAD_FAVOR_MULTIPLIER", "0", false),
            ("MYRIAD_DISFAVOR_MULTIPLIER", "0.1", true),
            ("MYRIAD_DISFAVOR_MULTIPLIER", "-1", false),
            ("MYRIAD_ADJACENCY_PENALTY", "0", true),
            ("MYRIAD_ADJACENCY_PENALTY", "1.1", false),
            ("MYRIAD_INDEX_COMMIT_PAGES", " 5 ", true),
        ];
        for name in [
            "MYRIAD_ANCHOR_TEXT",
            "MYRIAD_DID_YOU_MEAN",
            "MYRIAD_URL_WORDS",
        ] {
            for (value, accepted) in [
                ("0", true),
                ("1", true),
                ("true", true),
                ("false", true),
                (" true ", true),
                ("yes", false),
                ("TRUE", false),
                ("", true),
            ] {
                table.push((name, value, accepted));
            }
        }
        for (name, value, accepted) in table {
            match Config::from_vars(|var| (var == name).then(|| value.to_owned())) {
                Ok(_) => assert!(accepted, "{name}={value:?} accepted"),
                Err(err) => {
                    assert!(!accepted, "{name}={value:?} refused: {err}");
                    assert!(err.starts_with(name), "{err}");
                }
            }
        }
    }
}
