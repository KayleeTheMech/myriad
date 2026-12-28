# Ranking on a partial view of the web (design draft)

- Status: **draft for the maintainer**, written unattended on 2026-10-29 (lane A). It replaces nothing decided: D0042 (anchor
  text, linking hosts, "did you mean"; decided 2026-10-29: "did you mean" and match classes on by default, anchor
  text and linking hosts off) stands, and this note places it. Code changed in this run
  is named as such; everything else is a proposal.
- Starting point, the maintainer on 2026-10-29: "we can't do a proper pagerank because we'll always have a partial view of
  the web and that's fine. Re-work the plan to improve the search to include that we only have a partial graph and
  receive results from other sharded nodes."
- **Measured** marks numbers from `make search-quality` (below) on the sampled Wikipedia pages. **Assumed** marks
  what no test here has shown.

## 1 Two places where ranking happens

1. **A node's index** (`crates/index/src/store/`) ranks its own pages: tantivy BM25 over per-language title and
   body fields (`title_{en,de,fr,neutral}`, `body_*`, D0008), titles ×2, then the factor of
   `Ranking::tweak` (favor ×1.5, disfavor ×0.3, the slop adjacency penalty).
2. **The asking node's engine** (`crates/engine/src/peers/merge.rs`, `fuse`) merges the local list with the peers' lists.
   Only ranks cross the wire, never scores: per page the best `w / (60 + rank)` (reciprocal rank fusion, RRF) with
   `w` 1 for the local index and high-trust peers and 0.5 for low-trust ones, plus 10 % per extra source holding it.

Both see only part of the web. The index sees its own crawl: its term statistics and any link counts are those of
its pages. The engine sees each peer's top 100 for this query and nothing about how sure the peer was.

## 2 What was wrong in the index, and what changed (measured)

`make search-quality` (new; `crates/crawler/src/search_corpus.rs`, `crates/index/src/quality.rs`): the 26,405
sampled Wikipedia articles (en 14,510, de 6,322, fr 5,573) are extracted as the crawler extracts them, indexed in a
temporary store, and each article is searched by its title. Counted: the share at rank 1, in the top 10, and the
mean reciprocal rank (MRR) over the top 100. One store per language, as each compose node crawls one Wikipedia, and
a mixed store of all three, as the live demo or any node crawling several languages holds them. In the mixed store
only titles unique across languages count ("Golf" is three known items). "Shared word": one-word titles whose word
is in at least three other titles, the "Water" beside "Water polo" case.

| Store, queries | before: rank 1 / top 10 / MRR | after |
|---|---|---|
| en alone, 14,510 | 98.7 % / 99.7 % / 0.990 | 99.9 % / 100.0 % / 1.000 |
| de alone, 6,322 | 99.6 % / 100.0 % / 0.997 | 100.0 % / 100.0 % / 1.000 |
| fr alone, 5,573 | 99.1 % / 99.7 % / 0.994 | 99.4 % / 99.8 % / 0.996 |
| mixed, all unique titles, 22,269 | 97.9 % / 99.6 % / 0.986 | 99.6 % / 99.9 % / 0.997 |
| mixed, one-word titles, 5,780 | 97.3 % / 99.8 % / 0.983 | 100.0 % / 100.0 % / 1.000 |
| mixed, shared word, 264 | 90.9 % / 99.6 % / 0.945 | 99.6 % / 100.0 % / 0.998 |
| mixed German titles, 4,846 | 97.0 % / 99.9 % / 0.984 | 99.9 % / 100.0 % / 0.999 |
| mixed French titles, 4,173 | 96.9 % / 99.4 % / 0.980 | 99.0 % / 99.5 % / 0.992 |

Two causes, two changes, both in `crates/index/src/store/` (`search.rs`, `schema.rs`):

1. **Per-language fields split the statistics.** tantivy averages a field's length over *every* page of the index and
   takes a term's rarity against every page. A field that few pages use (German pages on a mostly English node, the
   `neutral` field of pages whose language went undetected, 1.5 % of English Wikipedia pages because the infobox at
   the top defeats detection, "Manganese" and "Ayurveda" among them) then has a tiny average length, so each of its
   pages looks many times too long and its score collapses. **Changed:** `SlotStatistics`, a BM25 statistics
   provider that scales each slot's token count by all pages over the slot's pages (the slot's own average length)
   and, once a slot has 1,000 pages, the term's page count likewise (the slot's own rarity; below that the
   index-wide rarity says more). Alone (measured with a first version that took every slot's own rarity, whatever
   its size) it raised the mixed store from 97.9 % to 99.0 % at rank 1 and the single English store from 98.7 % to
   99.7 %, and lowered the shared-word class in the mixed store (90.9 % to 86.0 %), which the next change more than
   recovers. The 1,000-page floor was added because in a slot of one page every word is in all of its pages, so the
   slot's own rarity would score nothing (reasoned, not measured).
2. **No signal for "this page is called what you typed".** BM25 on a one-word title barely separates "River" from
   "Hudson River". **Changed:** a `title_key` field holds the title's words as one term (and once more without a
   trailing site name after ` - `, ` | `, ` – `, ` — ` or ` · `, so "Water - Wikipedia" counts as "Water"); a query
   whose positive words equal it gets that term's BM25 on top, so a title many pages share ("Home") counts little.
   Schema version 2; older indexes are upgraded in place and their pages gain the key when crawled again. With a
   " - Wikipedia" suffix on every title the numbers above stay the same (measured).

Limits of the measurement: every query is an exact title, which favours exactly the second change. Topic queries
("how do rivers form"), misspellings and queries for pages the node does not hold are not measured. The sample has
no "Water" article; on the live demo the first crawl stopped at the 2,000-page domain limit (A1), so the Water
article was most likely never fetched (**assumed**: the live index was not inspected).

## 3 Signals that work on a partial link graph

PageRank needs the whole graph; a node's graph is the links of the pages it crawled, biased towards its seeds. A
signal is usable here when a partial view gives a lower bound rather than a distortion, and when it can be computed
from what the node fetched.

| Signal | Partial graph | Cost on a Pi | Gaming | Status |
|---|---|---|---|---|
| Title and exact title | needs no graph | one term per page | a page can title itself as anything; the re-fetch check and filters answer | built (section 2), measured |
| URL words (`/wiki/Water`) | needs no graph | a tokenized URL field | as titles | built, off by default (`url_words`); no gain on the Wikipedia sample, where URLs repeat titles; index +0.7 to 1.1 %; not tested on slug-style sites |
| Anchor text (D0042) | every anchor seen is real evidence; a node sees anchors from its own crawl only, so pages its crawl links to often get more words | the words of up to 500 links a page; a bounded map from target to anchor words until the target is indexed | link farms: cap words per target; same-host links count as text but not as hosts | built this run, off by default (`anchor_text`); measured: slightly worse on title queries (section 5) |
| Distinct linking hosts (D0042) | a lower bound of the true count; pages near the node's seeds are over-counted | a counter per target, hosts hashed | one operator with many hosts; capped at 64 and log-damped | built this run, off by default (`linking_hosts_boost`); not measurable on the testbed, whose Wikipedia links stay within one host |
| Freshness (`crawled_at`, `Last-Modified`) | needs no graph | a fast field exists | servers lie about `Last-Modified` | proposal, only for queries that ask for it; not built |
| Filters (favor, disfavor, slop) | needs no graph | built | the trust model's | built |
| PageRank, HITS | distorted by the crawl's shape, not just incomplete | a graph per node | link farms | not proposed |

Recommendation: keep the order D0042 gave (anchor text first, then linking hosts gently, each off by default), applied
inside the index, where the node's own statistics hold. A gentle linking-hosts boost means a factor such as
`1 + 0.1 · ln(1 + hosts)`, capped, so a well-linked page wins ties but never outranks a clearly better text match
(**assumed**; to be measured with `make search-quality` once built). Nodes could later exchange link evidence (a
"link digest": per page id the anchor words and linking-host count a node saw), which would widen everyone's view of
the graph; it costs bandwidth, reveals crawl contents and needs the trust model's checks, so it is not proposed now.

## 4 Merging results from sharded nodes

Each node's BM25 rests on its own statistics, so a score of 12 on one node and 12 on another mean different things.
Today's RRF ignores scores and uses ranks, which is safe against peers that lie about scores, but it makes every
source's rank 1 equal: a peer's weak rank 1 (a page that mentions "water" once) sits beside the local index's Water
article. That is one way results look "equally weighted" on the three-node testbed (**assumed**; no merge was
measured in this run).

| Option | What crosses the wire | Comparable? | Against |
|---|---|---|---|
| (a) RRF on ranks (today) | ranks | by construction | a weak rank 1 counts as a strong one |
| (b) Score normalisation (min–max or z per answer) | scores | roughly, per answer | a peer can inflate scores; a peer with one weak match normalises it to 1.0 |
| (c) Shared statistics (global idf): peers send their page count and the query terms' page counts, the asker computes one idf and asks again, or every node gossips term counts | term counts | yes, for BM25's idf part | a second round trip or a gossip protocol; term counts reveal what a node holds; a peer can still lie about its scores |
| (d) The asker re-scores the merged candidates itself, with its own statistics, on the returned title and snippet | nothing new | yes: one scorer for all candidates | snippets are short; a peer's page may hold the words outside the snippet |
| (e) Match classes from the returned titles: the asker computes, per result, "title is exactly the query", "title holds every query word", or neither, ranks by class first and RRF within a class | nothing new | yes: the classes are the asker's own judgement | a page can title itself to fit; the re-fetch check samples peers' pages already |

**Recommendation: (e), then measure (d).** (e) needs no protocol change, no scores from peers and no trust in them,
reuses the exact-title rule of section 2 (the same `title_key` words), and fixes the visible failure: the page called
what you typed comes first wherever it came from. RRF stays inside each class, so a peer's agreement still lifts a
page. (d) is the next step if topic queries still mix badly. (c) is the principled answer to "each node has its own
statistics" but costs a protocol and leaks term counts; not now. This is an engine change (`peers/merge.rs::fuse`),
outside this lane. Built since, on by default: `MYRIAD_MATCH_CLASSES` (`docs/operator.md`, "Match classes"), not
measured on a federation.

The re-fetch check (`crates/crawler/src/crawl/verify.rs`) already samples whether a peer's page holds the query's
stems; under (e) it would also be worth checking that a peer's title is the page's title, since the title then
carries rank.

## 5 Where things stand against D0042

- (1) Anchor text, built this run: the crawler extracts each followed link's text (or an image's `alt`), at most
  500 links and 256 KiB of URLs and texts per page, and sends them in `IngestDocument.links` (a `nofollow` page
  sends none). With `anchor_text = true` the public index keeps, per target page, up to 500 characters of distinct
  anchor texts (`crates/index/src/links.rs`, in memory, at most `link_targets` pages, 50,000 by default) and
  writes them into the target's `anchor_<slot>` field when the target is ingested; queries then search those
  fields too (`ANCHOR_BOOST` 1.0). Links found after a page was ingested reach it at its next fetch; a restart
  forgets the counts. **Measured** with `make search-quality` (`MYRIAD_QUALITY_ANCHORS=1`, every link recorded
  before any page is ingested): mixed store, all titles 99.6 % → 99.2 % at rank 1, shared-word titles
  99.6 % → 97.0 %; single English store 99.9 % → 99.6 %. Exact-title queries are the case anchors help least: a
  link reading "water" to "Water polo" lends that page the bare word. Topic and alias queries, where anchors
  should help, have no test set yet. Stays off.
- (2) Distinct linking hosts, built this run: per target the hashed hosts other than its own that link to it (at
  most 64); with `linking_hosts_boost = w` above 0 a page's score is multiplied by `1 + w · ln(1 + hosts)` in the
  ranked search, before the cut. **Not measurable here**: the sampled Wikipedia links all stay within one host, so
  every count is 0. Stays off until a crawl of several sites can be measured.
- (3) "Did you mean": `common::SearchResponse.suggestion` exists, the engine passes on its own index's, and the
  index makes it (`store/suggest.rs`, `MYRIAD_DID_YOU_MEAN`, on by default; `docs/operator.md`, "Slop counts and the
  index's data directory"); the web shows it. On a partial index the dictionary is the node's own words, so a suggestion can only point at what the node
  holds; that is the right behaviour for a local result list and wrong for the federation, where a peer may hold the
  word. Proposal, not built: suggest only when the local index and the merged list are both empty or tiny.

## 6 Needs the maintainer

- Whether (e) in section 4, match classes before RRF, is the merge she wants, and then the engine change.
- `EXACT_TITLE_BOOST` (1.0) and `MIN_SLOT_RARITY_PAGES` (1,000) are set on this one measurement; a node crawling
  very differently (forums, shops) is not measured.
- Whether link evidence should ever be exchanged between nodes (section 3, last paragraph).
