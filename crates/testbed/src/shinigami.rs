//! Port of the Shinigami Eyes bloom filters (hash, two-part test, Wikipedia id) and the distillation
//! of the labelled testbed pages from them (D0063).
//!
//! Ported from `extension/bloomfilter.ts` (FNV-1a variant, bloom filter, combined filter),
//! `extension/background.ts` (file layout) and `extension/content.ts` (identifier rules, in
//! `shinigami_id`) of https://github.com/shinigami-eyes/shinigami-eyes at commit
//! `07d8c4f65a00dfe113f7bb7fa0c7092985f829bf`, which is under the MIT licence. The upstream
//! `LICENSE` file names no copyright holder; its text is reproduced as it stands:
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
//! associated documentation files (the "Software"), to deal in the Software without restriction,
//! including without limitation the rights to use, copy, modify, merge, publish, distribute,
//! sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or
//! substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
//! NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
//! DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
//! OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
//!
//! The filter files are not under any licence and stay in the git-ignored `testbed-data/`; nothing
//! derived from them is committed. Output of this module never contains an id or a title.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::shinigami_id;
use crate::wiki_sample::{self, ARTICLE_PREFIX, LANGS, SampleIndex};

/// Size of one filter file: two bloom filters, the first [`FIRST_PART_LEN`] bytes long.
pub const FILE_LEN: usize = 1_419_972;
pub const FIRST_PART_LEN: usize = 287_552;
const HASHES: [u32; 2] = [20, 21];
/// Seed of the second hash; the extension picked it at random.
const SECOND_SEED: u32 = 1_576_284_489;

/// The port the testbed serves its Wikipedia hosts on.
const SERVED_PORT: u16 = 29900;

/// The extension's seeded FNV-1a variant over the UTF-16 code units of `text`. Every operation of
/// the original is exact modulo 2^32, so wrapping `u32` arithmetic gives its (signed) result.
pub fn fnv_1a(text: &str, seed: u32) -> i32 {
    let multiply = |a: u32| a.wrapping_mul(16_777_619);
    let mut a = 2_166_136_261_u32 ^ seed;
    for unit in text.encode_utf16() {
        let high = u32::from(unit & 0xff00);
        if high != 0 {
            a = multiply(a ^ (high >> 8));
        }
        a = multiply(a ^ u32::from(unit & 0xff));
    }
    a = a.wrapping_add(a << 13);
    a ^= a >> 7;
    a = a.wrapping_add(a << 3);
    a ^= a >> 17;
    a = a.wrapping_add(a << 5);
    a as i32
}

/// One bloom filter: little-endian 32-bit words, `k` bit positions per value.
pub struct Bloom<'a> {
    bytes: &'a [u8],
    k: u32,
}

impl<'a> Bloom<'a> {
    /// `None` unless the length is a whole number of 32-bit words.
    pub fn new(bytes: &'a [u8], k: u32) -> Option<Bloom<'a>> {
        (bytes.len().is_multiple_of(4) && !bytes.is_empty()).then_some(Bloom { bytes, k })
    }

    fn bits(&self) -> i64 {
        self.bytes.len() as i64 * 8
    }

    /// The `k` bit positions of `value`: `x = h1 mod m`, then `x = (x + h2) mod m`, with the
    /// sign of JavaScript's `%`.
    pub fn locations(&self, value: &str) -> Vec<u32> {
        let m = self.bits();
        let step = i64::from(fnv_1a(value, SECOND_SEED));
        let mut x = i64::from(fnv_1a(value, 0)) % m;
        (0..self.k)
            .map(|_| {
                let position = if x < 0 { x + m } else { x };
                x = (x + step) % m;
                position as u32
            })
            .collect()
    }

    pub fn test(&self, value: &str) -> bool {
        self.locations(value).into_iter().all(|bit| {
            let (byte, shift) = (bit as usize / 8, bit % 8);
            self.bytes[byte] >> shift & 1 == 1
        })
    }
}

/// A filter file: the value `id` is tested in the first part and `id|1` in the second.
pub struct Filter {
    bytes: Vec<u8>,
    split: usize,
}

impl Filter {
    /// A filter file as published. Errors when the size is not [`FILE_LEN`], like the extension.
    pub fn from_file(bytes: Vec<u8>) -> Result<Filter, String> {
        if bytes.len() != FILE_LEN {
            return Err(format!("expected {FILE_LEN} bytes, got {}", bytes.len()));
        }
        Ok(Filter {
            bytes,
            split: FIRST_PART_LEN,
        })
    }

    /// Two parts of any size, for tests of the port.
    pub fn with_split(bytes: Vec<u8>, split: usize) -> Filter {
        Filter { bytes, split }
    }

    /// A filter of two `part_bytes` parts holding `ids` in its first part, as the extension's
    /// `add` would; for tests that need a known member.
    #[cfg(test)]
    pub(crate) fn holding(ids: &[&str], part_bytes: usize) -> Filter {
        let mut bytes = vec![0; 2 * part_bytes];
        for id in ids {
            let bits = Bloom::new(&bytes[..part_bytes], HASHES[0])
                .expect("whole words")
                .locations(id);
            for bit in bits {
                bytes[bit as usize / 8] |= 1 << (bit % 8);
            }
        }
        Filter::with_split(bytes, part_bytes)
    }

    pub fn contains(&self, id: &str) -> bool {
        let (first, second) = self.bytes.split_at(self.split);
        let parts = [(first, id.to_owned()), (second, format!("{id}|1"))];
        parts
            .iter()
            .zip(HASHES)
            .any(|((bytes, value), k)| Bloom::new(bytes, k).is_some_and(|b| b.test(value)))
    }
}

/// Shinigami Eyes' id of a `*.wikipedia.org` URL (`shinigami_id::identifier`): articles are
/// `wikipedia.org/wiki/<decoded title>` without the language. `None` for other hosts and for
/// URLs the extension has no id for.
pub fn wikipedia_id(url: &str) -> Option<String> {
    let host = reqwest::Url::parse(url).ok()?.host_str()?.to_owned();
    if host != "wikipedia.org" && !host.ends_with(".wikipedia.org") {
        return None;
    }
    shinigami_id::identifier(url)
}

/// Reads the two pinned files (`bloomfilter_<version>_transphobic.dat` and `..._tfriendly.dat`).
pub fn load_filters(dir: &Path) -> Result<(Filter, Filter), String> {
    let load = |suffix: &str| -> Result<Filter, String> {
        let mut found = Vec::new();
        let entries =
            fs::read_dir(dir).map_err(|err| format!("reading {}: {err}", dir.display()))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("bloomfilter_") && name.ends_with(suffix) {
                found.push(entry.path());
            }
        }
        let [file] = found.as_slice() else {
            return Err(format!(
                "expected one bloomfilter_*{suffix} in {}, found {}",
                dir.display(),
                found.len()
            ));
        };
        let bytes = fs::read(file).map_err(|err| format!("reading {}: {err}", file.display()))?;
        Filter::from_file(bytes).map_err(|err| format!("{}: {err}", file.display()))
    };
    Ok((load("_transphobic.dat")?, load("_tfriendly.dat")?))
}

/// The id the testbed's article is known by: `page:` and the canonical id of its served URL.
pub fn served_page_id(lang: &str, path: &str) -> Result<String, String> {
    let url = format!(
        "http://{lang}.wikipedia.test:{SERVED_PORT}{ARTICLE_PREFIX}{}",
        wiki_sample::encode_path(path)
    );
    let id = common::canonical_page_id(&url).map_err(|err| format!("{url}: {err}"))?;
    Ok(format!("page:{id}"))
}

/// Counts of one language's sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LangCounts {
    pub lang: String,
    pub articles: usize,
    pub transphobic: usize,
    pub trans_friendly: usize,
}

/// What the filters say about the samples; ids only, never printed.
#[derive(Debug, Default)]
pub struct Distilled {
    pub languages: Vec<LangCounts>,
    /// Served page ids (`page:...`) of the labelled articles, sorted.
    pub transphobic: BTreeSet<String>,
    pub trans_friendly: BTreeSet<String>,
    /// Distinct Shinigami ids across languages.
    pub transphobic_ids: BTreeSet<String>,
    pub trans_friendly_ids: BTreeSet<String>,
}

/// Tests every sampled article of every language in `wikipedia_dir/<lang>/index.json`.
pub fn distill(shinigami_dir: &Path, wikipedia_dir: &Path) -> Result<Distilled, String> {
    let (transphobic, friendly) = load_filters(shinigami_dir)?;
    let mut out = Distilled::default();
    for lang in LANGS {
        let file = wikipedia_dir.join(lang).join("index.json");
        let json = fs::read(&file).map_err(|err| format!("reading {}: {err}", file.display()))?;
        let index: SampleIndex = serde_json::from_slice(&json)
            .map_err(|err| format!("parsing {}: {err}", file.display()))?;
        let mut counts = LangCounts {
            lang: lang.to_owned(),
            articles: index.articles.len(),
            transphobic: 0,
            trans_friendly: 0,
        };
        for article in &index.articles {
            let Some(id) = wikipedia_id(&article.original_url) else {
                continue;
            };
            let page = served_page_id(lang, &article.path)?;
            if transphobic.contains(&id) {
                counts.transphobic += 1;
                out.transphobic.insert(page.clone());
                out.transphobic_ids.insert(id.clone());
            }
            if friendly.contains(&id) {
                counts.trans_friendly += 1;
                out.trans_friendly.insert(page);
                out.trans_friendly_ids.insert(id);
            }
        }
        out.languages.push(counts);
    }
    Ok(out)
}

/// One id per line, sorted.
pub fn write_list(path: &Path, ids: &BTreeSet<String>) -> Result<(), String> {
    let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
    fs::write(path, text).map_err(|err| format!("writing {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Computed with the original JavaScript (`fnv_1a`, `BloomFilter`) on neutral strings.
    const HASHES_JS: [(&str, i32, i32); 8] = [
        ("", 1493338014, -1554989545),
        ("a", -649420593, 1477868974),
        ("abc", 33957123, 1908288307),
        ("example.test/page/1", 1933462636, 653928566),
        ("river garden engine", 2109787706, -1706873596),
        ("caf\u{e9}", 871349212, 1532796409),
        ("\u{65e5}\u{672c}\u{8a9e}", -748066894, -270831912),
        ("\u{1f600} smile", 1751606505, 1570589558),
    ];

    /// 16 words with k = 20, then 24 words with k = 21, built by the original `add`.
    const SMALL_FILTER_HEX: &str = "001000101000000414060404061404044400044000000005080000080500000001010001004001604040e0416070484442814420500c840281d0201080001000800000000080800084000080040000008480800804000080840880000400000884008000040800000400800884000000040880008000000080000400800084000000040080008c00000004008800840000000c00000084008800040000008c80";

    fn hex_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn the_hash_matches_the_original_javascript() {
        for (input, plain, seeded) in HASHES_JS {
            assert_eq!(fnv_1a(input, 0), plain, "{input:?}");
            assert_eq!(fnv_1a(input, SECOND_SEED), seeded, "{input:?}");
        }
        // 300 UTF-16 units, as a long id.
        let long = "x".repeat(300);
        assert_eq!(fnv_1a(&long, 0), 183697605);
        assert_eq!(fnv_1a(&long, SECOND_SEED), -1104699026);
    }

    #[test]
    fn bit_positions_match_the_original_javascript_at_the_real_sizes() {
        let (first, second) = (vec![0; 71_888 * 4], vec![0; 283_105 * 4]);
        assert_eq!(first.len(), FIRST_PART_LEN);
        assert_eq!(first.len() + second.len(), FILE_LEN);
        let (first, second) = (
            Bloom::new(&first, 20).unwrap(),
            Bloom::new(&second, 21).unwrap(),
        );
        assert_eq!(
            first.locations("example.test/page/1"),
            [
                1113196, 1723618, 33624, 644046, 1254468, 1864890, 174896, 785318, 1395740,
                2006162, 316168, 926590, 1537012, 2147434, 457440, 1067862, 1678284, 2288706,
                598712, 1209134
            ]
        );
        assert_eq!(
            second.locations("example.test/page/1|1"),
            [
                7419065, 4772243, 2125421, 8537959, 5891137, 3244315, 597493, 7010031, 4363209,
                1716387, 8128925, 5482103, 2835281, 188459, 6600997, 3954175, 1307353, 7719891,
                5073069, 2426247, 8838785
            ]
        );
        // Negative hashes wrap through `x + m`.
        assert_eq!(
            first.locations("\u{65e5}\u{672c}\u{8a9e}"),
            [
                1868722, 185482, 802658, 1419834, 2037010, 353770, 970946, 1588122, 2205298,
                522058, 1139234, 1756410, 73170, 690346, 1307522, 1924698, 241458, 858634, 1475810,
                2092986
            ]
        );
        assert_eq!(
            second.locations("\u{65e5}\u{672c}\u{8a9e}|1")[..4],
            [1324450, 2682354, 4040258, 5398162]
        );
    }

    #[test]
    fn the_two_part_test_matches_the_original_javascript() {
        let filter = Filter::with_split(hex_bytes(SMALL_FILTER_HEX), 16 * 4);
        let expected = [
            ("alpha", true),
            ("beta", true),
            ("gamma", false),
            ("river garden engine", true),
            ("caf\u{e9}", true),
            ("cafe", false),
            ("\u{65e5}\u{672c}\u{8a9e}", true),
            ("harbor|7", true),
            ("example.test/page/1", true),
            ("example.test/page/2", false),
            ("delta", false),
            ("epsilon", false),
            ("", false),
            ("\u{1f600} smile", false),
            ("harbor", false),
        ];
        for (id, found) in expected {
            assert_eq!(filter.contains(id), found, "{id:?}");
        }
        assert!(!filter.contains(&"x".repeat(300)));
    }

    #[test]
    fn a_filter_file_has_the_published_size() {
        assert!(Filter::from_file(vec![0; FILE_LEN - 1]).is_err());
        let empty = Filter::from_file(vec![0; FILE_LEN]).unwrap();
        assert!(!empty.contains("anything"));
        assert!(Bloom::new(&[0; 7], 20).is_none());
        assert!(Bloom::new(&[], 20).is_none());
    }

    #[test]
    fn wikipedia_ids_follow_the_extensions_rule() {
        for (url, id) in [
            (
                "https://en.wikipedia.org/wiki/River_(disambiguation)",
                "wikipedia.org/wiki/river_(disambiguation)",
            ),
            (
                "https://de.wikipedia.org/wiki/M%C3%BCnchen",
                "wikipedia.org/wiki/m\u{fc}nchen",
            ),
            (
                "https://fr.wikipedia.org/wiki/Lock_Haven%2C_Pennsylvania?x=1",
                "wikipedia.org/wiki/lock_haven,_pennsylvania",
            ),
            (
                "http://en.wikipedia.org:80/wiki/Garden",
                "wikipedia.org/wiki/garden",
            ),
        ] {
            assert_eq!(wikipedia_id(url).as_deref(), Some(id), "{url}");
        }
        for url in [
            "https://en.wikipedia.org/wiki/Help:Contents",
            "https://en.wikipedia.org/wiki/Wow%21",
            "https://en.wikipedia.org/wiki/Garden#History",
            "https://en.wikipedia.org/wiki/",
            "https://en.wikipedia.org/w/index.php?title=Garden",
            "https://en.wikipedia.org/wiki/Bad%FF",
            "https://example.org/wiki/Garden",
            "https://notwikipedia.org/wiki/Garden",
            "ftp://en.wikipedia.org/wiki/Garden",
        ] {
            assert_eq!(wikipedia_id(url), None, "{url}");
        }
    }

    #[test]
    fn served_ids_use_the_canonical_id_of_the_testbed_url() {
        assert_eq!(
            served_page_id("de", "M\u{fc}nchen").unwrap(),
            "page:de.wikipedia.test:29900/wiki/M%C3%BCnchen"
        );
        assert_eq!(
            served_page_id("en", "Lock_Haven,_Pennsylvania").unwrap(),
            "page:en.wikipedia.test:29900/wiki/Lock_Haven%2C_Pennsylvania"
        );
    }
}
