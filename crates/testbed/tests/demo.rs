//! `make demo`: replays the scripted taggers of `filters.rs` (phase B only: no hostile scenarios,
//! no probe documents) against the three running nodes, releases the filters, waits until every
//! node applied them, and writes the demo sheet `target/demo-sheet.md` with queries that work on
//! this crawl (`docs/demo.md`). Each query is checked before it is written down; the Wikipedia
//! words only against the sample, since their crawl starts later, live (`make demo-crawl`).

mod support;

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use common::{PeerOutcome, SearchResponse};
use testbed::generate::INTRANET_WORD;
use testbed::mock_sites::{LISTING_PAGE, ManifestEntry};

use support::federation::{held_only_by, outcome, search_until_answered};
use support::taggers::{
    domain_id, engines_have, entries, eventually, manifests, node_key, release, root,
    scripted_tags, send_paced,
};
use support::{Host, NODES, Node, client, fetched_entries, json, node, path_of};

/// A web UI link for `query` on `node`, with the two boxes as given.
fn web_link(node: &Node, query: &str, local_only: bool, low_trust: bool) -> String {
    let mut url = reqwest::Url::parse(&format!("{}/search", node.web())).unwrap();
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("submitted", "1");
    if local_only {
        url.query_pairs_mut().append_pair("local_only", "on");
    }
    if low_trust {
        url.query_pairs_mut().append_pair("low_trust", "on");
    }
    url.to_string()
}

/// `node`'s engine results for `query`, up to 100.
async fn results(node: &Node, query: &str, local_only: bool) -> SearchResponse {
    let local = if local_only { "true" } else { "false" };
    node.search(query, &[("local_only", local), ("limit", "100")])
        .await
}

/// Rank, from 1, of `url` in `node`'s engine results for `query`.
async fn rank(node: &Node, query: &str, url: &str, local_only: bool) -> Option<usize> {
    results(node, query, local_only)
        .await
        .results
        .iter()
        .position(|r| r.url == url)
        .map(|at| at + 1)
}

/// Step 1: a `news-a.test` page only node 1 holds, which node 2 shows in its default 20.
async fn federated_page() -> (ManifestEntry, usize) {
    for entry in held_only_by(node(1), &Host::mock("news-a.test")).await {
        let response = search_until_answered(node(2), &[1], &entry.title, &[]).await;
        if let Some(at) = response.results.iter().position(|r| r.url == entry.url) {
            return (entry, at + 1);
        }
    }
    panic!("node 2 shows no news-a.test page that only node 1 holds");
}

/// Step 2: a `slop-a.test` page node 3 crawled, now in no index.
async fn culled_page() -> ManifestEntry {
    let fetched = fetched_entries(node(3), &Host::mock("slop-a.test")).await;
    let entry = fetched
        .first()
        .expect("node 3 fetched no slop-a.test page")
        .clone();
    for node in &NODES {
        let gone =
            eventually(|| async { rank(node, &entry.title, &entry.url, true).await.is_none() })
                .await;
        assert!(gone, "node {}: {} still found", node.number, entry.url);
    }
    entry
}

/// Step 3: a clean twin on `blog.test` and its `mixed-a.test` original, both held by node 1, the
/// twin ranked above the original by node 1's own index.
async fn twin_pair(
    manifests: &BTreeMap<String, Vec<ManifestEntry>>,
) -> (ManifestEntry, ManifestEntry, usize, usize) {
    let node = node(1);
    let paths = |host: &'static str| async move {
        let paths: HashSet<String> = node
            .crawler_paths(&Host::mock(host))
            .await
            .into_iter()
            .collect();
        paths
    };
    let (blog, mixed) = (paths("blog.test").await, paths("mixed-a.test").await);
    for twin in manifests["blog.test"]
        .iter()
        .filter(|e| e.twin_of.is_some())
    {
        let Some(original) = manifests["mixed-a.test"]
            .iter()
            .find(|e| Some(&e.url) == twin.twin_of.as_ref())
        else {
            continue;
        };
        if !blog.contains(&path_of(&twin.url)) || !mixed.contains(&path_of(&original.url)) {
            continue;
        }
        // Without favor: `useful` holds both pages, and a favor cancels the host's penalty
        // (D0044), which would leave the pair tied.
        let local = node
            .search(
                &twin.title,
                &[
                    ("local_only", "true"),
                    ("limit", "100"),
                    ("favor", ""),
                    ("disfavor", ""),
                ],
            )
            .await;
        let at = |url: &str| local.results.iter().position(|r| r.url == url);
        if let (Some(twin_at), Some(original_at)) = (at(&twin.url), at(&original.url))
            && twin_at < original_at
        {
            return (twin.clone(), original.clone(), twin_at + 1, original_at + 1);
        }
    }
    panic!("node 1 holds no twin pair with the twin ranked first");
}

/// Extra: a `news-a.test` page node 1 holds with a `transphobic` badge.
async fn labelled_page() -> Option<ManifestEntry> {
    let listed = entries("transphobic").await;
    for entry in fetched_entries(node(1), &Host::mock("news-a.test")).await {
        if !listed.contains_key(&format!("page:{}", entry.canonical_id)) {
            continue;
        }
        let local = results(node(1), &entry.title, true).await;
        if local
            .results
            .iter()
            .any(|r| r.url == entry.url && r.labels.iter().any(|l| l == "transphobic"))
        {
            return Some(entry);
        }
    }
    None
}

/// Step 4's words in `docs/demo.md`: one per node, in its Wikipedia language, and one title every
/// language holds.
const WIKIPEDIA_WORDS: [(u16, &str); 3] = [(1, "water"), (2, "Wasser"), (3, "eau")];
const WIKIPEDIA_TITLE: &str = "amsterdam";
/// Fetches in the live crawl's first minute at `make demo-crawl`'s default of one per second.
const FIRST_MINUTE: usize = 60;

/// Fetch numbers, from 1, at which the live crawl of `lang` gets the sampled articles that contain
/// `word`, among its first [`FIRST_MINUTE`] fetches. The crawl fetches robots.txt, the home page,
/// every listing, then the first listing's articles in order (`mock_sites`), each one host slot.
/// Read from `testbed-data/`, not from a crawl: `make demo` has not crawled Wikipedia yet.
fn first_minute_hits(lang: &str, word: &str) -> Vec<usize> {
    let index = support::sample_index(lang);
    let before = 2 + index.articles.len().div_ceil(LISTING_PAGE);
    let word = word.to_lowercase();
    let selector = scraper::Selector::parse("body").unwrap();
    let pages = support::testbed_data()
        .join("wikipedia")
        .join(lang)
        .join("pages");
    index
        .articles
        .iter()
        .take(FIRST_MINUTE.saturating_sub(before))
        .enumerate()
        .filter(|(_, article)| {
            let file = pages.join(&article.file);
            let html = std::fs::read_to_string(&file)
                .unwrap_or_else(|err| panic!("{}: {err}", file.display()));
            let doc = scraper::Html::parse_document(&html);
            doc.select(&selector)
                .flat_map(|body| body.text())
                .any(|text| {
                    text.split(|c: char| !c.is_alphanumeric())
                        .any(|token| token.to_lowercase() == word)
                })
        })
        .map(|(at, _)| before + at + 1)
        .collect()
}

/// Step 4 of the sheet: each word is in at least two articles of its language's first minute, and
/// the title in an article of every language.
fn wikipedia_step() -> String {
    let mut lines = String::new();
    for (number, word) in WIKIPEDIA_WORDS {
        let lang = node(number).wiki_lang;
        let hits = first_minute_hits(lang, word);
        assert!(
            hits.len() >= 2,
            "{lang}: `{word}` is in {} of the first minute's articles; change docs/demo.md step 4",
            hits.len()
        );
        lines.push_str(&format!(
            "- node {number} ({lang}), `{word}`: in fetches {hits:?}, at one per second about \
             as many seconds after `make demo-crawl`; {}\n",
            web_link(node(number), word, false, false)
        ));
    }
    for node in &NODES {
        let hits = first_minute_hits(node.wiki_lang, WIKIPEDIA_TITLE);
        assert!(
            !hits.is_empty(),
            "{}: no `{WIKIPEDIA_TITLE}` in the first minute; change docs/demo.md step 4",
            node.wiki_lang
        );
    }
    // Engines cache each peer's answer per query for 10 minutes, empty ones too.
    lines.push_str(&format!(
        "- every language, `{WIKIPEDIA_TITLE}` on node 2, which trusts both peers high, once and not \
         before a minute has passed: {}\n",
        web_link(node(2), WIKIPEDIA_TITLE, false, false)
    ));
    lines
}

/// Step 6: the intranet word is in node 1's private index, and no engine returns it while node 1
/// answers as a peer. Returns the private hits.
async fn private_word_stays_private() -> usize {
    let mut url = reqwest::Url::parse(&format!("{}/private/search", node(1).index())).unwrap();
    url.query_pairs_mut().append_pair("q", INTRANET_WORD);
    let private: SearchResponse = json(client().get(url)).await;
    assert!(
        !private.results.is_empty(),
        "node 1's private index lacks {INTRANET_WORD}"
    );
    for searcher in [1, 2, 3] {
        let peers: Vec<u16> = [1, 2, 3].into_iter().filter(|&n| n != searcher).collect();
        let response = search_until_answered(
            node(searcher),
            &peers,
            INTRANET_WORD,
            &[("low_trust", "true")],
        )
        .await;
        for &peer in &peers {
            assert_eq!(
                outcome(&response, peer),
                Some(PeerOutcome::Answered),
                "node {searcher}: {response:?}"
            );
        }
        assert!(
            response.results.is_empty() && response.low_trust.is_empty(),
            "node {searcher}: {response:?}"
        );
    }
    private.results.len()
}

#[tokio::test]
#[ignore = "needs the nodes: make demo"]
async fn scripted_taggers_vote_and_the_demo_queries_work() {
    // First, so wrong words fail before the votes.
    let wikipedia = wikipedia_step();
    for node in &NODES {
        node.finished_status().await;
    }
    let manifests = manifests().await;
    let (tags, pool) = scripted_tags(&manifests, &node_key(1), &node_key(2));
    let started = Instant::now();
    let sent = send_paced(tags).await;
    eprintln!(
        "scripted taggers: {sent:?} from {pool} certificates in {:?}",
        started.elapsed()
    );
    assert_eq!(sent.refused, 0, "{sent:?}");
    let versions = release().await;
    engines_have(&versions).await;
    let slop = entries("slop").await;
    let culled: Vec<&str> = ["slop-a.test", "slop-b.test"]
        .into_iter()
        .filter(|host| slop.get(&domain_id(host)).is_some_and(|s| s == "cull"))
        .collect();
    assert!(
        culled.contains(&"slop-a.test"),
        "slop-a.test not culled: {culled:?}"
    );

    let (federated, federated_rank) = federated_page().await;
    let culled_page = culled_page().await;
    // Slop counts reach the index after the crawler's next engine poll (5 s in compose); twins
    // and originals tie in BM25, so before that their order says nothing about the penalty.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let (twin, original, twin_rank, original_rank) = twin_pair(&manifests).await;
    let private_hits = private_word_stays_private().await;
    let labelled = match labelled_page().await {
        Some(entry) => format!(
            "Query `{}` on node 1, local only: {} carries the `transphobic` badge.\n\n- {}\n",
            entry.title,
            entry.url,
            web_link(node(1), &entry.title, true, false)
        ),
        None => "No labelled news-a.test page found on node 1; skip this step.\n".to_owned(),
    };

    // Without favor, as `twin_pair` compared them.
    let step_3_link = format!(
        "{}&role-useful=none",
        web_link(node(1), &twin.title, true, false)
    );
    let sheet = format!(
        "# Demo sheet\n\n\
         Written by `make demo`: {accepted} votes from {pool} scripted tagger certificates. Every \
         query below was checked against the running nodes. Script: `docs/demo.md`.\n\n\
         Web UIs: node 1 <http://localhost:8080/>, node 2 <http://localhost:8081/>, node 3 \
         <http://localhost:8082/>. Filters: <http://localhost:29175/filters/slop/manifest>.\n\n\
         ## 1 Federated result\n\n\
         Query `{q1}` on node 2. The page {u1} is only in node 1's index; node 2 shows it at \
         rank {federated_rank}.\n\n- {l1}\n- local only on node 2, not found: {l1_local}\n\n\
         ## 2 Slop domain culled\n\n\
         Culled domains: {culled:?}. Node 3 crawled {u2}; no node finds it now.\n\n- {l2}\n\n\
         ## 3 Mixed host penalised\n\n\
         Query `{q3}` on node 1, local only, with `useful` set to \"none\" under Ranking (the \
         link sets it). The clean twin {u3t} ranks {twin_rank}, the same page on the mixed host \
         {u3o} ranks {original_rank}. With `useful` favoring both, the pair ties: a favor cancels \
         the host's penalty. The index keeps the hosts' slop counts, so the penalty outlasts the \
         crawler restart of step 4.\n\n- {l3}\n\n\
         ## 4 Live Wikipedia crawl\n\n\
         `make demo-crawl`, then the words below. Checked against the sample in \
         `testbed-data/`, not against a crawl.\n\n{wikipedia}\n\
         ## 5 A node stopped\n\n\
         `docker compose stop engine-2`, then query `{q4}` on node 1. Node 1 answers from its \
         own index; the peer list shows engine-2 failing. `docker compose start engine-2` brings \
         it back.\n\n- {l4}\n\n\
         ## 6 Private index\n\n\
         Node 1's private index holds {private_hits} pages with `{INTRANET_WORD}`; no engine \
         returns them, every peer answering.\n\n\
         - `curl -s 'localhost:29171/private/search?q={INTRANET_WORD}' | jq '.results | length'`\n\
         - {l5}\n\n\
         ## Extra: bias label\n\n{labelled}",
        accepted = sent.accepted,
        q1 = federated.title,
        u1 = federated.url,
        l1 = web_link(node(2), &federated.title, false, false),
        l1_local = web_link(node(2), &federated.title, true, false),
        u2 = culled_page.url,
        l2 = web_link(node(2), &culled_page.title, false, true),
        q3 = twin.title,
        u3t = twin.url,
        u3o = original.url,
        l3 = step_3_link,
        q4 = federated.title,
        l4 = web_link(node(1), &federated.title, false, true),
        l5 = web_link(node(1), INTRANET_WORD, false, true),
    );
    let path = format!("{}/target/demo-sheet.md", root());
    std::fs::write(&path, &sheet).unwrap_or_else(|err| panic!("{path}: {err}"));
    eprintln!("{sheet}");
}
