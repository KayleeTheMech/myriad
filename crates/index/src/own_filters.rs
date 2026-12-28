//! The exact entries of the node's own filters (D0045): its filters service sends them after
//! each release (`PUT /own-filters`), and the index keeps them in `own-filters.json` beside the
//! indexes, so a restarted index decides those filters' membership exactly before the next
//! release.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use common::signing;
use common::store::read_json;

use crate::blocking::ended;

/// One own filter's entries: page ids without `page:`, domain ids without `domain:`.
pub struct Entries {
    pub version: u64,
    pub pages: Arc<HashSet<String>>,
    pub domains: Arc<HashSet<String>>,
}

/// Each filter's entries by filters service key and filter name.
type ByFilter = HashMap<(String, String), Arc<Entries>>;

pub struct OwnFilters {
    /// `own-filters.json` in the data directory.
    path: PathBuf,
    held: RwLock<Arc<ByFilter>>,
}

impl OwnFilters {
    /// The entries saved in `data_dir`; none when the file is missing. An unreadable or invalid
    /// file is an error naming it.
    pub fn load(data_dir: &Path) -> Result<OwnFilters, String> {
        let path = data_dir.join("own-filters.json");
        let held = read_json::<common::OwnFilters>(&path)?
            .map_or_else(HashMap::new, |filters| by_filter(&filters));
        Ok(OwnFilters {
            path,
            held: RwLock::new(Arc::new(held)),
        })
    }

    /// No entries, and no file to keep any in.
    #[cfg(test)]
    pub fn none() -> Arc<OwnFilters> {
        Arc::new(OwnFilters {
            path: PathBuf::new(),
            held: RwLock::default(),
        })
    }

    /// Replaces every held entry with `filters`, stored first.
    pub fn update(&self, filters: &common::OwnFilters) -> Result<(), String> {
        let json = serde_json::to_vec(filters).expect("strings and numbers");
        common::store::write(&self.path, &json)?;
        *self.held.write().unwrap() = Arc::new(by_filter(filters));
        Ok(())
    }

    /// The entries of filter `filter` of the filters service with key `key`, if it sent them.
    pub fn get(&self, key: &str, filter: &str) -> Option<Arc<Entries>> {
        let held = Arc::clone(&self.held.read().unwrap());
        held.get(&(key.to_owned(), filter.to_owned())).cloned()
    }
}

impl Entries {
    /// The entries of release `version` from its `page:` and `domain:` ids; others are ignored.
    pub fn new<S: AsRef<str>>(version: u64, ids: &[S]) -> Entries {
        let (mut pages, mut domains) = (HashSet::new(), HashSet::new());
        for id in ids {
            let id = id.as_ref();
            if let Some(page) = id.strip_prefix("page:") {
                pages.insert(page.to_owned());
            } else if let Some(domain) = id.strip_prefix("domain:") {
                domains.insert(domain.to_owned());
            }
        }
        Entries {
            version,
            pages: Arc::new(pages),
            domains: Arc::new(domains),
        }
    }
}

fn by_filter(filters: &common::OwnFilters) -> ByFilter {
    filters
        .filters
        .iter()
        .map(|filter| {
            let entries = Entries::new(filter.version, &filter.ids);
            (
                (filters.key.clone(), filter.filter.clone()),
                Arc::new(entries),
            )
        })
        .collect()
}

/// `PUT /own-filters`: the node's own filters service's entries after a release; 204 once saved,
/// 400 for a key that does not decode. The filters take effect at the next poll of the engine.
pub(crate) async fn put_own_filters(
    State(own): State<Arc<OwnFilters>>,
    Json(filters): Json<common::OwnFilters>,
) -> StatusCode {
    if signing::decode_key(&filters.key).is_none() {
        return StatusCode::BAD_REQUEST;
    }
    match tokio::task::spawn_blocking(move || own.update(&filters)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        Ok(Err(err)) => {
            tracing::error!("own-filters.json not written: {err}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        Err(err) => {
            tracing::error!("own-filters task {}", ended(&err));
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
