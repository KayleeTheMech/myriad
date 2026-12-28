//! The index schema, its fields, and the upgrade of indexes built with an older one.

use std::path::Path;

use tantivy::Index;
use tantivy::directory::{Directory, MmapDirectory};
use tantivy::schema::{
    FAST, Field, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions,
};

use super::analysis::SLOTS;

/// Today's schema version (`schema_version`).
const SCHEMA_VERSION: u8 = 5;

pub(super) struct Fields {
    /// Canonical page id; the delete key on re-ingest and of `POST /delete`.
    pub(super) id: Field,
    /// `common::domain_id` of the page's host, absent for hosts without one; the delete key of a
    /// culled domain.
    pub(super) domain: Field,
    /// Host without port, as the crawler keys its slop shares.
    pub(super) host: Field,
    pub(super) url: Field,
    pub(super) title: Field,
    pub(super) snippet_text: Field,
    pub(super) description: Field,
    pub(super) language: Field,
    pub(super) max_snippet_chars: Field,
    /// Fast, so `GET /pages` sorts by it without loading documents.
    pub(super) crawled_at: Field,
    /// Searchable title and body, indexed by slot (`SLOTS`).
    pub(super) titles: [Field; 4],
    pub(super) bodies: [Field; 4],
    /// Anchor text of links to the page, by slot (D0042, `links::Links`).
    pub(super) anchors: [Field; 4],
    /// Distinct other hosts linking to the page, fast (D0042).
    pub(super) linking_hosts: Field,
    /// The fetch's validators, for the crawler's conditional revisit (D0028).
    pub(super) etag: Field,
    pub(super) last_modified: Field,
    /// The title's words as one term (`title_keys`), for the exact-title match.
    pub(super) title_key: Field,
    /// Unstemmed words of title and body of pages in a stemmed slot, for "did you mean" only.
    pub(super) spell: Field,
    /// The words of the page's host and path (`url_words`), by slot; written only with
    /// `MYRIAD_URL_WORDS` on.
    pub(super) urls: [Field; 4],
    /// The terms of the filters that hold the page (D0045, `store::filters`), indexed and fast.
    pub(super) filters: Field,
    /// The searchable text where it differs from `snippet_text` (`data-nosnippet` parts), stored
    /// only, so a rebuild from stored fields searches the same words.
    pub(super) body_text: Field,
    /// The anchor words indexed for the page, at most 500 bytes, stored only, for a rebuild after
    /// a restart, when `Links` has forgotten them.
    pub(super) anchor_text: Field,
}

impl Fields {
    pub(super) fn new(schema: &Schema) -> tantivy::Result<Fields> {
        let per_slot = |prefix: &str| -> tantivy::Result<[Field; 4]> {
            let [en, de, fr, neutral] =
                SLOTS.map(|(_, name, _)| schema.get_field(&format!("{prefix}_{name}")));
            Ok([en?, de?, fr?, neutral?])
        };
        Ok(Fields {
            id: schema.get_field("id")?,
            domain: schema.get_field("domain")?,
            host: schema.get_field("host")?,
            url: schema.get_field("url")?,
            title: schema.get_field("title")?,
            snippet_text: schema.get_field("snippet_text")?,
            description: schema.get_field("description")?,
            language: schema.get_field("language")?,
            max_snippet_chars: schema.get_field("max_snippet_chars")?,
            crawled_at: schema.get_field("crawled_at")?,
            titles: per_slot("title")?,
            bodies: per_slot("body")?,
            anchors: per_slot("anchor")?,
            linking_hosts: schema.get_field("linking_hosts")?,
            etag: schema.get_field("etag")?,
            last_modified: schema.get_field("last_modified")?,
            title_key: schema.get_field("title_key")?,
            spell: schema.get_field("spell")?,
            urls: per_slot("url")?,
            filters: schema.get_field("filters")?,
            body_text: schema.get_field("body_text")?,
            anchor_text: schema.get_field("anchor_text")?,
        })
    }
}

/// Today's schema.
pub(super) fn schema() -> Schema {
    schema_version(SCHEMA_VERSION)
}

/// Rewrites the schema of an index built with an older version in its `meta.json` to today's.
/// Its segments stay as they are: pages from before D0028 have no validators and no
/// fast `crawled_at`, so `GET /pages` lists them as crawled at 0, and pages from before version 2
/// no title key, so their exact title gives no boost, and pages from before version 3 no `spell`
/// words, so "did you mean" cannot suggest their words, and from before version 4 no URL words,
/// so their URLs match nothing, until they are ingested again, and from before version 5 no filter
/// terms, which the first reconcile of each filter writes (`store::filters`), and no stored body or
/// anchor text, so a rebuild of such a page searches only its `snippet_text` and anchors still
/// in memory until it is crawled again. The other
/// fields are unchanged, so search reads the old segments as before.
///
/// The on-disk version comes from the `schema-version` marker, or, for an index without one,
/// from the earliest version whose fields the on-disk schema starts with: fields were only ever
/// appended, in the same order, so the field ids in existing segments keep naming the same
/// fields however a field's options differ. A marker naming a newer version, or a schema no
/// version starts with, is refused with the way out.
pub(super) fn upgrade(directory: &MmapDirectory) -> tantivy::Result<()> {
    let index = Index::open(directory.clone())?;
    let on_disk = index.schema();
    if on_disk == schema() {
        return Ok(());
    }
    let starts_with = |target: &Schema| {
        on_disk.num_fields() <= target.num_fields()
            && on_disk
                .fields()
                .zip(target.fields())
                .all(|((_, have), (_, want))| have.name() == want.name())
    };
    let version = match marked_version(directory) {
        Some(version) if version > SCHEMA_VERSION => {
            return Err(tantivy::TantivyError::SchemaError(format!(
                "index schema version {version} is newer than this code ({SCHEMA_VERSION}); \
                 run the binary that wrote it"
            )));
        }
        Some(version) if starts_with(&schema_version(version)) => version,
        _ => (0..=SCHEMA_VERSION)
            .find(|&v| starts_with(&schema_version(v)))
            .ok_or_else(|| {
                tantivy::TantivyError::SchemaError(
                    "the index schema matches no earlier version, so it cannot be upgraded \
                     in place; delete the index directory and re-crawl (make reset \
                     WHAT=nodes or WHAT=live for the containers, /var/lib/myriad for \
                     the systemd install)"
                        .to_owned(),
                )
            })?,
    };
    let mut metas = index.load_metas()?;
    metas.schema = schema();
    let json = serde_json::to_vec_pretty(&metas)
        .map_err(|err| tantivy::TantivyError::InternalError(err.to_string()))?;
    directory.atomic_write(Path::new("meta.json"), &json)?;
    tracing::info!(from = version, to = SCHEMA_VERSION, "index schema upgraded");
    Ok(())
}

/// The file next to `meta.json` holding the schema version the index was last written for.
const VERSION_FILE: &str = "schema-version";

/// The version from the marker, `None` for an index built before markers existed.
fn marked_version(directory: &MmapDirectory) -> Option<u8> {
    let bytes = directory.atomic_read(Path::new(VERSION_FILE)).ok()?;
    std::str::from_utf8(&bytes).ok()?.trim().parse().ok()
}

/// Writes the marker with today's version; `Store::open` calls it once the index on disk is
/// today's, fresh or upgraded.
pub(super) fn write_version(directory: &MmapDirectory) -> tantivy::Result<()> {
    directory.atomic_write(
        Path::new(VERSION_FILE),
        SCHEMA_VERSION.to_string().as_bytes(),
    )?;
    Ok(())
}

/// The schema of `version`: 0 is the one of indexes built before D0028, without the
/// validator fields and a fast `crawled_at`; 1 adds them; 2 adds `title_key`, `anchor_*` and
/// `linking_hosts`; 3 adds `spell`; 4 adds `url_*`; 5 adds `filters`, `body_text` and
/// `anchor_text`. New fields go last, so the ids of the older ones stay as they are in existing
/// segments, and have no field norms, which older segments lack and a merge would ask for.
fn schema_version(version: u8) -> Schema {
    let validators = version >= 1;
    let mut builder = Schema::builder();
    // Fast, so the score tweak reads them per page without loading the stored document.
    builder.add_text_field("id", STRING | STORED | FAST);
    builder.add_text_field("domain", STRING | FAST);
    builder.add_text_field("host", STRING | FAST);
    builder.add_text_field("url", STORED);
    builder.add_text_field("title", STORED);
    builder.add_text_field("snippet_text", STORED);
    builder.add_text_field("description", STORED);
    builder.add_text_field("language", STORED);
    builder.add_u64_field("max_snippet_chars", STORED);
    if validators {
        builder.add_u64_field("crawled_at", STORED | FAST);
    } else {
        builder.add_u64_field("crawled_at", STORED);
    }
    for (_, name, _) in SLOTS {
        let options = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(name)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        );
        builder.add_text_field(&format!("title_{name}"), options.clone());
        builder.add_text_field(&format!("body_{name}"), options);
    }
    if validators {
        builder.add_text_field("etag", STORED);
        builder.add_text_field("last_modified", STORED);
    }
    if version >= 2 {
        // The whole title as one term (`title_keys`), for the exact-title match. No field norms:
        // segments from before version 2 have none for it, and merging them would fail.
        let key = TextFieldIndexing::default()
            .set_tokenizer("raw")
            .set_index_option(IndexRecordOption::Basic)
            .set_fieldnorms(false);
        builder.add_text_field(
            "title_key",
            TextOptions::default().set_indexing_options(key),
        );
        // Anchor text per slot (D0042), positions for phrases, no field norms for the same reason.
        for (_, name, _) in SLOTS {
            let anchor = TextFieldIndexing::default()
                .set_tokenizer(name)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                .set_fieldnorms(false);
            builder.add_text_field(
                &format!("anchor_{name}"),
                TextOptions::default().set_indexing_options(anchor),
            );
        }
        builder.add_u64_field("linking_hosts", FAST);
    }
    if version >= 3 {
        // Words only: no frequencies, positions or field norms, so it costs the least.
        let spell = TextFieldIndexing::default()
            .set_tokenizer("neutral")
            .set_index_option(IndexRecordOption::Basic)
            .set_fieldnorms(false);
        builder.add_text_field("spell", TextOptions::default().set_indexing_options(spell));
    }
    if version >= 4 {
        // URL words per slot, positions for phrases, no field norms for the same reason as the
        // anchor fields.
        for (_, name, _) in SLOTS {
            let url = TextFieldIndexing::default()
                .set_tokenizer(name)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions)
                .set_fieldnorms(false);
            builder.add_text_field(
                &format!("url_{name}"),
                TextOptions::default().set_indexing_options(url),
            );
        }
    }
    if version >= 5 {
        // One raw term per filter holding the page: indexed for the query's clause, fast for the
        // score's factor; no field norms, for the same reason as `title_key`.
        let filters = TextFieldIndexing::default()
            .set_tokenizer("raw")
            .set_index_option(IndexRecordOption::Basic)
            .set_fieldnorms(false);
        builder.add_text_field(
            "filters",
            TextOptions::default()
                .set_indexing_options(filters)
                .set_fast("raw"),
        );
        builder.add_text_field("body_text", STORED);
        builder.add_text_field("anchor_text", STORED);
    }
    builder.build()
}

#[cfg(test)]
mod tests;
