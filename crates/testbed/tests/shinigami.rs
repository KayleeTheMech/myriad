//! Gate 3 of D0013: the reference filters against the sampled Wikipedia pages.
//!
//! They need `make testbed-data` and are ignored so `make check` stays free of the download. The
//! port itself is checked against vectors from the original JavaScript by the unit tests of
//! `testbed::shinigami` (`the_hash_matches_the_original_javascript`,
//! `bit_positions_match_the_original_javascript_at_the_real_sizes`,
//! `the_two_part_test_matches_the_original_javascript`), which run in `make check`.
//!
//! Assertions are about counts and membership; no test prints an id or a title.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use testbed::mock_sites::Web;
use testbed::shinigami::{self, Distilled};
use testbed::wiki_sample::{LANGS, SampleIndex};

fn data_dir() -> PathBuf {
    std::env::var_os("MYRIAD_TESTBED_DATA").map_or_else(
        || PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testbed-data")),
        PathBuf::from,
    )
}

fn distilled() -> Distilled {
    let data = data_dir();
    shinigami::distill(&data.join("shinigami"), &data.join("wikipedia"))
        .unwrap_or_else(|err| panic!("{err} (run `make testbed-data`)"))
}

fn sample_index(lang: &str) -> SampleIndex {
    let file = data_dir().join("wikipedia").join(lang).join("index.json");
    let json = std::fs::read(&file)
        .unwrap_or_else(|err| panic!("{}: {err} (run `make testbed-data`)", file.display()));
    serde_json::from_slice(&json).unwrap()
}

fn lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

/// D0013's probe table per list: served pages per language (en, de, fr) and distinct ids.
const PROBE: [(&str, [usize; 3], usize); 2] = [
    ("transphobic.txt", [75, 14, 9], 77),
    ("trans-friendly.txt", [10, 4, 3], 11),
];

/// The files `make testbed-data` wrote and the filters test uploads, checked against the probe's
/// counts, which were taken before the port and do not depend on it.
#[test]
#[ignore = "needs `make testbed-data`"]
fn the_reference_files_list_the_probes_counts_of_served_pages() {
    let data = data_dir();
    // Served page id of every sampled article, with its language and Shinigami id.
    let mut served: HashMap<String, (&str, Option<String>)> = HashMap::new();
    for lang in LANGS {
        for article in sample_index(lang).articles {
            let page = shinigami::served_page_id(lang, &article.path).unwrap();
            served.insert(page, (lang, shinigami::wikipedia_id(&article.original_url)));
        }
    }
    let (transphobic, friendly) = shinigami::load_filters(&data.join("shinigami")).unwrap();
    for ((name, per_lang, distinct), filter) in PROBE.into_iter().zip([&transphobic, &friendly]) {
        let ids = lines(&data.join("reference").join(name));
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "{name} is sorted");
        assert_eq!(ids.len(), per_lang.iter().sum::<usize>(), "{name}: lines");
        let mut counts: HashMap<&str, usize> = HashMap::new();
        let mut shinigami_ids = BTreeSet::new();
        for id in &ids {
            let (lang, shinigami_id) = served
                .get(id)
                .unwrap_or_else(|| panic!("{name}: a listed id is no served page"));
            *counts.entry(lang).or_default() += 1;
            let shinigami_id = shinigami_id
                .as_ref()
                .unwrap_or_else(|| panic!("{name}: a listed page has no Shinigami id"));
            shinigami_ids.insert(shinigami_id.clone());
        }
        let expected: HashMap<&str, usize> = ["en", "de", "fr"].into_iter().zip(per_lang).collect();
        assert_eq!(counts, expected, "{name}: pages per language");
        assert_eq!(shinigami_ids.len(), distinct, "{name}: distinct ids");
        // And the files are current: no unlisted article's id is in the pinned filter.
        let listed: BTreeSet<&String> = ids.iter().collect();
        for (page, (_, shinigami_id)) in &served {
            let labelled = shinigami_id
                .as_deref()
                .is_some_and(|id| filter.contains(id));
            assert_eq!(
                listed.contains(page),
                labelled,
                "{name}: an article is listed differently from its filter result"
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs `make testbed-data`"]
async fn labelled_ids_are_ids_of_pages_the_mock_sites_serve() {
    let data = data_dir();
    let report = distilled();
    let web = Web::new(Default::default(), 0)
        .with_wikipedia(&data.join("wikipedia"))
        .unwrap();
    let mut manifest_ids = BTreeSet::new();
    for lang in LANGS {
        let host = format!("{lang}.wikipedia.test");
        let entries = web
            .manifest(&host, &format!("{host}:29900"))
            .unwrap()
            .unwrap();
        manifest_ids.extend(
            entries
                .into_iter()
                .map(|e| format!("page:{}", e.canonical_id)),
        );
    }
    for ids in [&report.transphobic, &report.trans_friendly] {
        assert!(!ids.is_empty());
        assert!(ids.is_subset(&manifest_ids));
    }
}

#[test]
#[ignore = "needs `make testbed-data`"]
fn the_probes_counts_are_reproduced_at_version_26101200() {
    let report = distilled();
    // D0013, probe table: articles, transphobic and trans-friendly per language.
    let expected = [
        ("en", 14_510, 75, 10),
        ("de", 6_322, 14, 4),
        ("fr", 5_573, 9, 3),
    ];
    for (lang, articles, transphobic, friendly) in expected {
        let counts = report.languages.iter().find(|c| c.lang == lang).unwrap();
        assert_eq!(
            (counts.articles, counts.transphobic, counts.trans_friendly),
            (articles, transphobic, friendly),
            "{lang}"
        );
    }
    assert_eq!(report.transphobic_ids.len(), 77);
    assert_eq!(report.trans_friendly_ids.len(), 11);
}

#[test]
#[ignore = "needs `make testbed-data`"]
fn random_ids_rarely_hit_a_reference_filter() {
    let (transphobic, friendly) = shinigami::load_filters(&data_dir().join("shinigami")).unwrap();
    // The probe found 0 and 1 false positives in 200,000 ids that no list holds.
    let (mut a, mut b) = (0, 0);
    for n in 0..200_000_u32 {
        let id = format!("wikipedia.org/wiki/no_such_page_{n}");
        a += usize::from(transphobic.contains(&id));
        b += usize::from(friendly.contains(&id));
    }
    eprintln!("false positives in 200,000 ids: {a} transphobic, {b} trans-friendly");
    assert!(a <= 5 && b <= 5, "{a} and {b} false positives in 200,000");
}
