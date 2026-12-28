//! Every route of the index in one place.

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post, put};

use crate::ingest::{delete, ingest};
use crate::own_filters::{OwnFilters, put_own_filters};
use crate::pages::{known, pages};
use crate::ranking::Ranking;
use crate::search::{Searches, search};
use crate::slop::{SlopCounts, get_slop_counts, put_slop_counts};
use crate::status::{health, stats};
use crate::store::Store;

/// Largest `POST /documents` body. The crawler cuts `text` and `snippet_text` to 3.5 MiB and
/// `title` and `description` to 256 KiB, JSON-escaped (`MAX_TEXT_JSON_BYTES`,
/// `MAX_META_JSON_BYTES` in `crawler/src/crawl.rs`), as a 2 MiB page can triple in decoding;
/// axum's default of 2 MB refused pages with more than about 1 MB of text (C1 review 5).
pub(crate) const INGEST_BODY_LIMIT: usize = 8 * 1024 * 1024;
/// `PUT /slop-counts` carries batches of up to 5,000 hosts; at 253-byte host names and the
/// largest counts that is about 1.5 MB, near axum's default of 2 MB.
const SLOP_COUNTS_BODY_LIMIT: usize = 4 * 1024 * 1024;
/// 1,000 ids of up to 2,048 bytes (the filters service's longest), escaped as JSON.
const KNOWN_BODY_LIMIT: usize = 4 * 1024 * 1024;
/// `PUT /own-filters` carries every label-tier filter's entries: a full 2 MB label Bloom filter
/// holds about 550,000 at 10⁻⁶, about 40 MB of JSON at typical id lengths.
const OWN_FILTERS_BODY_LIMIT: usize = 64 * 1024 * 1024;

/// One index and the ranking applied to its results; the private index has none, since the
/// filters and slop shares describe the public web.
#[derive(Clone)]
pub(crate) struct Side {
    pub(crate) store: Arc<Store>,
    pub(crate) ranking: Option<Arc<Ranking>>,
    /// `MYRIAD_DID_YOU_MEAN`: a search with few results carries a corrected query (D0042).
    pub(crate) did_you_mean: bool,
    /// Searches running at once on both indexes together (`MYRIAD_INDEX_MAX_SEARCHES`); a search
    /// that finds no permit gets a 503.
    pub(crate) searches: Arc<Searches>,
    /// The node's own private searches, which may use the reserved slots. On the public index
    /// the engine marks its own user's searches with `local=true`.
    pub(crate) local: bool,
}

/// Public and private routes are separate routers with separate state, so no handler reachable
/// from the public routes holds the private index (D0002).
pub(crate) fn router(
    public: Arc<Store>,
    private: Arc<Store>,
    ranking: Arc<Ranking>,
    slop: Arc<SlopCounts>,
    own: Arc<OwnFilters>,
    did_you_mean: bool,
    searches: Arc<Searches>,
) -> Router {
    let stores = [Arc::clone(&public), Arc::clone(&private)];
    let ingest = || post(ingest).layer(DefaultBodyLimit::max(INGEST_BODY_LIMIT));
    let public_routes = Router::new()
        .route("/documents", ingest())
        .route("/search", get(search))
        .route("/delete", post(delete))
        .route("/stats", get(stats))
        .route("/pages", get(pages))
        .route(
            "/pages/known",
            post(known).layer(DefaultBodyLimit::max(KNOWN_BODY_LIMIT)),
        )
        .with_state(Side {
            store: public,
            ranking: Some(ranking),
            did_you_mean,
            searches: Arc::clone(&searches),
            local: false,
        });
    let private_routes = Router::new()
        .route("/documents", ingest())
        .route("/search", get(search))
        .with_state(Side {
            store: private,
            ranking: None,
            // Words of private pages stay out of what a search response suggests.
            did_you_mean: false,
            searches,
            local: true,
        });
    let slop_routes = Router::new()
        .route(
            "/slop-counts",
            put(put_slop_counts)
                .layer(DefaultBodyLimit::max(SLOP_COUNTS_BODY_LIMIT))
                .get(get_slop_counts),
        )
        .with_state(slop);
    let own_routes = Router::new()
        .route(
            "/own-filters",
            put(put_own_filters).layer(DefaultBodyLimit::max(OWN_FILTERS_BODY_LIMIT)),
        )
        .with_state(own);
    Router::new()
        .route("/health", get(move || health(stores.clone())))
        .merge(public_routes)
        .merge(slop_routes)
        .merge(own_routes)
        .nest("/private", private_routes)
}
