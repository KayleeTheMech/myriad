//! What the index takes in and gives back: documents, deletions, page records, slop counts.

use serde::{Deserialize, Serialize};

/// Body of the index's `POST /documents` (public) and `POST /private/documents` (private, ADR
/// 0002). The index derives the canonical page id from `url`, so a re-crawl replaces the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestDocument {
    /// The fetched URL, not the canonical id; results link to it.
    pub url: String,
    pub title: String,
    /// Extracted text, searchable.
    pub text: String,
    /// `text` without elements marked `data-nosnippet`; the only source of extracts (D0006).
    pub snippet_text: String,
    /// `<meta name="description">`, else `og:description`.
    pub description: Option<String>,
    /// Detected language; `None` goes into the unstemmed, language-neutral field (D0008).
    pub language: Option<Language>,
    /// Publisher snippet cap from robots meta tags and `X-Robots-Tag`: `None` is the node cap,
    /// `Some(0)` is no snippet at all (`nosnippet` or `max-snippet:0`), `Some(n)` caps at `n`.
    pub max_snippet_chars: Option<u32>,
    /// Unix seconds.
    pub crawled_at: u64,
    /// The response's `ETag`, sent back as `If-None-Match` on a revisit (D0028).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// The response's `Last-Modified`, sent back as `If-Modified-Since` on a revisit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// The page's outgoing links with their anchor text, for anchor-text search and the
    /// linking-hosts boost (D0042), at most [`MAX_OUT_LINKS`]. Reserved: the crawler sends none
    /// yet and the index ignores the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<OutLink>,
}

/// The stemmed index languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
    De,
    Fr,
}

/// Bound of [`IngestDocument::links`].
pub const MAX_OUT_LINKS: usize = 500;
/// Bound of [`OutLink::text`], in characters.
pub const MAX_ANCHOR_CHARS: usize = 200;

/// A link on an ingested page: where it points and the words it uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutLink {
    /// The absolute target URL, as the crawler resolved it.
    pub url: String,
    /// The link's text (or an image link's `alt`), whitespace collapsed; may be empty.
    pub text: String,
}

/// Body of the index's `POST /delete`, public index only (D0053): pages by
/// canonical page id, and every page of each domain id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRequest {
    #[serde(default)]
    pub pages: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
}

/// One entry of the index's `GET /pages?crawled_before=<unix>&limit=<n>`, oldest first: the
/// public index as the record of what the crawler revisits (D0043).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRecord {
    /// Canonical page id.
    pub id: String,
    /// The fetched URL, as ingested.
    pub url: String,
    /// Unix seconds of the last fetch that reached the index.
    pub crawled_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

/// A host's slop counts, the index's record (D0043). The crawler `PUT`s the counts of the
/// hosts it touched since its last send to `/slop-counts` as a map by host; the index derives the
/// share, keeps the counts across restarts and answers `GET /slop-counts` with every host's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlopCount {
    /// Public pages a block filter holds.
    pub blocked: u32,
    /// Public pages the index accepted.
    pub ingested: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingest_document_wire_format() {
        let document = IngestDocument {
            url: "https://example.org/a".into(),
            title: "A".into(),
            text: "visible hidden".into(),
            snippet_text: "visible".into(),
            description: None,
            language: Some(Language::De),
            max_snippet_chars: Some(0),
            crawled_at: 1_761_350_400,
            etag: None,
            last_modified: None,
            links: Vec::new(),
        };
        let json = serde_json::to_value(&document).unwrap();
        assert_eq!(json["language"], "de");
        assert_eq!(json["description"], serde_json::Value::Null);
        assert!(json.get("etag").is_none(), "{json}");
        assert_eq!(
            serde_json::from_value::<IngestDocument>(json).unwrap(),
            document
        );
    }
}
