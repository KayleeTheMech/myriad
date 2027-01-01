//! The vote store (D0007, D0054): state in memory, JSON files per filter written
//! atomically in batches.
//!
//! `$MYRIAD_DATA_DIR/filters.json`: the register of the hosted filters, their use, metadata and
//! whether they are retired (D0058).
//!
//! Per filter, in `$MYRIAD_DATA_DIR/filters/<filter>/`:
//! - `secret`: the filter secret, 32 random bytes in the key file format;
//! - `votes.json`: vote records `{vote, id, direction, day}`;
//! - `authors.json`: authorship records `{vote, tagger_ref, issuer, root}` (`root` only for a
//!   vote through a root-certified node), joined to votes by `vote`;
//! - `verdicts.json`: signed verdicts with counts, signing days and issuers;
//! - `reports.json`: report counts by id;
//! - `taggers.json`: high-trust and banned `tagger_ref`s;
//! - `culls.json`: culls the maintainer accepted or dismissed and those a sample fetch confirmed
//!   (`slop` only);
//! - `reference.json`: the reference set, once the maintainer has set one;
//! - `release/` and `release-reference/`: the last signed releases.
//!
//! No raw key, signature, IP address or time finer than a day is stored.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use common::store::read_json;
use common::{TagDirection, Tier};

/// `HMAC-SHA256(filter secret, tagger public key)`.
pub type TaggerRef = [u8; 32];

/// Most ids one filter holds reports on. Reports need no certificate, and `reports.json` is
/// rewritten whole with every batch (D0016).
pub const MAX_REPORTED_IDS: usize = 100_000;
/// Most bytes of reported ids one filter holds; ids are up to 2,048 bytes, so the id count alone
/// would allow about 200 MB. With [`MAX_REPORTED_IDS`], about 14 MB of memory per filter at most
/// (D0016).
pub const MAX_REPORT_BYTES: usize = 8 * 1024 * 1024;

/// A counted vote not yet collapsed into a verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub direction: TagDirection,
    pub day: u32,
    /// The certificate's issuer key; kept until the verdict, which lists its issuers.
    pub issuer: String,
    /// The root key the vote's chain reached when the issuer was not accepted itself (D0073);
    /// `reclassify` keeps the vote counted while that root is configured.
    pub root: Option<String>,
}

/// What stays of a signed verdict (retention "none").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub direction: TagDirection,
    pub belongs: u32,
    pub does_not_belong: u32,
    /// Distinct taggers of the largest tally merged into this verdict, whose counts these are.
    /// Not a sum: a replayed or re-voted tally cannot be told apart after collapse.
    pub taggers: u32,
    /// Days on which tallies were signed into this verdict.
    pub days: BTreeSet<u32>,
    /// Keys of the nodes whose certificates carried counted votes.
    pub issuers: BTreeSet<String>,
    /// A high-trust tagger voted in the verdict's direction; needed for the veto.
    pub high_trust: bool,
}

#[derive(Debug, Clone)]
pub struct FilterState {
    pub name: String,
    pub tier: Tier,
    pub reference: Option<BTreeSet<String>>,
    /// Counted votes by id, then by tagger.
    pub pending: HashMap<String, HashMap<TaggerRef, Pending>>,
    pub verdicts: BTreeMap<String, Verdict>,
    /// Changed through [`FilterState::report`] and [`FilterState::clear_report`], which keep
    /// `report_bytes`.
    pub reports: BTreeMap<String, u32>,
    /// Bytes of the ids in `reports`.
    pub report_bytes: usize,
    pub high: BTreeSet<TaggerRef>,
    pub banned: BTreeSet<TaggerRef>,
    /// Vetoed `domain:` culls the maintainer accepted (culled despite the veto) or dismissed
    /// (out of the review queue); each lasts while the domain meets the cull rule.
    pub culls: Culls,
    /// Page ids the node's crawler classifier added without a vote; a verdict against one wins.
    pub classified: BTreeSet<String>,
    /// Counted votes per tagger, domain and tag day, for days from yesterday on; memory only,
    /// so no file links a tagger to domains.
    pub caps: HashMap<(TaggerRef, String, u32), u32>,
    /// The day `caps` was last pruned.
    pub cap_day: u32,
    pub dirty: bool,
    /// The filter's entry in the register; `name` and `tier` are its own.
    pub listing: Listing,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Culls {
    pub accepted: BTreeSet<String>,
    pub dismissed: BTreeSet<String>,
    /// Domains whose sample fetch held their pages (D0055); kept while the domain meets
    /// the cull rule, so a culled domain is not fetched again, whose pages the crawler now skips.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub confirmed: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct VoteRecord {
    vote: u64,
    id: String,
    direction: TagDirection,
    day: u32,
}

#[derive(Serialize, Deserialize)]
struct AuthorRecord {
    vote: u64,
    tagger_ref: String,
    issuer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Taggers {
    high: Vec<String>,
    banned: Vec<String>,
}

pub fn filter_dir(data_dir: &Path, filter: &str) -> PathBuf {
    data_dir.join("filters").join(filter)
}

pub fn encode_ref(tagger_ref: &TaggerRef) -> String {
    URL_SAFE_NO_PAD.encode(tagger_ref)
}

fn decode_ref(text: &str, file: &Path) -> Result<TaggerRef, String> {
    URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| format!("{}: bad tagger_ref", file.display()))
}

/// One filter of `$MYRIAD_DATA_DIR/filters.json`, the store's register of the filters it hosts (D0058):
/// seeded from `MYRIAD_FILTERS` and `MYRIAD_FILTERS_META` on the first start, then the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub name: String,
    pub tier: Tier,
    /// No new releases; the last one is served until it expires, entries and votes stay.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    /// The last release version of a record taken over from the filter's previous holder
    /// (`handover`): this host's releases of the filter are numbered above it, so subscribers of
    /// the old holder's releases accept them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub version_floor: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// The register in `data_dir`; `None` before the first start wrote it.
pub fn load_register(data_dir: &Path) -> Result<Option<Vec<Listing>>, String> {
    read_json(&data_dir.join("filters.json"))
}

/// Writes the register of `filters`, in their order.
pub fn save_register(data_dir: &Path, filters: &[FilterState]) -> Result<(), String> {
    let register: Vec<&Listing> = filters.iter().map(|filter| &filter.listing).collect();
    common::store::write(&data_dir.join("filters.json"), &json(&register))
}

impl FilterState {
    /// Loads the filter's files from `dir`; missing files are empty state.
    pub fn load(dir: &Path, listing: Listing) -> Result<FilterState, String> {
        let (name, tier) = (listing.name.as_str(), listing.tier);
        let votes: Vec<VoteRecord> = read_json(&dir.join("votes.json"))?.unwrap_or_default();
        let authors_file = dir.join("authors.json");
        let authors: Vec<AuthorRecord> = read_json(&authors_file)?.unwrap_or_default();
        let mut by_vote: HashMap<u64, AuthorRecord> = authors
            .into_iter()
            .map(|author| (author.vote, author))
            .collect();
        let mut pending: HashMap<String, HashMap<TaggerRef, Pending>> = HashMap::new();
        for vote in votes {
            // A vote without its authorship record cannot be judged or deduplicated.
            let Some(author) = by_vote.remove(&vote.vote) else {
                continue;
            };
            pending.entry(vote.id).or_default().insert(
                decode_ref(&author.tagger_ref, &authors_file)?,
                Pending {
                    direction: vote.direction,
                    day: vote.day,
                    issuer: author.issuer,
                    root: author.root,
                },
            );
        }
        let taggers_file = dir.join("taggers.json");
        let taggers: Taggers = read_json(&taggers_file)?.unwrap_or_default();
        let refs = |refs: &[String]| {
            refs.iter()
                .map(|text| decode_ref(text, &taggers_file))
                .collect::<Result<BTreeSet<_>, _>>()
        };
        let reports: BTreeMap<String, u32> =
            read_json(&dir.join("reports.json"))?.unwrap_or_default();
        Ok(FilterState {
            name: name.to_owned(),
            tier,
            reference: read_json(&dir.join("reference.json"))?,
            pending,
            verdicts: read_json(&dir.join("verdicts.json"))?.unwrap_or_default(),
            report_bytes: reports.keys().map(String::len).sum(),
            reports,
            high: refs(&taggers.high)?,
            banned: refs(&taggers.banned)?,
            culls: read_json(&dir.join("culls.json"))?.unwrap_or_default(),
            classified: read_json(&dir.join("classified.json"))?.unwrap_or_default(),
            caps: HashMap::new(),
            cap_day: 0,
            dirty: false,
            listing,
        })
    }

    /// The filter's files as they should be on disk, in write order. Vote numbers only join the
    /// two record files and are assigned afresh each time. Verdicts come before the vote and
    /// authorship records, so a crash between files can leave a collapsed tally's records
    /// behind (signed again and merged without inflating), never lose the tally.
    pub fn files(&self, dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut ids: Vec<&String> = self.pending.keys().collect();
        ids.sort();
        let mut votes = Vec::new();
        let mut authors = Vec::new();
        for id in ids {
            let mut tally: Vec<_> = self.pending[id].iter().collect();
            tally.sort_by_key(|(tagger_ref, _)| **tagger_ref);
            for (tagger_ref, vote) in tally {
                let number = votes.len() as u64;
                votes.push(VoteRecord {
                    vote: number,
                    id: id.clone(),
                    direction: vote.direction,
                    day: vote.day,
                });
                authors.push(AuthorRecord {
                    vote: number,
                    tagger_ref: encode_ref(tagger_ref),
                    issuer: vote.issuer.clone(),
                    root: vote.root.clone(),
                });
            }
        }
        let taggers = Taggers {
            high: self.high.iter().map(encode_ref).collect(),
            banned: self.banned.iter().map(encode_ref).collect(),
        };
        let mut files = vec![
            (dir.join("verdicts.json"), json(&self.verdicts)),
            (dir.join("votes.json"), json(&votes)),
            (dir.join("authors.json"), json(&authors)),
            (dir.join("reports.json"), json(&self.reports)),
            (dir.join("taggers.json"), json(&taggers)),
            (dir.join("culls.json"), json(&self.culls)),
        ];
        if let Some(reference) = &self.reference {
            files.push((dir.join("reference.json"), json(reference)));
        }
        if !self.classified.is_empty() {
            files.push((dir.join("classified.json"), json(&self.classified)));
        }
        files
    }

    /// Whether the filter holds `id` through its reference set or a verdict.
    pub fn holds(&self, id: &str) -> bool {
        self.reference
            .as_ref()
            .is_some_and(|reference| reference.contains(id))
            || self
                .verdicts
                .get(id)
                .is_some_and(|verdict| verdict.direction == TagDirection::Belongs)
    }

    /// Counts a report on `id`; `false` (dropped) when `id` is new and the filter already holds
    /// reports on [`MAX_REPORTED_IDS`] ids or [`MAX_REPORT_BYTES`], so anonymous tags on made-up
    /// ids cannot grow the store forever.
    pub fn report(&mut self, id: &str) -> bool {
        if let Some(count) = self.reports.get_mut(id) {
            *count += 1;
        } else if self.reports.len() < MAX_REPORTED_IDS
            && self.report_bytes + id.len() <= MAX_REPORT_BYTES
        {
            self.reports.insert(id.to_owned(), 1);
            self.report_bytes += id.len();
        } else {
            return false;
        }
        self.dirty = true;
        true
    }

    /// Drops the reports on `id`.
    pub fn clear_report(&mut self, id: &str) {
        if self.reports.remove(id).is_some() {
            self.report_bytes -= id.len();
            self.dirty = true;
        }
    }

    /// Drops every pending vote of `tagger_ref`.
    pub fn drop_votes_of(&mut self, tagger_ref: &TaggerRef) {
        self.pending.retain(|_, tally| {
            tally.remove(tagger_ref);
            !tally.is_empty()
        });
        self.dirty = true;
    }
}

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("store records have only string map keys")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_are_written_before_vote_and_authorship_records() {
        let dir = tempfile::tempdir().unwrap();
        let listing = Listing {
            name: "slop".into(),
            tier: Tier::Block,
            retired: false,
            title: None,
            description: None,
            criteria: None,
            tone: None,
            version_floor: 0,
        };
        let filter = FilterState::load(dir.path(), listing).unwrap();
        let names: Vec<String> = filter
            .files(dir.path())
            .iter()
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let at = |name: &str| names.iter().position(|n| n == name).unwrap();
        assert!(at("verdicts.json") < at("votes.json"), "{names:?}");
        assert!(at("verdicts.json") < at("authors.json"), "{names:?}");
    }
}
