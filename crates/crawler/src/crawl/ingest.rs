//! Posting a page to the index route of its scope, within the index's ingest limit.

use url::Url;

use common::{IngestDocument, OutLink};

use super::Crawler;
use super::counts::unix_now;
use super::fetch::Validators;
use crate::extract;
use crate::net::Scope;

/// Caps of an ingested page's `text` and `snippet_text`, and of its `title`, `description` and
/// `links` (URLs and anchor texts together), in JSON-escaped bytes. Decoding a legacy
/// single-byte encoding can triple a page in UTF-8, and the text travels twice; with these caps
/// a body stays below the index's 8 MiB ingest limit (`INGEST_BODY_LIMIT` in
/// `index/src/main.rs`).
pub(super) const MAX_TEXT_JSON_BYTES: usize = 3 * 1024 * 1024 + 512 * 1024;
pub(super) const MAX_META_JSON_BYTES: usize = 256 * 1024;

impl Crawler {
    /// Posts the page to the index route of its scope. A public page is checked against the block
    /// releases before and after: a release taken while the request ran sends it to `/delete`.
    /// Returns whether the page is ingested. `peer`: a peer's result enriched by `verify`, whose
    /// URL comes from a user's query, so a held one is neither counted nor recorded as an event.
    pub(super) async fn ingest(
        &self,
        url: &Url,
        page: extract::Page,
        scope: Scope,
        peer: bool,
        validators: Validators,
    ) -> bool {
        let public = scope == Scope::Public;
        let held = |url: &Url| {
            if peer {
                self.blocked(url).is_some()
            } else {
                self.refuse(url)
            }
        };
        if public && held(url) {
            tracing::debug!(%url, "not ingested: refused by a block filter");
            return false;
        }
        let route = match scope {
            Scope::Public => "documents",
            Scope::Private => "private/documents",
        };
        let document = IngestDocument {
            url: url.to_string(),
            title: json_capped(page.title, MAX_META_JSON_BYTES),
            text: json_capped(page.text, MAX_TEXT_JSON_BYTES),
            snippet_text: json_capped(page.snippet_text, MAX_TEXT_JSON_BYTES),
            description: page
                .description
                .map(|description| json_capped(description, MAX_META_JSON_BYTES)),
            language: page.language,
            max_snippet_chars: page.directives.max_snippet_chars,
            crawled_at: unix_now(),
            etag: validators.etag,
            last_modified: validators.last_modified,
            // A `nofollow` page vouches for none of its links.
            links: if page.directives.nofollow {
                Vec::new()
            } else {
                links_capped(page.out_links, MAX_META_JSON_BYTES)
            },
        };
        let sent = self
            .index
            .post(format!("{}/{route}", self.index_url))
            .json(&document)
            .send()
            .await;
        if sent.is_ok() {
            // The index answered, whatever the status.
            self.activity.touch();
        }
        match sent.and_then(reqwest::Response::error_for_status) {
            Ok(_) if public && !self.ingested(url, peer) => {
                tracing::debug!(%url, "ingested, then refused by a new block filter");
                false
            }
            Ok(_) => {
                tracing::debug!(%url, ?scope, "ingested");
                true
            }
            Err(err) => {
                tracing::warn!(%url, "index ingest failed: {}", err.without_url());
                false
            }
        }
    }
}

/// `text` cut at a character boundary so that it takes at most `max` bytes as a JSON string
/// (quotes excluded), escaped as serde_json escapes it.
pub(super) fn json_capped(mut text: String, max: usize) -> String {
    let mut bytes = 0;
    for (at, c) in text.char_indices() {
        bytes += match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            _ => c.len_utf8(),
        };
        if bytes > max {
            text.truncate(at);
            break;
        }
    }
    text
}

/// The first links that together take at most `max` bytes as JSON strings (URL and text, quotes
/// and keys not counted), so a page's links stay within the ingest limit beside its text.
fn links_capped(links: Vec<OutLink>, max: usize) -> Vec<OutLink> {
    let mut budget = max;
    links
        .into_iter()
        .map_while(|link| {
            // A parsed URL escapes quotes and backslashes itself.
            budget = budget.checked_sub(link.url.len() + json_bytes(&link.text))?;
            Some(link)
        })
        .collect()
}

/// The `text` bytes as serde_json escapes them, quotes excluded.
fn json_bytes(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            _ => c.len_utf8(),
        })
        .sum()
}
