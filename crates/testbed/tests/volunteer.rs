//! A page handed to node 1 through its "Index your webpage" form: the signed challenge and its
//! proof-of-work, the crawler's volunteered seeds, the index, and removal. Run last by
//! `make feature-test`, as it adds one page of `news-b.test` to node 1's index.

mod support;

use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use common::crawl::VolunteeredSeed;
use testbed::generate::{PDF_PATH, PDF_TITLE, PDF_WORD};

use support::{Host, client, node, path_of, searchable};

/// Time for the crawler to take the seed, fetch robots.txt and the page.
const CRAWLED_WITHIN: Duration = Duration::from_secs(60);

/// The leading zero bits of `digest`, as the web counts them.
fn leading_zero_bits(digest: &[u8]) -> u32 {
    let mut bits = 0;
    for byte in digest {
        if *byte != 0 {
            return bits + byte.leading_zeros();
        }
        bits += 8;
    }
    bits
}

/// The first nonce whose SHA-256 of `challenge` followed by it has the challenge's bits of
/// leading zeros; the bits are the third dot-separated field.
fn solve(challenge: &str) -> u64 {
    let bits: u32 = challenge.split('.').nth(2).unwrap().parse().unwrap();
    (0u64..)
        .find(|nonce| leading_zero_bits(&Sha256::digest(format!("{challenge}{nonce}"))) >= bits)
        .unwrap()
}

/// The challenge in the `/submit` form's `data-challenge` attribute.
fn challenge_of(page: &str) -> &str {
    let after = page
        .split(r#"data-challenge=""#)
        .nth(1)
        .unwrap_or_else(|| panic!("no challenge in the form\n{page}"));
    after.split('"').next().unwrap()
}

async fn seeds() -> Vec<VolunteeredSeed> {
    let response = client()
        .get(format!("{}/seeds", node(1).crawler()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}

async fn crawler_has_seed(url: &str) -> bool {
    seeds().await.iter().any(|seed| seed.url == url)
}

/// Node 1 does not seed `news-b.test` (node 2 does). A page submitted through the form is queued
/// in the crawler's volunteered seeds, fetched from the mock host by node 1's crawler, found in
/// node 1's own index, and gone from the seed list after removal.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_page_submitted_to_node_1_is_crawled_indexed_and_its_seed_removed() {
    let host = Host::mock("news-b.test");
    assert!(!node(1).hosts.contains(&"news-b.test"));
    node(1).finished_status().await;
    // The page is chosen from the host's manifest: not slop, so no filter hides it.
    let entry = host
        .manifest()
        .await
        .into_iter()
        .find(|entry| !entry.slop)
        .expect("news-b.test has a page that is not slop");
    let page = entry.url.clone();
    assert!(
        !crawler_has_seed(&page).await,
        "{page} is already a seed of node 1"
    );

    // The form carries a signed challenge; a nonce that solves it is the proof-of-work.
    let web = node(1).web();
    let form = client()
        .get(format!("{web}/submit"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let challenge = challenge_of(&form).to_owned();
    let started = Instant::now();
    let nonce = solve(&challenge);
    eprintln!("challenge solved in {:?}", started.elapsed());
    // The form's own encoding, built with the query serializer.
    let mut fields = reqwest::Url::parse("http://form.invalid/").unwrap();
    fields
        .query_pairs_mut()
        .append_pair("url", &page)
        .append_pair("challenge", &challenge)
        .append_pair("nonce", &nonce.to_string());
    let response = client()
        .post(format!("{web}/submit"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(fields.query().unwrap().to_owned())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Queued"), "{body}");

    // The crawler lists the volunteered seed with its time.
    let listed = seeds().await;
    let seed = listed
        .iter()
        .find(|seed| seed.url == page)
        .unwrap_or_else(|| panic!("{page} not in /seeds: {listed:?}"));
    assert!(seed.added.is_some(), "{seed:?}");

    // Node 1's crawler requests the page from the mock host (the crawl is unfinished until it
    // has), and the index then returns it by its title.
    let start = Instant::now();
    while !node(1).crawler_paths(&host).await.contains(&path_of(&page)) {
        assert!(
            start.elapsed() < CRAWLED_WITHIN,
            "node 1's crawler did not fetch {page} within {CRAWLED_WITHIN:?}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    searchable(node(1), &entry.title, &page).await;

    // Removal through the crawler: the seed is gone from /seeds, a second removal finds nothing.
    let remove = || async {
        client()
            .delete(format!("{}/seeds", node(1).crawler()))
            .json(&serde_json::json!({ "url": page }))
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(remove().await, 204);
    assert!(!crawler_has_seed(&page).await, "{page} still in /seeds");
    assert_eq!(remove().await, 404);
}

/// A PDF handed to node 1's crawler as a seed is fetched, its text read, and the index returns it
/// by a word only its text holds, under the title of its metadata. The seed goes to the crawler
/// directly (`POST /seeds`, the call the form ends in); the PDF stays in node 1's index.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_pdf_given_to_node_1_is_crawled_and_found_by_its_text() {
    let host = Host::mock("news-b.test");
    node(1).finished_status().await;
    let page = host.manifest().await.remove(0).url;
    let origin = page.rsplit_once("/page/").expect("a generated page URL").0;
    let pdf = format!("{origin}{PDF_PATH}");
    let posted = client()
        .post(format!("{}/seeds", node(1).crawler()))
        .json(&serde_json::json!({ "url": pdf }))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 202, "{}", posted.text().await.unwrap());

    let start = Instant::now();
    while !node(1)
        .crawler_paths(&host)
        .await
        .contains(&PDF_PATH.to_owned())
    {
        assert!(
            start.elapsed() < CRAWLED_WITHIN,
            "node 1's crawler did not fetch {pdf} within {CRAWLED_WITHIN:?}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    // Found by the word in its text; the result carries the metadata title.
    searchable(node(1), PDF_WORD, &pdf).await;
    let mut request = reqwest::Url::parse(&format!("{}/search", node(1).index())).unwrap();
    request.query_pairs_mut().append_pair("q", PDF_WORD);
    let found: common::SearchResponse = support::json(client().get(request)).await;
    let result = found
        .results
        .iter()
        .find(|r| r.url == pdf)
        .expect("the PDF");
    assert_eq!(result.title, PDF_TITLE);

    let removed = client()
        .delete(format!("{}/seeds", node(1).crawler()))
        .json(&serde_json::json!({ "url": pdf }))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 204);
}
