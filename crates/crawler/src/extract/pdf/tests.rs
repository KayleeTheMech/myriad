use std::io::Write;
use std::time::Duration;

use flate2::Compression;
use flate2::write::ZlibEncoder;

use super::*;
use crate::extract::tests::EN;

/// The objects as a PDF file, object `n` being `objects[n - 1]`, with a correct cross-reference
/// table; the catalog is object 1, the information dictionary object 6.
fn assemble(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (n, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", n + 1).bytes());
        out.extend(object);
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    out
}

fn stream_object(data: &[u8], dictionary: &str) -> Vec<u8> {
    let mut object = format!("<< /Length {} {dictionary} >>\nstream\n", data.len()).into_bytes();
    object.extend(data);
    object.extend(b"\nendstream");
    object
}

/// A one-page document whose content stream is the object `content`, with an information
/// dictionary holding `title` and a link annotation to each of `links`.
fn document(content: Vec<u8>, title: Option<&str>, links: &[&str]) -> Vec<u8> {
    let annotations: String = (0..links.len())
        .map(|n| format!("{} 0 R ", 7 + n))
        .collect();
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R /Annots [{annotations}] >>"
        )
        .into_bytes(),
        content,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        match title {
            Some(title) => format!("<< /Title ({title}) >>").into_bytes(),
            None => b"<< >>".to_vec(),
        },
    ];
    for link in links {
        objects.push(
            format!(
                "<< /Type /Annot /Subtype /Link /Rect [0 0 100 20] \
                 /A << /S /URI /URI ({link}) >> >>"
            )
            .into_bytes(),
        );
    }
    assemble(&objects)
}

/// A one-page PDF drawing each of `lines` in Helvetica, one below the other (no parentheses or
/// backslashes in them).
pub(crate) fn test_pdf(title: Option<&str>, lines: &[&str], links: &[&str]) -> Vec<u8> {
    padded_pdf(title, lines, links, 0)
}

/// [`test_pdf`] with a comment of `padding` bytes in the content stream, for a large file without
/// much text.
pub(crate) fn padded_pdf(
    title: Option<&str>,
    lines: &[&str],
    links: &[&str],
    padding: usize,
) -> Vec<u8> {
    let comment = format!("%{}\n", "x".repeat(padding));
    let content: String = lines
        .iter()
        .enumerate()
        .map(|(n, line)| {
            format!(
                "BT /F1 12 Tf 72 {} Td ({line}) Tj ET\n",
                720 - 20 * n as i64
            )
        })
        .collect();
    document(
        stream_object((comment + &content).as_bytes(), ""),
        title,
        links,
    )
}

fn url() -> Url {
    "https://example.org/files/report.pdf".parse().unwrap()
}

fn in_a_minute() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn extract(pdf: &[u8]) -> Result<Page, &'static str> {
    extract_pdf(pdf, &url(), &[], in_a_minute())
}

#[test]
fn text_title_and_links_are_extracted() {
    let pdf = test_pdf(
        Some("Annual report"),
        &["First line", "Second line"],
        &[
            "https://example.org/a#top",
            "mailto:x@example.org",
            "https://example.org/b",
        ],
    );
    let page = extract(&pdf).unwrap();
    assert_eq!(page.title, "Annual report");
    assert_eq!(page.text, "First line Second line");
    assert_eq!(page.snippet_text, page.text);
    let urls: Vec<&str> = page.links.iter().map(Url::as_str).collect();
    assert_eq!(urls, ["https://example.org/a", "https://example.org/b"]);
    assert_eq!(page.out_links.len(), 2);
    assert_eq!(page.out_links[0].url, "https://example.org/a");
}

#[test]
fn a_utf16_title_is_decoded() {
    // A byte order mark and "Hi" in UTF-16BE, as octal escapes of a literal string.
    let pdf = test_pdf(Some(r"\376\377\000H\000i"), &["Words"], &[]);
    assert_eq!(extract(&pdf).unwrap().title, "Hi");
}

#[test]
fn the_first_line_is_the_title_without_metadata() {
    let page = extract(&test_pdf(None, &["Chapter one", "Some text"], &[])).unwrap();
    assert_eq!(page.title, "Chapter one");
    let page = extract(&test_pdf(Some("  "), &["Chapter one"], &[])).unwrap();
    assert_eq!(page.title, "Chapter one");
}

#[test]
fn the_language_is_detected_from_the_text() {
    let page = extract(&test_pdf(None, &[EN], &[])).unwrap();
    assert_eq!(page.language, Some(common::Language::En));
}

#[test]
fn x_robots_tag_directives_apply() {
    let pdf = test_pdf(None, &["Words"], &["https://example.org/a"]);
    let tag = ["noindex, nofollow".to_owned()];
    let page = extract_pdf(&pdf, &url(), &tag, in_a_minute()).unwrap();
    assert!(page.directives.noindex && page.directives.nofollow);
}

#[test]
fn a_link_to_the_document_itself_is_no_out_link() {
    let pdf = test_pdf(
        None,
        &["Words"],
        &["https://example.org/files/report.pdf#page=2"],
    );
    let page = extract(&pdf).unwrap();
    assert_eq!(page.links.len(), 1);
    assert!(page.out_links.is_empty());
}

#[test]
fn links_are_capped() {
    let links: Vec<String> = (0..MAX_LINKS + 5)
        .map(|n| format!("https://example.org/{n}"))
        .collect();
    let refs: Vec<&str> = links.iter().map(String::as_str).collect();
    let page = extract(&test_pdf(None, &["Words"], &refs)).unwrap();
    assert_eq!(page.links.len(), MAX_LINKS);
    assert_eq!(page.out_links.len(), MAX_OUT_LINKS);
}

#[test]
fn a_page_without_text_is_a_scan() {
    let pdf = document(stream_object(b"0 0 100 100 re f", ""), Some("Scan"), &[]);
    assert_eq!(extract(&pdf).unwrap_err(), "no text layer");
}

#[test]
fn files_that_are_no_pdf_are_skipped() {
    assert_eq!(extract(b"").unwrap_err(), "not a readable PDF");
    assert_eq!(
        extract(b"<html>no</html>").unwrap_err(),
        "not a readable PDF"
    );
    let pdf = test_pdf(None, &["Words"], &[]);
    assert!(extract(&pdf[..pdf.len() / 2]).is_err());
    assert!(extract(&[pdf.as_slice(), b"\0\0"].concat()).is_ok());
}

/// Broken documents of every kind end as a skip, never a panic.
#[test]
fn damaged_documents_do_not_panic() {
    let pdf = test_pdf(Some("T"), &["Some words here"], &["https://example.org/a"]);
    for at in (0..pdf.len()).step_by(7) {
        for byte in [0u8, b'(', b'>', 255] {
            let mut damaged = pdf.clone();
            damaged[at] = byte;
            let _ = extract(&damaged);
        }
    }
}

#[test]
fn an_inflate_bomb_is_refused_before_the_parser_sees_it() {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    let zeros = vec![0u8; 1024 * 1024];
    for _ in 0..=MAX_STREAM_BYTES / zeros.len() {
        encoder.write_all(&zeros).unwrap();
    }
    let bomb = encoder.finish().unwrap();
    assert!(bomb.len() < 100 * 1024, "{}", bomb.len());
    let pdf = document(stream_object(&bomb, "/Filter /FlateDecode"), None, &[]);
    assert_eq!(
        extract(&pdf).unwrap_err(),
        "a stream inflates past the limit"
    );
}

#[test]
fn a_compressed_content_stream_is_read() {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(b"BT /F1 12 Tf 72 720 Td (Packed words) Tj ET")
        .unwrap();
    let packed = encoder.finish().unwrap();
    let pdf = document(stream_object(&packed, "/Filter /FlateDecode"), None, &[]);
    assert_eq!(extract(&pdf).unwrap().text, "Packed words");
}

#[test]
fn a_passed_deadline_skips_the_document() {
    let pdf = test_pdf(None, &["Words"], &[]);
    let past = Instant::now() - Duration::from_secs(1);
    assert_eq!(
        extract_pdf(&pdf, &url(), &[], past).unwrap_err(),
        "parse time limit reached"
    );
}

#[test]
fn text_stops_at_the_cap() {
    let line = "word ".repeat(100);
    let lines: Vec<&str> = std::iter::repeat_n(line.as_str(), 50_000).collect();
    let page = extract(&test_pdf(None, &lines, &[])).unwrap();
    assert!(page.text.len() >= MAX_TEXT_BYTES / 2, "{}", page.text.len());
    assert!(page.text.len() <= MAX_TEXT_BYTES + MAX_TEXT_BYTES / 4);
}
