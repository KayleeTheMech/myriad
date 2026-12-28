//! How a filter describes itself: the host's signed index of its filters and what a node does with one.

use serde::{Deserialize, Serialize};

use crate::config::Vars;
use crate::releases::Tier;
use crate::wire::signed_bytes;

/// Factors a search that favors or disfavors a filter multiplies a page's score by (D0040).
const DEFAULT_FAVOR_MULTIPLIER: f64 = 1.5;
const DEFAULT_DISFAVOR_MULTIPLIER: f64 = 0.3;

/// `MYRIAD_FAVOR_MULTIPLIER` (1.5) and `MYRIAD_DISFAVOR_MULTIPLIER` (0.3), as the index applies
/// them and the engine applies them to peers' results.
pub fn multipliers(v: &Vars) -> Result<(f64, f64), String> {
    let positive = |name, default| v.float(name, default, "a positive number", |n| n > 0.0);
    Ok((
        positive("MYRIAD_FAVOR_MULTIPLIER", DEFAULT_FAVOR_MULTIPLIER)?,
        positive("MYRIAD_DISFAVOR_MULTIPLIER", DEFAULT_DISFAVOR_MULTIPLIER)?,
    ))
}

/// What a label filter does to the rank of the results it holds in one search; neither when
/// absent (README, D0040). Every label filter labels its results whatever its role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Favor,
    Disfavor,
}

/// A filter as its host describes it: in the host's signed [`FilterIndex`] (D0056, D0059, D0085
/// `tone`, D0057) and in [`NodeInfo`](crate::NodeInfo). What is absent, a reader shows by the name
/// alone, in grey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterInfo {
    pub name: String,
    /// `block` or `label`.
    #[serde(rename = "use")]
    pub tier: Tier,
    /// One of [`TONES`]; anything else reads as grey.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What belongs on the filter and what does not (D0059).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
}

/// Longest filter name a user's filter URL and a federation search may carry.
pub const MAX_FILTER_NAME_CHARS: usize = 64;

/// Whether `name` is a filter name a user's filter URL and a federation search may carry: 1 to
/// [`MAX_FILTER_NAME_CHARS`] lowercase letters, digits and hyphens. No comma and no dot, so it is
/// safe in the index's `favor=` parameter and apart from the engine's names of filters cached for
/// peers.
pub fn is_filter_name(name: &str) -> bool {
    (1..=MAX_FILTER_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The fixed colours a filter may carry (D0057); a host's choice never reaches a `style`.
pub const TONES: [&str; 6] = ["red", "green", "yellow", "blue", "purple", "grey"];

/// Bounds of a filter's metadata, in characters: a host cannot make a reader render a novel.
pub const FILTER_TITLE_CHARS: usize = 80;
pub const FILTER_TEXT_CHARS: usize = 2_000;

/// A filters service's `GET /filters` on its public port: the filters it hosts with their metadata,
/// signed by the host's key, which with the name identifies a filter (D0056).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterIndex {
    /// The host's signing key, the key its releases are signed with.
    pub host_key: String,
    /// Day the index was signed.
    pub day: u32,
    pub filters: Vec<FilterInfo>,
    /// By the host key over [`FilterIndex::signed_bytes`].
    pub signature: String,
}

impl FilterIndex {
    /// Everything but the signature.
    pub fn signed_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Signed<'a> {
            host_key: &'a str,
            day: u32,
            filters: &'a [FilterInfo],
        }
        signed_bytes(
            "filter-index",
            &Signed {
                host_key: &self.host_key,
                day: self.day,
                filters: &self.filters,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_names_are_short_lowercase_words_with_hyphens() {
        for name in [
            "slop",
            "trans-friendly",
            "a1",
            &"x".repeat(MAX_FILTER_NAME_CHARS),
        ] {
            assert!(is_filter_name(name), "{name}");
        }
        let long = "x".repeat(MAX_FILTER_NAME_CHARS + 1);
        for name in ["", "Slop", "a,b", "peer.k.slop", "a b", "a/b", "ä", &long] {
            assert!(!is_filter_name(name), "{name}");
        }
    }
}
