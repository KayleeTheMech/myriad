//! The web's settings (D0090): `MYRIAD_*` variables, else the file, else the built-in default.

use common::config::Vars;
use common::limits::{self, Network};
use common::tags;

#[derive(Debug, PartialEq)]
pub struct Config {
    pub bind: String,
    pub engine_url: String,
    pub crawler_url: String,
    pub secure_cookie: bool,
    /// The path only; the secret is read from it at startup and is never a setting.
    pub maintainer_token_file: Option<String>,
    pub trusted_proxies: Vec<Network>,
    /// `MYRIAD_REQUIRE_PROXY`: refuse requests that carry no real client address.
    pub client_policy: Option<common::limits::ClientPolicy>,
    /// The node's filters service on its maintainer port; `None` leaves the labels read-only.
    pub filters_maintainer_url: Option<String>,
    /// Names and addresses visitors may open the web by besides localhost.
    pub web_hosts: Vec<String>,
    /// Where users' sessions are kept across restarts; `None` keeps them in memory.
    pub data_dir: Option<String>,
    /// The address visitors open the node by, shown with a QR code on `/display` (D0097).
    pub public_url: Option<String>,
    /// The display's line on how to get an invite.
    pub display_invite: String,
    /// Crawled page titles in the display's "Just indexed" (`MYRIAD_DISPLAY_TITLES = titles`);
    /// the default shows hosts only, as the titles come from a network nobody vets.
    pub display_titles: bool,
    /// The filters service's `MYRIAD_TAG_PROBATION_DAYS`, mirrored here (the web has no way to ask
    /// for it) so the message after tagging can say when a vote counts; `None` leaves that out.
    pub tag_probation_days: Option<u32>,
    /// How long a user's session holds without use, in days.
    pub session_days: u64,
    /// Open sessions per user; a new login ends the oldest beyond it.
    pub sessions_per_user: usize,
    /// Peer addresses and trust on `/peers`, `/display` and the results page for everyone
    /// (`MYRIAD_PEERS_SHOWN_TO = everyone`, congress nodes), else for logged-in users and the
    /// dashboard only (PQ14); counts are always shown.
    pub peers_public: bool,
    /// The project's page, linked in the footer; `None` hides the link.
    pub project_url: Option<String>,
    /// The operator's contact (an address, a URL or a line of text) in the footer; `None` hides it.
    pub operator_contact: Option<String>,
    /// The operator's HTML description on the About page, rendered unescaped; `None` shows the built-in one.
    pub about_html: Option<String>,
    /// A folder of the operator's images, served at `/images/<name>`; `None` serves none.
    pub images_dir: Option<String>,
    /// Leading zero bits of a first "Index your webpage" challenge; each is double the work.
    pub submit_bits: u32,
    /// Accepted submissions per client address (IPv6 per /64) in an hour.
    pub submit_per_hour: usize,
    /// Accepted submissions on the whole node in a day.
    pub submit_per_day: usize,
    /// `GET /search` requests per client address in a minute; a burst of a third of it.
    pub search_per_minute: u32,
    /// Tag, allowlist and submit actions per client address in a minute; a burst of a third of it.
    pub write_per_minute: u32,
    /// Open connections from one client address (IPv6 per /64); further ones are closed at once.
    /// 512, the listener's total, means no per-address cap. Trusted proxies are exempt.
    pub connections_per_address: usize,
    /// `MYRIAD_DISK_WARN_BYTES` (2 GB): the dashboard warns when a service's data directory has
    /// less free; 0 turns the warning off. The index reads the same setting.
    pub disk_warn_bytes: u64,
}

impl Config {
    /// The built-in defaults with these services, as tests and embedders start from.
    pub fn new(engine_url: &str, crawler_url: &str) -> Config {
        Config {
            engine_url: engine_url.to_owned(),
            crawler_url: crawler_url.to_owned(),
            ..Config::from_vars(|_| None).expect("the built-in defaults parse")
        }
    }

    /// Variables first, then the file; a file key no setting reads fails, naming it.
    pub fn from_settings(settings: &common::config::Settings) -> Result<Config, String> {
        common::config::read(settings, |var| Config::from_vars(var))
    }

    /// Invalid values name their variable.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let v = Vars::new(&var);
        // Rendered as a link's target, so only a web address may stand there.
        let project_url = v.with("MYRIAD_PROJECT_URL", |url| {
            if url.starts_with("http://") || url.starts_with("https://") {
                Ok(url.to_owned())
            } else {
                Err("an http:// or https:// address".to_owned())
            }
        })?;
        let (trusted_proxies, client_policy) = limits::proxy_settings(&v)?;
        let whole = |name: &str, default: u64, max: u64| v.number_in(name, default, 1..=max);
        Ok(Config {
            disk_warn_bytes: v
                .number("MYRIAD_DISK_WARN_BYTES", common::disk::DEFAULT_WARN_BYTES)?,
            tag_probation_days: tags::probation_days(&v)?,
            project_url,
            operator_contact: v.optional("MYRIAD_OPERATOR_CONTACT"),
            about_html: v.optional("MYRIAD_ABOUT_HTML"),
            images_dir: v.optional("MYRIAD_IMAGES_DIR"),
            submit_bits: whole("MYRIAD_SUBMIT_BITS", 19, 32)? as u32,
            submit_per_hour: whole("MYRIAD_SUBMIT_PER_HOUR", 3, 1_000)? as usize,
            submit_per_day: whole("MYRIAD_SUBMIT_PER_DAY", 50, 100_000)? as usize,
            search_per_minute: whole("MYRIAD_SEARCH_PER_MINUTE", 120, 100_000)? as u32,
            write_per_minute: whole("MYRIAD_WRITE_PER_MINUTE", 30, 100_000)? as u32,
            connections_per_address: whole(
                "MYRIAD_CONNECTIONS_PER_ADDRESS",
                64,
                common::limits::MAX_CONNECTIONS as u64,
            )? as usize,
            session_days: whole("MYRIAD_SESSION_DAYS", 30, 3_650)?,
            sessions_per_user: whole("MYRIAD_SESSIONS_PER_USER", 10, 1_000)? as usize,
            peers_public: v.one_of(
                "MYRIAD_PEERS_SHOWN_TO",
                false,
                &[("users", false), ("everyone", true)],
            )?,
            display_titles: v.one_of(
                "MYRIAD_DISPLAY_TITLES",
                false,
                &[("hosts", false), ("titles", true)],
            )?,
            bind: v.text("MYRIAD_BIND", "0.0.0.0:8080"),
            engine_url: v.text("MYRIAD_ENGINE_URL", "http://localhost:29173"),
            crawler_url: v.text("MYRIAD_CRAWLER_URL", "http://localhost:29172"),
            // Set behind a TLS proxy only: browsers drop a `Secure` cookie set over plain HTTP.
            secure_cookie: v.switch("MYRIAD_WEB_SECURE_COOKIE", false)?,
            // Unset or empty leaves the maintainer dashboard off.
            maintainer_token_file: v.optional("MYRIAD_MAINTAINER_TOKEN_FILE"),
            // The TLS proxy in front of the web; only its `X-Forwarded-For` names the client.
            web_hosts: common::local_host::parse_allowed_hosts(
                v.optional("MYRIAD_WEB_HOSTS").as_deref(),
            )?,
            data_dir: v.optional("MYRIAD_DATA_DIR"),
            public_url: v.optional("MYRIAD_PUBLIC_URL"),
            display_invite: v.text(
                "MYRIAD_DISPLAY_INVITE",
                "Ask at the stand for an invite to vote.",
            ),
            filters_maintainer_url: v.optional("MYRIAD_FILTERS_MAINTAINER_URL"),
            trusted_proxies,
            client_policy,
        })
    }

    /// What the display's "Try it" panel shows: `MYRIAD_PUBLIC_URL`, else the first of
    /// `MYRIAD_WEB_HOSTS` on port 8080; `None` without either.
    pub(crate) fn visitor_url(&self) -> Option<String> {
        self.public_url.clone().or_else(|| {
            self.web_hosts
                .first()
                .map(|host| format!("http://{host}:8080/"))
        })
    }
}

#[cfg(test)]
mod tests {
    use common::test_support::{check_default_file, check_unknown_key};

    use super::*;

    const DEFAULT_FILE: &str = include_str!("../../../config/web.toml");

    #[test]
    fn the_default_file_holds_the_built_in_defaults_and_names_every_setting() {
        check_default_file(DEFAULT_FILE, "config/web.toml", &[], &[], &|var| {
            Config::from_vars(var)
        });
    }

    #[test]
    fn an_unknown_file_key_fails_naming_it_and_a_variable_beats_the_file() {
        check_unknown_key("engine_ulr = \"http://e:1\"\n", "engine_ulr", &|var| {
            Config::from_vars(var)
        });

        let file = "web_secure_cookie = true\ntrusted_proxies = [\"10.0.0.1\", \"fd00::/8\"]\n";
        let settings = common::config::Settings::parse(file).unwrap();
        assert!(Config::from_settings(&settings).is_ok());
        let file = |name: &str| settings.file_value(name).map(str::to_owned);
        let config = Config::from_vars(file).unwrap();
        assert!(config.secure_cookie);
        assert_eq!(
            config.trusted_proxies,
            common::limits::parse_trusted_proxies("10.0.0.1,fd00::/8").unwrap()
        );
        let variable = |name: &str| match name {
            "MYRIAD_WEB_SECURE_COOKIE" => Some("false".to_owned()),
            name => file(name),
        };
        assert!(!Config::from_vars(variable).unwrap().secure_cookie);
    }

    #[test]
    fn invalid_settings_name_their_variable() {
        for (name, value) in [
            ("MYRIAD_WEB_SECURE_COOKIE", "yes"),
            ("MYRIAD_TRUSTED_PROXIES", "caddy"),
            ("MYRIAD_WEB_HOSTS", "node.example:8080"),
            ("MYRIAD_SESSION_DAYS", "0"),
            ("MYRIAD_SESSION_DAYS", "1.5"),
            ("MYRIAD_SESSIONS_PER_USER", "1001"),
            ("MYRIAD_PEERS_SHOWN_TO", "public"),
            ("MYRIAD_DISPLAY_TITLES", "all"),
        ] {
            let err =
                Config::from_vars(|asked| (asked == name).then(|| value.to_owned())).unwrap_err();
            assert!(err.starts_with(name), "{err}");
        }
        let blank = Config::from_vars(|name| {
            (name == "MYRIAD_MAINTAINER_TOKEN_FILE").then(|| " ".to_owned())
        });
        assert_eq!(blank.unwrap().maintainer_token_file, None);
    }

    #[test]
    fn the_probation_is_unknown_unless_set_and_zero_is_a_value() {
        let days = |value: Option<&str>| {
            Config::from_vars(|name| {
                (name == "MYRIAD_TAG_PROBATION_DAYS")
                    .then(|| value.map(str::to_owned))
                    .flatten()
            })
        };
        assert_eq!(days(None).unwrap().tag_probation_days, None);
        assert_eq!(days(Some("0")).unwrap().tag_probation_days, Some(0));
        assert_eq!(days(Some(" 7 ")).unwrap().tag_probation_days, Some(7));
        assert!(
            days(Some("soon"))
                .unwrap_err()
                .starts_with("MYRIAD_TAG_PROBATION_DAYS")
        );
    }

    #[test]
    fn the_display_shows_hosts_only_unless_titles_are_asked_for() {
        let with = |value: Option<&str>| {
            Config::from_vars(|name| {
                (name == "MYRIAD_DISPLAY_TITLES")
                    .then(|| value.map(str::to_owned))
                    .flatten()
            })
            .unwrap()
            .display_titles
        };
        assert!(!with(None));
        assert!(!with(Some("hosts")));
        assert!(with(Some("titles")));
    }

    #[test]
    fn the_write_limit_defaults_to_30_a_minute_and_reads_its_variable() {
        assert_eq!(Config::from_vars(|_| None).unwrap().write_per_minute, 30);
        let set =
            Config::from_vars(|name| (name == "MYRIAD_WRITE_PER_MINUTE").then(|| "90".into()));
        assert_eq!(set.unwrap().write_per_minute, 90);
        let zero =
            Config::from_vars(|name| (name == "MYRIAD_WRITE_PER_MINUTE").then(|| "0".into()));
        assert!(zero.unwrap_err().starts_with("MYRIAD_WRITE_PER_MINUTE"));
    }

    #[test]
    fn the_address_cap_defaults_to_64_and_stays_within_the_listener_total() {
        let with = |value: Option<&str>| {
            Config::from_vars(|name| {
                (name == "MYRIAD_CONNECTIONS_PER_ADDRESS")
                    .then(|| value.map(str::to_owned))
                    .flatten()
            })
        };
        assert_eq!(with(None).unwrap().connections_per_address, 64);
        assert_eq!(with(Some("512")).unwrap().connections_per_address, 512);
        for bad in ["0", "513"] {
            let err = with(Some(bad)).unwrap_err();
            assert!(err.starts_with("MYRIAD_CONNECTIONS_PER_ADDRESS"), "{err}");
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
        let proxy = ("MYRIAD_TRUSTED_PROXIES", "10.0.0.1");
        for (value, refused) in [
            ("true", false),
            ("false", false),
            ("", false),
            (" true ", false),
            ("1", false),
            ("0", false),
            ("yes", true),
        ] {
            let name = "MYRIAD_WEB_SECURE_COOKIE";
            check(&[(name, value)], refused.then_some(name));
        }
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
        check(
            &[("MYRIAD_TRUSTED_PROXIES", "caddy")],
            Some("MYRIAD_TRUSTED_PROXIES"),
        );
        // Each setting with its smallest and largest value, and one step past both.
        for (name, max) in [
            ("MYRIAD_SUBMIT_BITS", 32),
            ("MYRIAD_SUBMIT_PER_HOUR", 1_000),
            ("MYRIAD_SUBMIT_PER_DAY", 100_000),
            ("MYRIAD_SEARCH_PER_MINUTE", 100_000),
            ("MYRIAD_WRITE_PER_MINUTE", 100_000),
            ("MYRIAD_CONNECTIONS_PER_ADDRESS", 512),
            ("MYRIAD_SESSION_DAYS", 3_650),
            ("MYRIAD_SESSIONS_PER_USER", 1_000),
        ] {
            check(&[(name, "0")], Some(name));
            check(&[(name, "1")], None);
            check(&[(name, &max.to_string())], None);
            check(&[(name, &(max + 1).to_string())], Some(name));
            check(&[(name, " ")], None);
            check(&[(name, " 2 ")], None);
        }
        for (value, refused) in [
            ("0", false),
            ("7", false),
            ("14", false),
            ("15", true),
            ("3650", true),
            ("-1", true),
            ("soon", true),
        ] {
            let name = "MYRIAD_TAG_PROBATION_DAYS";
            check(&[(name, value)], refused.then_some(name));
        }
        for (name, good, bad) in [
            ("MYRIAD_DISK_WARN_BYTES", "0", "2GB"),
            ("MYRIAD_PEERS_SHOWN_TO", "everyone", "public"),
            ("MYRIAD_PEERS_SHOWN_TO", "users", "all"),
            ("MYRIAD_DISPLAY_TITLES", "titles", "all"),
            ("MYRIAD_DISPLAY_TITLES", "hosts", "yes"),
            (
                "MYRIAD_PROJECT_URL",
                "https://example.org",
                "ftp://example.org",
            ),
            ("MYRIAD_PROJECT_URL", "http://example.org", "example.org"),
        ] {
            check(&[(name, good)], None);
            check(&[(name, bad)], Some(name));
        }
    }

    #[test]
    fn sessions_last_30_days_ten_per_user_and_peers_show_to_users_unless_set() {
        let defaults = Config::from_vars(|_| None).unwrap();
        assert_eq!(
            (
                defaults.session_days,
                defaults.sessions_per_user,
                defaults.peers_public
            ),
            (30, 10, false)
        );
        let set = Config::from_vars(|name| match name {
            "MYRIAD_SESSION_DAYS" => Some("7".to_owned()),
            "MYRIAD_SESSIONS_PER_USER" => Some(" 3 ".to_owned()),
            "MYRIAD_PEERS_SHOWN_TO" => Some("everyone".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            (set.session_days, set.sessions_per_user, set.peers_public),
            (7, 3, true)
        );
    }
}
