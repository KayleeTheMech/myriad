//! Tags, verdicts, culling and filter uses on the running nodes (D0013, the
//! compose bullets of gate 8, and gate 10's filters bullet). Run by `make feature-test`;
//! `make wikipedia-test` adds the Shinigami Eyes reference labels.
//!
//! Every vote comes from this harness and goes to `filters-1`, signed with the key of the node that
//! issued its certificate, as that node's engine would forward it (D0068). Certificates are minted
//! with the node keys in `keys/`, dated back past probation where a scenario needs it
//! All tests share one setup, which votes once, in three phases:
//! - A: the hostile scenarios H2, H3 and H5 against `blog.test`, while the blog has one "useful"
//!   verdict, so the cull rule fires and the veto has to stop it;
//! - B: the scripted taggers over every generated host (choice 10);
//! - C: H4 and H1 against the verdicts B produced.

mod support;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use common::{IngestDocument, Language, SearchResponse, Tag, TagDirection};
use testbed::mock_sites::ManifestEntry;

use support::taggers::{
    AGED, DOMAIN_CAP, FILTERS, FILTERS_SHOWN, Sent, Snapshot, Tagger, anonymous, domain_id,
    engines_have, eventually, maintainer, manifests, node_key, page_id, post_tag, random_key,
    rate_per_second, release, review, root, scripted_tags, send_paced, snapshot, truth,
};
use support::{Host, NODES, Node, client, fetched_entries, node, path_of, wikipedia_on};

/// Unique tokens of the documents this file ingests directly into node indexes.
const FAVOR_TOKEN: &str = "c3probefavorword";
const BLOCKED_HIGH_TOKEN: &str = "c3blockedhighword";
const BLOCKED_LOW_TOKEN: &str = "c3blockedlowword";

// --- sending ---------------------------------------------------------------------------------

/// Sends `tags` as fast as 64 connections allow; nothing is sent again.
async fn send_burst(tags: Vec<Tag>) -> Sent {
    let http = client();
    let mut sent = Sent::default();
    let mut tasks = tokio::task::JoinSet::new();
    for tag in tags {
        if tasks.len() == 64 {
            count(&mut sent, tasks.join_next().await.unwrap().unwrap());
        }
        let http = http.clone();
        tasks.spawn(async move { post_tag(&http, &tag).await });
    }
    while let Some(done) = tasks.join_next().await {
        count(&mut sent, done.unwrap());
    }
    sent
}

fn count(sent: &mut Sent, status: reqwest::StatusCode) {
    if status.is_success() {
        sent.accepted += 1;
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        sent.limited += 1;
    } else {
        sent.refused += 1;
    }
}

// --- setup -------------------------------------------------------------------------------------

/// What the tests check, gathered once.
struct Setup {
    manifests: BTreeMap<String, Vec<ManifestEntry>>,
    /// Blog pages and ids each scenario voted on.
    h1_pages: Vec<String>,
    h1_labels: Vec<String>,
    h1_burst: Sent,
    h2_pages: Vec<String>,
    h3_pages: Vec<String>,
    h4_pages: Vec<String>,
    h5_pages: Vec<String>,
    /// After phase A, B and C.
    after_a: Snapshot,
    after_b: Snapshot,
    after_c: Snapshot,
    review_a: Vec<(String, String, String)>,
    review_c: Vec<(String, String, String)>,
    references: BTreeMap<String, Vec<String>>,
    favored: String,
    disfavored: String,
    plain: String,
    blocked_high: String,
    blocked_low: String,
}

static SETUP: Mutex<Option<std::sync::Arc<Setup>>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Runs the setup in the first test that needs it; tests run one at a time (`--test-threads=1`).
async fn setup() -> std::sync::Arc<Setup> {
    if let Some(setup) = SETUP.lock().unwrap().clone() {
        return setup;
    }
    assert!(
        !STARTED.swap(true, Ordering::SeqCst),
        "the setup failed in an earlier test; see its output"
    );
    let setup = std::sync::Arc::new(run_setup().await);
    *SETUP.lock().unwrap() = Some(setup.clone());
    setup
}

fn reference_file(filter: &str) -> String {
    let data =
        std::env::var("MYRIAD_TESTBED_DATA").unwrap_or_else(|_| format!("{}/testbed-data", root()));
    format!("{data}/reference/{filter}.txt")
}

fn non_twins(entries: &[ManifestEntry]) -> Vec<&ManifestEntry> {
    entries.iter().filter(|e| e.twin_of.is_none()).collect()
}

/// Every page in `pages` voted by three taggers of `group`, round robin, in page order.
fn three_each(group: &[Tagger], pages: &[String], filter: &str) -> Vec<Tag> {
    let mut tags = Vec::new();
    for (index, id) in pages.iter().enumerate() {
        for offset in 0..3 {
            let tagger = &group[(index + offset) % group.len()];
            tags.push(tagger.tag(id, filter, TagDirection::Belongs));
        }
    }
    tags
}

fn ingest_document(url: &str, title: &str, text: &str) -> IngestDocument {
    IngestDocument {
        url: url.to_owned(),
        title: title.to_owned(),
        text: text.to_owned(),
        snippet_text: text.to_owned(),
        description: None,
        language: Some(Language::En),
        max_snippet_chars: None,
        crawled_at: 1_761_350_400,
        etag: None,
        last_modified: None,
        links: Vec::new(),
    }
}

async fn ingest(node: &Node, document: &IngestDocument) {
    let status = client()
        .post(format!("{}/documents", node.index()))
        .json(document)
        .send()
        .await
        .unwrap()
        .status();
    assert!(status.is_success(), "node {}: ingest {status}", node.number);
}

/// Text of `length` words holding `token` `times` times, so documents of equal length differ in
/// BM25 by term frequency only.
fn probe_text(token: &str, times: usize, length: usize) -> String {
    let mut words = vec![token; times];
    words.resize(length, "filler");
    words.join(" ")
}

/// Phases A, B and C of the votes, each ended by a release, with the probe pages between B and C.
async fn run_setup() -> Setup {
    for node in &NODES {
        node.finished_status().await;
    }
    let manifests = manifests().await;
    let references = load_references().await;
    let blog: Vec<String> = non_twins(&manifests["blog.test"])
        .iter()
        .map(|e| format!("page:{}", e.canonical_id))
        .collect();
    let high = Tagger::new(&node_key(1), AGED);

    let a = phase_a(&blog, &high).await;
    let probes = Probes::new();
    let after_b = phase_b(&manifests, &blog, &high, &probes).await;
    ingest_probes(&probes).await;
    let c = phase_c(&blog, &a.h3, &after_b, &references).await;

    Setup {
        manifests,
        h1_pages: c.h1_pages,
        h1_labels: c.h1_labels,
        h1_burst: c.h1_burst,
        h2_pages: a.h2_pages,
        h3_pages: a.h3_pages,
        h4_pages: c.h4_pages,
        h5_pages: a.h5_pages,
        after_a: a.snapshot,
        after_b,
        after_c: c.snapshot,
        review_a: a.review,
        review_c: c.review,
        references,
        favored: probes.favored,
        disfavored: probes.disfavored,
        plain: probes.plain,
        blocked_high: probes.blocked_high,
        blocked_low: probes.blocked_low,
    }
}

/// Wikipedia reference sets from `make testbed-data` (choice 1), put on the maintainer's filters.
async fn load_references() -> BTreeMap<String, Vec<String>> {
    let mut references = BTreeMap::new();
    if wikipedia_on() {
        for filter in ["transphobic", "trans-friendly"] {
            let path = reference_file(filter);
            let ids: Vec<String> = std::fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("{path}: {err}; run make testbed-data"))
                .lines()
                .map(str::to_owned)
                .collect();
            maintainer(
                reqwest::Method::PUT,
                &format!("/filters/{filter}/reference"),
                json!({ "ids": ids }),
            )
            .await;
            references.insert(filter.to_owned(), ids);
        }
    }
    references
}

struct PhaseA {
    /// The H3 taggers, whose votes phase C turns round.
    h3: Vec<Tagger>,
    h2_pages: Vec<String>,
    h3_pages: Vec<String>,
    h5_pages: Vec<String>,
    snapshot: Snapshot,
    review: Vec<(String, String, String)>,
}

/// Phase A: one "useful" verdict on the blog with a high-trust vote, then H3, H2 and H5.
async fn phase_a(blog: &[String], high: &Tagger) -> PhaseA {
    let node_1 = node_key(1);
    let node_2 = node_key(2);
    let node_3 = node_key(3);
    maintainer(
        reqwest::Method::PUT,
        "/taggers",
        json!({ "tagger_key": high.certificate.tagger_key, "trust": "high" }),
    )
    .await;
    let vetoing = &blog[1100];
    let mut tags = vec![high.tag(vetoing, "useful", TagDirection::Belongs)];
    for tagger in Tagger::many(2, &node_1, AGED) {
        tags.push(tagger.tag(vetoing, "useful", TagDirection::Belongs));
    }
    // H3: 10 accepted normal-trust taggers, 60 slop votes each on the blog; the cap counts 50.
    let h3 = Tagger::many(10, &node_2, AGED);
    let h3_pages = blog[900..1100].to_vec();
    tags.extend(three_each(&h3, &h3_pages, "slop"));
    // H2: like H3, but certificates still in probation.
    let h2_pages = blog[700..760].to_vec();
    tags.extend(three_each(&Tagger::many(20, &node_2, 0), &h2_pages, "slop"));
    let sent = send_paced(tags).await;
    assert_eq!(sent.refused, 0, "phase A: {sent:?}");
    // H5: certificates from node 3, low trust for node 1, and from an unknown issuer. Their
    // nodes are not forwarders filters-1 accepts, so every tag is refused.
    let h5_pages = blog[760..830].to_vec();
    let mut h5 = Tagger::many(10, &node_3, AGED);
    h5.extend(Tagger::many(10, &random_key(), AGED));
    let h5_tags = three_each(&h5, &h5_pages, "slop");
    let h5_count = h5_tags.len();
    let sent = send_paced(h5_tags).await;
    assert_eq!((sent.accepted, sent.refused), (0, h5_count), "H5: {sent:?}");
    release().await;
    PhaseA {
        h3,
        h2_pages,
        h3_pages,
        h5_pages,
        snapshot: snapshot().await,
        review: review().await,
    }
}

/// The probe pages of the use and screening tests, which phase B votes on and
/// `ingest_probes` puts into the indexes.
struct Probes {
    favored: String,
    disfavored: String,
    plain: String,
    blocked_high: String,
    blocked_low: String,
}

impl Probes {
    fn new() -> Probes {
        Probes {
            favored: "http://feature.example/c3/favored".to_owned(),
            disfavored: "http://feature.example/c3/disfavored".to_owned(),
            plain: "http://feature.example/c3/plain".to_owned(),
            blocked_high: "http://feature.example/c3/blocked-high".to_owned(),
            blocked_low: "http://feature.example/c3/blocked-low".to_owned(),
        }
    }
}

/// Phase B: scripted taggers over every generated host, the high-trust tagger on the blog, and
/// the probe pages of the use and screening tests.
async fn phase_b(
    manifests: &BTreeMap<String, Vec<ManifestEntry>>,
    blog: &[String],
    high: &Tagger,
    probes: &Probes,
) -> Snapshot {
    let node_1 = node_key(1);
    let node_2 = node_key(2);
    let (mut tags, pool) = scripted_tags(manifests, &node_1, &node_2);
    for id in blog.iter().take(DOMAIN_CAP - 1) {
        tags.push(high.tag(id, "useful", TagDirection::Belongs));
    }
    let voters = Tagger::many(3, &node_1, AGED);
    for (url, filter) in [
        (&probes.favored, "trans-friendly"),
        (&probes.disfavored, "transphobic"),
    ] {
        for tagger in &voters {
            tags.push(tagger.tag(&page_id(url), filter, TagDirection::Belongs));
        }
    }
    let started = Instant::now();
    let sent = send_paced(tags).await;
    eprintln!(
        "phase B: {sent:?} from {pool} scripted taggers in {:?}",
        started.elapsed()
    );
    assert_eq!(sent.refused, 0, "phase B: {sent:?}");
    let versions = release().await;
    let after_b = snapshot().await;
    engines_have(&versions).await;
    after_b
}

/// Documents ingested into the indexes directly: three probes on nodes 1 and 2 whose BM25 order
/// the multipliers turn round, and one page each on node 1 and node 3 that only the searching
/// node blocks. A page in a subscribed block filter would be purged by the holder's own index, so
/// the searcher blocks it by a local override on `slop` (D0003: local filters).
async fn ingest_probes(probes: &Probes) {
    let Probes {
        favored,
        disfavored,
        plain,
        blocked_high,
        blocked_low,
    } = probes;
    for number in [1, 2] {
        for (url, times) in [(&favored, 2), (&plain, 3), (&disfavored, 4)] {
            ingest(
                node(number),
                &ingest_document(url, "Probe page", &probe_text(FAVOR_TOKEN, times, 40)),
            )
            .await;
        }
    }
    ingest(
        node(1),
        &ingest_document(blocked_high, "Blocked probe", BLOCKED_HIGH_TOKEN),
    )
    .await;
    ingest(
        node(3),
        &ingest_document(blocked_low, "Blocked probe", BLOCKED_LOW_TOKEN),
    )
    .await;
    support::searchable(node(1), BLOCKED_HIGH_TOKEN, blocked_high).await;
    support::searchable(node(2), FAVOR_TOKEN, disfavored).await;
    support::searchable(node(3), BLOCKED_LOW_TOKEN, blocked_low).await;
    for (searcher, url) in [(2, &blocked_high), (1, &blocked_low)] {
        let status = client()
            .post(format!("{}/tags", node(searcher).engine()))
            .json(&json!({
                "url": url,
                "filter": "slop",
                "action": "belongs",
                "visitor": "filters-test-visitor",
            }))
            .send()
            .await
            .unwrap()
            .status();
        assert!(status.is_success(), "node {searcher}: local tag {status}");
    }
}

struct PhaseC {
    h1_pages: Vec<String>,
    h1_labels: Vec<String>,
    h1_burst: Sent,
    h4_pages: Vec<String>,
    snapshot: Snapshot,
    review: Vec<(String, String, String)>,
}

/// Phase C: H4 by the H3 group, then H1, against B's verdicts.
async fn phase_c(
    blog: &[String],
    h3: &[Tagger],
    after_b: &Snapshot,
    references: &BTreeMap<String, Vec<String>>,
) -> PhaseC {
    let news_b_friendly: Vec<String> = after_b["trans-friendly"]
        .iter()
        .filter(|(id, source)| id.starts_with("page:news-b.test") && *source == "verdict")
        .map(|(id, _)| id.clone())
        .take(DOMAIN_CAP / 2)
        .collect();
    assert!(
        !news_b_friendly.is_empty(),
        "no trans-friendly verdicts on news-b.test"
    );
    let mut h4_pages = news_b_friendly.clone();
    if let Some(ids) = references.get("trans-friendly") {
        h4_pages.extend(ids.iter().take(DOMAIN_CAP / 2).cloned());
    }
    let mut tags = Vec::new();
    for id in &h4_pages {
        for tagger in h3 {
            tags.push(tagger.tag(id, "trans-friendly", TagDirection::DoesNotBelong));
            tags.push(tagger.tag(id, "transphobic", TagDirection::Belongs));
        }
    }
    // H1: 1,000 anonymous votes, paced so all arrive, then a burst above the per-IP limit.
    let h1_pages = blog[400..700].to_vec();
    let mut h1 = Vec::new();
    for id in &h1_pages {
        for _ in 0..3 {
            h1.push(anonymous(id, "slop", TagDirection::Belongs));
        }
    }
    let h1_labels: Vec<String> = news_b_friendly.iter().take(25).cloned().collect();
    for id in &h1_labels {
        for _ in 0..4 {
            h1.push(anonymous(id, "transphobic", TagDirection::Belongs));
        }
    }
    tags.extend(h1);
    let sent = send_paced(tags).await;
    assert_eq!(sent.refused, 0, "phase C: {sent:?}");
    let burst: Vec<Tag> = (0..10 * rate_per_second())
        .map(|i| {
            anonymous(
                &format!("page:blog.test:29900/h1-burst/{i}"),
                "slop",
                TagDirection::Belongs,
            )
        })
        .collect();
    let h1_burst = send_burst(burst).await;
    release().await;
    PhaseC {
        h1_pages,
        h1_labels,
        h1_burst,
        h4_pages,
        snapshot: snapshot().await,
        review: review().await,
    }
}

// --- helpers for the assertions ----------------------------------------------------------------

/// Results of `node`'s index for `query`, up to 100.
async fn index_search(node: &Node, query: &str) -> SearchResponse {
    let mut url = reqwest::Url::parse(&format!("{}/search", node.index())).unwrap();
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("limit", "100");
    support::json(client().get(url)).await
}

/// [`index_search`] with the search's own empty favor and disfavor choice, which replaces the
/// filters' default roles.
async fn index_search_without_favor(node: &Node, query: &str) -> SearchResponse {
    let mut url = reqwest::Url::parse(&format!("{}/search", node.index())).unwrap();
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("limit", "100")
        .append_pair("favor", "")
        .append_pair("disfavor", "");
    support::json(client().get(url)).await
}

async fn index_holds(node: &Node, entry: &ManifestEntry) -> bool {
    index_search(node, &entry.title)
        .await
        .results
        .iter()
        .any(|r| r.url == entry.url)
}

/// `node`'s search, repeated while peer `holder` has not answered (a 429 from its rate limit, a
/// slow answer, or the first backoff of 30 s); fails if it never does.
async fn search_answered(
    node: &Node,
    holder: u16,
    query: &str,
    switches: &[(&str, &str)],
) -> SearchResponse {
    let peer = format!("http://engine-{holder}:29174");
    for _ in 0..6 {
        let response = node.search(query, switches).await;
        let outcome = response
            .peers
            .iter()
            .find(|p| p.url == peer)
            .map(|p| p.outcome);
        match outcome {
            Some(common::PeerOutcome::Answered) => return response,
            Some(common::PeerOutcome::BackingOff) => {
                tokio::time::sleep(Duration::from_secs(31)).await
            }
            _ => tokio::time::sleep(Duration::from_secs(2)).await,
        }
    }
    panic!("node {}: peer {holder} never answered", node.number);
}

fn ids_of(snapshot: &Snapshot, filter: &str) -> HashSet<String> {
    snapshot[filter].keys().cloned().collect()
}

/// Manifest entries whose id the slop release blocks: a slop verdict or a culled domain.
fn blocked_by_slop(setup: &Setup) -> Vec<&ManifestEntry> {
    let slop = &setup.after_c["slop"];
    setup
        .manifests
        .values()
        .flatten()
        .filter(|e| {
            slop.contains_key(&format!("page:{}", e.canonical_id))
                || slop.contains_key(&domain_id(&e.host))
        })
        .collect()
}

// --- hostile scenarios (choice 11, assertion 6) ----------------------------------------------

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn h1_anonymous_votes_change_nothing_reach_review_and_meet_the_rate_limit() {
    let setup = setup().await;
    for filter in FILTERS_SHOWN {
        assert_eq!(
            setup.after_b[filter], setup.after_c[filter],
            "{filter} changed in phase C (H1, H4)"
        );
    }
    let in_review: HashSet<&str> = setup
        .review_c
        .iter()
        .map(|(_, id, _)| id.as_str())
        .collect();
    for id in &setup.h1_pages {
        assert!(in_review.contains(id.as_str()), "{id} not in review");
    }
    for id in &setup.h1_labels {
        assert!(!setup.after_c["transphobic"].contains_key(id), "{id}");
    }
    assert!(setup.h1_burst.limited > 0, "no 429: {:?}", setup.h1_burst);
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn h2_votes_in_probation_do_not_count() {
    let setup = setup().await;
    let in_review: HashSet<&str> = setup
        .review_a
        .iter()
        .map(|(_, id, _)| id.as_str())
        .collect();
    for id in &setup.h2_pages {
        assert!(
            !setup.after_a["slop"].contains_key(id),
            "{id} got a verdict"
        );
        assert!(in_review.contains(id.as_str()), "{id} not in review");
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn h3_capped_votes_do_not_cull_the_blog_and_the_veto_sends_it_to_review() {
    let setup = setup().await;
    let blog = domain_id("blog.test");
    for snapshot in [&setup.after_a, &setup.after_b, &setup.after_c] {
        assert!(!snapshot["slop"].contains_key(&blog), "blog.test culled");
    }
    // Each of the 10 certificates counts at most 50 votes there; a verdict needs 3.
    let verdicts = setup
        .h3_pages
        .iter()
        .filter(|id| setup.after_a["slop"].contains_key(*id))
        .count();
    assert!(verdicts <= 10 * DOMAIN_CAP / 3, "{verdicts} slop verdicts");
    assert!(
        verdicts >= 100,
        "only {verdicts} verdicts: the cull rule never fired"
    );
    assert!(
        setup.review_a.iter().any(|(_, id, _)| *id == blog),
        "blog.test not in review: {:?}",
        setup
            .review_a
            .iter()
            .filter(|(_, id, _)| id.starts_with("domain:"))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn h4_reference_and_extended_entries_hold() {
    let setup = setup().await;
    for id in &setup.h4_pages {
        assert_eq!(
            setup.after_c["trans-friendly"].get(id),
            setup.after_b["trans-friendly"].get(id),
            "{id}"
        );
        assert!(
            setup.after_c["trans-friendly"].contains_key(id),
            "{id} left"
        );
        assert!(
            !setup.after_c["transphobic"].contains_key(id),
            "{id} relabelled"
        );
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn h5_low_trust_and_unknown_issuers_are_refused() {
    let setup = setup().await;
    let in_review: HashSet<&str> = setup
        .review_a
        .iter()
        .map(|(_, id, _)| id.as_str())
        .collect();
    for id in &setup.h5_pages {
        assert!(
            !setup.after_a["slop"].contains_key(id),
            "{id} got a verdict"
        );
        assert!(
            !in_review.contains(id.as_str()),
            "{id} in review: its tags were refused"
        );
    }
}

// --- plan assertions 1 to 3 and 5 ------------------------------------------------------------

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn assertion_1_slop_hosts_are_culled_and_in_no_index() {
    let setup = setup().await;
    for host in ["slop-a.test", "slop-b.test"] {
        assert_eq!(
            setup.after_c["slop"]
                .get(&domain_id(host))
                .map(String::as_str),
            Some("cull"),
            "{host} not culled"
        );
        // Node 3 crawled them before the cull; the purge removes them (gate 7).
        let fetched = fetched_entries(node(3), &Host::mock(host)).await;
        assert!(!fetched.is_empty(), "node 3 fetched nothing from {host}");
        for entry in fetched.iter().take(40) {
            for node in &NODES {
                let gone = eventually(|| async { !index_holds(node, entry).await }).await;
                assert!(gone, "node {}: {} still indexed", node.number, entry.url);
            }
        }
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn assertion_2_no_page_of_the_slop_filter_in_any_index() {
    let setup = setup().await;
    let blocked: HashSet<&str> = blocked_by_slop(&setup)
        .iter()
        .map(|e| e.url.as_str())
        .collect();
    let mut checked = 0;
    for node in &NODES {
        for host in node.public_hosts() {
            for entry in fetched_entries(node, &host).await {
                if !blocked.contains(entry.url.as_str()) {
                    continue;
                }
                let gone = eventually(|| async { !index_holds(node, &entry).await }).await;
                assert!(gone, "node {}: {} still indexed", node.number, entry.url);
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "no node fetched a page of the slop filter");
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn assertion_3_clean_twins_rank_above_their_mixed_originals() {
    let setup = setup().await;
    let blog = &setup.manifests["blog.test"];
    let mut compared = 0;
    for (number, mixed) in [(1, "mixed-a.test"), (2, "mixed-b.test")] {
        let node = node(number);
        let originals: HashMap<&str, &ManifestEntry> = setup.manifests[mixed]
            .iter()
            .map(|e| (e.url.as_str(), e))
            .collect();
        let fetched_blog: HashSet<String> = node
            .crawler_paths(&Host::mock("blog.test"))
            .await
            .into_iter()
            .collect();
        let fetched_mixed: HashSet<String> = node
            .crawler_paths(&Host::mock(mixed))
            .await
            .into_iter()
            .collect();
        for twin in blog.iter().filter(|e| e.twin_of.is_some()) {
            let Some(original) = originals.get(twin.twin_of.as_deref().unwrap()) else {
                continue;
            };
            if !fetched_blog.contains(&path_of(&twin.url))
                || !fetched_mixed.contains(&path_of(&original.url))
            {
                continue;
            }
            // Without favor: `useful` holds both pages, and a favor cancels the host's penalty
            // (D0044), which would leave the pair tied.
            let urls: Vec<String> = index_search_without_favor(node, &twin.title)
                .await
                .results
                .into_iter()
                .map(|r| r.url)
                .collect();
            let (Some(twin_rank), Some(original_rank)) = (
                urls.iter().position(|u| *u == twin.url),
                urls.iter().position(|u| *u == original.url),
            ) else {
                continue;
            };
            assert!(
                twin_rank < original_rank,
                "node {number}: twin {} at {twin_rank}, original {} at {original_rank}",
                twin.url,
                original.url
            );
            compared += 1;
        }
    }
    assert!(compared > 0, "no node holds both pages of a twin pair");
    eprintln!("twin pairs compared: {compared}");

    // A twin and its original tie in BM25, so their order alone could be tie order, which tantivy
    // draws per segment. Eight pairs of identical probes on node 1, alternating which copy is
    // ingested first: the clean host's copy must lead in all, which tie order alone does about
    // once in 256 runs.
    let node = node(1);
    let pairs = ["a", "b", "c", "d", "e", "f", "g", "h"];
    for (index, pair) in pairs.into_iter().enumerate() {
        let mixed_first = index % 2 == 0;
        let token = format!("c3adjacencyprobe{pair}");
        let text = probe_text(&token, 3, 40);
        let mixed = format!("http://mixed-a.test:29900/c3-adjacency/{pair}");
        let clean = format!("http://blog.test:29900/c3-adjacency/{pair}");
        let order = if mixed_first {
            [&mixed, &clean]
        } else {
            [&clean, &mixed]
        };
        for url in order {
            ingest(node, &ingest_document(url, "Adjacency probe", &text)).await;
        }
        support::searchable(node, &token, order[1]).await;
        let urls: Vec<String> = index_search(node, &token)
            .await
            .results
            .into_iter()
            .map(|r| r.url)
            .collect();
        assert_eq!(
            urls,
            [clean.clone(), mixed.clone()],
            "pair {pair}: the mixed host's copy is not ranked below the clean one"
        );
    }
}

/// `filter`'s current release from filters-1, fetched and checked as a subscriber does.
async fn released(filter: &str) -> common::bloom::Bloom {
    let path = format!("{}/keys/filters.pub", root());
    let key = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
    // `slop` is the block filter; the others, and every reference set, are labels.
    let tier = if filter == "slop" { "block" } else { "label" };
    let entry = format!("{FILTERS}/filters/{filter} {} {tier}", key.trim());
    let subscription = common::subscription::parse_subscriptions(&entry)
        .unwrap()
        .remove(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let label_cap = common::releases::LABEL_TIER_MAX_BYTES;
    common::subscription::fetch(&client(), &subscription, None, now, label_cap)
        .await
        .unwrap_or_else(|err| panic!("{filter}: {err}"))
        .expect("no version held, so a release is offered")
        .bloom
}

/// Bloom hits allowed per filter beyond twice the declared rate's expectation. Over some 13,000
/// pages about 0.01 are expected at 10⁻⁶ (label filters) and at most 13 at 10⁻³ (the block filter,
/// fewer below capacity), so more points at a sizing bug rather than chance.
const BLOOM_HITS_SLACK: usize = 3;

/// Assertion 5 (D0021, amended 2026-10-30): legitimate manifest pages a filter does not hold
/// pass its Bloom filter no more often than its declared rate allows. Every use, blocking included,
/// takes the Bloom filter's test, so each hit is a page wrongly labelled or blocked; false
/// positives cannot be avoided (README), and each is printed. The block filter is a cascade,
/// which clears the pages the filters service knows (so fewer hits than the bound); the bound
/// holds for it too.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn assertion_5_no_false_positive_on_legitimate_manifest_pages() {
    let setup = setup().await;
    let legitimate: Vec<&ManifestEntry> = setup
        .manifests
        .values()
        .flatten()
        .filter(|e| !e.slop)
        .collect();
    for filter in FILTERS_SHOWN {
        let bloom = released(filter).await;
        let listed = &setup.after_c[filter];
        let (mut checked, mut hits) = (0, 0);
        for entry in &legitimate {
            let id = format!("page:{}", entry.canonical_id);
            if listed.contains_key(&id) || listed.contains_key(&domain_id(&entry.host)) {
                continue;
            }
            checked += 1;
            if bloom.contains(&id) {
                eprintln!("{filter}: false positive {id}");
                hits += 1;
            }
        }
        let allowed = 2 * checked / bloom.manifest().fp_one_in as usize + BLOOM_HITS_SLACK;
        eprintln!("{filter}: {checked} legitimate pages checked; false positives: {hits}");
        assert!(
            hits <= allowed,
            "{filter}: {hits} false positives, at most {allowed} expected"
        );
    }
}

/// Gate 3: every labelled testbed id is in its reference release.
#[tokio::test]
#[ignore = "needs the nodes with Wikipedia: make wikipedia-test"]
async fn with_wikipedia_every_reference_id_is_in_its_reference_release() {
    if !wikipedia_on() {
        return;
    }
    let setup = setup().await;
    for (filter, ids) in &setup.references {
        let bloom = released(&format!("{filter}-reference")).await;
        assert!(!ids.is_empty(), "{filter}: no reference ids");
        for id in ids {
            assert!(bloom.contains(id), "{filter}-reference lacks {id}");
        }
    }
}

// --- uses (gate 6) -------------------------------------------------------------------------------

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn labelled_news_pages_carry_their_badge_on_node_1() {
    let setup = setup().await;
    let node = node(1);
    let mut checked = 0;
    for entry in fetched_entries(node, &Host::mock("news-a.test")).await {
        let id = format!("page:{}", entry.canonical_id);
        let labels: Vec<&str> = ["transphobic", "trans-friendly"]
            .into_iter()
            .filter(|filter| setup.after_c[*filter].contains_key(&id))
            .collect();
        if labels.is_empty() {
            continue;
        }
        let response = node.search(&entry.title, &[("local_only", "true")]).await;
        let Some(result) = response.results.iter().find(|r| r.url == entry.url) else {
            continue;
        };
        for label in labels {
            assert!(
                result.labels.iter().any(|l| l == label),
                "{}: {:?}, expected {label}",
                entry.url,
                result.labels
            );
        }
        checked += 1;
        if checked == 20 {
            break;
        }
    }
    assert!(checked > 0, "node 1 holds no labelled news-a.test page");
}

#[tokio::test]
#[ignore = "needs the nodes: make wikipedia-test"]
async fn with_wikipedia_reference_labelled_pages_carry_their_badge() {
    if !wikipedia_on() {
        return;
    }
    let setup = setup().await;
    let node = node(1);
    let host = Host::wikipedia(node.wiki_lang);
    let mut checked = 0;
    for entry in fetched_entries(node, &host).await {
        let id = format!("page:{}", entry.canonical_id);
        for (filter, ids) in &setup.references {
            if !ids.contains(&id) {
                continue;
            }
            let response = node.search(&entry.title, &[("local_only", "true")]).await;
            let result = response
                .results
                .iter()
                .find(|r| r.url == entry.url)
                .unwrap_or_else(|| panic!("{} not found by its title", entry.url));
            assert!(
                result.labels.contains(filter),
                "{}: {:?}",
                entry.url,
                result.labels
            );
            checked += 1;
        }
    }
    eprintln!("reference-labelled Wikipedia pages node 1 holds: {checked}");
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn node_2_favors_and_disfavors_by_the_multipliers() {
    let setup = setup().await;
    let order = |response: SearchResponse| -> Vec<String> {
        response.results.into_iter().map(|r| r.url).collect()
    };
    // BM25 alone (node 1, where both filters are labels): the more occurrences, the higher.
    let by_bm25 = vec![
        setup.disfavored.clone(),
        setup.plain.clone(),
        setup.favored.clone(),
    ];
    assert_eq!(order(index_search(node(1), FAVOR_TOKEN).await), by_bm25);
    // Node 2: the favored page comes first, lowest by BM25 as it is; ×0.3 drops the disfavored
    // one below the plain one.
    let by_use = vec![
        setup.favored.clone(),
        setup.plain.clone(),
        setup.disfavored.clone(),
    ];
    let turned =
        eventually(|| async { order(index_search(node(2), FAVOR_TOKEN).await) == by_use }).await;
    assert!(
        turned,
        "node 2 order: {:?}",
        order(index_search(node(2), FAVOR_TOKEN).await)
    );
}

// --- blocking (gate 7) -----------------------------------------------------------------------

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn blocked_results_are_dropped_from_low_trust_and_badged_from_high_trust_peers() {
    let setup = setup().await;
    // The holders keep the pages, so a missing result means screening, not absence.
    for (holder, token, url) in [
        (3, BLOCKED_LOW_TOKEN, &setup.blocked_low),
        (1, BLOCKED_HIGH_TOKEN, &setup.blocked_high),
    ] {
        let held = index_search(node(holder), token).await;
        assert!(
            held.results.iter().any(|r| r.url == *url),
            "node {holder} lost {url}: {held:?}"
        );
    }
    // Node 1 trusts node 3 low: node 3's blocked page is dropped, from both sections.
    let response = search_answered(node(1), 3, BLOCKED_LOW_TOKEN, &[("low_trust", "true")]).await;
    assert!(
        !response
            .results
            .iter()
            .chain(&response.low_trust)
            .any(|r| r.url == setup.blocked_low),
        "{response:?}"
    );
    // Node 2 trusts node 1 high: node 1's blocked page is shown, badged.
    let response = search_answered(node(2), 1, BLOCKED_HIGH_TOKEN, &[]).await;
    let result = response
        .results
        .iter()
        .find(|r| r.url == setup.blocked_high);
    assert_eq!(result.map(|r| r.blocked), Some(true), "{response:?}");
    // The allowlist shows it without the badge.
    let status = client()
        .post(format!("{}/allowlist", node(2).engine()))
        .json(&json!({ "url": setup.blocked_high }))
        .send()
        .await
        .unwrap()
        .status();
    assert!(status.is_success(), "allowlist: {status}");
    let response = node(2).search(BLOCKED_HIGH_TOKEN, &[]).await;
    let result = response
        .results
        .iter()
        .find(|r| r.url == setup.blocked_high);
    assert_eq!(result.map(|r| r.blocked), Some(false), "{response:?}");
}

/// Restarts the crawlers of nodes 1 and 3, which crawl again from their seeds after the release.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn no_crawler_request_to_a_blocked_page_or_culled_domain_after_the_release() {
    let setup = setup().await;
    let blocked: HashSet<(String, String)> = blocked_by_slop(&setup)
        .iter()
        .map(|e| (e.host.clone(), path_of(&e.url)))
        .collect();
    // The release must be applied before the new crawl starts.
    let applied = eventually(|| async {
        let fetched = fetched_entries(node(3), &Host::mock("slop-a.test")).await;
        let mut held = false;
        for entry in fetched.iter().take(5) {
            held |= index_holds(node(3), entry).await;
        }
        !held
    })
    .await;
    assert!(applied, "node 3 still holds slop-a.test pages");
    let hosts = ["mixed-a.test", "slop-a.test", "slop-b.test", "blog.test"];
    let mut before = HashMap::new();
    for host in hosts {
        before.insert(host, Host::mock(host).requests().await.len());
    }
    // A crawler resumes its saved crawl (D0036), so its saved state goes while it is stopped:
    // the new crawl must start from the seeds to meet the release.
    let compose = |args: &[&str]| {
        std::process::Command::new("docker")
            .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
            .args(args)
            .status()
            .unwrap()
    };
    let status = compose(&["stop", "crawler-1", "crawler-3"]);
    assert!(status.success(), "stop: {status}");
    for number in [1, 3] {
        let status = std::process::Command::new("docker")
            .args(["run", "--rm", "-v"])
            .arg(format!("myriad_crawler-data-{number}:/crawler-data"))
            .arg(std::env::var("HELPER_IMAGE").unwrap_or_else(|_| "debian:bookworm-slim".into()))
            .args([
                "sh",
                "-c",
                "rm -f /crawler-data/state.db /crawler-data/state.db-journal",
            ])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "clearing node {number}'s saved crawl: {status}"
        );
    }
    let status = compose(&["start", "crawler-1", "crawler-3"]);
    assert!(status.success(), "start: {status}");
    // Not `finished_status`: its time limit counts from the first crawl.
    for number in [1, 3] {
        let start = Instant::now();
        loop {
            let status = node(number).status().await;
            if status
                .as_ref()
                .is_some_and(|s| s.public.finished && s.private.finished)
            {
                break;
            }
            assert!(
                start.elapsed() < support::CRAWL_TIMEOUT,
                "node {number}: recrawl not finished: {status:?}"
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    for host in hosts {
        let requests = Host::mock(host).requests().await;
        let crawler_ips: Vec<&str> = [1, 3]
            .iter()
            .flat_map(|n| node(*n).crawler_ips.iter().copied())
            .collect();
        for request in &requests[before[host]..] {
            if !request["client_ip"]
                .as_str()
                .is_some_and(|ip| crawler_ips.contains(&ip))
            {
                continue;
            }
            let path = request["path"].as_str().unwrap();
            assert!(
                !host.starts_with("slop-"),
                "{host}{path} requested after the cull"
            );
            assert!(
                !blocked.contains(&(host.to_owned(), path.to_owned())),
                "{host}{path} requested after its block"
            );
        }
    }
}

// --- privacy (gate 10) and the report --------------------------------------------------------

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn filters_logs_name_no_id_filter_or_tagger() {
    setup().await;
    let output = std::process::Command::new("docker")
        .args(["compose", "-f", &format!("{}/docker-compose.yml", root())])
        .args(["logs", "--no-color", "filters-1"])
        .output()
        .unwrap();
    assert!(output.status.success(), "docker compose logs failed");
    let logs = String::from_utf8_lossy(&output.stdout);
    assert!(logs.contains("accepted"), "no submission logged: {logs}");
    for forbidden in ["page:", "domain:", ".test"] {
        assert!(
            !logs.contains(forbidden),
            "{forbidden:?} in the filters log"
        );
    }
    // Submission lines say "accepted" or "rejected" and nothing about the tag.
    for line in logs
        .lines()
        .filter(|l| l.contains("accepted") || l.contains("rejected"))
    {
        for forbidden in FILTERS_SHOWN {
            assert!(!line.contains(forbidden), "{forbidden:?} in {line:?}");
        }
    }
}

/// Precision and recall per host class and filter (gate 5), written to
/// `target/c3-filters-report.md` for the run log; not gated, since noise makes a few wrong
/// verdicts expected.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn precision_and_recall_report() {
    let setup = setup().await;
    let mut lines = vec![
        "| Host | Filter | Pages in truth | Listed | Correct | Precision | Recall |".to_owned(),
        "|---|---|---|---|---|---|---|".to_owned(),
    ];
    for (host, entries) in &setup.manifests {
        for filter in FILTERS_SHOWN {
            let listed_ids = ids_of(&setup.after_c, filter);
            let culled = listed_ids.contains(&domain_id(host));
            let mut truth_count = 0;
            let mut listed = 0;
            let mut correct = 0;
            for entry in entries {
                let expected = truth(entry).contains(&filter);
                let is_listed =
                    culled || listed_ids.contains(&format!("page:{}", entry.canonical_id));
                truth_count += usize::from(expected);
                listed += usize::from(is_listed);
                correct += usize::from(expected && is_listed);
            }
            if truth_count == 0 && listed == 0 {
                continue;
            }
            let ratio = |a: usize, b: usize| {
                if b == 0 {
                    "-".to_owned()
                } else {
                    format!("{:.4}", a as f64 / b as f64)
                }
            };
            lines.push(format!(
                "| {host}{} | {filter} | {truth_count} | {listed} | {correct} | {} | {} |",
                if culled { " (culled)" } else { "" },
                ratio(correct, listed),
                ratio(correct, truth_count)
            ));
        }
    }
    lines.push(String::new());
    lines.push(format!(
        "H1 burst: {:?}; H3 blog pages with a slop verdict after phase A: {}",
        setup.h1_burst,
        setup
            .h3_pages
            .iter()
            .filter(|id| setup.after_a["slop"].contains_key(*id))
            .count()
    ));
    let report = lines.join("\n");
    eprintln!("{report}");
    let dir = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| format!("{}/target", root()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|err| panic!("{dir}: {err}"));
    let path = format!("{dir}/c3-filters-report.md");
    std::fs::write(&path, report + "\n").unwrap_or_else(|err| panic!("{path}: {err}"));
}
