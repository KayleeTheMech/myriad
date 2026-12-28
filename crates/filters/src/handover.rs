//! Block-filter handover (D0061): the filter's holder exports its record signed with its filters
//! key, the new holder imports it and continues the filter's releases with higher versions. ADR
//! 0013 keeps no per-vote records, so the record is what the store keeps after collapse: the
//! signed verdicts, the reference set, the cull decisions and the last release version. Pending
//! tallies, reports and tagger trust are by `tagger_ref`, which the old holder's filter secret
//! makes meaningless elsewhere, so they stay behind.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::{Tier, signing};

use crate::maintainer::{FAILED, NO_SUCH_FILTER};
use crate::state::Filters;
use crate::store::{self, Culls, Verdict};

/// How far ahead of this host's clock a record's last version may be: a day of clock skew.
const VERSION_AHEAD_SECS: u64 = 86_400;

/// A block filter's record as its holder signed it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilterRecord {
    pub filter: String,
    /// The exporting holder's filters key, which signed the record.
    pub holder_key: String,
    /// Day of the export.
    pub day: u32,
    pub record: Record,
    /// By `holder_key` over [`FilterRecord::signed_bytes`].
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Signed verdicts by id, with their counts, days and issuers.
    pub verdicts: BTreeMap<String, Verdict>,
    #[serde(default)]
    pub reference: Option<BTreeSet<String>>,
    #[serde(default)]
    pub culls: Culls,
    /// Version of the last release the holder built; absent before the first.
    #[serde(default)]
    pub version: Option<u64>,
}

impl FilterRecord {
    /// Everything but the signature, behind the `filter-record` kind line.
    pub fn signed_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Signed<'a> {
            filter: &'a str,
            holder_key: &'a str,
            day: u32,
            record: &'a Record,
        }
        common::signed_bytes(
            "filter-record",
            &Signed {
                filter: &self.filter,
                holder_key: &self.holder_key,
                day: self.day,
                record: &self.record,
            },
        )
    }
}

/// `GET /filters/{filter}/record` on the maintainer port: the block filter's record, signed with
/// this host's filters key. 404 for an unknown filter, 400 for a label filter (labels are hosted
/// by any node, D0056, and not handed over).
pub async fn export(State(filters): State<Arc<Filters>>, Path(name): Path<String>) -> Response {
    let version = filters
        .published
        .read()
        .unwrap()
        .get(&name)
        .map(|release| release.version);
    let record = {
        let state = filters.state.lock().unwrap();
        let Some(filter) = state.iter().find(|filter| filter.name == name) else {
            return NO_SUCH_FILTER.into_response();
        };
        if filter.tier != Tier::Block {
            return (
                StatusCode::BAD_REQUEST,
                "only block filters are handed over",
            )
                .into_response();
        }
        Record {
            verdicts: filter.verdicts.clone(),
            reference: filter.reference.clone(),
            culls: filter.culls.clone(),
            version,
        }
    };
    let mut exported = FilterRecord {
        filter: name,
        holder_key: filters.public_key.clone(),
        day: filters.today(),
        record,
        signature: String::new(),
    };
    exported.signature = signing::sign(&filters.key, &exported.signed_bytes());
    Json(exported).into_response()
}

/// What an import took.
#[derive(Serialize)]
pub struct Imported {
    /// Verdicts taken for ids this host had none for.
    pub verdicts_taken: usize,
    /// Verdicts of the record for ids this host already had one for, which stayed as they were.
    pub verdicts_kept: usize,
}

/// The refusals that need no look at the register: a record of another filter, not signed by
/// the holder key it names, this host's own, from a holder the root marked compromised, or with
/// a version in the future.
fn check_record(
    filters: &Filters,
    name: &str,
    record: &FilterRecord,
) -> Result<(), (StatusCode, &'static str)> {
    let bad = |reason| Err((StatusCode::BAD_REQUEST, reason));
    if record.filter != name {
        return bad("the record is of another filter");
    }
    if !signing::verify(
        &record.holder_key,
        &record.signed_bytes(),
        &record.signature,
    ) {
        return bad("not signed by the holder key it names");
    }
    if record.holder_key == filters.public_key {
        return bad("the record is this host's own");
    }
    // A holder the root's move marked compromised may have signed anything (decision 12).
    let compromised = {
        let revoked = filters.revoked.read().unwrap();
        revoked
            .delegation(name)
            .is_some_and(|delegation| delegation.is_compromised(&record.holder_key))
    };
    if compromised {
        return Err((
            StatusCode::FORBIDDEN,
            "the root marked this record's holder compromised",
        ));
    }
    // Versions are the unix seconds of a build; one far ahead would pin every later release.
    if record
        .record
        .version
        .is_some_and(|version| version > filters.now().saturating_add(VERSION_AHEAD_SECS))
    {
        return bad("the record's version is in the future");
    }
    Ok(())
}

/// `POST /filters/{filter}/record` on the maintainer port: takes a record exported by the
/// filter's previous holder. It must be signed by the `holder_key` it names (400), for this block
/// filter of the register (404 unknown, 400 a label filter), from another host (400). Merged:
/// verdicts for ids without one here, the reference set if this host has none, the cull decisions
/// joined; this host's releases of the filter are numbered above the record's last version from
/// now on.
pub async fn import(
    State(filters): State<Arc<Filters>>,
    Path(name): Path<String>,
    Json(record): Json<FilterRecord>,
) -> Response {
    if let Err(refusal) = check_record(&filters, &name, &record) {
        return refusal.into_response();
    }
    let imported = {
        let mut state = filters.state.lock().unwrap();
        let Some(filter) = state.iter_mut().find(|filter| filter.name == name) else {
            let reason = "no such filter; add it to MYRIAD_FILTERS first";
            return (StatusCode::NOT_FOUND, reason).into_response();
        };
        if filter.tier != Tier::Block {
            let reason = "only block filters are handed over";
            return (StatusCode::BAD_REQUEST, reason).into_response();
        }
        let taken = record.record;
        let mut imported = Imported {
            verdicts_taken: 0,
            verdicts_kept: 0,
        };
        for (id, verdict) in taken.verdicts {
            match filter.verdicts.entry(id) {
                Entry::Occupied(_) => imported.verdicts_kept += 1,
                Entry::Vacant(slot) => {
                    slot.insert(verdict);
                    imported.verdicts_taken += 1;
                }
            }
        }
        if filter.reference.is_none() {
            filter.reference = taken.reference;
        }
        filter.culls.accepted.extend(taken.culls.accepted);
        filter.culls.dismissed.extend(taken.culls.dismissed);
        filter.culls.confirmed.extend(taken.culls.confirmed);
        let floor = taken.version.unwrap_or(0);
        filter.listing.version_floor = filter.listing.version_floor.max(floor);
        filter.dirty = true;
        if let Err(err) = store::save_register(&filters.config.data_dir, &state) {
            tracing::error!("filter register write failed: {err}");
            return FAILED.into_response();
        }
        imported
    };
    if let Err(err) = filters.persist() {
        tracing::error!("vote store write failed: {err}");
        return FAILED.into_response();
    }
    tracing::info!(
        taken = imported.verdicts_taken,
        kept = imported.verdicts_kept,
        "block filter {name} record imported"
    );
    Json(imported).into_response()
}

#[cfg(test)]
mod tests;
