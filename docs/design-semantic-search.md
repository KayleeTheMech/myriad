# Semantic search next to lexical search (design draft)

- The Raspberry Pi profile this note cites (`raspberry-pi.md`) is not part of this repository.
- Status: **draft for the maintainer's decision**, written unattended on 2026-10-28. Nothing here is decided; no code,
  dependency, ADR or configuration was changed. Open choices are collected under "Needs the maintainer". Stage 1's
  measurement ran on 2026-10-30: see "Stage 1 results".
- Scope: a search mode per query, `lexical` (today), `semantic` or `both`, on the local index first and later across
  federation.
- Figures marked *estimate* rest on the stated assumptions; figures marked *to verify* were not checked against a
  source in this run. Only the brute-force scan was measured, on an Apple M4 Max, not on a Pi.
- Lexical ranking on a partial link graph and the merge of sharded nodes' results: `docs/design-ranking.md`.

## Today, in short

- **Index** (`crates/index/src/store/`): tantivy BM25 over per-language stemmed fields `title_{en,de,fr,neutral}`
  and `body_*` (D0008), title boosted. `top_ranked` multiplies each page's BM25 by the factor of
  `Ranking::tweak` (`ranking.rs`: ×1.5 per favor filter, ×0.3 per disfavor filter, adjacency penalty
  `(1 − 0.5)^share`) *before* the top-`limit` cut, favored pages (product above 1) before the others. AND first, OR when AND finds nothing (D0038). Stored per page: URL, title,
  `snippet_text` (text without `data-nosnippet`), description, language, snippet cap. The body text is indexed,
  not stored. About 3.2 KB per Wikipedia summary page (`docs/raspberry-pi.md`).
- **Engine merge** (`crates/engine/src/peers/merge.rs`, `fuse`): per canonical id the best `w / (60 + rank)` over local and
  peer sources, plus `MYRIAD_MERGE_SOURCE_BONUS` (0.1) of it per extra source (D0041). Peer hits are
  screened by block filters and weighted by the search's chosen favor/disfavor (D0059); labels are added after fusion.
  Only ranks cross the wire, never scores.
- **Federation** (`common::FederationRequest`/`FederationAnswer`): the query text, a stamp and nonce out; title, URL,
  snippet and rank back, at most 100, plus `or_fallback`.
- **Re-fetch check** (`crates/crawler/src/crawl/verify.rs`, D0064): one random hit per
  fresh peer answer, at most `MYRIAD_REFETCH_PER_MIN` (10); passes when the query's stems are in the fetched page's
  title or text.
- **Extraction** (`crates/crawler/src/extract.rs`): visible text without `head`, `script`, `style` and the like;
  language by whatlang on the first 4,000 characters; pages up to 2 MiB.

## What the README implies

- "Completely out of scope are LLMs" (M1). A sentence-embedding model is a small non-generative encoder, but the
  transformer kind is a language model in the literal sense. Whether it falls under the exclusion is the maintainer's call
  (Needs the maintainer 1). A static embedding model (a lookup table, below) is not a language model in any usual reading.
- Backend in Rust; one library per concern; minimal abstractions; best case a Raspberry Pi 3+ with RAM, bandwidth and
  disk knobs. So semantic search is **optional per node and off by default**; a node without it works as today.
- Resilience on fractured networks: the model is a pinned file shipped with the node, never fetched at run time.
- Privacy (value 6) and D0006: queries are never persisted. That extends to query vectors.
- Anti-slop (value 4): semantic retrieval favours fluent, on-topic text, which is what generated slop is. The block
  and disfavor filters stay the defence; semantic hits must pass through them exactly like lexical ones.

## 1 Embeddings

### Model class

| Model | Kind | Dims | Languages | Licence | Fit |
|---|---|---|---|---|---|
| `sentence-transformers/static-similarity-mrl-multilingual-v1` | static (token table, mean) | 1024, truncatable (Matryoshka) | multilingual | Apache-2.0 *to verify* | cheapest; quality below encoders, how far on this testbed is to measure |
| `minishlab/potion-multilingual-128M` (model2vec) | static | 256 *to verify* | multilingual | MIT *to verify* | as above |
| `sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2` | 12-layer encoder, ~118M params (mostly a 250k-token embedding table) | 384 | 50+ incl. en/de/fr | Apache-2.0 | max 128 tokens per input *to verify* |
| `intfloat/multilingual-e5-small` | 12-layer encoder, ~118M params | 384 | ~100 incl. en/de/fr | MIT *to verify* | 512 tokens; needs `query: ` / `passage: ` prefixes; similarities sit in a narrow high band |
| `sentence-transformers/all-MiniLM-L6-v2` | 6-layer encoder, 22M params | 384 | English only | Apache-2.0 | half the cost, but the index is en/de/fr |
| `BAAI/bge-m3`, `Alibaba-NLP/gte-multilingual-base` | 568M / 305M params | 1024 / 768 | multilingual | MIT / Apache-2.0 *to verify* | too large for a Pi |
| `jinaai/jina-embeddings-v3` | encoder | 1024 | multilingual | CC BY-NC 4.0 *to verify* | excluded if confirmed: non-commercial terms against GPL-3.0 distribution |

- Model weights are not crates: `make deny` never sees them. Each model needs a hand check like D0008's
  Exhibit B check: the weights' licence, the licences of the training data the card names (several retrieval models
  train on MS MARCO, whose terms are *to verify*), and the tokenizer files' licence.
- A multilingual model makes retrieval cross-lingual: a German query finds French pages. Lexical search does not do
  that today. The results page then needs the page language (section 7).
- **Recommendation:** a static multilingual model for the first stage (no inference runtime, negligible CPU, see
  below); a 12-layer multilingual encoder at 384 dimensions only if the static model's quality is measured as
  insufficient. Pin the file by SHA-256 like the Wikipedia ZIMs (D0104), fetched by a Makefile target.

### Where vectors are computed

| Option | For | Against |
|---|---|---|
| (a) **index**, at ingest and at query time | one model in one process for documents and queries, so model and version always match; re-embedding after a model change from the stored `snippet_text`, without a re-crawl; no wire change (`IngestDocument` unchanged); the verifier's similarity check can call it (section 5) | the ingest handler gets slower; embedding work must not starve searches (own thread budget) |
| (b) crawler at ingest, vector in `IngestDocument` | the crawler has the full text and already spends CPU on extraction | queries still need the model at index or engine: two copies in memory; versions can drift; a model change needs a re-crawl |
| (c) a new `embed` service | memory and CPU isolated, replaceable | one more container and HTTP hop; against "minimal abstractions" while one service suffices |

- **Recommendation:** (a), the index. A bounded queue and `MYRIAD_EMBED_THREADS` (default 1) keep it off the search
  path; the crawler's posts to `/documents` then wait, which paces the crawl to what the node can embed.

### Chunking

- The 12-layer encoders read 128 to 512 tokens; a 50 KB HTML page carries roughly 5 to 15 KB of text, about 1,250 to
  3,750 tokens at 4 characters per token (German compounds take more). One vector of a whole page averages topics away.
- Options: (1) **lead chunk**: title, description and the first ~256 tokens, one vector per page; (2) fixed chunks of
  ~256 tokens with ~32 overlap, up to `MYRIAD_EMBED_MAX_CHUNKS`, a page scoring its best chunk; (3) chunks at block
  boundaries from extraction (headings, paragraphs), which needs offsets `extract.rs` does not keep today.
- **Recommendation:** (1) on the Pi and in the first stage; (2) with a per-node chunk cap later, on the strong node.
  Chunks come from `snippet_text`, so re-embedding needs only stored data and the best chunk can serve as the snippet
  (section 6). Cost: text inside `data-nosnippet` is lexically searchable but not semantically (Needs the maintainer 6).

### CPU cost, *estimate*

Assumptions:

- A 12-layer, 384-wide encoder costs about 47 MFLOP per token at 256 tokens (2 × 21M non-embedding parameters plus
  attention), so about **12 GFLOP per 256-token chunk**; a short query of ~16 tokens about 0.75 GFLOP.
- Raspberry Pi 5: four Cortex-A76 at 2.4 GHz, NEON peak about 150 GFLOP/s fp32; an inference runtime reaches 50 to
  100 GFLOP/s on all four cores with int8 weights. Strong node: a ThinkPad P14s-class 8-core x86 (the README's
  machine; D0097 leaves the hardware open) at 300 to 600 GFLOP/s.
- Paces from D0097: the strong node's budget is 120 KiB/s, about 65,000 pages per 8-hour cycle, **2.3 pages/s**; the
  Pi's pace is chosen for the display, assumed **0.5 pages/s**. About 10 chunks for a 50 KB page.

| Work | Pi 5 (4 cores) | Strong node (8 cores) |
|---|---|---|
| one 256-token chunk | 0.12–0.25 s | 20–40 ms |
| one query | 8–15 ms | 1–3 ms |
| lead chunk per page at the D0097 pace | 6–12 % of the CPU | 5–9 % |
| all ~10 chunks per page at the D0097 pace | 60–125 %: not feasible | 46–92 %: only with skipping unchanged text |
| static model, any of the above | microseconds per page; tokenizing dominates, comparable to stemming | same |

- Revisits answered 304 cost nothing; a 200 with unchanged text can skip re-embedding when the index keeps a text
  hash per page.
- A 6-layer English model halves the encoder rows. The Pi 3 B+ (four A53, 1 GB) is out of reach for an encoder; a
  static model may fit, *to measure*.

### Rust inference options

| Option | Crate licence | Native code | Notes, what `make deny` would need |
|---|---|---|---|
| none (static model) | — | none | tokenizer plus table lookup plus mean, written in the index crate. mBERT-style WordPiece is ~150 lines; a SentencePiece Unigram tokenizer more. `safetensors` is an 8-byte length, a JSON header (serde_json, present) and raw tensors, readable without a crate. **No new dependency.** |
| `tract` (`tract-onnx`) | MIT OR Apache-2.0 | none, pure Rust; NEON kernels for ARM | ONNX import via `prost`; support for the quantized ops an int8 BERT export uses (`MatMulInteger`, `DynamicQuantizeLinear`) *to verify*; full tree's licences *to verify* |
| `candle` (`candle-core`, `-nn`, `-transformers`) | MIT OR Apache-2.0 | none on CPU (`gemm`); MKL, Accelerate, CUDA, Metal optional | BERT in `candle-transformers`; int8 for BERT-class models *to verify*; a large tree (`gemm`, `half`, `safetensors`, `rayon`, …) *to verify* |
| `ort` (ONNX Runtime) | MIT OR Apache-2.0; ONNX Runtime itself MIT | C++ library | default feature downloads prebuilt binaries at build time *to verify for the current version*: a build-time download outside `[sources]`, which cargo-deny does not see; alternative `load-dynamic` with a system library in the image; the C++ library's third-party notices by hand; aarch64 Linux builds *to verify* |
| `tokenizers` (Hugging Face), for any encoder | Apache-2.0 | default features pull `onig` (Oniguruma, BSD-2-Clause, **not** in `deny.toml`'s allow list) and C++ `esaxx` *to verify* | `default-features = false` with `fancy-regex` may avoid both *to verify*; otherwise `deny.toml` would widen, which needs the maintainer |

- Every option keeps `unsafe_code = "forbid"` in the workspace crates; unsafe inside dependencies is unaffected.
- What would need checking before any crate is added: `cargo deny check` on the candidate's full tree in a scratch
  project (licences, advisories, sources, duplicate versions), the tree's size and build time on the Pi's
  cross-build (`docs/raspberry-pi.md`), and whether any `build.rs` downloads.
- **Recommendation:** no inference crate in the first stage (static model). If an encoder is needed: `tract` first
  (pure Rust, ARM-oriented, no download), `candle` second, `ort` last because of its native library and build-time
  download.

## 2 Storage and search

### Vectors per page

- 384 dimensions, int8 per dimension with one f32 scale per vector (symmetric, max-abs), plus an 8-byte page-id hash:
  **396 bytes per vector**. Ranking by the int8 dot product of normalised vectors loses little against f32 (*to
  measure* on the testbed queries, section 8).
- Per page with one vector: +12 % on today's 3.2 KB per page. 10k pages 3.8 MiB, 100k 38 MiB, 1M 378 MiB. Four chunks
  per page multiply this by four.
- Further options if memory binds: fewer dimensions (Matryoshka models allow truncation to 256 or 128), or 1 bit per
  dimension (48 bytes) as a first pass with int8 rescoring of the best few hundred.

### Where the vectors live

| Option | For | Against |
|---|---|---|
| (A) a tantivy bytes fast field per document | deletes, purges, block releases and commits apply to vectors for free; the segment's `Ranking::tweak` factor applies during the scan as for BM25 | adding or replacing a vector means re-adding the document, whose body is not stored: a model change or a backfill re-indexes `snippet_text` as body and loses `data-nosnippet` words, or needs a re-crawl; schema change through `upgrade()`; scan speed over the column *to measure* |
| (B) **a sidecar file** in the index directory: fixed rows, loaded into memory, appended at commit, tombstoned and compacted at startup | the measured flat scan; vectors added later (backfill, model change) without touching tantivy; schema unchanged | own persistence code; must stay consistent with deletions, so each hit is looked up in tantivy (needed anyway for title, URL, snippet) and dropped when gone; the ranking factor is applied after the scan (below) |

- **Recommendation:** (B). Rows record the model id; rows of another model are ignored until re-embedded. The file is
  written at the index's commit, so a crash loses what D0046 already accepts losing. Lexical search is unaffected if
  the file is missing or corrupt.
- tantivy 0.27 has no dense-vector field as far as known (*to verify*); an upgrade that adds one would reopen this.

### Brute force or an ANN index

Measured: a dependency-free scan, int8 dot products accumulated in i32 over 16 lanes (auto-vectorised, no `unsafe`),
top 100 kept, random vectors, 384 dimensions. Apple M4 Max (14 cores), rustc 1.99.1, `--release`; medians of 21
queries (9 at 1M); two runs, and a third built with `-C target-cpu=native` gave the same times. The program was a
throwaway in the session scratchpad, not kept; its kernel, per vector:

```rust
let mut acc = [0i32; 16];
for (ca, cb) in a.chunks_exact(16).zip(b.chunks_exact(16)) {
    for i in 0..16 { acc[i] += ca[i] as i32 * cb[i] as i32; }
}
acc.iter().sum()
```

| Vectors | int8 data | int8, 1 thread | int8, 4 threads | f32, 1 thread (for comparison) |
|---|---|---|---|---|
| 10,000 | 3.7 MiB | 0.27–0.41 ms | 0.26–0.27 ms | 0.21–0.28 ms |
| 100,000 | 36.6 MiB | 1.24–1.32 ms | 0.53 ms | 2.13–2.32 ms |
| 1,000,000 | 366 MiB | 10.9–11.2 ms | 3.0 ms | 21.4–22.9 ms |

- At 10k, thread start-up dominates and int8 widening costs as much as it saves. From 100k, int8 is about twice as
  fast as f32 (a quarter of the bytes) and scales with threads, to about 120 GB/s at 1M on four threads here. A Pi
  has a small fraction of that bandwidth, so there memory, not arithmetic, will bound the scan.
- Pi 5, *estimate*: a core 5 to 10 times slower than an M4 performance core and roughly 5 to 10 GB/s of memory
  bandwidth give about **1–2 ms at 10k, 5–15 ms at 100k, 40–100 ms at 1M** with four threads. *To measure on the Pi.*
- ANN (HNSW and kin): needed only when a scan exceeds the latency budget. Costs: graph links of about 128 bytes per
  vector at M = 16 on top of the vectors, a build that is CPU-heavy on a Pi, deletions that degrade the graph (every
  revisit 404 and block purge), recall below 100 %, and a dependency (`hnsw_rs`, `instant-distance`, `usearch` with
  C++; licences *to verify*).
- **Recommendation:** brute force, threads from `std::thread::scope` (no new crate). Revisit when one node holds more
  than about 1M vectors or a Pi scan passes ~100 ms; try 1-bit pre-filtering before an ANN index.

### Memory on a 4 GB Pi

- Today: about 250 to 400 MB for all services with the Pi settings (`docs/raspberry-pi.md`).
- Encoder (12-layer multilingual, int8): about 120 MB of weights, of which ~96 MB is the 250k-token table, plus the
  runtime's working memory per thread (*to measure*). Static model: 25 to 130 MB depending on vocabulary and the
  dimensions kept (*to verify per model*).
- Vectors: 38 MiB at 100k pages, 378 MiB at 1M with one vector per page.
- A 4 GB Pi holds a 100k-page node with an encoder comfortably and 1M lead vectors at a squeeze. A Pi 3 B+ (1 GB):
  static model and lead vectors only, up to roughly 100k pages (*estimate*), or semantic off.

## 3 Fusion

- **Hybrid:** the BM25 list (today's, up to 100) and the vector list (top 100 by similarity), fused by reciprocal rank
  fusion `Σ 1/(60 + rank)` (Cormack et al. 2009), with `MYRIAD_SEMANTIC_WEIGHT` (1.0) on the vector list's term.
- **Where:**

  | Option | For | Against |
  |---|---|---|
  | (a) **index** returns one fused list | the engine's merge and the federation answer stay as they are; a peer's answer is its own hybrid list; the factor and blocks act where they act today | the index grows a second ranking path |
  | (b) engine fuses local lexical, local semantic and peers in one `fuse` | one fusion place | `fuse` takes the *best* score plus a bonus per extra source (D0041): agreement of two methods on one node would count like agreement of two nodes; the index's `/search` would answer two lists |

  **Recommendation:** (a), with the sum as in standard RRF; the engine's best-plus-bonus stays for sources.
- **Favor, disfavor and the adjacency penalty:** today the factor multiplies BM25 before the cut, so a favoured page can
  enter the top 100. Options: (1) each list ranked by score × factor, then fused; (2) both lists unweighted, the fused
  score × factor, as the engine weights peer hits; (3) (1) for BM25 as today, and for the vector list a wider raw cut
  (top 300 by similarity) re-ranked by `(similarity − floor)⁺ × factor` before the cut to 100. A multiplier on raw
  cosine misbehaves: e5's model card reports scores mostly between 0.7 and 1.0 even for unrelated pairs (*to
  verify*), so ×0.3 sinks any page and ×1.5 lifts any page; subtracting the model's floor first restores the intended scale. Computing the factor for every one of 1M
  sidecar rows is too slow (decoding a page id cost about 6 µs, `ranking.rs`), hence the wider raw cut.
  **Recommendation:** (3). The lexical mode stays bit-for-bit today's ranking.
- **Similarity floor:** a vector list is never empty, even for nonsense. `semantic` mode drops hits below a per-model
  floor `MYRIAD_SEMANTIC_MIN_SIMILARITY`, calibrated on the testbed; `both` keeps the floor for vector-only hits.
- **Query syntax** (D0038): the embedded text is the query's positive words (`Reading::positive`).
  `-term` still excludes: vector hits whose page holds an excluded term are dropped (a tantivy check on at most 300
  ids). Phrases, `+` and prefixes act on the lexical list only. `or_fallback` stays a lexical notion.
- **Blocks:** blocked pages are purged from tantivy; vector hits are looked up there, so they vanish with them. The
  sidecar row is tombstoned on that lookup and dropped at compaction.
- **Labels and local overrides:** the engine adds labels after fusion, unchanged. Overrides act through the factor
  and the labels, unchanged.
- **Private index:** same mechanism on its own sidecar if the operator enables it; no factors, as today. Its vectors
  and model answers never leave the node.

## 4 Federation

| Option | Privacy | Model coupling | Cost |
|---|---|---|---|
| (a) **query text plus `mode`**; the peer embeds with its own model | as today: peers see the text | none: only ranks cross, and RRF needs no common score scale | one query embedding per peer (1–15 ms) |
| (b) the query vector | no gain: embeddings can be inverted to recover much of the text (Morris et al., "Text Embeddings Reveal (Almost) As Much As Text", 2023); a vector looks anonymous and is not | sender and peer must run the same model and version | saves the peer's query embedding |
| (c) both | worst of both | as (b) | — |

- **Recommendation:** (a). `FederationRequest` gains `mode` (absent = lexical, so older peers answer lexically);
  `FederationAnswer` states the mode actually used and the model id, so a peer without a model answers `lexical` and
  says so; each `FederationResult` gains `matched`: `lexical`, `semantic` or `both`. `NodeInfo` lists the node's
  modes and model id for the `/peers` page (adds to what PQ15 discusses). The signed body is the JSON as sent, so new
  optional fields do not break signatures.
- Peers on different models are fine under (a): each ranks by its own model, the asker fuses ranks. Only the
  verifier's similarity check (section 5) uses a model, and it uses its own.
- The peer-answer cache key gains the mode.
- **Low-trust peers:** a semantic hit cannot be checked by terms, and low-trust peers are where lying is expected.
  Options: (1) ask low-trust peers lexical only; (2) ask with the user's mode and show their semantic-only hits only in
  the low-trust section; (3) treat them like high-trust peers. **Recommendation:** (1).
- Sub-linear cost (README "scale") is unaffected: one query still goes to every peer the switches allow.

## 5 The re-fetch check

A semantic-only hit need not contain any query stem, so today's check fails honest peers. A peer that labels every
hit `semantic` must not escape the check either.

| Option | Strength | Cost |
|---|---|---|
| (a) **verify semantic-only hits by similarity at the verifier**: the crawler fetches and extracts as today, sends query and lead text to its index (`POST /similarity`, node-internal, nothing stored or logged), passes at or above a low per-model floor | catches dead, private and unrelated pages, the purpose D0064 gives the check; the peer's model does not matter | one lead-chunk embedding per check, at most 10 a minute: under 3 s of Pi CPU a minute with an encoder, negligible with a static model; thresholds per model |
| (b) accept semantic-only hits unverified at a lower weight (e.g. ×0.5) | none; a lying peer labels everything semantic | none |
| (c) lexical only between peers | full, as today | no semantic recall from peers |

- **Recommendation:** (c) until stage 3, then (a), with `matched` deciding which test applies: `lexical` and `both`
  by stems as today, `semantic` by similarity. A fail counts as today (halving, three in a row suspend). PQ4's
  question about what a failed re-fetch may conclude applies unchanged.
- An embedding spammer's page passes (a) as a keyword-stuffed page passes today's check; the check is not a quality
  test (D0064 on enrichment).

## 6 Snippets

- D0006 holds unchanged: description first; otherwise an extract from `snippet_text`; the publisher's
  `nosnippet`/`max-snippet` cap; `data-nosnippet` text never shown.
- A semantic-only hit usually has no query word in the text, so `snippet::build` already falls back to the lead.
- With chunks (stage 4): the extract starts at the best-matching chunk. Chunks are cut from `snippet_text`, so the
  extract can never come from `data-nosnippet` text.
- Strict mode and peer snippets: unchanged.
- **Recommendation:** no snippet change before chunks; then the best chunk as the query-dependent extract.

## 7 The user surface

- **Search mode** per query, like `local_only` (D0011) and D0059's per-search choices: an engine parameter
  `mode=lexical|semantic|both`, the node default `MYRIAD_SEARCH_MODE` (`lexical`) in `SearchDefaults`, and three radio
  buttons in the search form ("Words", "Meaning", "Both") that work without JavaScript. Modes the node lacks are not
  offered; an unknown or unavailable mode is a 400, as an unknown switch value is today.
- **Why a hit matched:** a small tag per result, "words", "meaning" or "words and meaning", from the index's
  `matched`; for a peer hit it is the peer's claim and is shown as such. A semantic hit in another language than the
  query shows the page's language. No similarity numbers: they invite more trust than they deserve.
- Local results and peer results keep today's layout and low-trust section.

## 8 Staging

Each stage is built behind its own setting, lexical stays the default, and each needs the maintainer's go first.

1. **Measure offline** (scratchpad, no workspace change). Candidate models on a judged query set from the Wikipedia
   sample: per language, ~30 known-item queries made from an article's lead sentence with its title words removed,
   the article as the answer; plus ~20 ordinary queries. MRR@10 and recall@100 for lexical, semantic and RRF; ingest
   cost per page on this machine. *Needs before:* the model download and its licence check (Needs the maintainer 1–3).
2. **Semantic re-ranking of the top 100 BM25 hits, local index only.** Lead vectors embedded at ingest by the index
   into the sidecar; at query time the BM25 top 100 are fused with their own similarity order. No new recall, so no
   embedding spam from outside the lexical candidates, no federation, snippet or UI change beyond a node setting.
   Measure: quality as in stage 1 on the live testbed, ingest pace with and without, index memory, and the scan on a
   Pi. *Needs before:* the model, index-side embedding, the sidecar (Needs the maintainer 2, 4).
3. **Semantic retrieval and hybrid on the local index.** Full scan, the similarity floor, the three modes, the form
   switch and the "why" tag; federation stays lexical (section 5 (c)). *Needs before:* the factor rule (Needs the maintainer
   5), the UI wording, the floor's calibration.
4. **Federation.** `mode`, model id and `matched` on the wire; low-trust peers lexical only; the similarity
   re-fetch. *Needs before:* sections 4 and 5 (Needs the maintainer 7, 8) and the D0011 and D0013 amendments.
5. **Chunks on strong nodes, best-chunk snippets; an encoder if the static model fell short; ANN only past ~1M
   vectors.** *Needs before:* chunk cap, inference crate and its `make deny` result (Needs the maintainer 3).

## Stage 1 results (2026-10-30, unattended)

Measurement only; no service, dependency or configuration changed. Reproduce: `make semantic-model` once (downloads
the model into `testbed-data/models/`, SHA-256 pinned), then `make search-quality SEMANTIC=1` (skips with a message
when the model is missing). Code: `crates/testbed/tests/semantic_quality/` (an ignored test, so `make check` stays
container-free and model-free; no new crate).

**Model.** `minishlab/potion-multilingual-128M` (model2vec): 500,353 SentencePiece Unigram tokens, 256 dimensions,
f32 table of 512,361,472 bytes, mean pooling, L2-normalised. Source:
`https://huggingface.co/minishlab/potion-multilingual-128M`. `model.safetensors` SHA-256
`14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397`, `tokenizer.json` SHA-256
`19f1909063da3cfe3bd83a782381f040dccea475f4816de11116444a73e1b6a1`. Licence: MIT (model card). Not yet hand-checked
(Needs the maintainer 2): the card says it is distilled from `BAAI/bge-m3` (MIT *to verify*) and trained on the C4 dataset
(ODC-By *to verify*), and carries no separate licence for the tokenizer file. The tokenizer and pooling are
re-implemented in the test (about 150 lines, no crate): whitespace folding without NFKC, Viterbi over piece scores, unknown
tokens dropped. Sanity (cosine): dog/Hund 0.70, dog/chien 0.71, dog/puppy 0.71, dog/railway station 0.01, "The capital of France"/Paris
0.54, /banana bread 0.01. There is no reference tokenizer in this environment, so token ids were **not** compared with
the reference implementation.

**Setup.** The corpus of `make search-quality` (`target/search-corpus`: en 14,510, de 6,322, fr 5,573 pages), one
store per language. Lexical is the real `index` binary run as a local process (default ranking, did-you-mean off),
through `POST /documents` and `GET /search?limit=100`; its title numbers equal `make search-quality`'s. Semantic:
document vectors from title plus text, either the first 256 tokens ("lead") or all tokens ("full"); a query is
embedded the same way; brute-force dot product over all pages, top 100. Hybrid: reciprocal rank fusion
`1/(60 + rank)` over the lexical and the semantic top 100, equal weights. Query sets: every unique title (as
`make search-quality`), plus 500 seeded topic queries per language built as the index's topic test builds them (two
rare lead words; one title word plus one rare lead word). The page the query came from is the only relevant page.

**Quality** (all three languages summed; MRR over the top 100; per-language and 1-word rows are in the test's output):

| Query set | Method | Rank 1 | Top 10 | MRR@100 |
|---|---|---|---|---|
| title, 26,405 | lexical | 99.8 % | 99.9 % | 0.999 |
| | semantic lead | 66.4 % | 88.5 % | 0.744 |
| | semantic full | 64.2 % | 87.6 % | 0.727 |
| | RRF lexical + lead | 93.5 % | 99.8 % | 0.962 |
| | RRF lexical + full | 93.8 % | 99.8 % | 0.964 |
| 1-word title, 7,311 | lexical | 100 % | 100 % | 1.000 |
| | semantic lead | 58.7 % | 82.6 % | 0.673 |
| | RRF lexical + full | 92.1 % | 99.7 % | 0.953 |
| shared 1-word title, 243 | lexical | 99.6 % | 100 % | 0.998 |
| | semantic lead | 39.9 % | 77.4 % | 0.530 |
| | RRF lexical + full | 67.1 % | 97.9 % | 0.778 |
| topic, two rare lead words, 1,500 | lexical | 92.6 % | 99.7 % | 0.958 |
| | semantic lead | 5.3 % | 16.3 % | 0.090 |
| | RRF lexical + full | 63.2 % | 99.5 % | 0.801 |
| topic, title word + rare word, 1,500 | lexical | 96.2 % | 100 % | 0.979 |
| | semantic lead | 27.5 % | 53.7 % | 0.364 |
| | RRF lexical + full | 84.5 % | 99.8 % | 0.917 |

By language, semantic lead on titles: en 0.695, de 0.832, fr 0.772 MRR (lexical 1.000, 1.000, 0.996). Lead against full
differ by at most a few points either way, so "full" has no clear advantage over the cheaper lead vector.

**Cost** (Apple M4 Max, one thread for embedding; **not measured on a Pi**):

| | en (14,510 pages) | de (6,322) | fr (5,573) |
|---|---|---|---|
| lexical ingest over HTTP, commits included | 0.9–1.0 ms/page | 0.9 | 0.9–1.6 |
| static embedding at ingest (tokenize, cold word cache, both vectors) | 0.11–0.16 ms/page (726 tokens/page) | 0.10 (412) | 0.10 (522) |
| lexical query over HTTP | 0.8 ms | 0.3 | 0.5 |
| query embedding | 0.002 ms | 0.002 | 0.003 |
| brute-force scan, one variant, 256 dims | 1.2 ms | 0.5 | 0.5 |
| vectors per variant, f32 | 14.9 MB | 6.5 MB | 5.7 MB |

- The table dominates memory: the test process went from 7 MB to 610 MB RSS on loading (512 MB f32 table, loaded in
  0.2 s). The index process held 73–128 MB for these corpora. A 1 GB Pi cannot hold the table as f32; a 4 GB Pi can.
  Reducing it (f16 or int8 rows, dropping tokens that never occur in en/de/fr text) was **not tried**.
- Scan time is linear in pages: about 8 ms at 100k pages and 80 ms at 1M on this machine (*estimate*; a Pi is slower,
  not measured). Embedding is cheaper than the lexical ingest it sits next to.

**Reading.**

- Known-item queries are the lexical engine's best case and the semantic model's worst: the query is the page's own
  words, and exactly one page counts. This measurement can show how much a semantic list *costs* on such queries
  (equal-weight RRF lowers rank 1 on titles from 99.8 % to 93.5 %, and on shared one-word titles from 99.6 % to 67 %),
  not what it *gains* on paraphrased, descriptive or cross-lingual queries, where lexical search finds nothing and a
  semantic list could. It has no judged set for those.
- On the two-rare-word topic queries the static model is close to useless (MRR 0.09): rare words carry a page's identity
  and a mean over 500k-vocabulary tokens washes them out.
- The static model is cheap in CPU, but not free in memory, and its quality alone (MRR 0.74 on titles) is below what
  would justify replacing or even equally weighting lexical results.
- Small differences between repeated runs of the lexical part (a tenth of a point in fr topic rows) come from index
  segment timing; the semantic part is deterministic.

**Recommendation for stage 2.** Do not start the re-ranking build yet. This stage found no evidence that the static
model improves any query set this testbed can judge, and one clear cost in memory. If semantic search stays on the
plan (it is the maintainer's call, Needs the maintainer 1), first build the missing measurement: a judged set of paraphrase,
descriptive and cross-lingual queries (about 50 per language, written by hand or generated and checked by hand;
a policy choice about what counts as relevant, to add to `docs/policy-questions.md` if she wants it), and measure
lexical, semantic and fusion on it. Only if semantic gains there, stage 2 as designed (re-rank the BM25 top 100 with
a low weight, lexical stays the default), with a reduced table size as a precondition for Pi nodes with 2 GB or less. An
encoder stays out of scope until a static model has been shown to fall short on that judged set.
(Stage 1b below built that set; its recommendation replaces this one.)

## Stage 1b: paraphrase and cross-lingual (2026-10-30, unattended)

Measurement only; same model, corpus and code as stage 1. The judged set is `crates/testbed/tests/semantic_quality/queries.txt`
(420 queries, version 1; how they were made and their bias: `queries.md` beside it). It runs with `make search-quality
SEMANTIC=1` (the same test target) or `cargo test --release -p testbed --test semantic_quality paraphrase -- --ignored
--nocapture`.

**Set.** 100 articles per language (en, de, fr), drawn with a fixed seed from pages of at least 1,500 characters. For
each, one paraphrase written without the title's words (300 queries, 13.8 words on average). For the first 40 articles
per language, one cross-lingual query: an English query for 40 German and 40 French articles, a German (20) or French
(20) query for 40 English articles (120 queries). Exactly one page counts as relevant. **An LLM wrote every query**
(Claude, from the article text, one pass, no second judge, no human sample): they use the article's own vocabulary and
name entities a person who forgot the title might not remember, which probably flatters lexical search through shared
proper nouns, and the embedding model too. Direction and size of the net bias are unknown. Four paraphrases still share
a generic word with the title (`division`, `série`, `parc`, `seit`).

**Setup.** As stage 1 (lexical = the real `index` binary, semantic = title plus text, lead 256 tokens or full, brute
force; RRF `1/(60 + rank)` over the two top-100 lists). Paraphrases ran against one index per language and again against
one index with all 26,405 pages; cross-lingual queries only against the combined index. The number of queries per row is
small: with 300 queries the standard error of an MRR is roughly 0.03, with 20 or 40 queries it is 0.05 to 0.08, so
differences below that are noise. Results are deterministic across two runs.

| Query set | Method | Rank 1 | Top 10 | In top 100 | MRR@100 |
|---|---|---|---|---|---|
| paraphrase, all languages, combined index, 300 | lexical | 31.3 % | 71.7 % | 91.7 % | 0.446 |
| | semantic lead | 19.0 % | 46.7 % | 77.7 % | 0.285 |
| | semantic full | 21.0 % | 59.0 % | 86.3 % | 0.331 |
| | RRF lexical + lead | 35.7 % | 79.0 % | 93.7 % | 0.499 |
| | RRF lexical + full | 41.0 % | 84.7 % | 94.3 % | 0.565 |
| paraphrase en, own index, 100 | lexical | 41.0 % | 78.0 % | 94.0 % | 0.554 |
| | semantic full | 29.0 % | 67.0 % | 89.0 % | 0.415 |
| | RRF lexical + full | 44.0 % | 87.0 % | 97.0 % | 0.578 |
| paraphrase de, own index, 100 | lexical | 33.0 % | 70.0 % | 92.0 % | 0.464 |
| | semantic full | 25.0 % | 59.0 % | 88.0 % | 0.357 |
| | RRF lexical + full | 43.0 % | 82.0 % | 95.0 % | 0.581 |
| paraphrase fr, own index, 100 | lexical | 32.0 % | 69.0 % | 98.0 % | 0.436 |
| | semantic full | 25.0 % | 67.0 % | 93.0 % | 0.382 |
| | RRF lexical + full | 48.0 % | 92.0 % | 99.0 % | 0.630 |
| cross-lingual, all pairs, 120 | lexical | 1.7 % | 16.7 % | 40.0 % | 0.069 |
| | semantic lead | 5.0 % | 25.0 % | 59.2 % | 0.123 |
| | semantic full | 6.7 % | 24.2 % | 60.0 % | 0.127 |
| | RRF lexical + lead | 5.8 % | 29.2 % | 61.7 % | 0.141 |
| | RRF lexical + full | 4.2 % | 30.8 % | 61.7 % | 0.133 |
| cross-lingual English query, German article, 40 | lexical / semantic full / RRF full | 2.5 / 5.0 / 0.0 % | 20.0 / 20.0 / 27.5 % | 35 / 42.5 / 50 % | 0.096 / 0.107 / 0.088 |
| cross-lingual English query, French article, 40 | lexical / semantic full / RRF full | 2.5 / 7.5 / 5.0 % | 12.5 / 17.5 / 25.0 % | 40 / 60 / 60 % | 0.067 / 0.112 / 0.106 |
| cross-lingual German query, English article, 20 | lexical / semantic full / RRF full | 0 / 5 / 10 % | 15 / 35 / 35 % | 45 / 70 / 70 % | 0.036 / 0.149 / 0.232 |
| cross-lingual French query, English article, 20 | lexical / semantic full / RRF full | 0 / 10 / 5 % | 20 / 35 / 45 % | 45 / 85 / 80 % | 0.048 / 0.173 / 0.181 |

Lexical finds cross-lingual targets only where a proper noun is shared (the 40 % in the top 100, rank 1 in two of 120).

**Reading.**

- On paraphrases lexical search is no longer near-perfect (rank 1 in 31 % of queries, top 10 in 72 %, against 99.8 % for
  titles), so there is room to gain. The static model alone is worse than lexical (MRR 0.33 against 0.45 with full
  vectors; the lead variant is worse still, 0.29), which agrees with stage 1.
- The fusion is better than either list: RRF lexical + full lifts rank 1 from 31.3 % to 41.0 %, top 10 from 71.7 % to
  84.7 % and MRR from 0.446 to 0.565 on 300 queries. The gain holds in each language (MRR +0.02 en, +0.12 de, +0.19 fr; the
  en gain is within noise). Full vectors are better than lead vectors on paraphrases here, unlike on titles. RRF with lead
  vectors gains less (0.499).
- The cost seen in stage 1 does not go away: on titles equal-weight RRF lowered rank 1 from 99.8 % to 93.8 %. Paraphrases
  gain about ten points of rank 1; known-item titles lose about six. Which matters more is a product choice, and the
  measurement does not say how often users type which.
- Cross-lingual retrieval is poor for every method. The static model beats lexical (MRR 0.127 against 0.069, top 100
  60 % against 40 %), but even the best method puts the page in the top 10 in only 31 % of queries. The sets of 20 to 40
  queries per direction are too small to rank the methods against each other; nothing here supports claiming that the
  static model "does cross-lingual search".
- The lexical top 100 holds the page for 92 % of paraphrases and 40 % of cross-lingual queries. A re-rank of the BM25 top
  100 (stage 2 as designed) can therefore reach at most those shares; fusion of two retrieval lists, as measured here, is
  not what stage 2 describes and needs the vectors scanned over all pages (about 1 ms per 10,000 pages, stage 1 costs).
- Not measured: a re-rank of the BM25 top 100 itself, weights other than equal, a different model, an encoder, short
  keyword queries, obscure pages, queries written by people.

**Recommendation.** The stage 1 conclusion (no gain on any judged set) no longer holds: on LLM-written paraphrases
the fusion of lexical and static-embedding results is clearly better than lexical alone, in each of three languages;
on cross-lingual queries both are weak and the sample is too small to decide. The decision for the maintainer (Needs the maintainer 1)
is now less "is there any gain" than "is a gain on descriptive queries worth 512 MB of table, a vector store and a
loss of about six points of rank 1 on exact-title queries". If yes, build stage 2 with two changes from its draft:
(1) fuse the full-scan semantic top 100 with the lexical top 100, not re-rank the lexical list alone, since a re-rank
cannot recover the 8 % of paraphrases lexical misses; (2) keep lexical dominant for queries that are exactly a title or
a quoted phrase (the cost side), for example by weighting RRF or skipping the semantic list when lexical rank 1 is
a title match, and measure that variant before shipping. Before any decision rests on these numbers, repeat the paraphrase
measurement with queries written or checked by people (a sample of 50 per language is enough to see whether the
direction holds), and treat the cross-lingual rows as not established.

## 9 Risks

- **Index size and memory:** +12 % disk per vector per page; 378 MiB of RAM at 1M lead vectors. Chunks multiply both.
- **Crawl slowdown on the Pi:** with an encoder, embedding becomes the crawl's pace; all chunks are not feasible at
  0.5 pages/s. The queue and `MYRIAD_EMBED_THREADS` bound it; search latency must be checked under crawl load.
- **Model updates:** a new model invalidates every vector. With the sidecar and stored `snippet_text`, re-embedding is
  local (100k pages: minutes with a static model, hours on a Pi with an encoder, *estimate*); during it, pages without
  a current vector are lexical-only. Peers on different models stay compatible (section 4 (a)). A model is pinned by
  SHA-256; changing it is an operator act, never automatic.
- **Adversarial content:** keyword stuffing is bounded by BM25 saturation; embedding spam is different: text written
  to sit near many queries ("hub" pages), hidden CSS text the extractor keeps, generated pages that paraphrase popular
  topics. Mitigations: re-ranking only (stage 2) adds no new candidates; lead-only vectors; the similarity floor; the
  block, disfavor and penalty paths apply to semantic hits; low-trust peers lexical only. The README's bloom filters
  remain the main defence; semantic search makes them more important, not less.
- **Data voids** (PQ7): for rare queries the vector list always returns *something*, the nearest page, which may be
  propaganda written for that void. Lexical search returns nothing there. The floor and PQ7's options apply; this is a
  new policy question (PQ21).
- **README fit:** the LLM exclusion (Needs the maintainer 1); the Pi 3+ target is met only with semantic off or static; the
  README names no semantic search, so it serves value 1 ("useful again") and value 3 (discovery) and must not weaken
  value 4 (anti-slop).
- **Estimate risk:** every CPU and Pi figure above except the M4 scan is an estimate.

## Needs the maintainer

1. **Is an embedding model within the README's "LLMs out of scope"?** Recommendation: a static embedding model is in
   scope; a transformer encoder only after M1 or with an explicit yes. Alternatives: no semantic search in M1; any
   small encoder allowed.
2. **Model class and licence check.** Recommendation: a static multilingual model first, pinned by SHA-256 and
   fetched by a Makefile target after its licence (weights, tokenizer, training data) is checked by hand.
   Alternatives: `paraphrase-multilingual-MiniLM-L12-v2` (Apache-2.0) or `multilingual-e5-small` (MIT *to verify*)
   from the start.
3. **Inference crate**, only for an encoder. Recommendation: `tract`, after a scratch `cargo deny` of its tree; no
   `deny.toml` change. Alternatives: `candle`; `ort` with a system ONNX Runtime; any of them needing `onig` or another
   licence would widen `deny.toml`, which stays her call.
4. **Where vectors are computed and kept.** Recommendation: the index embeds at ingest and query time, vectors in a
   sidecar file. Alternatives: crawler-side embedding with a vector in `IngestDocument`; a tantivy fast field; a
   separate `embed` service.
5. **How favor, disfavor and the penalty act on semantic hits.** Recommendation: a wider raw cut re-ranked by
   `(similarity − floor)⁺ × factor`, then RRF with the unchanged BM25 list. Alternatives: the factor on the fused
   score; the factor on raw similarity.
6. **`data-nosnippet` text and embeddings.** Recommendation: embed from `snippet_text` only (searchable lexically,
   not semantically). Alternative: embed full text and map chunks back to `snippet_text` for snippets.
7. **Federation wire.** Recommendation: query text plus `mode`; answers state mode and model; per-hit `matched`;
   low-trust peers lexical only. Alternatives: query vectors (no privacy gain, model lock-in); semantic-only hits of
   low-trust peers in their own section.
8. **Re-fetch of semantic peer hits.** Recommendation: lexical-only federation until the similarity check exists,
   then the check at the verifier's index. Alternatives: unverified at a lower weight; lexical-only for good.
9. **UI wording and default.** Recommendation: "Words / Meaning / Both", node default `lexical`, a per-result "why"
   tag, no scores. Alternative: `both` as default once stage 3 is measured.
10. **Chunk policy on the strong node.** Recommendation: lead only until stage 5, then `MYRIAD_EMBED_MAX_CHUNKS` with
    re-embedding skipped for unchanged text. Alternative: lead only for good.
11. **PQ21** in `docs/policy-questions.md`: what a semantic match claims, and whether unverifiable "related" pages
    are shown.

## ADRs this would change

- **0006** (snippets, queries): query vectors are never persisted, like queries; the best-chunk extract; vectors as
  stored derived data of a page.
- **0008** (index languages, choice 2): a language-independent vector next to the per-language stems; cross-lingual
  hits.
- **0004 / 0011** (federation): choice 3's wire types (`mode`, model id, `matched`), choice 6's cache key, choice 7's
  switches (the mode), choice 8's re-fetch for semantic hits.
- **0013**: choice 5's multipliers applied to similarity, choice 13's query semantics per mode, choice 15's re-fetch
  terms.
- **0016** (request limits), if a peer's query embedding needs its own budget.
- **0005 / README scope**, through Needs the maintainer 1.
- A new ADR for the model, its pin and its licence check, as D0104 did for the Wikipedia files.
