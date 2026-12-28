//! Configuration files in TOML next to the `MYRIAD_*` variables (D0090).
//!
//! One flat file per service: each key is a variable's name without `MYRIAD_`, lowercase
//! (`max_hosts = 200` is `MYRIAD_MAX_HOSTS=200`). A variable beats the file, the file beats the
//! built-in default. Values are rendered to the strings the variables take, so every setting
//! keeps the one parser it has.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use url::Url;

/// Directory of the default files (D0090).
pub const DIR: &str = "/etc/myriad";

/// Where an effective setting came from, for the `config` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Default,
    File,
    Variable,
}

/// The service's file, loaded once at startup.
#[derive(Debug, Default)]
pub struct Settings {
    /// The file read, if any.
    pub path: Option<PathBuf>,
    /// By variable name (`MYRIAD_MAX_HOSTS`), rendered as the variable would be written.
    values: BTreeMap<String, String>,
    /// Every variable the service asked for, so keys nobody reads can be refused.
    read: Mutex<BTreeSet<String>>,
}

impl Settings {
    /// `MYRIAD_CONFIG` if set, else `/etc/myriad/<service>.toml` if it exists, else no file.
    /// An unreadable or invalid file fails, naming the path and the line.
    pub fn load(service: &str) -> Result<Settings, String> {
        match std::env::var("MYRIAD_CONFIG") {
            Ok(path) if !path.trim().is_empty() => Settings::from_file(Path::new(path.trim())),
            _ => {
                let path = Path::new(DIR).join(format!("{service}.toml"));
                if path.exists() {
                    Settings::from_file(&path)
                } else {
                    Ok(Settings::default())
                }
            }
        }
    }

    pub fn from_file(path: &Path) -> Result<Settings, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("config file {}: {err}", path.display()))?;
        let mut settings = Settings::parse(&text)
            .map_err(|err| format!("config file {}: {err}", path.display()))?;
        settings.path = Some(path.to_owned());
        Ok(settings)
    }

    /// The file's text as settings; no path.
    pub fn parse(text: &str) -> Result<Settings, String> {
        let document: toml_edit::DocumentMut = text.parse().map_err(|err| format!("{err}"))?;
        let mut values = BTreeMap::new();
        for (key, item) in document.iter() {
            let Some(value) = item.as_value() else {
                return Err(format!("{key}: sections are not supported, keys are flat"));
            };
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err(format!(
                    "{key}: keys are lowercase variable names without MYRIAD_"
                ));
            }
            values.insert(
                format!("MYRIAD_{}", key.to_ascii_uppercase()),
                render(key, value)?,
            );
        }
        Ok(Settings {
            path: None,
            values,
            read: Mutex::default(),
        })
    }

    /// The variable if set and not blank, else the file's value if not blank: the closure every
    /// service's config parser takes. Blank counts as unset, since compose passes `${X:-}` as an
    /// empty variable and that must not hide the file.
    pub fn var(&self, name: &str) -> Option<String> {
        self.lookup(name, env)
    }

    fn lookup(&self, name: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
        self.read.lock().unwrap().insert(name.to_owned());
        env(name).or_else(|| self.file_text(name))
    }

    fn file_text(&self, name: &str) -> Option<String> {
        self.values
            .get(name)
            .filter(|value| !value.trim().is_empty())
            .cloned()
    }

    /// The file's value only, ignoring the environment.
    pub fn file_value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Fails naming the file's keys that no setting read: a typo must not silently default.
    /// Call after the service has read its whole configuration.
    pub fn check_unknown(&self) -> Result<(), String> {
        let read = self.read.lock().unwrap();
        let unknown: Vec<String> = self
            .values
            .keys()
            .filter(|name| !read.contains(*name))
            .map(|name| name["MYRIAD_".len()..].to_ascii_lowercase())
            .collect();
        if unknown.is_empty() {
            return Ok(());
        }
        let path = self.path.as_ref().map_or_else(
            || "config file".to_owned(),
            |path| format!("config file {}", path.display()),
        );
        Err(format!("{path}: unknown keys: {}", unknown.join(", ")))
    }

    /// Every variable the service read, with its effective value (`None` for the built-in
    /// default) and source, in name order: the `config` subcommand's output.
    pub fn effective(&self) -> Vec<(String, Option<String>, Source)> {
        self.effective_with(env)
    }

    fn effective_with(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Vec<(String, Option<String>, Source)> {
        let read = self.read.lock().unwrap().clone();
        read.into_iter()
            .map(|name| {
                if let Some(value) = env(&name) {
                    (name, Some(value), Source::Variable)
                } else if let Some(value) = self.file_text(&name) {
                    (name, Some(value), Source::File)
                } else {
                    (name, None, Source::Default)
                }
            })
            .collect()
    }

    /// [`Settings::effective`] as lines `key = value  # source`, keys as in the file.
    pub fn print(&self) -> String {
        let mut out = String::new();
        if let Some(path) = &self.path {
            out.push_str(&format!("# file: {}\n", path.display()));
        } else {
            out.push_str("# file: none\n");
        }
        for (name, value, source) in self.effective() {
            let key = name
                .strip_prefix("MYRIAD_")
                .unwrap_or(&name)
                .to_ascii_lowercase();
            match (value, source) {
                (Some(value), Source::Variable) => {
                    out.push_str(&format!("{key} = {value:?}  # variable {name}\n"));
                }
                (Some(value), _) => out.push_str(&format!("{key} = {value:?}  # file\n")),
                (None, _) => out.push_str(&format!("# {key}: built-in default\n")),
            }
        }
        out
    }
}

/// The variable `name` unless unset or blank.
fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// A value as the variable's string: integers, floats, booleans and strings as written; arrays
/// joined by commas, which is what the list variables parse.
fn render(key: &str, value: &toml_edit::Value) -> Result<String, String> {
    use toml_edit::Value;
    Ok(match value {
        Value::String(s) => s.value().clone(),
        Value::Integer(i) => i.value().to_string(),
        Value::Float(f) => f.value().to_string(),
        Value::Boolean(b) => b.value().to_string(),
        Value::Array(array) => {
            let mut parts = Vec::new();
            for item in array.iter() {
                if matches!(item, Value::Array(_) | Value::InlineTable(_)) {
                    return Err(format!("{key}: arrays hold plain values only"));
                }
                parts.push(render(key, item)?);
            }
            parts.join(",")
        }
        Value::Datetime(_) | Value::InlineTable(_) => {
            return Err(format!("{key}: only strings, numbers, booleans and arrays"));
        }
    })
}

/// Typed reads of `MYRIAD_*` settings over a service's `var` closure. A blank value counts as
/// unset and every other value is trimmed; every error is `NAME: expected <what>, got "<value>"`.
pub struct Vars<'a> {
    var: &'a dyn Fn(&str) -> Option<String>,
}

impl<'a> Vars<'a> {
    pub fn new(var: &'a dyn Fn(&str) -> Option<String>) -> Vars<'a> {
        Vars { var }
    }

    fn get(&self, name: &str) -> Option<String> {
        (self.var)(name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    /// The value, or `default` when unset.
    pub fn text(&self, name: &str, default: &str) -> String {
        self.get(name).unwrap_or_else(|| default.to_owned())
    }

    /// The value, or `None` when unset.
    pub fn optional(&self, name: &str) -> Option<String> {
        self.get(name)
    }

    /// A number of any parsable type.
    pub fn number<T: FromStr>(&self, name: &str, default: T) -> Result<T, String> {
        self.number_where(name, default, "a number", |_| true)
    }

    /// A number `ok` accepts; `what` completes "expected …" in the error.
    pub fn number_where<T: FromStr>(
        &self,
        name: &str,
        default: T,
        what: &str,
        ok: impl Fn(&T) -> bool,
    ) -> Result<T, String> {
        let Some(value) = self.get(name) else {
            return Ok(default);
        };
        match value.parse::<T>() {
            Ok(number) if ok(&number) => Ok(number),
            _ => Err(refused(name, what, &value)),
        }
    }

    /// A number within `range`.
    pub fn number_in<T: FromStr + PartialOrd + Display>(
        &self,
        name: &str,
        default: T,
        range: RangeInclusive<T>,
    ) -> Result<T, String> {
        let what = format!("a number from {} to {}", range.start(), range.end());
        self.number_where(name, default, &what, |n| range.contains(n))
    }

    /// A number of at least `min`.
    pub fn at_least<T: FromStr + PartialOrd + Display>(
        &self,
        name: &str,
        default: T,
        min: T,
    ) -> Result<T, String> {
        let what = format!("a number of at least {min}");
        self.number_where(name, default, &what, |n| *n >= min)
    }

    /// A finite number `ok` accepts, such as a share between 0 and 1.
    pub fn float(
        &self,
        name: &str,
        default: f64,
        what: &str,
        ok: impl Fn(f64) -> bool,
    ) -> Result<f64, String> {
        self.number_where(name, default, what, |n: &f64| n.is_finite() && ok(*n))
    }

    /// `0`, `1`, `true` or `false`.
    pub fn switch(&self, name: &str, default: bool) -> Result<bool, String> {
        match self.get(name).as_deref() {
            None => Ok(default),
            Some("0" | "false") => Ok(false),
            Some("1" | "true") => Ok(true),
            Some(value) => Err(refused(name, "0, 1, true or false", value)),
        }
    }

    /// One of `choices`, by its text.
    pub fn one_of<T: Copy>(
        &self,
        name: &str,
        default: T,
        choices: &[(&str, T)],
    ) -> Result<T, String> {
        let Some(value) = self.get(name) else {
            return Ok(default);
        };
        match choices.iter().find(|(text, _)| *text == value) {
            Some((_, choice)) => Ok(*choice),
            None => {
                let texts: Vec<&str> = choices.iter().map(|(text, _)| *text).collect();
                let what = match texts.split_last() {
                    Some((last, [])) => (*last).to_owned(),
                    Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
                    None => String::new(),
                };
                Err(refused(name, &what, &value))
            }
        }
    }

    /// Whole seconds of at least `min`, a span the clock can hold.
    pub fn seconds(&self, name: &str, default: u64, min: u64) -> Result<Duration, String> {
        self.span(name, default, min, "seconds", Duration::from_secs)
    }

    /// Whole milliseconds of at least `min`, a span the clock can hold.
    pub fn millis(&self, name: &str, default: u64, min: u64) -> Result<Duration, String> {
        self.span(name, default, min, "milliseconds", Duration::from_millis)
    }

    fn span(
        &self,
        name: &str,
        default: u64,
        min: u64,
        unit: &str,
        make: fn(u64) -> Duration,
    ) -> Result<Duration, String> {
        let at_least = if min > 0 {
            format!(" of at least {min}")
        } else {
            String::new()
        };
        let what = format!("a whole number of {unit}{at_least} that the clock can hold");
        let count = self.number_where(name, default, &what, |n: &u64| *n >= min)?;
        let span = make(count);
        // A deadline is an `Instant`, which cannot be pushed past what the clock holds.
        match Instant::now().checked_add(span) {
            Some(_) => Ok(span),
            None => Err(refused(name, &what, &count.to_string())),
        }
    }

    /// Comma-separated entries, empty ones left out.
    pub fn list(&self, name: &str) -> Vec<String> {
        self.get(name)
            .iter()
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// `per second,burst`, both positive whole numbers.
    pub fn rate(&self, name: &str, default: &str) -> Result<(NonZeroU32, NonZeroU32), String> {
        let value = self.text(name, default);
        let parsed = value.split_once(',').and_then(|(per_second, burst)| {
            Some((
                per_second.trim().parse::<NonZeroU32>().ok()?,
                burst.trim().parse::<NonZeroU32>().ok()?,
            ))
        });
        parsed.ok_or_else(|| refused(name, "`per second,burst` as positive whole numbers", &value))
    }

    /// An absolute URL.
    pub fn url(&self, name: &str, default: &str) -> Result<Url, String> {
        let value = self.text(name, default);
        Url::parse(&value).map_err(|_| refused(name, "a URL", &value))
    }

    /// A URL of scheme, host and port only, or `None` when unset.
    pub fn origin(&self, name: &str) -> Result<Option<Url>, String> {
        let what = "a URL of scheme, host and port only";
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let url = Url::parse(&value).map_err(|_| refused(name, what, &value))?;
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(refused(name, what, &value));
        }
        Ok(Some(url))
    }

    /// A value in the service's own format: `parse` gives what was expected when it fails.
    pub fn with<T>(
        &self,
        name: &str,
        parse: impl FnOnce(&str) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        parse(&value)
            .map(Some)
            .map_err(|what| refused(name, &what, &value))
    }
}

/// `NAME: expected <what>, got "<value>"`, the value without a user name and password.
fn refused(name: &str, what: &str, value: &str) -> String {
    format!(
        "{name}: expected {what}, got {:?}",
        without_credentials(value)
    )
}

/// `value` with the user name and password of a URL removed; any other text unchanged.
pub fn without_credentials(value: &str) -> String {
    if let Ok(mut url) = Url::parse(value)
        && (!url.username().is_empty() || url.password().is_some())
    {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        return url.to_string();
    }
    // Unparsable text still shows no credentials: drop what stands before the last `@` of an
    // authority.
    match value.split_once("://") {
        Some((scheme, rest)) => {
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            match rest[..authority_end].rfind('@') {
                Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
                None => value.to_owned(),
            }
        }
        None => value.to_owned(),
    }
}

/// The start of a service's `main`: tracing first, so warnings while parsing are not lost, then
/// the service's file and `parse` over its settings. The only argument `config` prints the
/// effective settings and gives `None`; any other argument fails with `usage`.
pub fn startup<T>(
    service: &str,
    usage: &str,
    parse: impl FnOnce(&dyn Fn(&str) -> Option<String>) -> Result<T, String>,
) -> Result<Option<T>, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let print = match args.as_slice() {
        [] => false,
        [command] if command == "config" => true,
        _ => return Err(usage.to_owned()),
    };
    crate::init_tracing();
    let settings = Settings::load(service)?;
    let parsed = read(&settings, parse)?;
    if print {
        print!("{}", settings.print());
        return Ok(None);
    }
    Ok(Some(parsed))
}

/// Parses with `parse` over the settings' variables, then refuses file keys no setting read.
pub fn read<T>(
    settings: &Settings,
    parse: impl FnOnce(&dyn Fn(&str) -> Option<String>) -> Result<T, String>,
) -> Result<T, String> {
    let parsed = parse(&|name| settings.var(name))?;
    settings.check_unknown()?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_variables_and_values_render_as_the_variables_are_written() {
        let settings = Settings::parse(
            "# comment\nmax_hosts = 200\nbandwidth_kbps = 120.5\nlocal_only = true\n\
             seeds = [\"http://a.test/\", \"http://b.test/\"]\ncontact = \"mailto:x@example.org\"\n",
        )
        .unwrap();
        assert_eq!(settings.var("MYRIAD_MAX_HOSTS").as_deref(), Some("200"));
        assert_eq!(
            settings.var("MYRIAD_BANDWIDTH_KBPS").as_deref(),
            Some("120.5")
        );
        assert_eq!(settings.var("MYRIAD_LOCAL_ONLY").as_deref(), Some("true"));
        assert_eq!(
            settings.var("MYRIAD_SEEDS").as_deref(),
            Some("http://a.test/,http://b.test/")
        );
        assert_eq!(
            settings.var("MYRIAD_CONTACT").as_deref(),
            Some("mailto:x@example.org")
        );
        assert_eq!(settings.var("MYRIAD_NOT_IN_FILE_XYZ"), None);
        settings.check_unknown().unwrap();
    }

    #[test]
    fn a_variable_beats_the_file() {
        let settings = Settings::parse("max_hosts = 1\nmax_pages = 3\n").unwrap();
        let env = |name: &str| (name == "MYRIAD_MAX_HOSTS").then(|| "2".to_owned());
        assert_eq!(
            settings.lookup("MYRIAD_MAX_HOSTS", env).as_deref(),
            Some("2")
        );
        assert_eq!(
            settings.lookup("MYRIAD_MAX_PAGES", env).as_deref(),
            Some("3")
        );
        assert_eq!(settings.lookup("MYRIAD_WORKERS", env), None);
        assert_eq!(settings.file_value("MYRIAD_MAX_HOSTS"), Some("1"));
        assert_eq!(
            settings.effective_with(env),
            vec![
                (
                    "MYRIAD_MAX_HOSTS".to_owned(),
                    Some("2".to_owned()),
                    Source::Variable
                ),
                (
                    "MYRIAD_MAX_PAGES".to_owned(),
                    Some("3".to_owned()),
                    Source::File
                ),
                ("MYRIAD_WORKERS".to_owned(), None, Source::Default),
            ]
        );
    }

    #[test]
    fn unknown_keys_sections_and_bad_files_fail_naming_what_is_wrong() {
        let settings = Settings::parse("max_hosts = 1\nmax_hots = 2\n").unwrap();
        settings.var("MYRIAD_MAX_HOSTS");
        let err = settings.check_unknown().unwrap_err();
        assert!(
            err.contains("max_hots") && !err.contains("max_hosts,"),
            "{err}"
        );

        let err = Settings::parse("[crawler]\nmax_hosts = 1\n").unwrap_err();
        assert!(err.contains("sections"), "{err}");
        let err = Settings::parse("MAX_HOSTS = 1\n").unwrap_err();
        assert!(err.contains("lowercase"), "{err}");
        let err = Settings::parse("a = 1\nb = = 2\n").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        let err = Settings::parse("a = [[1]]\n").unwrap_err();
        assert!(err.contains("plain values"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crawler.toml");
        std::fs::write(&path, "x = = 1\n").unwrap();
        let err = Settings::from_file(&path).unwrap_err();
        assert!(
            err.contains("crawler.toml") && err.contains("line 1"),
            "{err}"
        );
        let err = Settings::from_file(&dir.path().join("missing.toml")).unwrap_err();
        assert!(err.contains("missing.toml"), "{err}");
    }

    #[test]
    fn a_blank_file_value_counts_as_unset_like_a_blank_variable() {
        let settings =
            Settings::parse("max_hosts = \"\"\nmax_pages = \" \"\nworkers = 2\n").unwrap();
        let none = |_: &str| None;
        assert_eq!(settings.lookup("MYRIAD_MAX_HOSTS", none), None);
        assert_eq!(settings.lookup("MYRIAD_MAX_PAGES", none), None);
        assert_eq!(
            settings.lookup("MYRIAD_WORKERS", none).as_deref(),
            Some("2")
        );
        let effective = settings.effective_with(none);
        assert!(
            effective
                .iter()
                .filter(|(name, ..)| name != "MYRIAD_WORKERS")
                .all(|(_, value, source)| value.is_none() && *source == Source::Default),
            "{effective:?}"
        );
        settings.check_unknown().unwrap();
    }

    /// The settings `pairs` give, as a service's `from_vars` closure sees them.
    fn vars_of(pairs: &'static [(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn vars_trim_and_read_blank_as_unset() {
        let var = vars_of(&[
            ("MYRIAD_A", "  x  "),
            ("MYRIAD_B", "   "),
            ("MYRIAD_N", " 5 "),
        ]);
        let v = Vars::new(&var);
        assert_eq!(v.text("MYRIAD_A", "d"), "x");
        assert_eq!(v.text("MYRIAD_B", "d"), "d");
        assert_eq!(v.text("MYRIAD_C", "d"), "d");
        assert_eq!(v.optional("MYRIAD_A").as_deref(), Some("x"));
        assert_eq!(v.optional("MYRIAD_B"), None);
        assert_eq!(v.number("MYRIAD_N", 1u32), Ok(5));
        assert_eq!(v.number("MYRIAD_B", 1u32), Ok(1));
    }

    #[test]
    fn vars_numbers_name_the_variable_and_quote_the_value() {
        let var = vars_of(&[("MYRIAD_N", "fast"), ("MYRIAD_M", "7"), ("MYRIAD_Z", "0")]);
        let v = Vars::new(&var);
        assert_eq!(
            v.number("MYRIAD_N", 1u32).unwrap_err(),
            "MYRIAD_N: expected a number, got \"fast\""
        );
        assert_eq!(v.number_in("MYRIAD_M", 1u32, 1..=7), Ok(7));
        assert_eq!(
            v.number_in("MYRIAD_M", 1u32, 1..=6).unwrap_err(),
            "MYRIAD_M: expected a number from 1 to 6, got \"7\""
        );
        assert_eq!(
            v.at_least("MYRIAD_Z", 5u32, 1).unwrap_err(),
            "MYRIAD_Z: expected a number of at least 1, got \"0\""
        );
        assert_eq!(v.at_least("MYRIAD_M", 5u32, 1), Ok(7));
        assert_eq!(v.at_least("MYRIAD_UNSET", 5u32, 1), Ok(5));
    }

    #[test]
    fn vars_floats_must_be_finite_and_accepted() {
        let var = vars_of(&[
            ("MYRIAD_OK", "0.5"),
            ("MYRIAD_NAN", "NaN"),
            ("MYRIAD_INF", "inf"),
            ("MYRIAD_BIG", "2"),
        ]);
        let v = Vars::new(&var);
        let share = |name| {
            v.float(name, 0.1, "a number from 0 to 1", |n| {
                (0.0..=1.0).contains(&n)
            })
        };
        assert_eq!(share("MYRIAD_OK"), Ok(0.5));
        assert_eq!(share("MYRIAD_UNSET"), Ok(0.1));
        for name in ["MYRIAD_NAN", "MYRIAD_INF", "MYRIAD_BIG"] {
            assert!(share(name).unwrap_err().starts_with(name));
        }
    }

    #[test]
    fn vars_switches_take_zero_one_true_and_false() {
        for (value, expected) in [("0", false), ("false", false), ("1", true), ("true", true)] {
            let var = move |_: &str| Some(format!(" {value} "));
            assert_eq!(Vars::new(&var).switch("MYRIAD_S", !expected), Ok(expected));
        }
        let none = |_: &str| None;
        assert_eq!(Vars::new(&none).switch("MYRIAD_S", true), Ok(true));
        let blank = |_: &str| Some(" ".to_owned());
        assert_eq!(Vars::new(&blank).switch("MYRIAD_S", true), Ok(true));
        for value in ["yes", "TRUE", "2", "on"] {
            let var = move |_: &str| Some(value.to_owned());
            assert_eq!(
                Vars::new(&var).switch("MYRIAD_S", false).unwrap_err(),
                format!("MYRIAD_S: expected 0, 1, true or false, got {value:?}")
            );
        }
    }

    #[test]
    fn vars_one_of_lists_the_choices() {
        let var = vars_of(&[("MYRIAD_P", "20"), ("MYRIAD_Q", "30"), ("MYRIAD_R", "b")]);
        let v = Vars::new(&var);
        let steps = [("0", 0), ("20", 20), ("40", 40)];
        assert_eq!(v.one_of("MYRIAD_P", 0, &steps), Ok(20));
        assert_eq!(v.one_of("MYRIAD_UNSET", 40, &steps), Ok(40));
        assert_eq!(
            v.one_of("MYRIAD_Q", 0, &steps).unwrap_err(),
            "MYRIAD_Q: expected 0, 20 or 40, got \"30\""
        );
        assert_eq!(
            v.one_of("MYRIAD_Q", 0, &[("a", 1)]).unwrap_err(),
            "MYRIAD_Q: expected a, got \"30\""
        );
        assert_eq!(v.one_of("MYRIAD_R", 0, &[("a", 1), ("b", 2)]), Ok(2));
    }

    #[test]
    fn vars_spans_have_a_minimum_and_fit_the_clock() {
        let var = vars_of(&[
            ("MYRIAD_FAST", "fast"),
            ("MYRIAD_ZERO", "0"),
            ("MYRIAD_TWO", " 2 "),
            ("MYRIAD_HUGE", "18446744073709551615"),
        ]);
        let v = Vars::new(&var);
        assert_eq!(v.seconds("MYRIAD_TWO", 9, 1), Ok(Duration::from_secs(2)));
        assert_eq!(v.millis("MYRIAD_TWO", 9, 1), Ok(Duration::from_millis(2)));
        assert_eq!(v.seconds("MYRIAD_UNSET", 9, 1), Ok(Duration::from_secs(9)));
        assert_eq!(v.seconds("MYRIAD_ZERO", 9, 0), Ok(Duration::ZERO));
        assert_eq!(
            v.millis("MYRIAD_FAST", 800, 0).unwrap_err(),
            "MYRIAD_FAST: expected a whole number of milliseconds that the clock can hold, got \"fast\""
        );
        assert_eq!(
            v.seconds("MYRIAD_ZERO", 9, 1).unwrap_err(),
            "MYRIAD_ZERO: expected a whole number of seconds of at least 1 that the clock can hold, got \"0\""
        );
        // The clock cannot hold u64::MAX seconds or milliseconds from now.
        assert!(
            v.seconds("MYRIAD_HUGE", 9, 0)
                .unwrap_err()
                .starts_with("MYRIAD_HUGE: expected")
        );
    }

    #[test]
    fn vars_lists_rates_and_urls() {
        let var = vars_of(&[
            ("MYRIAD_LIST", " a, b ,,c "),
            ("MYRIAD_BLANK", " , "),
            ("MYRIAD_RATE", "2, 10"),
            ("MYRIAD_BADRATE", "0,5"),
            ("MYRIAD_URL", "http://filters-1:29175"),
            ("MYRIAD_BADURL", "not a url"),
            ("MYRIAD_PATH", "https://n.example/svc"),
            ("MYRIAD_ORIGIN", "https://n.example/"),
        ]);
        let v = Vars::new(&var);
        assert_eq!(v.list("MYRIAD_LIST"), ["a", "b", "c"]);
        assert!(v.list("MYRIAD_BLANK").is_empty());
        assert!(v.list("MYRIAD_UNSET").is_empty());
        let (per_second, burst) = v.rate("MYRIAD_RATE", "1,1").unwrap();
        assert_eq!((per_second.get(), burst.get()), (2, 10));
        assert_eq!(v.rate("MYRIAD_UNSET", "3,4").unwrap().0.get(), 3);
        assert_eq!(
            v.rate("MYRIAD_BADRATE", "1,1").unwrap_err(),
            "MYRIAD_BADRATE: expected `per second,burst` as positive whole numbers, got \"0,5\""
        );
        assert_eq!(
            v.url("MYRIAD_URL", "http://d:1").unwrap().as_str(),
            "http://filters-1:29175/"
        );
        assert_eq!(
            v.url("MYRIAD_UNSET", "http://d:1").unwrap().as_str(),
            "http://d:1/"
        );
        assert!(
            v.url("MYRIAD_BADURL", "http://d:1")
                .unwrap_err()
                .starts_with("MYRIAD_BADURL: expected a URL")
        );
        assert!(v.origin("MYRIAD_ORIGIN").unwrap().is_some());
        assert!(v.origin("MYRIAD_UNSET").unwrap().is_none());
        assert!(
            v.origin("MYRIAD_PATH")
                .unwrap_err()
                .starts_with("MYRIAD_PATH: expected a URL of scheme, host and port only")
        );
    }

    #[test]
    fn vars_show_a_url_without_its_credentials() {
        let var = vars_of(&[
            ("MYRIAD_A", "http://user:secret@host/path"),
            ("MYRIAD_B", "http://user:secret@bad host/"),
        ]);
        let v = Vars::new(&var);
        let err = v.origin("MYRIAD_A").unwrap_err();
        assert!(
            err.contains("http://host/path") && !err.contains("secret"),
            "{err}"
        );
        let err = v.url("MYRIAD_B", "http://d:1").unwrap_err();
        assert!(
            err.contains("http://bad host/") && !err.contains("secret"),
            "{err}"
        );
    }

    #[test]
    fn vars_with_a_services_own_format_name_the_variable_and_the_value() {
        let var = vars_of(&[("MYRIAD_OWN", "x y z"), ("MYRIAD_GOOD", "7")]);
        let v = Vars::new(&var);
        let pair = |text: &str| {
            text.split_once(' ')
                .map(|(a, b)| (a.to_owned(), b.to_owned()))
                .ok_or("two words".to_owned())
        };
        assert_eq!(
            v.with("MYRIAD_OWN", pair),
            Ok(Some(("x".to_owned(), "y z".to_owned())))
        );
        assert_eq!(v.with("MYRIAD_UNSET", pair), Ok(None));
        assert_eq!(
            v.with("MYRIAD_GOOD", pair).unwrap_err(),
            "MYRIAD_GOOD: expected two words, got \"7\""
        );
    }

    #[test]
    fn the_settings_two_services_share_have_one_reader_each() {
        let none = |_: &str| None;
        let v = Vars::new(&none);
        assert_eq!(crate::filters::multipliers(&v), Ok((1.5, 0.3)));
        assert_eq!(
            crate::community::timing(&v),
            Ok((Duration::from_secs(600), Duration::from_secs(21_600)))
        );
        assert_eq!(crate::tags::probation_days(&v), Ok(None));
        let (trusted, policy) = crate::limits::proxy_settings(&v).unwrap();
        assert!(trusted.is_empty() && policy.is_none());

        let var = vars_of(&[
            ("MYRIAD_FAVOR_MULTIPLIER", "2"),
            ("MYRIAD_ROOT_POLL_SECS", "0"),
            ("MYRIAD_TAG_PROBATION_DAYS", "15"),
            ("MYRIAD_REQUIRE_PROXY", "1"),
            ("MYRIAD_TRUSTED_PROXIES", "10.0.0.1, 10.0.0.2"),
        ]);
        let v = Vars::new(&var);
        assert_eq!(crate::filters::multipliers(&v), Ok((2.0, 0.3)));
        assert!(
            crate::community::timing(&v)
                .unwrap_err()
                .starts_with("MYRIAD_ROOT_POLL_SECS: expected")
        );
        assert_eq!(
            crate::tags::probation_days(&v).unwrap_err(),
            "MYRIAD_TAG_PROBATION_DAYS: expected a whole number of days from 0 to 14, got \"15\""
        );
        // The proxies are parsed once and serve both the setting and the policy.
        let (trusted, policy) = crate::limits::proxy_settings(&v).unwrap();
        assert_eq!(trusted.len(), 2);
        assert!(policy.is_some());
    }

    #[test]
    fn read_refuses_file_keys_no_setting_read() {
        let settings = Settings::parse("a = 1\nb = 2\n").unwrap();
        let err = read(&settings, |var| Ok(var("MYRIAD_A"))).unwrap_err();
        assert!(err.contains("unknown keys: b"), "{err}");
        let settings = Settings::parse("a = 1\n").unwrap();
        assert_eq!(
            read(&settings, |var| Ok(var("MYRIAD_A"))),
            Ok(Some("1".to_owned()))
        );
    }

    #[test]
    fn print_names_each_setting_read_with_its_source() {
        let settings = Settings::parse("max_hosts = 7\n").unwrap();
        settings.var("MYRIAD_MAX_HOSTS");
        settings.var("MYRIAD_CONFIG_TEST_NEVER_SET");
        let printed = settings.print();
        assert!(printed.contains("max_hosts = \"7\"  # file"), "{printed}");
        assert!(
            printed.contains("# config_test_never_set: built-in default"),
            "{printed}"
        );
    }
}
