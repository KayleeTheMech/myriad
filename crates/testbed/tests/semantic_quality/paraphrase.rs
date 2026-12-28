//! Stage 1b of `docs/design-semantic-search.md`: the judged paraphrase and cross-lingual queries of
//! `queries.txt` (written by hand, see `queries.md`) against lexical search, the static model and
//! their fusion. Paraphrases run against one index per language, as stage 1; cross-lingual queries
//! (and the paraphrases again) against one index holding all three languages, since a query in
//! another language only has a target there. Ignored for the same reasons as the stage 1 test.

use std::collections::HashMap;
use std::io::BufRead as _;
use std::ops::Range;

use super::{
    LEAD_TOKENS, Line, METHODS, Query, StaticModel, Tally, env_path, fuse, lexical, rank, root,
    scan, words,
};

struct Judged {
    lang: String,
    kind: String,
    title: String,
    text: String,
}

fn load(path: &std::path::Path) -> Vec<Judged> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.splitn(4, " | ");
            let mut next = || parts.next().expect("four fields").trim().to_owned();
            Judged {
                lang: next(),
                kind: next(),
                title: next(),
                text: next(),
            }
        })
        .collect()
}

/// Query words sharing a title word or its first five letters; the queries are meant to have none.
fn overlaps(judged: &Judged) -> Vec<String> {
    let title = words(&judged.title);
    let stem = |w: &str| w.chars().take(5).collect::<String>();
    words(&judged.text)
        .into_iter()
        .filter(|q| q.chars().count() >= 4)
        .filter(|q| {
            title
                .iter()
                .any(|t| t.chars().count() >= 4 && (t == q || stem(t) == stem(q)))
        })
        .collect()
}

#[test]
#[ignore = "needs make testbed-data, the corpus, the model and the index binary; run by make search-quality SEMANTIC=1"]
fn paraphrase_and_cross_lingual() {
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
    let judged = load(&root().join("crates/testbed/tests/semantic_quality/queries.txt"));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut model = StaticModel::load(&model_dir).unwrap();

    // All pages, language after language; `ranges` slices them per language.
    let mut all: Vec<Line> = Vec::new();
    let mut ranges: HashMap<&str, Range<usize>> = HashMap::new();
    for lang in ["en", "de", "fr"] {
        let start = all.len();
        let file = std::fs::File::open(corpus.join(format!("{lang}.jsonl"))).unwrap();
        all.extend(
            std::io::BufReader::new(file)
                .lines()
                .map(|line| serde_json::from_str::<Line>(&line.unwrap()).unwrap()),
        );
        ranges.insert(lang, start..all.len());
    }
    let mut by_title: HashMap<(&str, &str), usize> = HashMap::new();
    for (lang, range) in &ranges {
        for at in range.clone() {
            let title = all[at].document.title.as_str();
            if let Some(other) = by_title.insert((lang, title), at) {
                // The judged titles are unique by construction; a duplicate would be ambiguous.
                eprintln!("duplicate title in {lang}: {title} ({other}, {at})");
            }
        }
    }

    // Unmatched ids and queries that share a title word.
    let mut target = Vec::new();
    for j in &judged {
        let at = by_title
            .get(&(j.lang.as_str(), j.title.as_str()))
            .unwrap_or_else(|| panic!("no article {:?} in {}", j.title, j.lang));
        target.push(*at);
        let shared = overlaps(j);
        if !shared.is_empty() {
            eprintln!("overlap: {} / {}: {shared:?}", j.lang, j.title);
        }
    }
    let count = |kind: &str| judged.iter().filter(|j| j.kind == kind).count();
    eprintln!(
        "{} queries: para {}, xl {}",
        judged.len(),
        count("para"),
        judged.iter().filter(|j| j.kind.starts_with("xl")).count()
    );

    // Document vectors per language, concatenated for the combined index.
    let dim = model.dim;
    let (mut lead, mut full) = (Vec::new(), Vec::new());
    for lang in ["en", "de", "fr"] {
        model.clear_cache();
        for line in &all[ranges[lang].clone()] {
            let ids = model.tokens(&format!("{} {}", line.document.title, line.document.text));
            lead.extend(model.pool(&ids[..ids.len().min(LEAD_TOKENS)]));
            full.extend(model.pool(&ids));
        }
    }

    let mut tallies: Vec<(String, [Tally; 5])> = Vec::new();
    let mut run =
        |index: &str, range: Range<usize>, picked: Vec<usize>, name: &dyn Fn(&Judged) -> String| {
            let lines = &all[range.clone()];
            let url_to_doc: HashMap<&str, usize> = lines
                .iter()
                .enumerate()
                .map(|(i, l)| (l.document.url.as_str(), i))
                .collect();
            let queries: Vec<Query> = picked
                .iter()
                .map(|&q| Query {
                    text: judged[q].text.clone(),
                    target: target[q] - range.start,
                    set: "",
                    classes: [false; 3],
                })
                .collect();
            let found = runtime.block_on(lexical(&binary, index, lines, &url_to_doc, &queries));
            let (lead, full) = (
                &lead[range.start * dim..range.end * dim],
                &full[range.start * dim..range.end * dim],
            );
            let mut scores = Vec::new();
            for ((query, lex), &q) in queries.iter().zip(&found).zip(&picked) {
                let vector = {
                    let ids = model.tokens(&query.text);
                    model.pool(&ids)
                };
                let by_lead = scan(lead, dim, &vector, &mut scores);
                let by_full = scan(full, dim, &vector, &mut scores);
                let lists = [
                    lex.clone(),
                    by_lead.clone(),
                    by_full.clone(),
                    fuse([lex, &by_lead]),
                    fuse([lex, &by_full]),
                ];
                let label = format!("{} [{index} index]", name(&judged[q]));
                let at = tallies
                    .iter()
                    .position(|(n, _)| *n == label)
                    .unwrap_or_else(|| {
                        tallies.push((label, Default::default()));
                        tallies.len() - 1
                    });
                for (m, list) in lists.iter().enumerate() {
                    tallies[at].1[m].add(rank(list, query.target));
                }
            }
        };

    let every = 0..all.len();
    for lang in ["en", "de", "fr"] {
        let picked: Vec<usize> = (0..judged.len())
            .filter(|&q| judged[q].kind == "para" && judged[q].lang == lang)
            .collect();
        run(lang, ranges[lang].clone(), picked, &|j| {
            format!("para {}", j.lang)
        });
    }
    let all_para: Vec<usize> = (0..judged.len())
        .filter(|&q| judged[q].kind == "para")
        .collect();
    run("all", every.clone(), all_para, &|_| {
        "para all languages".to_owned()
    });
    let all_xl: Vec<usize> = (0..judged.len())
        .filter(|&q| judged[q].kind.starts_with("xl"))
        .collect();
    run("all", every.clone(), all_xl.clone(), &|j| {
        format!("xl {}->{}", j.kind.trim_start_matches("xl:"), j.lang)
    });
    run("all", every, all_xl, &|_| "xl all pairs".to_owned());

    for (name, row) in &tallies {
        for (m, tally) in row.iter().enumerate() {
            eprintln!("{}", tally.line(&format!("{name} / {}", METHODS[m])));
        }
    }
}
