//! `docs/protocol.md` stays in step with the code: every `file.rs::name` it cites exists, and every
//! route of every service's `routes.rs` is named in it. Plain string scanning, no containers.

use std::fs;
use std::path::{Path, PathBuf};

/// References (`path.rs` or `path.rs::name`) that are not meant to resolve, with the reason.
const UNRESOLVED_REFERENCES: &[(&str, &str)] = &[(
    "crate/src/file.rs::function",
    "the placeholder in the document's own citation convention",
)];

/// Routes (path prefixes) with no entry of their own in the document, with the reason.
const UNDOCUMENTED_ROUTES: &[(&str, &str)] = &[
    (
        "/static/",
        "embedded assets; the document names them as `/static/*`",
    ),
    (
        "/",
        "the web's search page; the document names no bare root route",
    ),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.' | '-')
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Every `path.rs` and `path.rs::name` in the text, with its line.
fn references(doc: &str) -> Vec<(usize, String, Option<String>)> {
    let mut found = Vec::new();
    for (at, _) in doc.match_indices(".rs") {
        let after = &doc[at + 3..];
        if after.chars().next().is_some_and(is_ident_char) {
            continue;
        }
        let start = doc[..at]
            .rfind(|c: char| !is_path_char(c))
            .map_or(0, |i| i + 1);
        let path = doc[start..at + 3]
            .trim_start_matches(['.', '/'])
            .to_string();
        let name = after.strip_prefix("::").map(|rest| {
            rest.chars()
                .take_while(|c| is_ident_char(*c))
                .collect::<String>()
        });
        found.push((line_of(doc, at), path, name.filter(|n| !n.is_empty())));
    }
    found
}

/// Whether `name` is declared in `source`: an item, a field, or an enum variant.
fn declares(source: &str, name: &str) -> bool {
    let word = |line: &str, from: usize| {
        let before = line[..from].chars().next_back();
        let after = line[from + name.len()..].chars().next();
        !before.is_some_and(is_ident_char) && !after.is_some_and(is_ident_char)
    };
    source.lines().any(|line| {
        let trimmed = line.trim_start();
        line.match_indices(name).any(|(i, _)| {
            if !word(line, i) {
                return false;
            }
            let head = line[..i].trim_end();
            let tail = line[i + name.len()..].trim_start();
            let item = [
                "fn", "struct", "enum", "const", "static", "mod", "type", "trait", "union",
            ]
            .iter()
            .any(|k| {
                head.ends_with(k)
                    && head[..head.len() - k.len()]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !is_ident_char(c))
            });
            let field = tail.starts_with(':') && !tail.starts_with("::");
            let variant = trimmed.starts_with(name) && tail.starts_with([',', '(', '{']);
            item || field || variant
        })
    })
}

#[test]
fn every_file_and_name_protocol_md_cites_exists() {
    let root = root();
    let doc = fs::read_to_string(root.join("docs/protocol.md")).unwrap();
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    let files: Vec<String> = files
        .iter()
        .map(|f| {
            f.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();

    let mut problems = Vec::new();
    for (line, path, name) in references(&doc) {
        let cited = match &name {
            Some(name) => format!("{path}::{name}"),
            None => path.clone(),
        };
        if UNRESOLVED_REFERENCES.iter().any(|(p, _)| *p == cited) {
            continue;
        }
        // A short path names the file by its tail, as in `peers/peer_state.rs`; a path from
        // the repository root (`crates/testbed/tests/x.rs`) also resolves.
        let suffix = format!("/{}", path.trim_start_matches("crates/"));
        let matches: Vec<&String> = files.iter().filter(|f| f.ends_with(&suffix)).collect();
        if matches.is_empty() {
            problems.push(format!("line {line}: no file {path}"));
            continue;
        }
        if let Some(name) = name {
            let declared = matches
                .iter()
                .any(|f| declares(&fs::read_to_string(root.join(f)).unwrap(), &name));
            if !declared {
                problems.push(format!("line {line}: {path} declares no {name}"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "stale references:\n{}",
        problems.join("\n")
    );
}

/// The route paths of a `routes.rs`, with a `.nest("/prefix", router)` prefix applied to the routes
/// of that router's `let` block.
fn routes(source: &str) -> Vec<String> {
    let source = source.split("#[cfg(test)]").next().unwrap();
    let mut nests = Vec::new();
    for (at, _) in source.match_indices(".nest(") {
        let args = &source[at + 6..];
        let prefix = args.split('"').nth(1).unwrap();
        let router: String = args
            .split(',')
            .nth(1)
            .unwrap()
            .trim()
            .chars()
            .take_while(|c| is_ident_char(*c))
            .collect();
        let block = source.find(&format!("let {router} ")).unwrap();
        let end = source[block..]
            .find(";\n")
            .map_or(source.len(), |e| block + e);
        nests.push((prefix.to_string(), block, end));
    }
    let mut paths = Vec::new();
    for (at, _) in source.match_indices(".route(") {
        let rest = source[at + 7..].trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            continue;
        };
        let path = &rest[..rest.find('"').unwrap()];
        let prefix = nests
            .iter()
            .find(|(_, from, to)| (*from..*to).contains(&at))
            .map_or("", |(p, _, _)| p.as_str());
        paths.push(format!("{prefix}{path}"));
    }
    paths
}

/// The text with each `/prefix/{a,b}` group also written out as `/prefix/a` and `/prefix/b`.
fn expand_groups(doc: &str) -> String {
    let mut out = doc.to_string();
    for (at, _) in doc.match_indices("/{") {
        let Some(end) = doc[at..].find('}') else {
            continue;
        };
        let group = &doc[at + 2..at + end];
        if !group.contains(',') {
            continue;
        }
        let start = doc[..at]
            .rfind(|c: char| !is_path_char(c))
            .map_or(0, |i| i + 1);
        for item in group.split(',') {
            out.push_str(&format!("\n{}/{}\n", &doc[start..at], item.trim()));
        }
    }
    out
}

/// Whether the document names the path as a whole path, not as part of a longer one. A path with
/// parameters is also named by its prefix followed by a brace group, as `/account/{register,login}`.
fn documented(doc: &str, path: &str) -> bool {
    let named = |needle: &str, open_end: bool| {
        doc.match_indices(needle).any(|(i, _)| {
            let before = doc[..i].chars().next_back();
            let after = doc[i + needle.len()..].chars().next();
            !before.is_some_and(|c| is_ident_char(c) || c == '-')
                && (open_end || !after.is_some_and(|c| is_ident_char(c) || matches!(c, '/' | '-')))
        })
    };
    named(path, false)
        || path
            .find('{')
            .is_some_and(|brace| named(&format!("{}{{", &path[..brace]), true))
}

#[test]
fn every_route_is_in_protocol_md() {
    let root = root();
    let doc = expand_groups(&fs::read_to_string(root.join("docs/protocol.md")).unwrap());
    let mut problems = Vec::new();
    for service in ["crawler", "engine", "filters", "index", "web"] {
        let file = root.join(format!("crates/{service}/src/routes.rs"));
        let paths = routes(&fs::read_to_string(&file).unwrap());
        assert!(!paths.is_empty(), "no routes found in {}", file.display());
        for path in paths {
            let allowed = UNDOCUMENTED_ROUTES.iter().any(|(p, _)| {
                if p.ends_with('/') && p.len() > 1 {
                    path.starts_with(p)
                } else {
                    path == *p
                }
            });
            if !allowed && !documented(&doc, &path) {
                problems.push(format!("{service}: {path}"));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "routes missing from protocol.md:\n{}",
        problems.join("\n")
    );
}

const METHODS: [&str; 4] = ["GET", "POST", "PUT", "DELETE"];

/// The route-like texts of `docs/protocol.html` with their lines: every `<code>` span that is a
/// path or a method and a path, and every diagram `<text>` that starts with a method. Texts with
/// `...`, `*`, `<`, `&` or a second word after the path are prose, not routes.
fn html_routes(html: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (open, close, need_method) in [("<code>", "</code>", false), ("<text", "</text>", true)] {
        for (at, _) in html.match_indices(open) {
            let rest = &html[at..];
            let Some(start) = rest.find('>') else {
                continue;
            };
            let Some(end) = rest.find(close) else {
                continue;
            };
            if end < start {
                continue;
            }
            let text = rest[start + 1..end].trim();
            let path = match text.split_once(' ') {
                Some((method, path)) if METHODS.contains(&method) => path.trim(),
                _ if need_method => continue,
                _ => text,
            };
            if path.starts_with('/')
                && !path.contains(char::is_whitespace)
                && !path.contains(['*', '<', '&'])
                && !path.contains("...")
            {
                found.push((line_of(html, at), path.to_string()));
            }
        }
    }
    found
}

#[test]
fn every_route_protocol_html_names_exists() {
    let root = root();
    let html = fs::read_to_string(root.join("docs/protocol.html")).unwrap();
    let mut known = Vec::new();
    for service in ["crawler", "engine", "filters", "index", "web"] {
        let file = root.join(format!("crates/{service}/src/routes.rs"));
        known.extend(routes(&fs::read_to_string(&file).unwrap()));
    }
    let named = html_routes(&html);
    assert!(!named.is_empty(), "no routes found in docs/protocol.html");
    let problems: Vec<String> = named
        .into_iter()
        .filter(|(_, path)| !known.contains(path))
        .map(|(line, path)| format!("docs/protocol.html:{line}: {path}"))
        .collect();
    assert!(
        problems.is_empty(),
        "routes in no routes.rs:\n{}",
        problems.join("\n")
    );
}
