//! The `GET /stats` answers of the engine and the index.

use serde::{Deserialize, Serialize};

/// The engine's `GET /stats`, read by the stats strip and the maintainer dashboard (D0085). A
/// figure the engine cannot know is left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStats {
    /// Committed pages of the node's public index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high_trust_peers: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_trust_peers: Option<u64>,
    /// Subscribed filters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub community_nodes: Option<u64>,
    /// Taggers past probation whose votes the community's filters count; an estimate, since each
    /// issuer only knows its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligible_voters: Option<u64>,
    /// Free bytes of the index's data directory, relayed from its `/stats` for the maintainer
    /// dashboard's disk warning; no page shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_free_bytes: Option<u64>,
}

/// The index's `GET /stats`, on the node network.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexStats {
    /// Committed pages of the public index; the private index is not counted.
    pub pages: u64,
    /// Free bytes of the file system holding the index's data directory; absent when unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// The filters whose membership the public index stores as terms (D0045); absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<FilterTerms>,
}

/// One filter stored as terms in the index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterTerms {
    /// The key the filter is signed with, unpadded base64url.
    pub holder_key: String,
    /// The filter's name as its host names it.
    pub filter: String,
    /// The release the membership comes from.
    pub version: u64,
    /// `ids`: the node's own filters service sent its entries; `filter`: each page is tested
    /// against the release's Bloom.
    pub source: String,
    /// Every page carries the term the membership gives it, so searches use the terms.
    pub applied: bool,
    /// Committed pages carrying the term.
    pub pages: u64,
    /// `domain:` entries, applied at query time and never written into pages.
    pub domains: u64,
}
