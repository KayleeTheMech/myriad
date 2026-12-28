//! Settings of the gateway node.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use common::config::Vars;

#[derive(Debug, Clone, PartialEq)]
pub struct PluginConfig {
    pub name: String,
    pub command: Vec<String>,
    pub enabled: bool,
    pub timeout_ms: u64,
    pub rate_per_plugin: String,
    pub rate: (NonZeroU32, NonZeroU32),
    pub max_results: usize,
    pub rank_weight: f64,
    pub language_bias: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub data_dir: PathBuf,
    pub federation_bind: String,
    pub plugin_dir: Option<PathBuf>,
    pub rate_per_key: (NonZeroU32, NonZeroU32),
    pub rate_per_ip: (NonZeroU32, NonZeroU32),
    pub rate_unknown_keys: (NonZeroU32, NonZeroU32),
    pub hard_limit: Duration,
    pub plugins: Vec<PluginConfig>,
}

pub const DEFAULT_FILE: &str = include_str!("../../../config/gateway-node-template.toml");

impl Config {
    #[allow(dead_code)]
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        Self::from_vars_and_plugins(var, Some(DEFAULT_FILE))
    }

    pub fn from_vars_and_plugins(
        var: impl Fn(&str) -> Option<String>,
        file_text: Option<&str>,
    ) -> Result<Config, String> {
        let v = Vars::new(&var);
        let (per_key_ps, per_key_b) = v.rate("MYRIAD_RATE_PER_KEY", "2,10")?;
        let (per_ip_ps, per_ip_b) = v.rate("MYRIAD_RATE_PER_IP", "4,20")?;
        let (unknown_ps, unknown_b) = v.rate("MYRIAD_RATE_UNKNOWN_KEYS", "10,30")?;
        let hard_limit = v.millis("MYRIAD_HARD_LIMIT_MS", 3000, 0)?;

        let text = file_text.unwrap_or(DEFAULT_FILE);
        let plugins = parse_plugins(text)?;

        Ok(Config {
            data_dir: v.text("MYRIAD_DATA_DIR", "data/gateway-node").into(),
            federation_bind: v.text("MYRIAD_FEDERATION_BIND", "127.0.0.1:29180"),
            plugin_dir: v.optional("MYRIAD_PLUGIN_DIR").map(PathBuf::from),
            rate_per_key: (per_key_ps, per_key_b),
            rate_per_ip: (per_ip_ps, per_ip_b),
            rate_unknown_keys: (unknown_ps, unknown_b),
            hard_limit,
            plugins,
        })
    }
}

fn parse_plugins(text: &str) -> Result<Vec<PluginConfig>, String> {
    let doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|err| format!("gateway config: {err}"))?;
    let Some(plugins_item) = doc.get("plugins") else {
        return Err("gateway config: no [plugins.*] tables".to_owned());
    };
    let plugins_table = match plugins_item.as_table() {
        Some(t) if !t.is_empty() => t,
        _ => return Err("gateway config: no [plugins.*] tables".to_owned()),
    };

    if !plugins_table
        .iter()
        .any(|(_, item)| item.as_table().is_some())
    {
        return Err("gateway config: no [plugins.*] tables".to_owned());
    }

    let mut out = Vec::new();
    for (name, item) in plugins_table.iter() {
        let table = item
            .as_table()
            .ok_or_else(|| format!("plugins.{name}: expected a table"))?;
        let command = parse_string_array(table.get("command"), name)?;
        let enabled = table
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let timeout_ms = table
            .get("timeout_ms")
            .and_then(|v| v.as_integer())
            .map(|n| n as u64)
            .unwrap_or(5000);
        let rate_str = table
            .get("rate_per_plugin")
            .and_then(|v| v.as_str())
            .unwrap_or("1,2")
            .to_owned();
        let rate = parse_rate(&rate_str, name)?;
        let max_results = table
            .get("max_results")
            .and_then(|v| v.as_integer())
            .map(|n| n as usize)
            .unwrap_or(50);
        let rank_weight = table
            .get("rank_weight")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|n| n as f64)))
            .unwrap_or(1.0);
        let language_bias = table
            .get("language_bias")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        out.push(PluginConfig {
            name: name.to_owned(),
            command,
            enabled,
            timeout_ms,
            rate_per_plugin: rate_str,
            rate,
            max_results,
            rank_weight,
            language_bias,
        });
    }
    Ok(out)
}

fn parse_string_array(item: Option<&toml_edit::Item>, plugin: &str) -> Result<Vec<String>, String> {
    let arr = item
        .and_then(|i| i.as_array())
        .ok_or_else(|| format!("plugins.{plugin}.command: expected an array of strings"))?;
    let mut out = Vec::new();
    for value in arr.iter() {
        let s = value
            .as_str()
            .ok_or_else(|| format!("plugins.{plugin}.command: expected strings"))?;
        out.push(s.to_owned());
    }
    if out.is_empty() {
        return Err(format!("plugins.{plugin}.command: must not be empty"));
    }
    Ok(out)
}

fn parse_rate(s: &str, plugin: &str) -> Result<(NonZeroU32, NonZeroU32), String> {
    let (a, b) = s
        .split_once(',')
        .ok_or_else(|| format!("plugins.{plugin}.rate_per_plugin: expected `per second,burst`"))?;
    let a = a
        .trim()
        .parse::<NonZeroU32>()
        .map_err(|_| format!("plugins.{plugin}.rate_per_plugin: bad per-second"))?;
    let b = b
        .trim()
        .parse::<NonZeroU32>()
        .map_err(|_| format!("plugins.{plugin}.rate_per_plugin: bad burst"))?;
    Ok((a, b))
}

#[cfg(test)]
fn flatten_top_level_for_test(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT_FILE: &str = include_str!("../../../config/gateway-node-template.toml");

    #[test]
    fn default_file_parses() {
        let cfg = Config::from_vars(|_| None).unwrap();
        assert_eq!(cfg.plugins.len(), 1);
        assert_eq!(cfg.plugins[0].name, "hn");
        assert!(cfg.plugins[0].enabled);
    }

    #[test]
    fn unknown_key_fails() {
        // top-level unknown key via Settings
        let settings =
            common::config::Settings::parse("data_dir = \"x\"\nbogus_key = 1\n").unwrap();
        settings.var("MYRIAD_DATA_DIR");
        let err = settings.check_unknown().unwrap_err();
        assert!(err.contains("bogus_key"), "{err}");
    }

    #[test]
    fn default_file_matches_builtins() {
        let settings =
            common::config::Settings::parse(&flatten_top_level_for_test(DEFAULT_FILE)).unwrap();
        let from_file = Config::from_vars_and_plugins(
            |name: &str| settings.file_value(name).map(str::to_owned),
            Some(DEFAULT_FILE),
        )
        .unwrap();
        let defaults = Config::from_vars(|_| None).unwrap();
        assert_eq!(from_file, defaults);

        // The template carries exactly one plugin table, the hn reference example, and its
        // values match the built-in plugin defaults.
        let plugin_tables: Vec<&str> = DEFAULT_FILE
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("[plugins.") && line.ends_with(']'))
            .collect();
        assert_eq!(plugin_tables, vec!["[plugins.hn]"]);
        assert_eq!(from_file.plugins.len(), 1);
        assert_eq!(from_file.plugins[0], defaults.plugins[0]);
    }

    #[test]
    fn unparseable_config_text_is_an_error() {
        let err =
            Config::from_vars_and_plugins(|_| None, Some("language_bias = [en]\n")).unwrap_err();
        assert!(err.starts_with("gateway config:"), "{err}");
        assert!(
            err.contains("TOML parse error") || err.contains("expected"),
            "{err}"
        );
    }

    #[test]
    fn config_without_plugins_table_is_an_error() {
        let err = Config::from_vars_and_plugins(|_| None, Some("data_dir = \"x\"\n")).unwrap_err();
        assert_eq!(err, "gateway config: no [plugins.*] tables");
    }

    #[test]
    fn config_with_all_plugins_disabled_is_allowed() {
        let text = "[plugins.hn]\ncommand = [\"echo\"]\nenabled = false\n";
        let cfg = Config::from_vars_and_plugins(|_| None, Some(text)).unwrap();
        assert_eq!(cfg.plugins.len(), 1);
        assert!(!cfg.plugins[0].enabled);
    }

    #[test]
    fn valid_plugins_still_parse() {
        let text = "[plugins.hn]\ncommand = [\"echo\", \"hi\"]\n";
        let cfg = Config::from_vars_and_plugins(|_| None, Some(text)).unwrap();
        assert_eq!(cfg.plugins.len(), 1);
        assert_eq!(cfg.plugins[0].name, "hn");
        assert!(cfg.plugins[0].enabled);
    }
}
