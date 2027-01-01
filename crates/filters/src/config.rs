//! The filters service's settings, read from the `MYRIAD_*` variables and the configuration file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use governor::Quota;

use common::config::Vars;
use common::{Tier, Trust, community, limits, peers, signing, tags};

/// Filters service settings from `MYRIAD_*` variables and the configuration file (D0090); defaults
/// are D0013's values.
#[derive(Debug, PartialEq)]
pub struct Config {
    pub data_dir: PathBuf,
    /// `MYRIAD_BIND`: the public API.
    pub bind: String,
    pub maintainer_bind: String,
    /// `MYRIAD_FILTERS`: `name tier` entries, in release order; they seed an empty store, after
    /// which only block filters missing from it are taken (`register`).
    pub filters: Vec<(String, Tier)>,
    /// `MYRIAD_FILTERS_META`: a JSON file of the filters' titles, descriptions, criteria and tones,
    /// taken with `MYRIAD_FILTERS` when it seeds the store.
    pub filters_meta: Vec<FilterMeta>,
    /// Issuers whose certificates make votes count: `MYRIAD_MAINTAINER_NODE_KEY` and the
    /// `high` entries of `MYRIAD_PEERS`, in wire form.
    pub accepted_issuers: HashSet<String>,
    pub rate_per_ip: Quota,
    /// `MYRIAD_TRUSTED_PROXIES`: peers whose `X-Forwarded-For` names the client for the per-IP
    /// limit; none by default.
    pub trusted_proxies: Vec<common::limits::Network>,
    /// `MYRIAD_REQUIRE_PROXY`: refuse public requests that carry no real client address.
    pub client_policy: Option<common::limits::ClientPolicy>,
    /// `MYRIAD_CONNECTIONS_PER_ADDRESS` (32): open connections one client address may hold on
    /// the public port, 1 to the listener's total.
    pub connections_per_address: usize,
    pub domain_cap: u32,
    pub probation_days: u32,
    pub review_after_reports: u32,
    /// Counted votes from distinct taggers a page verdict needs.
    pub verdict_min_votes: u32,
    /// `MYRIAD_VOTES_PER_ISSUER` (1, D0055): votes of one issuer's taggers a verdict counts per id.
    pub votes_per_issuer: u32,
    pub cull_min_pages: u32,
    pub cull_min_taggers: u32,
    pub cull_slop_share: f64,
    pub cull_useful_max: f64,
    /// Judge the shares by their 95 % Wilson bounds instead of the point estimates.
    pub cull_wilson: bool,
    pub release_interval: Duration,
    pub release_ttl_secs: u64,
    pub label_cap: u64,
    /// `MYRIAD_ROOT`: votes of taggers certified by a node the root certified count (D0073).
    pub root: Option<common::Root>,
    /// `MYRIAD_REVOCATIONS_URL`: the root's revocation list as this service's own node's engine
    /// holds it (D0074 serves it to nodes only); needs `MYRIAD_ROOT`.
    pub revocations_url: Option<String>,
    /// `MYRIAD_ROOT_POLL_SECS` (600); also how often the earlier holders of a block list are
    /// asked (D0061).
    pub root_poll: Duration,
    /// `MYRIAD_HOLDER_SILENCE_SECS` (21600): how long the holders before this one in a block
    /// filter's order stay silent before this service releases it.
    pub holder_silence: Duration,
    /// `MYRIAD_EVIDENCE_ENGINE_URL`: the node's engine user API; a page verdict needs the page
    /// held by the node's index or a high-trust peer other than the tally's issuers (D0055,
    /// `POST /evidence`). Unset, no such check.
    pub evidence_engine_url: Option<String>,
    /// `MYRIAD_EVIDENCE_CRAWLER_URL`: the node's crawler; a domain cull needs a sample fetch of
    /// its pages through `POST /verify` (D0055). Unset, no sample.
    pub evidence_crawler_url: Option<String>,
    /// `MYRIAD_INDEX_URL`: the node's index; after each release the entries of every label-tier
    /// filter go there (`PUT /own-filters`, D0045), so it holds this node's filters exactly. Unset,
    /// the index tests their pages against the filters.
    pub index_url: Option<String>,
    /// `MYRIAD_CLASSIFIER_FILTERS`: label filters the node's crawler classifier may add pages to
    /// without a vote (`POST /classifier/{filter}`). Empty, the default, turns the route off.
    pub classifier_filters: Vec<String>,
}

/// One entry of the `MYRIAD_FILTERS_META` file (D0056).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterMeta {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub criteria: Option<String>,
    pub tone: Option<String>,
}

impl Config {
    /// Invalid values name their variable, as in D0009.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let var = &var;
        let v = Vars::new(var);
        let share = |name: &str, default: f64| {
            v.float(name, default, "a number from 0 to 1", |n| {
                (0.0..=1.0).contains(&n)
            })
        };
        let positive = |name: &str, default: u32| v.at_least(name, default, 1);
        let accepted_issuers = accepted_issuers(var)?;
        let root = common::parse_root(v.optional("MYRIAD_ROOT").as_deref())?;
        let url = |name: &str| {
            v.optional(name)
                .map(|url| url.trim_end_matches('/').to_owned())
                .filter(|url| !url.is_empty())
        };
        // Removed without an alias; ignored, it would turn the evidence check off unnoticed.
        if url("MYRIAD_EVIDENCE_INDEX_URL").is_some() {
            return Err(
                "MYRIAD_EVIDENCE_INDEX_URL was replaced by MYRIAD_EVIDENCE_ENGINE_URL, \
                 the node's engine user API (http://engine-N:29173)"
                    .into(),
            );
        }
        let revocations_url = url("MYRIAD_REVOCATIONS_URL");
        if revocations_url.is_some() && root.is_none() {
            return Err(
                "MYRIAD_REVOCATIONS_URL: needs MYRIAD_ROOT, whose key signs the list".into(),
            );
        }
        let filters = parse_filters(&v.text(
            "MYRIAD_FILTERS",
            "slop block,useful label,transphobic label,trans-friendly label",
        ))
        .map_err(|err| format!("MYRIAD_FILTERS: {err}"))?;
        let (per_second, burst) = v.rate("MYRIAD_TAG_RATE_PER_IP", "2,20")?;
        let (root_poll, holder_silence) = community::timing(&v)?;
        let (trusted_proxies, client_policy) = limits::proxy_settings(&v)?;
        let classifier_filters: Vec<String> = v
            .optional("MYRIAD_CLASSIFIER_FILTERS")
            .unwrap_or_default()
            .split(',')
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        if let Some(name) = classifier_filters.iter().find(|n| !valid_filter_name(n)) {
            return Err(format!(
                "MYRIAD_CLASSIFIER_FILTERS: {name:?}: not a filter name"
            ));
        }
        Ok(Config {
            classifier_filters,
            root,
            revocations_url,
            root_poll,
            holder_silence,
            evidence_engine_url: url("MYRIAD_EVIDENCE_ENGINE_URL"),
            evidence_crawler_url: url("MYRIAD_EVIDENCE_CRAWLER_URL"),
            index_url: url("MYRIAD_INDEX_URL"),
            data_dir: v.text("MYRIAD_DATA_DIR", "data").into(),
            bind: v.text("MYRIAD_BIND", "0.0.0.0:29175"),
            // Loopback by default; compose opens it to the node network, where the token guards it.
            maintainer_bind: v.text("MYRIAD_MAINTAINER_BIND", "127.0.0.1:29176"),
            filters_meta: match v.optional("MYRIAD_FILTERS_META") {
                Some(path) => load_filters_meta(Path::new(&path), &filters)?,
                None => Vec::new(),
            },
            filters,
            accepted_issuers,
            rate_per_ip: Quota::per_second(per_second).allow_burst(burst),
            trusted_proxies,
            client_policy,
            connections_per_address: v.number_in(
                "MYRIAD_CONNECTIONS_PER_ADDRESS",
                32,
                1..=limits::MAX_CONNECTIONS,
            )?,
            domain_cap: v.number("MYRIAD_TAG_DOMAIN_CAP", 50)?,
            probation_days: tags::probation_days(&v)?.unwrap_or(tags::DEFAULT_PROBATION_DAYS),
            review_after_reports: positive("MYRIAD_REVIEW_AFTER_REPORTS", 3)?,
            verdict_min_votes: positive("MYRIAD_VERDICT_MIN_VOTES", 3)?,
            votes_per_issuer: positive("MYRIAD_VOTES_PER_ISSUER", 1)?,
            cull_min_pages: positive("MYRIAD_CULL_MIN_PAGES", 100)?,
            cull_min_taggers: positive("MYRIAD_CULL_MIN_TAGGERS", 3)?,
            cull_slop_share: share("MYRIAD_CULL_SLOP_SHARE", 0.99)?,
            cull_useful_max: share("MYRIAD_CULL_USEFUL_MAX", 0.01)?,
            cull_wilson: v.switch("MYRIAD_CULL_WILSON", false)?,
            release_interval: v.seconds("MYRIAD_RELEASE_INTERVAL_SECS", 3_600, 1)?,
            release_ttl_secs: v.number("MYRIAD_RELEASE_TTL_SECS", 7 * 86_400)?,
            label_cap: common::releases::label_tier_max_bytes(
                v.optional("MYRIAD_LABEL_TIER_MAX_BYTES").as_deref(),
            )?,
        })
    }
}

/// Lowercase letters, digits and hyphens, not ending in `-reference`, which names the reference
/// releases.
pub fn valid_filter_name(name: &str) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.ends_with("-reference")
}

/// The issuers whose certificates count: the `high` peers and the maintainer's own node.
fn accepted_issuers(var: &dyn Fn(&str) -> Option<String>) -> Result<HashSet<String>, String> {
    // The same value as the node's engine; only `high` entries name issuers, `low` and
    // `community` entries are the engine's concern.
    let mut accepted: HashSet<String> =
        peers::parse_peers(&var("MYRIAD_PEERS").unwrap_or_default())
            .map_err(|err| format!("MYRIAD_PEERS: {err}"))?
            .into_iter()
            .filter(|peer| peer.trust == Trust::High)
            .filter_map(|peer| peer.pinned)
            .map(|key| signing::encode_key(&key))
            .collect();
    if let Some(key) = var("MYRIAD_MAINTAINER_NODE_KEY").filter(|key| !key.trim().is_empty()) {
        let key =
            signing::decode_key(key.trim()).ok_or("MYRIAD_MAINTAINER_NODE_KEY: invalid key")?;
        accepted.insert(signing::encode_key(&key));
    }
    Ok(accepted)
}

/// `name tier` entries; names are lowercase letters, digits and dashes, and do not end in
/// `-reference`, which names the reference releases.
fn parse_filters(value: &str) -> Result<Vec<(String, Tier)>, String> {
    let mut filters: Vec<(String, Tier)> = Vec::new();
    for entry in value.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let [name, tier] = entry.split_whitespace().collect::<Vec<_>>()[..] else {
            return Err(format!("expected `name tier`, got {entry:?}"));
        };
        if !valid_filter_name(name) {
            return Err(format!("{name:?}: not a filter name"));
        }
        let tier = match tier {
            "block" => Tier::Block,
            "label" => Tier::Label,
            other => {
                return Err(format!(
                    "{name}: tier must be block or label, got {other:?}"
                ));
            }
        };
        if filters.iter().any(|(known, _)| known == name) {
            return Err(format!("{name}: listed twice"));
        }
        filters.push((name.to_owned(), tier));
    }
    if filters.is_empty() {
        return Err("no filters".into());
    }
    Ok(filters)
}

/// The metadata file at `path`: an entry naming a filter `filters` lacks or naming one twice, a
/// tone outside `common::TONES`, or a title or text over its bound fails, naming the file and entry.
fn load_filters_meta(path: &Path, filters: &[(String, Tier)]) -> Result<Vec<FilterMeta>, String> {
    let at = |what: String| format!("MYRIAD_FILTERS_META {}: {what}", path.display());
    let json = std::fs::read(path).map_err(|err| at(err.to_string()))?;
    let entries: Vec<FilterMeta> =
        serde_json::from_slice(&json).map_err(|err| at(err.to_string()))?;
    let mut seen = HashSet::new();
    for entry in &entries {
        let name = &entry.name;
        let fail = |what: &str| Err(at(format!("entry {name:?}: {what}")));
        if !filters.iter().any(|(known, _)| known == name) {
            return fail("not in MYRIAD_FILTERS");
        }
        if !seen.insert(name) {
            return fail("listed twice");
        }
        if entry
            .tone
            .as_deref()
            .is_some_and(|tone| !common::TONES.contains(&tone))
        {
            return fail(&format!("tone must be one of {}", common::TONES.join(", ")));
        }
        let chars = |text: &Option<String>| text.as_deref().map_or(0, |text| text.chars().count());
        if chars(&entry.title) > common::FILTER_TITLE_CHARS {
            return fail(&format!(
                "title over {} characters",
                common::FILTER_TITLE_CHARS
            ));
        }
        if chars(&entry.description).max(chars(&entry.criteria)) > common::FILTER_TEXT_CHARS {
            return fail(&format!(
                "description or criteria over {} characters",
                common::FILTER_TEXT_CHARS
            ));
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests;
