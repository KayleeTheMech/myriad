//! The node's settings, read from `MYRIAD_*` variables and the configuration file.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use governor::Quota;

use common::config::{Settings, Vars};
use common::limits::{self, Network};
use common::peers::{self, ConfiguredPeer};
use common::subscription::{self, Subscription};
use common::{Root, community, filters, releases, snippet};

/// Node settings from `MYRIAD_*` variables or the configuration file (D0011, D0090).
#[derive(Debug, PartialEq)]
pub struct Config {
    pub index_url: reqwest::Url,
    /// Not named by D0011; the engine's route to the crawler's `POST /verify`.
    pub crawler_url: reqwest::Url,
    pub data_dir: PathBuf,
    /// `MYRIAD_BIND`: the user API.
    pub user_bind: String,
    pub federation_bind: String,
    pub peers: Vec<ConfiguredPeer>,
    /// `MYRIAD_ANSWER_FROM=peers`.
    pub answer_from_peers_only: bool,
    pub rate_per_key: Quota,
    /// Searches this node sends to each peer; kept under the peers' `rate_per_key`.
    pub peer_search_rate: Quota,
    pub rate_per_ip: Quota,
    pub rate_unknown_keys: Quota,
    /// `MYRIAD_ACCOUNT_PER_MINUTE`: account requests per client address in a minute.
    pub account_per_minute: NonZeroU32,
    pub peer_timeout: Duration,
    pub federation_timeout: Duration,
    pub weight_local: f64,
    pub weight_high: f64,
    pub weight_low: f64,
    pub cache_ttl: Duration,
    pub local_only: bool,
    pub low_trust: bool,
    pub refetch_per_min: usize,
    pub suspend_secs: u64,
    pub snippet_cap: usize,
    /// `MYRIAD_SUBSCRIPTIONS` (D0052); the engine also follows their hosts' labels
    /// (`Engine::filters`).
    pub subscriptions: Vec<Subscription>,
    pub subscription_poll: Duration,
    /// `MYRIAD_MAX_FILTERS`: subscribed filters at most, configured and followed together (D0059);
    /// the labels followed from hosts stop there.
    pub max_filters: usize,
    /// `MYRIAD_EXCLUDED_LABELS`: host labels never followed, as `name` (from any host) or
    /// `<host key>/<name>`.
    pub excluded_labels: Vec<String>,
    /// `MYRIAD_MAX_USER_FILTERS`: filters one user may subscribe to themselves (D0059, D0078).
    pub max_user_filters: usize,
    /// `MYRIAD_MAX_USER_FILTERS_NODE`: distinct filters the node holds for its users, apart from
    /// the node's own (`MYRIAD_MAX_FILTERS`).
    pub max_user_filters_node: usize,
    /// `MYRIAD_MAX_OVERRIDES`: local overrides the node holds; at the cap a visitor's oldest goes.
    pub max_overrides: usize,
    /// `MYRIAD_MAX_VISITOR_QUEUES`: anonymous visitors' tag queues; the longest unused goes.
    pub max_visitor_queues: usize,
    /// `MYRIAD_MAX_QUEUED_TAGS`: tags in all visitors' queues together; the oldest queues go.
    pub max_queued_tags: usize,
    /// `MYRIAD_MAX_ALLOWLIST`: allowlisted pages; the oldest goes.
    pub max_allowlist: usize,
    /// `MYRIAD_OUTSIDE_FILTERS_PER_USER`: filters one user may hold whose host is outside the
    /// trusted network (D0060), counted within `max_user_filters`.
    pub outside_filters_per_user: usize,
    /// `MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS`: whether such a filter's host may sit on a
    /// loopback, private or link-local address; off, so a user cannot aim the engine at the
    /// node's network.
    pub outside_filters_private_hosts: bool,
    /// `MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR`: previews and subscriptions one user may make that
    /// fetch a host outside the trusted network, per hour.
    pub outside_fetches_per_user_hour: NonZeroU32,
    /// `MYRIAD_OUTSIDE_FETCHES_PER_HOUR`: the same for all users of the node together.
    pub outside_fetches_per_hour: NonZeroU32,
    /// `MYRIAD_USER_FILTER_POLL_HOURS`: how often the users' own filters are fetched, whole hours.
    pub user_filter_poll: Duration,
    /// `MYRIAD_LABEL_TIER_MAX_BYTES`.
    pub label_cap: u64,
    /// `MYRIAD_PEER_FILTER_FETCH_SECS` (20): the node starts at most one fetch of a filter a
    /// peer's search names and the node does not hold per this many seconds (D0062).
    pub peer_filter_fetch: Duration,
    /// `MYRIAD_PEER_FILTERS_MAX` (16): filters fetched for peers' searches the node keeps; the
    /// least recently used goes.
    pub peer_filters_max: usize,
    /// Share of a page's best score added per extra source (choice 14).
    pub merge_source_bonus: f64,
    /// `MYRIAD_MATCH_CLASSES` (true): merged results rank by title match class before fusion score.
    pub match_classes: bool,
    pub low_trust_shown: usize,
    /// `MYRIAD_TRUSTED_PROXIES`: only behind these is `X-Forwarded-For` read, for the per-IP
    /// limit, and the per-address connection cap left to the proxy's clients. One setting for
    /// both listeners, since both name services the operator runs: the TLS proxy before the
    /// federation port, the web before the user API's account limits.
    pub trusted_proxies: Vec<Network>,
    /// `MYRIAD_REQUIRE_PROXY`: refuse federation requests that carry no real client address (the
    /// user API, which only the web and the node's own services reach, is not affected).
    pub client_policy: Option<common::limits::ClientPolicy>,
    /// `MYRIAD_KEY_STORAGE`: whether this issuer offers to keep its users' encrypted tagger keys
    /// (D0076); off unless the operator chooses it.
    pub key_storage: bool,
    /// `MYRIAD_ROOT`: the community root (D0073); this engine is the root when the key is its own.
    pub root: Option<Root>,
    /// `MYRIAD_ROOT_POLL_SECS`: how often a member fetches the root's revocation list.
    pub root_poll: Duration,
    /// `MYRIAD_HOLDER_SILENCE_SECS` (21600): how long the followed holder of a block filter stays
    /// silent before the engine follows the next one in the root's order (D0061).
    pub holder_silence: Duration,
    /// `MYRIAD_HOSTED_FILTERS_URL`: the URL the engine fetches its own filters service's index
    /// from; the index names the filters the node hosts in `/federation/info`.
    pub hosted_filters_url: Option<reqwest::Url>,
    /// `MYRIAD_PUBLIC_FILTERS_URL`: the URL of that filters service announced to peers as
    /// `filters_url`, when the engine reaches it at an internal address (D0067); else the hosted
    /// URL is announced.
    pub public_filters_url: Option<reqwest::Url>,
    /// `MYRIAD_FAVOR_MULTIPLIER` and `MYRIAD_DISFAVOR_MULTIPLIER`, the index's variables with the
    /// index's defaults: the engine applies them to peer results of a search that chooses its
    /// favor and disfavor filters (D0040).
    pub favor_multiplier: f64,
    pub disfavor_multiplier: f64,
}

impl Config {
    /// Variables first, then the file; a file key no setting reads fails, naming it.
    pub fn from_settings(settings: &Settings) -> Result<Config, String> {
        common::config::read(settings, |var| Config::from_vars(var))
    }

    /// Invalid values name their variable, as in D0009.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let var = &var;
        let v = Vars::new(var);
        let weight = |name: &str, default: f64| {
            v.float(name, default, "a number of at least 0", |n| n >= 0.0)
        };
        let (favor_multiplier, disfavor_multiplier) = filters::multipliers(&v)?;
        let (root_poll, holder_silence) = community::timing(&v)?;
        let (trusted_proxies, client_policy) = limits::proxy_settings(&v)?;
        let quota = |name: &str, default: &str| {
            let (per_second, burst) = v.rate(name, default)?;
            Ok::<_, String>(Quota::per_second(per_second).allow_burst(burst))
        };
        let config = Config {
            index_url: v.url("MYRIAD_INDEX_URL", "http://localhost:29171")?,
            crawler_url: v.url("MYRIAD_CRAWLER_URL", "http://localhost:29172")?,
            data_dir: v.text("MYRIAD_DATA_DIR", "data").into(),
            user_bind: v.text("MYRIAD_BIND", "0.0.0.0:29173"),
            federation_bind: v.text("MYRIAD_FEDERATION_BIND", "0.0.0.0:29174"),
            peers: peers::parse_peers(&v.optional("MYRIAD_PEERS").unwrap_or_default())
                .map_err(|err| format!("MYRIAD_PEERS: {err}"))?,
            answer_from_peers_only: v.one_of(
                "MYRIAD_ANSWER_FROM",
                false,
                &[("anyone", false), ("peers", true)],
            )?,
            rate_per_key: quota("MYRIAD_RATE_PER_KEY", "2,10")?,
            peer_search_rate: quota("MYRIAD_PEER_SEARCH_RATE", "1,8")?,
            rate_per_ip: quota("MYRIAD_RATE_PER_IP", "4,20")?,
            rate_unknown_keys: quota("MYRIAD_RATE_UNKNOWN_KEYS", "10,30")?,
            account_per_minute: v
                .number("MYRIAD_ACCOUNT_PER_MINUTE", NonZeroU32::new(30).unwrap())?,
            peer_timeout: v.millis("MYRIAD_PEER_TIMEOUT_MS", 800, 0)?,
            federation_timeout: v.millis("MYRIAD_FEDERATION_TIMEOUT_MS", 1500, 0)?,
            weight_local: weight("MYRIAD_RRF_WEIGHT_LOCAL", 1.0)?,
            weight_high: weight("MYRIAD_RRF_WEIGHT_HIGH", 1.0)?,
            weight_low: weight("MYRIAD_RRF_WEIGHT_LOW", 0.5)?,
            cache_ttl: v.seconds("MYRIAD_REMOTE_CACHE_TTL_SECS", 600, 0)?,
            local_only: v.switch("MYRIAD_LOCAL_ONLY", false)?,
            low_trust: v.switch("MYRIAD_QUERY_LOW_TRUST", false)?,
            refetch_per_min: v.number("MYRIAD_REFETCH_PER_MIN", 10)?,
            suspend_secs: v.number("MYRIAD_PEER_SUSPEND_SECS", 86_400)?,
            snippet_cap: v.number("MYRIAD_SNIPPET_MAX_CHARS", snippet::DEFAULT_MAX_CHARS)?,
            subscriptions: subscription::parse_subscriptions(
                &v.optional("MYRIAD_SUBSCRIPTIONS").unwrap_or_default(),
            )
            .map_err(|err| format!("MYRIAD_SUBSCRIPTIONS: {err}"))?,
            subscription_poll: v.seconds("MYRIAD_SUBSCRIPTION_POLL_SECS", 600, 1)?,
            max_filters: v.at_least("MYRIAD_MAX_FILTERS", 32, 1)?,
            excluded_labels: v.list("MYRIAD_EXCLUDED_LABELS"),
            max_user_filters: v.number("MYRIAD_MAX_USER_FILTERS", 20)?,
            max_user_filters_node: v.number("MYRIAD_MAX_USER_FILTERS_NODE", 100)?,
            max_overrides: v.number("MYRIAD_MAX_OVERRIDES", 2_000)?,
            max_visitor_queues: v.number("MYRIAD_MAX_VISITOR_QUEUES", 500)?,
            max_queued_tags: v.number("MYRIAD_MAX_QUEUED_TAGS", 5_000)?,
            max_allowlist: v.number("MYRIAD_MAX_ALLOWLIST", 2_000)?,
            outside_filters_per_user: v.number("MYRIAD_OUTSIDE_FILTERS_PER_USER", 5)?,
            outside_filters_private_hosts: v
                .switch("MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS", false)?,
            outside_fetches_per_user_hour: v.number(
                "MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR",
                NonZeroU32::new(20).unwrap(),
            )?,
            outside_fetches_per_hour: v.number(
                "MYRIAD_OUTSIDE_FETCHES_PER_HOUR",
                NonZeroU32::new(200).unwrap(),
            )?,
            user_filter_poll: Duration::from_secs(
                v.at_least("MYRIAD_USER_FILTER_POLL_HOURS", 1u64, 1)?
                    .saturating_mul(3600),
            ),
            label_cap: releases::label_tier_max_bytes(
                v.optional("MYRIAD_LABEL_TIER_MAX_BYTES").as_deref(),
            )?,
            peer_filter_fetch: v.seconds("MYRIAD_PEER_FILTER_FETCH_SECS", 20, 1)?,
            peer_filters_max: v.at_least("MYRIAD_PEER_FILTERS_MAX", 16, 1)?,
            merge_source_bonus: weight("MYRIAD_MERGE_SOURCE_BONUS", 0.1)?,
            match_classes: v.switch("MYRIAD_MATCH_CLASSES", true)?,
            low_trust_shown: v.number("MYRIAD_LOW_TRUST_SHOWN", 5)?,
            trusted_proxies,
            client_policy,
            key_storage: v.switch("MYRIAD_KEY_STORAGE", false)?,
            root: common::parse_root(v.optional("MYRIAD_ROOT").as_deref())?,
            root_poll,
            holder_silence,
            hosted_filters_url: v.origin("MYRIAD_HOSTED_FILTERS_URL")?,
            public_filters_url: v.origin("MYRIAD_PUBLIC_FILTERS_URL")?,
            favor_multiplier,
            disfavor_multiplier,
        };
        if config.root.is_none() && config.peers.iter().any(|peer| peer.community) {
            return Err("MYRIAD_PEERS: community peers need MYRIAD_ROOT".into());
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use common::test_support::{check_default_file, check_unknown_key};

    use super::*;

    #[test]
    fn a_filters_url_that_does_not_parse_fails_naming_its_variable_and_a_blank_one_is_unset() {
        let with = |value: &'static str| {
            Config::from_vars(move |name| {
                (name == "MYRIAD_PUBLIC_FILTERS_URL").then(|| value.into())
            })
        };
        let err = with("node.example.org").unwrap_err();
        assert!(err.contains("MYRIAD_PUBLIC_FILTERS_URL"), "{err}");
        assert_eq!(with(" ").unwrap().public_filters_url, None);
    }

    #[test]
    fn a_filters_url_with_a_path_query_or_fragment_fails_naming_its_variable() {
        for name in ["MYRIAD_PUBLIC_FILTERS_URL", "MYRIAD_HOSTED_FILTERS_URL"] {
            let with = |value: &'static str| {
                Config::from_vars(move |var| (var == name).then(|| value.into()))
            };
            for value in [
                "https://n.example/filters-svc",
                "https://n.example/filters-svc/",
                "https://n.example/?a=b",
                "https://n.example/#top",
            ] {
                let err = with(value).unwrap_err();
                assert!(err.contains(name), "{value}: {err}");
            }
            for value in [
                "https://n.example",
                "https://n.example/",
                "http://filters-1:29175",
            ] {
                assert!(with(value).is_ok(), "{name}={value}");
            }
        }
    }

    #[test]
    fn config_defaults_follow_adr_0011() {
        let config = Config::from_vars(|_| None).unwrap();
        assert_eq!(config.user_bind, "0.0.0.0:29173");
        assert_eq!(config.federation_bind, "0.0.0.0:29174");
        assert_eq!(config.index_url.as_str(), "http://localhost:29171/");
        assert_eq!(config.crawler_url.as_str(), "http://localhost:29172/");
        assert!(!config.answer_from_peers_only);
        assert_eq!(
            config.rate_per_key,
            Quota::per_second(NonZeroU32::new(2).unwrap())
                .allow_burst(NonZeroU32::new(10).unwrap())
        );
        assert_eq!(
            config.rate_per_ip,
            Quota::per_second(NonZeroU32::new(4).unwrap())
                .allow_burst(NonZeroU32::new(20).unwrap())
        );
        assert_eq!(
            config.rate_unknown_keys,
            Quota::per_second(NonZeroU32::new(10).unwrap())
                .allow_burst(NonZeroU32::new(30).unwrap())
        );
        assert_eq!(config.account_per_minute.get(), 30);
        let set =
            Config::from_vars(|name| (name == "MYRIAD_ACCOUNT_PER_MINUTE").then(|| "90".into()));
        assert_eq!(set.unwrap().account_per_minute.get(), 90);
        let zero =
            Config::from_vars(|name| (name == "MYRIAD_ACCOUNT_PER_MINUTE").then(|| "0".into()));
        assert!(zero.unwrap_err().starts_with("MYRIAD_ACCOUNT_PER_MINUTE"));
        assert_eq!(config.peer_timeout, Duration::from_millis(800));
        assert_eq!(config.federation_timeout, Duration::from_millis(1500));
        assert_eq!(
            (config.weight_local, config.weight_high, config.weight_low),
            (1.0, 1.0, 0.5)
        );
        assert_eq!(config.cache_ttl, Duration::from_secs(600));
        assert!(!config.local_only && !config.low_trust && config.match_classes);
        assert_eq!(config.refetch_per_min, 10);
        assert_eq!(config.suspend_secs, 86_400);
        assert_eq!(config.snippet_cap, 160);
    }

    #[test]
    fn config_defaults_follow_adr_0013() {
        let config = Config::from_vars(|_| None).unwrap();
        assert!(config.subscriptions.is_empty());
        assert_eq!(config.subscription_poll, Duration::from_secs(600));
        assert_eq!(config.label_cap, 2_000_000);
        assert_eq!(config.peer_filter_fetch, Duration::from_secs(20));
        assert_eq!(config.peer_filters_max, 16);
        assert_eq!(config.merge_source_bonus, 0.1);
        assert_eq!(config.low_trust_shown, 5);
        assert!(!config.key_storage, "off by default (D0076)");
    }

    const DEFAULT_FILE: &str = include_str!("../../../config/engine.toml");

    #[test]
    fn the_default_file_holds_the_built_in_defaults_and_names_every_setting() {
        check_default_file(DEFAULT_FILE, "config/engine.toml", &[], &[], &|var| {
            Config::from_vars(var)
        });
    }

    #[test]
    fn an_unknown_file_key_fails_naming_it_and_a_variable_beats_the_file() {
        check_unknown_key("peer_timout_ms = 900\n", "peer_timout_ms", &|var| {
            Config::from_vars(var)
        });

        let settings = Settings::parse("peer_timeout_ms = 900\n").unwrap();
        assert!(Config::from_settings(&settings).is_ok());
        let file = |name: &str| settings.file_value(name).map(str::to_owned);
        let config = Config::from_vars(file).unwrap();
        assert_eq!(config.peer_timeout, Duration::from_millis(900));
        let variable = |name: &str| match name {
            "MYRIAD_PEER_TIMEOUT_MS" => Some("700".to_owned()),
            name => file(name),
        };
        let config = Config::from_vars(variable).unwrap();
        assert_eq!(config.peer_timeout, Duration::from_millis(700));
    }

    #[test]
    fn invalid_config_names_the_variable() {
        for (name, value) in [
            ("MYRIAD_ANSWER_FROM", "friends"),
            ("MYRIAD_RATE_PER_KEY", "2"),
            ("MYRIAD_PEER_SEARCH_RATE", "1"),
            ("MYRIAD_RATE_PER_IP", "0,5"),
            ("MYRIAD_RATE_UNKNOWN_KEYS", "a,b"),
            ("MYRIAD_PEER_TIMEOUT_MS", "-1"),
            ("MYRIAD_RRF_WEIGHT_LOW", "-0.5"),
            ("MYRIAD_RRF_WEIGHT_HIGH", "NaN"),
            ("MYRIAD_LOCAL_ONLY", "yes"),
            ("MYRIAD_QUERY_LOW_TRUST", "yes"),
            ("MYRIAD_PEERS", "http://a:29174 high"),
            ("MYRIAD_CRAWLER_URL", "not a url"),
            (
                "MYRIAD_SUBSCRIPTIONS",
                "http://filters-1:29175/filters/slop nokey block",
            ),
            ("MYRIAD_SUBSCRIPTION_POLL_SECS", "0"),
            ("MYRIAD_USER_FILTER_POLL_HOURS", "0"),
            ("MYRIAD_ROOT_POLL_SECS", "0"),
            ("MYRIAD_HOLDER_SILENCE_SECS", "0"),
            ("MYRIAD_MAX_FILTERS", "0"),
            ("MYRIAD_PEER_FILTER_FETCH_SECS", "0"),
            ("MYRIAD_PEER_FILTERS_MAX", "0"),
            ("MYRIAD_LABEL_TIER_MAX_BYTES", "2MB"),
            ("MYRIAD_MERGE_SOURCE_BONUS", "-0.1"),
            ("MYRIAD_LOW_TRUST_SHOWN", "five"),
            ("MYRIAD_TRUSTED_PROXIES", "caddy"),
            ("MYRIAD_KEY_STORAGE", "on"),
        ] {
            let err = Config::from_vars(|var| (var == name).then(|| value.to_owned()))
                .err()
                .unwrap_or_else(|| panic!("{name}={value} accepted"));
            assert!(err.starts_with(name), "{err}");
        }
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
        for name in [
            "MYRIAD_LOCAL_ONLY",
            "MYRIAD_QUERY_LOW_TRUST",
            "MYRIAD_KEY_STORAGE",
            "MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS",
            "MYRIAD_MATCH_CLASSES",
        ] {
            for (value, refused) in [
                ("true", false),
                ("false", false),
                ("", false),
                (" true ", false),
                ("1", false),
                ("0", false),
                ("yes", true),
                ("TRUE", true),
            ] {
                check(&[(name, value)], refused.then_some(name));
            }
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
            "MYRIAD_SUBSCRIPTION_POLL_SECS",
            "MYRIAD_MAX_FILTERS",
            "MYRIAD_USER_FILTER_POLL_HOURS",
            "MYRIAD_PEER_FILTER_FETCH_SECS",
            "MYRIAD_PEER_FILTERS_MAX",
            "MYRIAD_ROOT_POLL_SECS",
            "MYRIAD_HOLDER_SILENCE_SECS",
            "MYRIAD_ACCOUNT_PER_MINUTE",
            "MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR",
            "MYRIAD_OUTSIDE_FETCHES_PER_HOUR",
        ] {
            check(&[(name, "0")], Some(name));
            check(&[(name, "1")], None);
            check(&[(name, " 2 ")], None);
            check(&[(name, "-1")], Some(name));
            check(&[(name, "")], None);
        }
        for name in [
            "MYRIAD_PEER_TIMEOUT_MS",
            "MYRIAD_FEDERATION_TIMEOUT_MS",
            "MYRIAD_REMOTE_CACHE_TTL_SECS",
            "MYRIAD_REFETCH_PER_MIN",
            "MYRIAD_PEER_SUSPEND_SECS",
            "MYRIAD_SNIPPET_MAX_CHARS",
            "MYRIAD_MAX_USER_FILTERS",
            "MYRIAD_MAX_USER_FILTERS_NODE",
            "MYRIAD_MAX_OVERRIDES",
            "MYRIAD_MAX_VISITOR_QUEUES",
            "MYRIAD_MAX_QUEUED_TAGS",
            "MYRIAD_MAX_ALLOWLIST",
            "MYRIAD_OUTSIDE_FILTERS_PER_USER",
            "MYRIAD_LOW_TRUST_SHOWN",
        ] {
            check(&[(name, "0")], None);
            check(&[(name, "x")], Some(name));
        }
        for name in [
            "MYRIAD_RRF_WEIGHT_LOCAL",
            "MYRIAD_RRF_WEIGHT_HIGH",
            "MYRIAD_RRF_WEIGHT_LOW",
            "MYRIAD_MERGE_SOURCE_BONUS",
        ] {
            check(&[(name, "0")], None);
            check(&[(name, "-1")], Some(name));
            check(&[(name, "NaN")], Some(name));
            check(&[(name, "inf")], Some(name));
        }
        for name in ["MYRIAD_FAVOR_MULTIPLIER", "MYRIAD_DISFAVOR_MULTIPLIER"] {
            check(&[(name, "2")], None);
            check(&[(name, "0")], Some(name));
            check(&[(name, "NaN")], Some(name));
        }
        for name in [
            "MYRIAD_RATE_PER_KEY",
            "MYRIAD_PEER_SEARCH_RATE",
            "MYRIAD_RATE_PER_IP",
            "MYRIAD_RATE_UNKNOWN_KEYS",
        ] {
            check(&[(name, "2,10")], None);
            check(&[(name, "2")], Some(name));
            check(&[(name, "0,5")], Some(name));
            check(&[(name, "")], None);
        }
        let name = "MYRIAD_ANSWER_FROM";
        check(&[(name, "anyone")], None);
        check(&[(name, "peers")], None);
        check(&[(name, "")], None);
        check(&[(name, "friends")], Some(name));
        for name in ["MYRIAD_INDEX_URL", "MYRIAD_CRAWLER_URL"] {
            check(&[(name, "http://x:1")], None);
            check(&[(name, "not a url")], Some(name));
            check(&[(name, "")], None);
        }
    }

    #[test]
    fn match_classes_are_on_unless_set_to_false() {
        let with = |value: Option<&str>| {
            Config::from_vars(|var| {
                (var == "MYRIAD_MATCH_CLASSES")
                    .then(|| value.map(str::to_owned))
                    .flatten()
            })
            .unwrap()
            .match_classes
        };
        assert!(with(None));
        assert!(with(Some("true")));
        assert!(!with(Some("false")));
    }

    #[test]
    fn switch_defaults_are_trimmed_and_empty_is_false() {
        for (value, expected) in [
            ("", false),
            ("  ", false),
            (" true ", true),
            ("false\n", false),
        ] {
            for name in [
                "MYRIAD_LOCAL_ONLY",
                "MYRIAD_QUERY_LOW_TRUST",
                "MYRIAD_KEY_STORAGE",
            ] {
                let config = Config::from_vars(|var| (var == name).then(|| value.to_owned()))
                    .unwrap_or_else(|err| panic!("{name}={value:?}: {err}"));
                assert_eq!(
                    config.local_only || config.low_trust || config.key_storage,
                    expected,
                    "{name}={value:?}"
                );
            }
        }
        let err = Config::from_vars(|var| (var == "MYRIAD_LOCAL_ONLY").then(|| "TRUE".into()))
            .err()
            .unwrap();
        assert!(err.starts_with("MYRIAD_LOCAL_ONLY"), "{err}");
    }
}
