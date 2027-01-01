//! Wire types and service bootstrap shared by all MyriadNode services.

pub mod bloom;
pub mod client;
pub mod community;
pub mod config;
pub mod crawl;
pub mod disk;
pub mod federation;
pub mod filters;
pub mod health;
mod ids;
pub mod index;
pub mod limits;
pub mod local_host;
pub mod outage;
mod panics;
pub mod peers;
pub mod qr;
pub mod query_guard;
pub mod releases;
pub mod search;
pub mod service;
pub mod shares;
pub mod signing;
pub mod snippet;
pub mod stats;
pub mod store;
pub mod subscription;
pub mod tags;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod wire;

pub use community::{
    Certificate, CertificateRequest, CertificateRole, Delegation, Permissions, Revocation,
    RevocationList, RevocationReason, RevokedAnswer, Root, Successor, parse_root,
};
pub use crawl::{
    CrawlStatus, CrawlerActivity, DomainCounts, DomainOrigin, DroppedLinks, FetchErrors,
    HostCounts, RECENT_PAGES, RecentPage, Refusals, STATUS_DOMAINS, ScanStatus, ScopeStatus,
};
pub use federation::{
    Evidence, EvidenceRequest, FederationAnswer, FederationRequest, FederationResult, FilterId,
    FiltersReport, KnownAnswer, KnownRequest, MAX_REQUEST_FILTERS, MemberRequest,
    RevocationsAnswer, SearchFilters, SkipReason, SkippedFilter, Stamp, VerifyOutcome,
    VerifyRequest,
};
pub use filters::{FILTER_TEXT_CHARS, FILTER_TITLE_CHARS, FilterIndex, FilterInfo, Role, TONES};
pub use health::Health;
pub use ids::{
    IdError, MAX_ID_BYTES, canonical_page_id, domain_id, domain_id_of_url, domain_of,
    is_unlabelable, page_id,
};
pub use index::{
    DeleteRequest, IngestDocument, Language, MAX_ANCHOR_CHARS, MAX_OUT_LINKS, OutLink, PageRecord,
    SlopCount,
};
pub use panics::catch_expected;
pub use peers::{FiltersSummary, NodeInfo, PeerOutcome, PeerReport, PeerState, Trust};
pub use releases::{
    FILTER_EVENTS, FilterEvent, FilterEventKind, FilterLevel, FilterSet, LocalOverride, OwnFilter,
    OwnFilters, ReleaseManifest, SignedManifest, SubscribedRelease, Tier,
};
pub use search::{SearchDefaults, SearchResponse, SearchResult};
pub use service::{init_tracing, serve, serve_behind_proxy, serve_with_address_cap};
pub use snippet::cut;
pub use stats::{FilterTerms, IndexStats, NodeStats};
pub use tags::{Conflict, Tag, TagConflict, TagDirection};
pub use wire::{signed_bytes, today, unix_now};
