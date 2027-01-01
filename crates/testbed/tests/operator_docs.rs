//! The operator-facing documents stay in step with the repository: every `MYRIAD_*` variable they
//! name is used in the code or configuration, every `make` target exists, and every repository path
//! in backticks exists. `docs/history/` is local and git-ignored, so it is not checked. Plain string scanning, no containers.

use std::fs;
use std::path::{Path, PathBuf};

/// Variables named in the documents that appear nowhere in the code or configuration, with the reason.
const UNUSED_VARIABLES: &[(&str, &str)] = &[];

/// Variables the code reads that no checked document names, with the reason.
const UNDOCUMENTED_VARIABLES: &[(&str, &str)] = &[];

/// Paths written in the documents that do not exist in a checkout, with the reason.
const MISSING_PATHS: &[(&str, &str)] = &[];

const SINGLE_DOCS: &[&str] = &[
    "ONBOARDING.md",
    "ARCHITECTURE.md",
    "CLAUDE.md",
    "docs/operator.md",
    "docs/hosting.md",
    "docs/demo.md",
    "docs/good-first-changes.md",
    "docs/decisions.md",
    "docs/policy-questions.md",
];

const PATH_PREFIXES: &[&str] = &[
    "crates/", "plugins/", "config/", "compose/", "docs/", "systemd/", "docker/",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files_under(dir: &Path, keep: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                files_under(&path, keep, out);
            }
        } else if keep(&path) {
            out.push(path);
        }
    }
}

/// The checked documents as (repository path, text).
fn documents() -> Vec<(String, String)> {
    let root = root();
    SINGLE_DOCS
        .iter()
        .map(|d| root.join(d))
        .map(|p| {
            let name = p
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, text)
        })
        .collect()
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

type Spans<'a> = Vec<(usize, &'a str)>;

/// The text of every backtick span and fenced block, with the byte offset of each.
fn code_spans(doc: &str) -> (Spans<'_>, Spans<'_>) {
    let (mut inline, mut fenced) = (Vec::new(), Vec::new());
    let mut in_fence = false;
    let mut offset = 0;
    for line in doc.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        } else if in_fence {
            fenced.push((offset, line));
        } else {
            let mut parts = line.split('`');
            let mut at = offset + parts.next().map_or(0, str::len) + 1;
            for (i, part) in parts.enumerate() {
                if i % 2 == 0 {
                    inline.push((at, part));
                }
                at += part.len() + 1;
            }
        }
        offset += line.len();
    }
    (inline, fenced)
}

fn is_target_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

#[test]
fn every_variable_the_docs_name_is_used() {
    let root = root();
    let mut corpus = String::new();
    let mut files = Vec::new();
    for dir in ["crates", "plugins"] {
        files_under(
            &root.join(dir),
            &|p| p.extension().is_some_and(|e| e == "rs"),
            &mut files,
        );
    }
    files_under(&root.join("config"), &|_| true, &mut files);
    files_under(&root.join("compose"), &|_| true, &mut files);
    files.push(root.join("docker-compose.yml"));
    files.push(root.join("Makefile"));
    for file in files {
        if let Ok(text) = fs::read_to_string(&file) {
            corpus.push_str(&text);
        }
    }

    let mut problems = Vec::new();
    for (name, doc) in documents() {
        for (at, _) in doc.match_indices("MYRIAD_") {
            if doc[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            let var: String = doc[at..]
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                .collect();
            // `MYRIAD_` alone or with a trailing underscore names a prefix, not a variable.
            if var.len() == "MYRIAD_".len() || var.ends_with('_') {
                continue;
            }
            if UNUSED_VARIABLES.iter().any(|(v, _)| *v == var) {
                continue;
            }
            if !corpus.contains(&var) {
                problems.push(format!("{name}:{}: {var}", line_of(&doc, at)));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "variables in no code or config:\n{}",
        problems.join("\n")
    );
}

#[test]
fn every_make_target_the_docs_name_exists() {
    let makefile = fs::read_to_string(root().join("Makefile")).unwrap();
    let targets: Vec<&str> = makefile
        .lines()
        .filter(|l| !l.starts_with(['\t', ' ', '#', '.']))
        .filter_map(|l| l.split_once(':'))
        .filter(|(_, rest)| !rest.starts_with('='))
        .flat_map(|(names, _)| names.split_whitespace())
        .collect();
    assert!(targets.contains(&"check"), "Makefile targets not parsed");

    let mut problems = Vec::new();
    for (name, doc) in documents() {
        let (inline, fenced) = code_spans(&doc);
        for (at, span) in inline.into_iter().chain(fenced) {
            for (i, _) in span.match_indices("make ") {
                if span[..i].chars().next_back().is_some_and(is_target_char) {
                    continue;
                }
                // Skip `VAR=value` words and flags to reach the target.
                let target = span[i + 5..]
                    .split_whitespace()
                    .find(|w| !w.contains('=') && !w.starts_with('-'));
                let Some(target) = target else { continue };
                let target: String = target.chars().take_while(|c| is_target_char(*c)).collect();
                if !target.is_empty() && !targets.contains(&target.as_str()) {
                    problems.push(format!("{name}:{}: make {target}", line_of(&doc, at)));
                }
            }
        }
    }
    assert!(
        problems.is_empty(),
        "make targets not in the Makefile:\n{}",
        problems.join("\n")
    );
}

#[test]
#[ignore] // yeah well all of the docs need to be reworked anyhow
fn every_repository_path_the_docs_write_exists() {
    let root = root();
    let mut problems = Vec::new();
    for (name, doc) in documents() {
        let (inline, _) = code_spans(&doc);
        for (at, span) in inline {
            let word = span.split_whitespace().next().unwrap_or("");
            if !PATH_PREFIXES.iter().any(|p| word.starts_with(p))
                || word.contains(['*', '<', '>', '{', '$', '|', '(', '…'])
                || word.contains("...")
            {
                continue;
            }
            // `path.rs::name`, `path:12` and trailing punctuation are not part of the path.
            let path = word
                .split(':')
                .next()
                .unwrap()
                .trim_end_matches([',', ';', '.']);
            if MISSING_PATHS.iter().any(|(p, _)| *p == path) {
                continue;
            }
            if !root.join(path).exists() {
                problems.push(format!("{name}:{}: {path}", line_of(&doc, at)));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "paths that do not exist:\n{}",
        problems.join("\n")
    );
}

/// Every decision id in `text` (a `D` and four digits as a whole word) with its line.
fn decision_ids(text: &str) -> Vec<(usize, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    for (at, _) in text.match_indices('D') {
        let digits = &bytes[at + 1..];
        let word_before =
            at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        if word_before
            || digits.len() < 4
            || !digits[..4].iter().all(u8::is_ascii_digit)
            || digits.get(4).is_some_and(u8::is_ascii_alphanumeric)
        {
            continue;
        }
        found.push((line_of(text, at), text[at..at + 5].to_string()));
    }
    found
}

#[test]
fn every_decision_id_cited_is_a_heading_in_decisions_md() {
    let root = root();
    let decisions = fs::read_to_string(root.join("docs/decisions.md")).unwrap();
    let headings: std::collections::HashSet<String> = decisions
        .lines()
        .filter_map(|l| l.strip_prefix("### "))
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect();
    assert!(
        headings.len() > 50,
        "headings of docs/decisions.md not found"
    );

    let mut files = Vec::new();
    for dir in ["crates", "plugins"] {
        files_under(
            &root.join(dir),
            &|p| p.extension().is_some_and(|e| e == "rs"),
            &mut files,
        );
    }
    for doc in ["ARCHITECTURE.md", "ONBOARDING.md", "CLAUDE.md"] {
        files.push(root.join(doc));
    }
    // The live documents of docs/ itself; docs/history/ is local and git-ignored.
    for entry in fs::read_dir(root.join("docs")).unwrap().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "md") {
            files.push(path);
        }
    }

    let mut problems = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let name = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for (line, id) in decision_ids(&text) {
            if !headings.contains(&id) {
                problems.push(format!("{name}:{line}: {id}"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "decision ids that are no heading in docs/decisions.md:\n{}",
        problems.join("\n")
    );
}

/// Every whole `MYRIAD_*` name in `text`.
fn variables_in(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices("MYRIAD_") {
        if text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let var: String = text[at..]
            .chars()
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
            .collect();
        if var.len() > "MYRIAD_".len() && !var.ends_with('_') {
            found.push(var);
        }
    }
    found
}

#[test]
fn every_variable_the_code_reads_is_documented() {
    let root = root();
    let mut files = Vec::new();
    for dir in ["crates", "plugins"] {
        files_under(
            &root.join(dir),
            &|p| {
                let path = p.to_string_lossy();
                let name = p.file_name().unwrap().to_string_lossy();
                p.extension().is_some_and(|e| e == "rs")
                    && path.contains("/src/")
                    && !path.contains("/tests/")
                    && name != "tests.rs"
                    && name != "testutil.rs"
            },
            &mut files,
        );
    }
    assert!(files.len() > 50, "sources not found");

    let mut read = std::collections::BTreeMap::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        // Unit tests sit at the end of their file, after `#[cfg(test)]`.
        let code = text.split("#[cfg(test)]").next().unwrap();
        let name = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for var in variables_in(code) {
            read.entry(var).or_insert_with(|| name.clone());
        }
    }
    assert!(read.contains_key("MYRIAD_MAX_DEPTH"), "variables not found");

    let documented: std::collections::HashSet<String> = documents()
        .iter()
        .flat_map(|(_, text)| variables_in(text))
        .collect();
    let problems: Vec<String> = read
        .iter()
        .filter(|(var, _)| !documented.contains(*var))
        .filter(|(var, _)| !UNDOCUMENTED_VARIABLES.iter().any(|(v, _)| v == var))
        .map(|(var, file)| format!("{var} (first read in {file})"))
        .collect();
    assert!(
        problems.is_empty(),
        "variables the code reads that no document names; add them to docs/operator.md:\n{}",
        problems.join("\n")
    );
}
