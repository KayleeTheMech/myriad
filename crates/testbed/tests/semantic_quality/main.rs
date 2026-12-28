//! Stage 1 of `docs/design-semantic-search.md` (`make search-quality SEMANTIC=1`): the known-item
//! measurement of `make search-quality` for lexical search (the index service, started as a local
//! process on 127.0.0.1) next to a static embedding model and their reciprocal rank fusion, per
//! language on the sampled Wikipedia corpus (`target/search-corpus`). Ignored: it needs the
//! corpus, the model under `testbed-data/models/` and a built `index` binary; it skips with a
//! message when one is missing. Measurement only: nothing here is used by a service.

mod model;
mod paraphrase;

use std::collections::HashMap;
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use common::{IngestDocument, SearchResponse};
use model::{LEAD_TOKENS, StaticModel};

const LIMIT: usize = 100;
/// Other titles a one-word title's word must be in to count as shared (as `index/src/quality.rs`).
const SHARED: usize = 3;
/// Reciprocal rank fusion constant (design-semantic-search.md section 3).
const RRF_K: f64 = 60.0;
const METHODS: [&str; 5] = [
    "lexical",
    "semantic lead",
    "semantic full",
    "RRF lex+lead",
    "RRF lex+full",
];

#[derive(Deserialize)]
struct Line {
    query: String,
    document: IngestDocument,
}

#[derive(Default, Clone)]
struct Tally {
    queries: usize,
    first: usize,
    top10: usize,
    /// Queries whose page is anywhere in the top `LIMIT`.
    listed: usize,
    reciprocal: f64,
}

impl Tally {
    fn add(&mut self, rank: Option<usize>) {
        self.queries += 1;
        if let Some(rank) = rank {
            self.listed += 1;
            self.first += usize::from(rank == 1);
            self.top10 += usize::from(rank <= 10);
            self.reciprocal += 1.0 / rank as f64;
        }
    }

    fn line(&self, name: &str) -> String {
        let share = |n: usize| 100.0 * n as f64 / self.queries.max(1) as f64;
        format!(
            "{name:<34} {:>6} queries  rank 1 {:>5.1} %  top 10 {:>5.1} %  top {LIMIT} {:>5.1} %  MRR@{LIMIT} {:.3}",
            self.queries,
            share(self.first),
            share(self.top10),
            share(self.listed),
            self.reciprocal / self.queries.max(1) as f64
        )
    }
}

/// One query: its text, the page it should find, and the title classes it belongs to (all
/// unique titles, one-word titles, one-word titles with a shared word; topic queries: none).
struct Query {
    text: String,
    target: usize,
    set: &'static str,
    classes: [bool; 3],
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name).map_or(default, PathBuf::from)
}

/// Resident memory of a process in MB, from `ps` (macOS and Linux).
fn rss_mb(pid: u32) -> f64 {
    Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .map_or(f64::NAN, |kb| kb / 1024.0)
}

/// The index service as a local process, killed on drop.
struct IndexProcess {
    child: Child,
    base: String,
    _dir: tempfile::TempDir,
}

impl Drop for IndexProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_index(binary: &Path) -> IndexProcess {
    let dir = tempfile::tempdir().unwrap();
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let child = Command::new(binary)
        .env("MYRIAD_DATA_DIR", dir.path())
        .env("MYRIAD_BIND", format!("127.0.0.1:{port}"))
        .env("MYRIAD_DID_YOU_MEAN", "false")
        .env("MYRIAD_INDEX_COMMIT_INTERVAL_MS", "500")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let node = IndexProcess {
        child,
        base: format!("http://127.0.0.1:{port}"),
        _dir: dir,
    };
    for _ in 0..100 {
        if reqwest::get(format!("{}/health", node.base))
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return node;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the index did not start");
}

/// Lexical top-`LIMIT` document numbers per query, with ingest and query timings printed.
async fn lexical(
    binary: &Path,
    lang: &str,
    lines: &[Line],
    url_to_doc: &HashMap<&str, usize>,
    queries: &[Query],
) -> Vec<Vec<usize>> {
    let node = start_index(binary).await;
    let client = reqwest::Client::new();
    let started = Instant::now();
    for line in lines {
        let status = client
            .post(format!("{}/documents", node.base))
            .json(&line.document)
            .send()
            .await
            .unwrap()
            .status();
        assert!(status.is_success(), "ingest: {status}");
    }
    loop {
        let pages = client
            .get(format!("{}/stats", node.base))
            .send()
            .await
            .unwrap()
            .json::<common::IndexStats>()
            .await
            .unwrap()
            .pages;
        if pages as usize >= lines.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let ingest = started.elapsed();
    let mut found = Vec::new();
    let started = Instant::now();
    for query in queries {
        let mut url = reqwest::Url::parse(&format!("{}/search", node.base)).unwrap();
        url.query_pairs_mut()
            .append_pair("q", &query.text)
            .append_pair("limit", &LIMIT.to_string());
        let response: SearchResponse = client.get(url).send().await.unwrap().json().await.unwrap();
        found.push(
            response
                .results
                .iter()
                .filter_map(|r| url_to_doc.get(r.url.as_str()).copied())
                .collect(),
        );
    }
    let search = started.elapsed();
    eprintln!(
        "{lang} lexical cost: ingest {} pages in {:.1} s ({:.1} ms/page, wall clock over HTTP, \
         commits included); {} queries in {:.1} s ({:.2} ms/query over HTTP); index process RSS \
         {:.0} MB",
        lines.len(),
        ingest.as_secs_f64(),
        ingest.as_secs_f64() * 1000.0 / lines.len() as f64,
        queries.len(),
        search.as_secs_f64(),
        search.as_secs_f64() * 1000.0 / queries.len() as f64,
        rss_mb(node.child.id())
    );
    found
}

/// The titles' and topics' queries of one language, as `index/src/quality.rs` builds them (same
/// seeded sample, `MYRIAD_QUALITY_TOPICS` pages, default 500).
fn queries(lines: &[Line]) -> Vec<Query> {
    let mut titles: HashMap<String, usize> = HashMap::new();
    let mut in_titles: HashMap<String, usize> = HashMap::new();
    for line in lines {
        *titles.entry(line.query.to_lowercase()).or_default() += 1;
        let mut seen = words(&line.query);
        seen.dedup();
        for word in seen {
            *in_titles.entry(word).or_default() += 1;
        }
    }
    let mut out = Vec::new();
    for (target, line) in lines.iter().enumerate() {
        if titles[&line.query.to_lowercase()] > 1 {
            continue;
        }
        let one = words(&line.query);
        out.push(Query {
            text: line.query.clone(),
            target,
            set: "title",
            classes: [
                true,
                one.len() == 1,
                one.len() == 1 && in_titles[&one[0]] > SHARED,
            ],
        });
    }

    let size: usize = std::env::var("MYRIAD_QUALITY_TOPICS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(500);
    let lead_words = |line: &Line| -> Vec<String> {
        let mut seen = words(&line.document.snippet_text);
        seen.sort();
        seen.dedup();
        seen
    };
    let mut df: HashMap<String, usize> = HashMap::new();
    for line in lines {
        for word in lead_words(line) {
            *df.entry(word).or_default() += 1;
        }
    }
    let mut pool: Vec<usize> = (0..lines.len()).collect();
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    for i in (1..pool.len()).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        pool.swap(i, (state >> 33) as usize % (i + 1));
    }
    let mut taken = 0;
    for &at in &pool {
        if taken == size {
            break;
        }
        let line = &lines[at];
        let title = words(&line.query);
        let mut rare: Vec<(usize, String)> = lead_words(line)
            .into_iter()
            .filter(|w| w.chars().count() >= 5 && !w.chars().any(char::is_numeric))
            .filter(|w| !title.contains(w) && df[w] >= 2)
            .map(|w| (df[&w], w))
            .collect();
        rare.sort();
        let Some(title_word) = title.iter().find(|w| w.chars().count() >= 4) else {
            continue;
        };
        if rare.len() < 2 {
            continue;
        }
        taken += 1;
        for (set, text) in [
            ("topic, lead words", format!("{} {}", rare[0].1, rare[1].1)),
            ("topic, title+lead", format!("{title_word} {}", rare[0].1)),
        ] {
            out.push(Query {
                text,
                target: at,
                set,
                classes: [false; 3],
            });
        }
    }
    out
}

/// The `LIMIT` best documents by dot product, best first.
fn top(scores: &mut [f32]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    let cut = LIMIT.min(order.len());
    order.select_nth_unstable_by(cut - 1, |&a, &b| scores[b].total_cmp(&scores[a]));
    order.truncate(cut);
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    order
}

fn scan(docs: &[f32], dim: usize, query: &[f32], scores: &mut Vec<f32>) -> Vec<usize> {
    scores.clear();
    scores.extend(
        docs.chunks_exact(dim)
            .map(|doc| doc.iter().zip(query).map(|(a, b)| a * b).sum::<f32>()),
    );
    top(scores)
}

fn fuse(lists: [&[usize]; 2]) -> Vec<usize> {
    let mut score: HashMap<usize, f64> = HashMap::new();
    for list in lists {
        for (i, &doc) in list.iter().enumerate() {
            *score.entry(doc).or_default() += 1.0 / (RRF_K + (i + 1) as f64);
        }
    }
    let mut fused: Vec<(usize, f64)> = score.into_iter().collect();
    fused.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    fused.into_iter().map(|(doc, _)| doc).take(LIMIT).collect()
}

fn rank(list: &[usize], target: usize) -> Option<usize> {
    list.iter().position(|&d| d == target).map(|i| i + 1)
}

#[test]
#[ignore = "needs make testbed-data, the corpus, the model and the index binary; run by make search-quality SEMANTIC=1"]
fn lexical_against_static_embeddings() {
    let corpus = env_path("MYRIAD_SEARCH_CORPUS", root().join("target/search-corpus"));
    let model_dir = env_path(
        "MYRIAD_SEMANTIC_MODEL",
        root().join("testbed-data/models/potion-multilingual-128M"),
    );
    let binary = env_path("MYRIAD_INDEX_BIN", root().join("target/release/index"));
    for (what, path) in [
        ("model", model_dir.join("model.safetensors")),
        ("corpus", corpus.join("en.jsonl")),
        ("index binary", binary.clone()),
    ] {
        if !path.exists() {
            eprintln!("skipped: {what} missing: {}", path.display());
            return;
        }
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let me = std::process::id();
    let before = rss_mb(me);
    let started = Instant::now();
    let mut model = StaticModel::load(&model_dir).unwrap();
    eprintln!(
        "model: {} dims, table {:.0} MB f32, loaded in {:.1} s, test process RSS {:.0} MB -> {:.0} MB",
        model.dim,
        model.table_bytes() as f64 / 1e6,
        started.elapsed().as_secs_f64(),
        before,
        rss_mb(me)
    );

    // Sanity of the tokenizer and table: translations and related words should sit closer than
    // unrelated ones.
    for (a, b) in [
        ("dog", "Hund"),
        ("dog", "chien"),
        ("dog", "puppy"),
        ("dog", "railway station"),
        ("The capital of France", "Paris"),
        ("The capital of France", "banana bread"),
    ] {
        let [va, vb] = [a, b].map(|text| {
            let ids = model.tokens(text);
            model.pool(&ids)
        });
        let cosine: f32 = va.iter().zip(&vb).map(|(x, y)| x * y).sum();
        eprintln!("sanity: cosine({a:?}, {b:?}) = {cosine:.3}");
    }

    let mut totals: HashMap<(&str, usize), Tally> = HashMap::new();
    for lang in ["en", "de", "fr"] {
        let path = corpus.join(format!("{lang}.jsonl"));
        let lines: Vec<Line> = std::io::BufReader::new(std::fs::File::open(&path).unwrap())
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        let url_to_doc: HashMap<&str, usize> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| (l.document.url.as_str(), i))
            .collect();
        let queries = queries(&lines);

        let lexical = runtime.block_on(lexical(&binary, lang, &lines, &url_to_doc, &queries));

        // Documents: title and text; "lead" is the first LEAD_TOKENS tokens, "full" all of them.
        model.clear_cache();
        let started = Instant::now();
        let dim = model.dim;
        let mut lead = Vec::with_capacity(lines.len() * dim);
        let mut full = Vec::with_capacity(lines.len() * dim);
        let mut tokens = 0usize;
        for line in &lines {
            let ids = model.tokens(&format!("{} {}", line.document.title, line.document.text));
            tokens += ids.len();
            lead.extend(model.pool(&ids[..ids.len().min(LEAD_TOKENS)]));
            full.extend(model.pool(&ids));
        }
        let embed = started.elapsed();
        eprintln!(
            "{lang} semantic cost: embed {} pages ({} tokens, {:.0} per page) in {:.1} s ({:.2} ms/page, \
             one thread, word cache cold at start); vectors {:.1} MB per variant at {dim} f32; \
             test process RSS {:.0} MB",
            lines.len(),
            tokens,
            tokens as f64 / lines.len() as f64,
            embed.as_secs_f64(),
            embed.as_secs_f64() * 1000.0 / lines.len() as f64,
            (lines.len() * dim * 4) as f64 / 1e6,
            rss_mb(me)
        );

        let mut tallies: HashMap<(&str, usize), [Tally; 5]> = HashMap::new();
        let (mut embed_query, mut scan_time) = (Duration::ZERO, Duration::ZERO);
        let mut scores = Vec::new();
        for (query, lex) in queries.iter().zip(&lexical) {
            let started = Instant::now();
            let ids = model.tokens(&query.text);
            let vector = model.pool(&ids);
            embed_query += started.elapsed();
            let started = Instant::now();
            let by_lead = scan(&lead, dim, &vector, &mut scores);
            scan_time += started.elapsed() / 2;
            let started = Instant::now();
            let by_full = scan(&full, dim, &vector, &mut scores);
            scan_time += started.elapsed() / 2;
            let lists = [
                lex.clone(),
                by_lead.clone(),
                by_full.clone(),
                fuse([lex, &by_lead]),
                fuse([lex, &by_full]),
            ];
            let ranks = lists.map(|list| rank(&list, query.target));
            let sets: Vec<(&str, usize)> = if query.set == "title" {
                query
                    .classes
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| **c)
                    .map(|(i, _)| ("title", i))
                    .collect()
            } else {
                vec![(query.set, 0)]
            };
            for key in sets {
                for (m, r) in ranks.iter().enumerate() {
                    tallies.entry(key).or_default()[m].add(*r);
                    totals.entry((key.0, key.1 * 10 + m)).or_default().add(*r);
                }
            }
        }
        eprintln!(
            "{lang} semantic query: embed {:.3} ms, brute-force scan of {} pages x {dim} dims {:.2} ms \
             (one variant, one thread), {} queries",
            embed_query.as_secs_f64() * 1000.0 / queries.len() as f64,
            lines.len(),
            scan_time.as_secs_f64() * 1000.0 / queries.len() as f64,
            queries.len()
        );
        let classes = ["", " 1-word", " shared word"];
        let mut keys: Vec<_> = tallies.keys().copied().collect();
        keys.sort_by_key(|k| (k.0 != "title", k.0, k.1));
        for key in keys {
            let name = if key.0 == "title" {
                format!("{lang} title{}", classes[key.1])
            } else {
                format!("{lang} {}", key.0)
            };
            for (m, tally) in tallies[&key].iter().enumerate() {
                eprintln!("{}", tally.line(&format!("{name} / {}", METHODS[m])));
            }
        }
    }
    eprintln!("all three languages, summed per set:");
    let mut keys: Vec<_> = totals.keys().copied().collect();
    keys.sort_by_key(|k| (k.0 != "title", k.0, k.1));
    for (set, code) in keys {
        let (class, m) = (code / 10, code % 10);
        let name = match (set, class) {
            ("title", 0) => "all title".to_owned(),
            ("title", 1) => "all title 1-word".to_owned(),
            ("title", _) => "all title shared word".to_owned(),
            (set, _) => format!("all {set}"),
        };
        eprintln!(
            "{}",
            totals[&(set, code)].line(&format!("{name} / {}", METHODS[m]))
        );
    }
}
