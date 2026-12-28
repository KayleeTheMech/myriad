# Query-language proximity ranking (design sketch)

- Status: **draft for the maintainer**, not built. A plan for boosting results whose detected language
  matches the query's language (a German query favors German results).
- Starting point: "adjusts the ranking based on proximity of the query language (Query language
  german <-> german results are favored)".
- **Verified** marks what was read in the code; **assumed** marks what no test has shown.

## 1 What already exists (verified)

- **Page language is indexed.** The crawler detects it with `whatlang`
  (`crawler/src/extract.rs::detect_language`: en/de/fr else `None`, only when
  `whatlang::Info::is_reliable`), sends it as `IngestDocument.language`, and the index stores it
  in the `language` field (`crates/index/src/store/schema.rs:191`) as the slot name
  `"en"`/`"de"`/`"fr"`/`"neutral"` (`store/mod.rs:215`). The field is `STORED` only, **not
  `FAST`**.
- **Query language is detected nowhere** today.
- **Ranking is split in two** (`docs/design-ranking.md` §1): the index's score tweak
  (`crates/index/src/ranking.rs::Ranking::tweak` → `Factors`), and the engine's RRF merge
  (`crates/engine/src/peers/merge.rs::fuse`). Only ranks cross the wire — `SearchResult`
  (`crates/common/src/search.rs`) has no `language` field.
- The tweak already reads the `host`/`domain`/`id`/`filters` fast columns; `top_ranked` prunes
  with an upper bound `max_label * hosts_max` (`store/search.rs:336`).

## 2 Design

**Goal:** a German (or en/fr) query gets a configurable score boost on results in the same
detected language. A *soft* multiplier, not the hard "favored comes first" reorder — a matching
language must not reorder like a favor filter.

**Recommended scope (index-only, no protocol change):** each node's index detects the query
language and multiplies matching-language pages' scores. This covers federated results too,
because every peer's index runs the same query and therefore orders its own answer
language-first; the asker's fusion then sees already-language-ordered lists. This mirrors how the
index already owns BM25 plus favor/disfavor.

### 2.1 The changes

1. `common` — a shared detector `common::language::detect(text) -> Option<Language>`, the exact
   mapping of `detect_language` (whatlang, `is_reliable`, en/de/fr else `None`). Add
   `whatlang.workspace = true` to `crates/common/Cargo.toml`. Optional cleanup:
   `crawler/src/extract.rs::detect_language` delegates to it (DRY, matches "shared common
   library").
2. Index config — `MYRIAD_LANGUAGE_BOOST`, a float ≥ 1.0, default **1.0 (off)**. New field
   `Config::language_boost`, read like `linking_hosts_boost` (`crates/index/src/config.rs`),
   validated naming the variable. Add it to `config/index.toml` and the config tests.
3. Schema — add `FAST` to `language` (`schema.rs:191`), bump `SCHEMA_VERSION` to 6 with the
   `schema_version(6)` branch. Old segments have no `language` column → the tweak reads `None` →
   those pages get no boost until re-crawled (the same precedent as `title_key`/`spell`).
4. `store/search.rs::search_with` — detect the query language once (only when
   `language_boost > 1.0`), pass it into `ranking.tweak`.
5. `ranking.rs` — carry `language: Option<Language>` and `language_boost` into `Factors`. In the
   `tweak` closure, read the `language` fast column (cached by ordinal, like `host`/`domain`),
   and multiply `score * label_factor * adjacency * lang_factor`, where `lang_factor` is the
   boost when the page's slot name equals the query language's slot name else 1.0. `favored`
   stays driven by the label factor only.
6. **Correctness-critical:** fold the language boost's maximum into the pruning bound.
   `Tweak::max` (currently `max_label`) must become `max_label * language_boost` (or `top_ranked`
   must multiply it in alongside `hosts_max`). Missing this means `pass`'s
   `threshold = lowest / max` silently drops matching pages that could still win.
7. Docs — `docs/operator.md` (the ranking area) and a short note in `ARCHITECTURE.md`'s
   index/ranking lines; a `docs/design-ranking.md` §3 row.

### 2.2 Out of scope (follow-up, flag if wanted)

Weighting language *across* sources in the engine merge. That needs `language` added to the
federation answer (`SearchResult`) and a boost in `fuse`, i.e. a protocol change plus
serialization/tests. It only matters for the "peer's weak English #1 vs peer's German #5" case,
already documented as the RRF "weak rank 1" problem (`design-ranking.md` §4).

## 3 Tests

- `ranking/tests.rs`: factor unit tests — matching language boosted, non-matching and undetected
  pages at 1.0, boost does not set `favored`, boost multiplies independently of the
  favor/adjacency cancel.
- `store/search/tests.rs` + `schema/tests.rs`: schema version 6 upgrade path; an old segment
  without the column gets no boost and no error.
- Config test: `MYRIAD_LANGUAGE_BOOST` accepted/rejected values.
- `make search-quality` (`crates/index/src/quality.rs`): measure the mixed-store effect on
  German/French title queries before/after, matching the §2 methodology of `design-ranking.md`.

## 4 Open decisions for the maintainer

- **Default on or off.** Recommended off (1.0), measure first — the same rationale as
  `anchor_text`/`linking_hosts_boost`.
- **Boost only vs. also demote non-matching.** The request says "favored", so boost-only; a
  disfavor option is a one-line extension if wanted.
- **Detection reliability on short queries.** whatlang on a one-word query ("python", "rust")
  often returns `None` → no boost. Expected; the crawler already relies on the same `is_reliable`
  filter. Not a failure, but it caps the feature's effect on short queries.

## 5 Work order

1. `common::language::detect` (+ optional crawler delegation)
2. Schema FAST + version 6 + upgrade
3. `MYRIAD_LANGUAGE_BOOST` config + tests
4. `ranking.rs` factor + `Tweak::max` bound + `search_with` detection
5. Unit tests + config/schema tests
6. `search-quality` measurement; tune the default if the numbers justify
7. Docs
