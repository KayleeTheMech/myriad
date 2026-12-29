//! PDF responses: read like pages, under their own size limit; unreadable ones are skipped.

use super::*;
use crate::extract::{padded_pdf, test_pdf};

fn pdf(bytes: Vec<u8>) -> Reply {
    Reply::Bytes("application/pdf", bytes)
}

#[tokio::test]
async fn a_pdf_is_ingested_and_its_links_are_followed() {
    let (index_url, posts) = spawn_index().await;
    // A link annotation is absolute, so the site's port is known first: the PDF is served by a
    // second site that the first one's page links to.
    let (linked, hits) = spawn_site(vec![("/from-pdf", html("linked from the pdf"))]).await;
    let target = format!("http://{linked}/from-pdf");
    let report = test_pdf(Some("Annual report"), &["Findings of the year"], &[&target]);
    let (site, _) = spawn_site(vec![
        ("/", html("<a href=\"/doc.pdf\">report</a>")),
        ("/doc.pdf", pdf(report)),
    ])
    .await;
    let seeds = vec![url(&format!("http://{site}/"))];
    crawler(&index_url).crawl(seeds, Scope::Private).await;
    assert_eq!(
        posted(&posts),
        [
            ("private", "/".to_owned()),
            ("private", "/doc.pdf".to_owned()),
            ("private", "/from-pdf".to_owned())
        ]
    );
    let posts = posts.lock().unwrap();
    let (_, doc) = posts
        .iter()
        .find(|(_, doc)| doc.url.ends_with("/doc.pdf"))
        .unwrap();
    assert_eq!(doc.title, "Annual report");
    assert_eq!(doc.text, "Findings of the year");
    assert_eq!(doc.links.len(), 1);
    assert!(paths(&hits).contains(&"/from-pdf".to_owned()));
}

#[tokio::test]
async fn a_pdf_over_its_limit_is_skipped_and_counted_as_too_large() {
    let (index_url, posts) = spawn_index().await;
    let big = test_pdf(None, &["Findings of the year"], &[]);
    let (site, _) = spawn_site(vec![("/doc.pdf", pdf(big.clone()))]).await;
    let config = Config {
        max_pdf_bytes: NonZeroUsize::new(big.len() - 1).unwrap(),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let seeds = vec![url(&format!("http://{site}/doc.pdf"))];
    Arc::clone(&crawler).crawl(seeds, Scope::Private).await;
    assert!(posted(&posts).is_empty());
    assert_eq!(crawler.status().private.fetch_errors.too_large, 1);
}

/// Off, a PDF is skipped like any other non-HTML type: its body is not read (the tiny limit
/// would count `too_large`), nothing is parsed or counted as an error, and no parse slot exists.
#[tokio::test]
async fn a_pdf_is_skipped_without_an_error_when_crawl_pdf_is_off() {
    let (index_url, posts) = spawn_index().await;
    let report = test_pdf(Some("Annual report"), &["Findings of the year"], &[]);
    let (site, _) = spawn_site(vec![
        ("/", html("<a href=\"/doc.pdf\">report</a>")),
        ("/doc.pdf", pdf(report)),
    ])
    .await;
    let config = Config {
        crawl_pdf: false,
        max_pdf_bytes: NonZeroUsize::MIN,
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    assert!(crawler.pdf_slot.is_none());
    let seeds = vec![url(&format!("http://{site}/"))];
    Arc::clone(&crawler).crawl(seeds, Scope::Private).await;
    assert_eq!(posted(&posts), [("private", "/".to_owned())]);
    let errors = crawler.status().private.fetch_errors;
    assert_eq!(errors, FetchErrors::default());
}

#[test]
fn the_pdf_slot_exists_only_with_crawl_pdf() {
    assert!(crawler("http://index.test").pdf_slot.is_some());
}

#[tokio::test]
async fn a_pdf_waits_for_the_slot_and_frees_it_once_indexed() {
    let (index_url, posts) = spawn_index().await;
    let report = test_pdf(None, &["Findings of the year"], &[]);
    let (site, _) = spawn_site(vec![("/doc.pdf", pdf(report))]).await;
    let crawler = crawler(&index_url);
    let slot = Arc::clone(crawler.pdf_slot.as_ref().unwrap());
    let held = Arc::clone(&slot).acquire_owned().await.unwrap();
    let seeds = vec![url(&format!("http://{site}/doc.pdf"))];
    let crawl = tokio::spawn(Arc::clone(&crawler).crawl(seeds, Scope::Private));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(posted(&posts).is_empty());
    drop(held);
    crawl.await.unwrap();
    assert_eq!(posted(&posts), [("private", "/doc.pdf".to_owned())]);
    assert_eq!(slot.available_permits(), 1);
}

#[tokio::test]
async fn a_pdf_that_gets_no_slot_in_time_is_skipped_and_counted_as_a_timeout() {
    let (index_url, posts) = spawn_index().await;
    let report = test_pdf(None, &["Findings of the year"], &[]);
    let (site, _) = spawn_site(vec![("/doc.pdf", pdf(report))]).await;
    let config = Config {
        fetch_timeout: Duration::from_millis(200),
        ..test_config()
    };
    let crawler = crawler_with(&index_url, config);
    let _held = crawler.pdf_slot.as_ref().unwrap().acquire().await.unwrap();
    let seeds = vec![url(&format!("http://{site}/doc.pdf"))];
    Arc::clone(&crawler).crawl(seeds, Scope::Private).await;
    assert!(posted(&posts).is_empty());
    assert_eq!(crawler.status().private.fetch_errors.timeout, 1);
}

/// The page limit stays what bounds HTML; a PDF above it is read.
#[tokio::test]
async fn a_pdf_may_be_larger_than_a_page() {
    let (index_url, posts) = spawn_index().await;
    let big = padded_pdf(None, &["Findings of the year"], &[], MAX_PAGE_BYTES);
    assert!(big.len() > MAX_PAGE_BYTES);
    let (site, _) = spawn_site(vec![("/doc.pdf", pdf(big))]).await;
    let seeds = vec![url(&format!("http://{site}/doc.pdf"))];
    crawler(&index_url).crawl(seeds, Scope::Private).await;
    assert_eq!(posted(&posts), [("private", "/doc.pdf".to_owned())]);
}

#[tokio::test]
async fn a_scanned_or_broken_pdf_is_skipped_and_counted() {
    let (index_url, posts) = spawn_index().await;
    let (site, _) = spawn_site(vec![
        (
            "/",
            html(
                "<a href=\"/scan.pdf\">a</a><a href=\"/broken.pdf\">b</a><a href=\"/ok.pdf\">c</a>",
            ),
        ),
        ("/scan.pdf", pdf(test_pdf(Some("Scan"), &[], &[]))),
        ("/broken.pdf", pdf(b"%PDF-1.4 and then nothing".to_vec())),
        ("/ok.pdf", pdf(test_pdf(None, &["Readable words"], &[]))),
    ])
    .await;
    let crawler = crawler(&index_url);
    let seeds = vec![url(&format!("http://{site}/"))];
    Arc::clone(&crawler).crawl(seeds, Scope::Private).await;
    assert_eq!(
        posted(&posts),
        [
            ("private", "/".to_owned()),
            ("private", "/ok.pdf".to_owned())
        ]
    );
    assert_eq!(crawler.status().private.fetch_errors.other, 2);
}
