//! PDF extraction: text, title and link annotations of one document, as a [`Page`]. Documents
//! are untrusted: streams are checked for inflate bombs first, a parser panic or a broken file is
//! a skip, and the walk stops at its deadline.

use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

use flate2::read::ZlibDecoder;
use pdf_extract::{
    Document, MediaBox, OutputDev, OutputError, PlainTextOutput, Transform, decode_text_string,
};
use url::Url;

use common::{MAX_OUT_LINKS, OutLink};

use super::{Directives, Page, collapse, detect_language};

/// Text kept of one document, in bytes; the ingest caps it further (`MAX_TEXT_JSON_BYTES`).
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;
/// Link annotations read of one document.
const MAX_LINKS: usize = 1_000;
/// Title kept of a document, in characters.
const MAX_TITLE_CHARS: usize = 200;
/// Inflated size of one stream, and of all streams together; far above any real page content,
/// below what a Pi can hold next to the parse.
const MAX_STREAM_BYTES: usize = 32 * 1024 * 1024;
const MAX_INFLATED_BYTES: usize = 128 * 1024 * 1024;
/// Characters between two looks at the clock.
const CLOCK_EVERY: u32 = 4096;

/// Extracts a PDF fetched from `url`; `x_robots_tag` holds the response's `X-Robots-Tag` values.
/// `Err` names why the document is skipped: broken, encrypted, an inflate bomb, past `deadline`,
/// or without a text layer (a scan; no OCR). Runs on a blocking thread.
pub fn extract_pdf(
    bytes: &[u8],
    url: &Url,
    x_robots_tag: &[String],
    deadline: Instant,
) -> Result<Page, &'static str> {
    if !inflates_within_limits(bytes) {
        return Err("a stream inflates past the limit");
    }
    // The parsers index and unwrap on malformed input; a panic skips the document.
    let (raw, document) = catch_unwind(AssertUnwindSafe(|| read(bytes, deadline)))
        .map_err(|_| "the parser panicked")??;
    let text = collapse(&raw);
    if text.is_empty() {
        return Err("no text layer");
    }
    let title = catch_unwind(AssertUnwindSafe(|| metadata_title(&document)))
        .ok()
        .flatten()
        .or_else(|| first_line(&raw))
        .unwrap_or_default();
    let links = catch_unwind(AssertUnwindSafe(|| links(&document))).unwrap_or_default();
    let mut directives = Directives::default();
    for value in x_robots_tag {
        directives.apply_header(value);
    }
    let mut page = url.clone();
    page.set_fragment(None);
    let out_links = links
        .iter()
        .filter(|link| **link != page)
        .take(MAX_OUT_LINKS)
        .map(|link| OutLink {
            url: link.to_string(),
            text: String::new(),
        })
        .collect();
    Ok(Page {
        title,
        language: detect_language(&text),
        snippet_text: text.clone(),
        text,
        description: None,
        directives,
        links,
        out_links,
    })
}

/// The document's text, up to about `MAX_TEXT_BYTES`, and the parsed document.
fn read(bytes: &[u8], deadline: Instant) -> Result<(String, Document), &'static str> {
    let document = Document::load_mem(bytes).map_err(|_| "not a readable PDF")?;
    if document.is_encrypted() {
        return Err("encrypted");
    }
    let mut text = String::new();
    let mut output = Bounded {
        inner: PlainTextOutput::new(&mut text),
        deadline,
        bytes: 0,
        until_clock: 0,
        stop: None,
    };
    let result = pdf_extract::output_doc(&document, &mut output);
    let stop = output.stop;
    match (result, stop) {
        (_, Some(Stop::Deadline)) => Err("parse time limit reached"),
        (_, Some(Stop::TextCap)) | (Ok(()), None) => Ok((text, document)),
        // One broken page or font does not lose the rest of the document.
        (Err(_), None) if !text.is_empty() => Ok((text, document)),
        (Err(_), None) => Err("not a readable PDF"),
    }
}

enum Stop {
    Deadline,
    TextCap,
}

/// A plain-text output that ends the walk at the deadline or at `MAX_TEXT_BYTES`.
struct Bounded<'a> {
    inner: PlainTextOutput<&'a mut String>,
    deadline: Instant,
    bytes: usize,
    until_clock: u32,
    stop: Option<Stop>,
}

impl Bounded<'_> {
    fn halt(&mut self, stop: Stop) -> Result<(), OutputError> {
        self.stop = Some(stop);
        Err(OutputError::IoError(io::ErrorKind::Interrupted.into()))
    }

    fn check_clock(&mut self) -> Result<(), OutputError> {
        if Instant::now() >= self.deadline {
            return self.halt(Stop::Deadline);
        }
        Ok(())
    }
}

impl OutputDev for Bounded<'_> {
    fn begin_page(
        &mut self,
        page_num: u32,
        media_box: &MediaBox,
        art_box: Option<(f64, f64, f64, f64)>,
    ) -> Result<(), OutputError> {
        self.check_clock()?;
        self.inner.begin_page(page_num, media_box, art_box)
    }

    fn end_page(&mut self) -> Result<(), OutputError> {
        self.inner.end_page()
    }

    fn output_character(
        &mut self,
        trm: &Transform,
        width: f64,
        spacing: f64,
        font_size: f64,
        char: &str,
    ) -> Result<(), OutputError> {
        self.bytes += char.len();
        if self.bytes > MAX_TEXT_BYTES {
            return self.halt(Stop::TextCap);
        }
        if self.until_clock == 0 {
            self.until_clock = CLOCK_EVERY;
            self.check_clock()?;
        }
        self.until_clock -= 1;
        self.inner
            .output_character(trm, width, spacing, font_size, char)
    }

    fn begin_word(&mut self) -> Result<(), OutputError> {
        self.inner.begin_word()
    }

    fn end_word(&mut self) -> Result<(), OutputError> {
        self.inner.end_word()
    }

    fn end_line(&mut self) -> Result<(), OutputError> {
        self.inner.end_line()
    }
}

/// The `/Title` of the document information dictionary, if it has text.
fn metadata_title(document: &Document) -> Option<String> {
    let info = document.trailer.get(b"Info").ok()?;
    let info = document.dereference(info).ok()?.1.as_dict().ok()?;
    let title = document.dereference(info.get(b"Title").ok()?).ok()?.1;
    let title = collapse(&decode_text_string(title).ok()?);
    (!title.is_empty()).then(|| title.chars().take(MAX_TITLE_CHARS).collect())
}

/// The first line of the text with a word in it.
fn first_line(raw: &str) -> Option<String> {
    let line = collapse(raw.lines().find(|line| !line.trim().is_empty())?);
    Some(line.chars().take(MAX_TITLE_CHARS).collect())
}

/// The http(s) targets of the document's link annotations, without fragment, at most `MAX_LINKS`.
fn links(document: &Document) -> Vec<Url> {
    let mut links = Vec::new();
    for page in document.get_pages().into_values() {
        let Ok(annotations) = document.get_page_annotations(page) else {
            continue;
        };
        for annotation in annotations {
            let target = annotation
                .get(b"A")
                .ok()
                .and_then(|action| document.dereference(action).ok()?.1.as_dict().ok())
                .and_then(|action| action.get(b"URI").ok()?.as_str().ok())
                .and_then(|uri| Url::parse(std::str::from_utf8(uri).ok()?.trim()).ok());
            if let Some(mut target) = target
                && matches!(target.scheme(), "http" | "https")
            {
                target.set_fragment(None);
                links.push(target);
                if links.len() >= MAX_LINKS {
                    return links;
                }
            }
        }
    }
    links
}

/// Whether every zlib stream in the file inflates to at most `MAX_STREAM_BYTES`, and all together
/// to at most `MAX_INFLATED_BYTES`. The file is scanned for `stream` keywords instead of parsed,
/// so an object stream is checked before the parser inflates it. A stream behind another filter
/// first (ASCII85, LZW) is not seen.
fn inflates_within_limits(pdf: &[u8]) -> bool {
    let mut total = 0usize;
    let mut buffer = [0u8; 64 * 1024];
    let mut from = 0;
    while let Some(found) = pdf[from..].windows(6).position(|w| w == b"stream") {
        let after = from + found + 6;
        from = after;
        let start = match &pdf[after..] {
            [b'\r', b'\n', ..] => after + 2,
            [b'\n', ..] => after + 1,
            _ => continue,
        };
        // Not zlib (an `endstream`, a text stream) fails at the header, or reads nothing.
        let mut decoder = ZlibDecoder::new(&pdf[start..]);
        let mut stream = 0usize;
        while let Ok(read @ 1..) = decoder.read(&mut buffer) {
            stream += read;
            total += read;
            if stream > MAX_STREAM_BYTES || total > MAX_INFLATED_BYTES {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
pub(crate) mod tests;
