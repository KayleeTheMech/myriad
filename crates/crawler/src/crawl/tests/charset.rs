//! Pages decoded by their declared encoding (C1 deviation: lossy UTF-8 before).

use super::*;
use crate::extract::tests::{DE, EN, FR};

/// `text` in ISO-8859-1, which holds every character used here below U+0100.
fn latin1(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).expect("a Latin-1 character"))
        .collect()
}

/// `text` in windows-1252: Latin-1 plus `€`, `œ` and typographic quotes in 0x80–0x9F.
fn windows_1252(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match c {
            '€' => 0x80,
            'œ' => 0x9c,
            '“' => 0x93,
            '”' => 0x94,
            c => u8::try_from(u32::from(c)).expect("a windows-1252 character"),
        })
        .collect()
}

/// Crawls `/` serving `reply`, and returns the ingested title and text.
async fn ingest(reply: Reply) -> (String, String, Option<Language>) {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![("/", reply)]).await;
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 1);
    let (_, doc) = posts.lock().unwrap().pop().unwrap();
    (doc.title, doc.text, doc.language)
}

#[tokio::test]
async fn a_german_iso_8859_1_page_is_decoded_by_its_content_type() {
    let page = format!("<title>Größe und Straße</title><p>{DE}</p>");
    let (title, text, language) =
        ingest(Reply::Bytes("text/html; charset=ISO-8859-1", latin1(&page))).await;
    assert_eq!(title, "Größe und Straße");
    assert!(
        text.contains("springt über den faulen Hund, während"),
        "{text}"
    );
    assert_eq!(language, Some(Language::De));
}

#[tokio::test]
async fn a_french_windows_1252_page_is_decoded_by_its_meta_charset() {
    let page = format!(
        "<html><head><meta charset=\"windows-1252\"><title>L’œuvre à 5 €</title></head>\
         <body><p>{FR} “Déjà”</p></body></html>"
    )
    .replace('’', "'");
    let (title, text, language) = ingest(Reply::Bytes("text/html", windows_1252(&page))).await;
    assert_eq!(title, "L'œuvre à 5 €");
    assert!(text.contains("la fenêtre de sa maison"), "{text}");
    assert!(text.ends_with("“Déjà”"), "{text}");
    assert_eq!(language, Some(Language::Fr));
}

#[tokio::test]
async fn http_equiv_declares_the_charset_too() {
    let page = format!(
        "<head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=iso-8859-1\">\
         </head><p>{DE}</p>"
    );
    let (_, text, _) = ingest(Reply::Bytes("text/html", latin1(&page))).await;
    assert!(text.contains("über"), "{text}");
}

#[tokio::test]
async fn content_type_wins_over_meta_and_a_byte_order_mark_over_both() {
    // The header says windows-1252, the page claims UTF-8: the header wins.
    let page = "<meta charset=utf-8><p>Straße</p>";
    let (_, text, _) = ingest(Reply::Bytes(
        "text/html; charset=windows-1252",
        latin1(page),
    ))
    .await;
    assert_eq!(text, "Straße");
    // A UTF-8 byte order mark wins over a Latin-1 header.
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend_from_slice("<p>Straße</p>".as_bytes());
    let (_, text, _) = ingest(Reply::Bytes("text/html; charset=iso-8859-1", bom)).await;
    assert_eq!(text, "Straße");
}

#[tokio::test]
async fn a_page_that_grows_in_decoding_is_cut_to_fit_the_index_body_limit() {
    // An index stand-in refusing bodies above the index's 8 MiB (`INGEST_BODY_LIMIT`).
    let posts = Posts::default();
    let record = |State(posts): State<Posts>, axum::Json(doc): axum::Json<IngestDocument>| async move {
        posts.lock().unwrap().push(("private", doc));
        StatusCode::NO_CONTENT
    };
    let router = Router::new()
        .route("/private/documents", post(record))
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(Arc::clone(&posts));
    let index_url = format!("http://{}", serve(router).await);
    // Each `€` is one byte in windows-1252 and three in UTF-8: about 2 MB of page decode to
    // about 4.4 MB of text, twice in the body, plus the title and description.
    let page = format!(
        "<title>{}</title><meta name=description content=\"{}\"><p>{}",
        "€".repeat(150_000),
        "€".repeat(150_000),
        "€€€€ ".repeat(340_000)
    );
    let body = windows_1252(&page);
    assert!(body.len() <= MAX_PAGE_BYTES);
    let (site, _) = spawn_site(vec![(
        "/",
        Reply::Bytes("text/html; charset=windows-1252", body),
    )])
    .await;
    let seeds = vec![url(&format!("http://{site}/"))];
    assert_eq!(crawler(&index_url).crawl(seeds, Scope::Private).await, 1);
    let (_, doc) = posts.lock().unwrap().pop().unwrap();
    // Cut, not refused: the page keeps its start.
    assert!(doc.text.starts_with("€€€€ €€€€ "));
    assert!(doc.text.len() <= MAX_TEXT_JSON_BYTES, "{}", doc.text.len());
    assert!(doc.text.len() > MAX_TEXT_JSON_BYTES - 8);
    assert!(doc.title.len() <= MAX_META_JSON_BYTES);
    assert!(doc.description.unwrap().len() <= MAX_META_JSON_BYTES);
}

#[tokio::test]
async fn links_go_to_the_index_with_their_text_within_the_cap_and_not_from_a_nofollow_page() {
    // 500 links of about 1.5 KB of URL and 600 bytes of text: about 1 MB, four times the cap.
    let links: String = (0..common::MAX_OUT_LINKS)
        .map(|i| {
            format!(
                "<a href=\"/{i}/{}\">{}</a>",
                "p".repeat(1_500),
                "€".repeat(200)
            )
        })
        .collect();
    let page = format!("<title>Links</title><p>{EN}</p>{links}");
    assert!(page.len() <= MAX_PAGE_BYTES);
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![
        ("/", Reply::Bytes("text/html", page.into_bytes())),
        (
            "/nofollow",
            Reply::Bytes(
                "text/html",
                "<meta name=robots content=nofollow><a href=\"/x\">Water</a>".into(),
            ),
        ),
    ])
    .await;
    let seeds = vec![
        url(&format!("http://{site}/")),
        url(&format!("http://{site}/nofollow")),
    ];
    crawler(&index_url).crawl(seeds, Scope::Private).await;
    let docs: Vec<IngestDocument> = posts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, d)| d.clone())
        .collect();
    let linked = docs.iter().find(|d| d.title == "Links").unwrap();
    let size: usize = linked
        .links
        .iter()
        .map(|l| l.url.len() + l.text.len())
        .sum();
    assert!(size <= MAX_META_JSON_BYTES, "{size}");
    assert!(linked.links.len() > 100, "{}", linked.links.len());
    assert!(linked.links.len() < common::MAX_OUT_LINKS);
    assert_eq!(linked.links[0].text, "€".repeat(200));
    assert!(
        linked.links[0]
            .url
            .ends_with(&format!("/0/{}", "p".repeat(1_500)))
    );
    let nofollow = docs.iter().find(|d| d.url.ends_with("/nofollow")).unwrap();
    assert!(nofollow.links.is_empty());
}

#[test]
fn json_capped_counts_bytes_as_serde_json_escapes_them() {
    // reqwest's `json` serializes with serde_json, as the ingest request does.
    let json_len = |text: &str| {
        let request = reqwest::Client::new()
            .post("http://127.0.0.1:9/")
            .json(text)
            .build()
            .unwrap();
        request.body().unwrap().as_bytes().unwrap().len() - 2
    };
    for text in [
        "plain",
        "quote\" back\\slash",
        "tab\tnew\nline\r",
        "\u{1}\u{1f}\u{7f}",
        "€ü字🦀",
    ] {
        let len = json_len(text);
        assert_eq!(json_capped(text.into(), len), text);
        let cut = json_capped(text.into(), len - 1);
        assert!(text.starts_with(&cut) && cut.len() < text.len(), "{text:?}");
        assert!(json_len(&cut) < len, "{text:?}");
    }
}

#[tokio::test]
async fn undeclared_pages_are_utf_8_with_invalid_bytes_replaced() {
    let (_, text, _) = ingest(Reply::Bytes("text/html", "<p>Straße</p>".into())).await;
    assert_eq!(text, "Straße");
    let (_, text, _) = ingest(Reply::Bytes("text/html", latin1("<p>Straße</p>"))).await;
    assert_eq!(text, "Stra\u{fffd}e");
    // An unknown label decodes as UTF-8.
    let (_, text, _) = ingest(Reply::Bytes(
        "text/html; charset=no-such-encoding",
        "<p>Straße</p>".into(),
    ))
    .await;
    assert_eq!(text, "Straße");
}
