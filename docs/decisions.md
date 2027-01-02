# Decisions

DRAFT of 2026-10-31 for the maintainer's reading. Every decision the project has taken, in one place: what is settled, why,
and what it binds in the code. It condenses the former ADRs 0001 to 0022, the P entries of the post-overnight decision
log, the "Needs the maintainer" items of the run logs and the defaults of the first full-auto plan. Those documents are no
longer in the repository; the ids they used survive as labels in the **Source** lines and in the mapping table at
the end.

How to read an entry:

- **Decision**: what holds now. **Why**: the reason. **Binds**: the code, setting or document it constrains.
  **Status**: see below. **Source**: the old ids it condenses (ADR, P, run entry, timetable row, PQ).
- Status values:
  - **decided**: the maintainer took it (an ADR, a P entry, an answer in a review or the timetable), with the date;
  - **provisional**: a run chose or built it and she has not confirmed it; the run is named. It holds until she
    says otherwise;
  - **superseded**: replaced by a later decision; listed once in "Superseded" at the end, not as an entry.
- Ids: D0001 to D0022 keep the ADR numbers and their subject; new entries are numbered from D0023 in the order they
  appear. A checkpoint ADR (0008, 0009, 0011, 0012, 0013) keeps only its decision paragraphs; choices of it that
  have their own subject are entries of their own, listed in the mapping table.
- Terms: a **filter** is the published, subscribable, Bloom-shipped thing (slop, useful, transphobic, …); the code
  said "list" before the rename of D0112. The **filters service** was the `lists` service (`crates/filters`,
  `filters-1`). Paths, routes and settings are named as after that rename and with the new ports of D0093.
- Open questions are not here: policy and trust choices are in `docs/policy-questions.md` (PQ1 to PQ43), backlog
  items were kept in a timetable that is not part of this repository. A run never decides a PQ.

Run names used in sources: overnight 2026-10-26 (D-numbers of its log), evening 2026-10-26 (R1 to R3), run 2.3 (T1
to T3), run 1 (Run1-…), overnight 2026-10-27 (N0 to N12, written N…/27), afternoon 2026-10-27 (A1 to A3), overnight
2026-10-28 (O1 to O34), midday 2026-10-29 (R1 to R5, written R…/29), readability 2026-10-29 (B1 to B4), spike
2026-10-29 (S1 to S3), evening 2026-10-29 (E1 to E43), night 2026-10-30 (N1 to N36, written N…/30), afternoon and
evening 2026-10-30 (lane logs, cited as `log-lane-…`). WO is the work order "# Next run".

## Ids

### D0001 Canonical page and domain ids

- **Decision:** a page id is `host[:port]/path[?query]`: http and https share it; ports 80 and 443, fragment and
  credentials dropped; host lowercased, punycode, trailing dot stripped; `www.` and subdomains kept; path case and
  trailing slash kept; unreserved escapes decoded; tracking parameters dropped (`utm_*`, `oly_*`, `vero_*`, the click
  ids, `_ga`, `_gl`, `si`, `mkt_tok`; `ref` and `source` kept), the rest sorted by key. A domain id is the registrable
  domain per the Public Suffix List with its private section; an admitted IP host is its own domain id.
- **Why:** filters, votes and the index are keyed by these ids, so every change re-keys every published filter.
- **Binds:** `crates/common/src/ids.rs`; `Cargo.lock` committed (pins the `psl` snapshot). A `psl` upgrade or a new
  tracking parameter is an id migration, not a routine change. Open: `+` and `%20` in queries are not unified.
- **Status:** decided (the maintainer, 2026-10-24).
- **Source:** ADR 0001, ADR 0005 (tracking parameters), ADR 0009 (IP hosts), plan 2.4.

### D0023 Filter entries are `page:` and `domain:` ids in one set

- **Decision:** a filter holds page ids and domain ids, written `page:<id>` and `domain:<id>`, so a culled domain is
  one entry. Tags, filters and overrides use the prefixed form; `/pages/known`, `/federation/known` and `/evidence`
  take bare ids. Node ids (hash of a node key) are a third namespace, for node denylists (not built).
- **Why:** one lookup tests a page and its domain; a domain cull costs one entry.
- **Binds:** `common` filter and tag types, `crates/filters/src/evidence.rs` (strips and re-adds the prefix).
- **Status:** provisional (D0013 marks the id form a proposal; built on since 2026-10-25); node ids decided
  (the maintainer, D0004, 2026-10-24), not built.
- **Source:** ADR 0013 choice 4, ADR 0004, protocol 4.5.

### D0024 Shinigami Eyes ids follow the extension's own rules

- **Decision:** the extension's id rules are ported as found (upstream commit `07d8c4f`): a Wikipedia id keeps two
  path segments and no language (`/wiki/AC/DC` gives `wikipedia.org/wiki/ac`); a hit on a site's bare registrable
  domain becomes a `domain:` entry and labels the whole site; any other hit a `page:` entry.
- **Why:** the filters are the extension's; its rule is the only one its data was built with.
- **Binds:** `crates/testbed/src/shinigami_id.rs`, `shinigami_labels.rs`, the MIT notice of the port.
- **Status:** decided (the maintainer, 2026-10-29, PQ23 "as built"; decision 8 accepted 2026-10-30).
- **Source:** row 35, S1.2/29, decisions-open 7 and 8, PQ23, ADR 0013 choice 1 (id rule).

## Crawling and address ranges

### D0002 Private networks are crawled only from private seeds, into the private index

- **Decision:** private addresses are 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, ::1, fc00::/7, fe80::/10. The
  public crawl never connects to one: the check is on the resolved address, for IP literals and every redirect hop,
  and the crawler connects to the address it checked. Private pages come only from operator seeds (or private
  discovery, off, not built) and go only to the private index; their link data stays there. Public IP hosts need
  `MYRIAD_IP_ALLOWLIST`. The federation endpoint has no route to the private index. The private crawl also refuses
  NAT64, 6to4 and Teredo addresses that embed a private IPv4.
- **Why:** the README indexes private documents but never shares them; a free crawler would let any page make the
  node fetch its own LAN.
- **Binds:** `crates/crawler/src/net.rs` (`admits`, own resolver and connector), index `/private/*` handler.
- **Status:** decided (the maintainer, 2026-10-24); the NAT64 rule decided with N12/27 (P27 point 15). Open: discovery
  mechanism and scope, CGNAT 100.64/10. Address ranges: D0019.
- **Source:** ADR 0002, plan 2.2, N12.4/27.

### D0019 Crawl address ranges: local, allow, deny

- **Decision:** the operator sets `MYRIAD_LOCAL_CIDRS` (private ranges treated as the live web: RFC 1918 at /16 or
  narrower, fc00::/7 at /48 or narrower), `MYRIAD_ALLOW_CIDRS` (when set, the public crawl connects only inside them)
  and `MYRIAD_DENY_CIDRS` / `MYRIAD_DENY_CIDRS_FILE` (never connected, in both crawls). Deny is checked first, on the
  address and every embedded IPv4; then D0002's scope; then allow. One check, `admits`, serves the resolver, IP
  literals and redirects. The deny file takes `#` and `;` comments and bare addresses (/32, /128), so a Spamhaus DROP
  file loads unchanged. Invalid input stops startup naming the variable and line. `MYRIAD_TESTBED_CIDRS` is refused
  with a pointer to the new name. A `/verify` of a denied or not-allowed address is unverifiable, not a fail.
- **Why:** a congress node must stay inside the congress network; a real-web node must keep away from known bad
  ranges; a peer must not be punished for the node's own ranges.
- **Binds:** `crates/crawler/src/net.rs`, `settings.rs`, `docs/operator.md`. No range is hard-coded.
- **Status:** decided (the maintainer, P5 2026-10-26; built semantics accepted 2026-10-27, P27 points 4 and 12). Open:
  PQ41 (IP literals inside allow ranges).
- **Source:** ADR 0019, P5, WO 2.5, N4/27, O2.1, ADR 0009 choice 3 (generalised).

### D0025 Scope by host name: `MYRIAD_ALLOW_HOSTS`

- **Decision:** `MYRIAD_ALLOW_HOSTS` lists names (`example.org`) or names with subdomains (`.example.org`) that lift
  an allow-range refusal of the public crawl; deny ranges and D0002's scope still apply, checked per connection,
  redirect hop and re-fetch. IP-literal URLs keep the address rule. Startup warns without `MYRIAD_ALLOW_CIDRS`.
- **Why:** congress services live on hosts outside the allow ranges but are reached by name.
- **Binds:** `crates/crawler/src/net.rs` (`admits_host`), `config/crawler.toml`.
- **Status:** decided (the maintainer, P21, 2026-10-27). Provisional (overnight 2026-10-28, O4): unlisted names are judged by
  address after resolution, not refused before DNS, although WO 2.7 asked for a check before resolution.
- **Source:** WO 2.7, O4, row 12.

### D0009 The crawler follows redirects itself and takes its limits from settings

- **Decision:** the HTTP client follows no redirects; the crawler follows up to 5, each hop through the address check
  of its scope, its own robots.txt, the per-host interval and the bandwidth limit; a loop or a sixth hop ingests
  nothing; the final page is ingested under its final URL. Limits are settings: `MYRIAD_HOST_INTERVAL_MS` (1000),
  `MYRIAD_MAX_PAGES_PER_HOST`, `MYRIAD_MAX_PAGES_PER_DOMAIN`, `MYRIAD_MAX_DEPTH` (all unlimited by default),
  `MYRIAD_SERVER_TIMEOUT_SECS` (60), `MYRIAD_FETCH_TIMEOUT_SECS` (90, wall clock incl. limiter waits),
  `MYRIAD_PUBLIC_WORKERS` (8), `MYRIAD_PRIVATE_WORKERS` (1), `MYRIAD_BANDWIDTH_KBPS` (256 KiB/s of bodies for both
  crawls). Links over 2,048 bytes are dropped. The crawler's `GET /status` reports each scope's progress per host.
- **Why:** D0002's checks must see every hop; traps and slow servers must end; a private LAN is easily overloaded.
- **Binds:** `crates/crawler/src/crawl/`, `settings.rs`, `config/crawler.toml`.
- **Status:** decided (the maintainer, 2026-10-25) for the bandwidth default, the per-scope worker counts and the fetch-time
  rule; the rest of D0009 is provisional (its status stayed "proposed"; D0012 left acceptance to her), built and
  committed since 2026-10-25. Open: real-web limit values; `MYRIAD_BANDWIDTH_KBPS` names KiB/s.
- **Source:** ADR 0009 choices 1, 2, 6.

### D0008 HTML extraction with `scraper` only; unknown languages go to a neutral field

- **Decision:** `scraper` is the one HTML library (crawler and Wikipedia sampler; `lol_html` removed). Its MPL-2.0
  selector crates are allowed per crate in `deny.toml`, never globally; Zlib is allowed globally. Pages not in
  en/de/fr, or undetected, go to an unstemmed neutral field. The bandwidth gate accepts the cap within ±10 % over 30 s.
- **Why:** one library per concern; MPL-2.0 is file-level copyleft and GPL-compatible without Exhibit B notices.
- **Binds:** `deny.toml`, `crates/crawler/src/extract.rs`, index language slots. An upgrade of the four MPL crates
  repeats the Exhibit B check by hand.
- **Status:** decided (the maintainer, 2026-10-25; Zlib by her the same day). The `scraper`-only rule of D0009 is
  provisional like the rest of D0009.
- **Source:** ADR 0008 choices 1 to 3, ADR 0009 choice 7 and its "recorded from the first run".

### D0010 Crawler activity in `/health`; panics; time limits validated by use

- **Decision:** the crawler's `/health` carries `crawler` (`last_activity_secs`, `in_flight`, `panicked`) and answers
  503 when tasks are in flight and nothing happened for `MYRIAD_SERVER_TIMEOUT_SECS` + 30 s. A panic in a fetch task
  ends that task, is logged with its URL and counted; a panic elsewhere ends the process. Fetched content never
  panics: input errors are errors of one fetch, property-tested. Time limits must pass `Instant::checked_add` at
  startup.
- **Why:** a stalled crawler looked healthy; an overflowing limit made every fetch panic silently.
- **Binds:** `crates/crawler/src/crawl/activity.rs`, `common::Health`, `tests/health.rs`.
- **Status:** provisional (main session, 2026-10-25; D0010 stayed "proposed"; built and committed).
- **Source:** ADR 0010.

### D0026 Crawl preferences: domains and languages

- **Decision:** `MYRIAD_ALLOW_DOMAINS` and `MYRIAD_DENY_DOMAINS` (domain ids; deny wins) are checked before any
  request, robots.txt and redirect hops included; a refused fetch counts toward no limit. `MYRIAD_LANGUAGES` is a
  subset of `en,de,fr,other`; pages outside it are not ingested, their links still followed.
- **Why:** the README's "independent crawling based on user configuration, preferences, biases".
- **Binds:** `crates/crawler/src/settings.rs`, `crawl/`. Open: hosts without a domain id (D0026).
- **Status:** decided (the maintainer, 2026-10-25). Provisional (2027-01-01): every crawler start has the public index
  delete the pages of `MYRIAD_DENY_DOMAINS`; the private index and pages outside `MYRIAD_ALLOW_DOMAINS` stay.
- **Source:** ADR 0011 choice 9, plan 2.2.

### D0027 Bandwidth fairness and frontier memory

- **Decision:** the bandwidth limiter is taken one 1 KiB cell at a time, so long pages get their share beside small
  ones. The frontier is bounded by `MYRIAD_MAX_SEEN_LINKS` (1,000,000) and `MYRIAD_MAX_QUEUED_LINKS` (100,000).
  Compose crawlers run with `MALLOC_ARENA_MAX=2` (RSS was glibc arenas, not a leak; about 15 % slower with the
  bandwidth lifted). A startup warning names a fetch limit too short for a 2 MiB page at one worker's share. Waiting
  links are fetched nearest to a seed first (domain hops, then link hops), then domains the engine's `useful` filter
  holds, hosts of one place taking turns; a full frontier gives up its farthest link for a nearer one.
- **Why:** pages were lost to the fetch limit under the bandwidth cap; RSS grew with threads. In arrival order, a few
  heavily linked sites filled the frontier and pages close to the seeds waited behind them.
- **Binds:** `crates/crawler/src/crawl/fetch.rs`, `crawl/queue.rs`, `config/crawler.toml`, `docker-compose.yml`
  (`x-crawler-env`).
- **Status:** provisional (run 1 and overnight 2026-10-27; `MALLOC_ARENA_MAX` is still on the timetable's list for
  her; the link order 2026-12-29). Open: memory with many hosts is unmeasured.
- **Source:** WO 1.2, Run1-1.1, Run1-1.2, N2.1/27.

### D0028 Continuous crawl with revisits

- **Decision:** with `MYRIAD_REVISIT_INTERVAL_S` set the public crawl never finishes: when its queue is empty it asks
  the index for pages older than the interval (`GET /pages?crawled_before=`, oldest first, 1,000 at a time) and
  revisits them with conditional requests: 304 touches the time, 200 re-ingests, 404/410 delete the page, other
  errors keep it. The interval is a minimum age, not a schedule. The index is the record (`etag`, `last_modified` in
  `IngestDocument`). Unset or 0: the crawl finishes as before (tests).
- **Why:** congress nodes refresh the congress web for days (P21).
- **Binds:** `crates/crawler/src/crawl/revisit.rs`, index `GET /pages`, `config/congress/*/crawler.toml`.
- **Status:** decided (the maintainer, P21 2026-10-27; conditional requests and delete accepted with the 2026-10-28 review,
  points 3.17 and 3.18). Provisional (O5): revisits start at depth 0, a robots-disallowed page is kept, the Pi's
  interval of 24 h (the strong node's 8 h is hers).
- **Source:** P21 point 3, WO 2.9, O5, row 13.

### D0029 Domain hops: `MYRIAD_MAX_SITE_HOPS`

- **Decision:** a hop is a link that leaves the current registrable domain; links inside a domain are not hops.
  `MYRIAD_MAX_SITE_HOPS` 0 stays on the seeds' domains, 1 adds the domains they link to, and so on; the smallest count
  per domain wins; cross-domain redirects count; revisits never open new domains; unset keeps no hop table. The live
  demo defaults to `SITE_HOPS=1`. A link to a redirect page that names its target (`…/redirect?url=…`) counts as a
  link to the target; the redirect page is not fetched (provisional, 2026-12-29;
  `crates/crawler/src/extract.rs::dereferrer_target`).
- **Why:** link depth limited crawling inside a site; the maintainer wanted to bound the crawl by sites.
- **Binds:** `crates/crawler/src/crawl/frontier.rs`, `Makefile` (`live-demo SITE_HOPS= MAX_DEPTH=`).
- **Status:** decided (the maintainer, 2026-10-29; the default 1 kept 2026-10-30).
- **Source:** row 43, E2/29, review-2026-10-29c item 5.

### D0030 The seed scan is for a LAN the operator owns, never for a demo

- **Decision:** `MYRIAD_SCAN_CIDRS` (off by default) probes ports 80 and 443 inside the allow ranges (20 addresses/s,
  every 6 h, at most 1,048,576 addresses, IPv4 only, no overlap with deny) and seeds open ports. A scan range counts
  as consent to crawl by address: such literals skip `MYRIAD_IP_ALLOWLIST`. The host name is tried first by reverse
  lookup. No scan and no reverse-DNS sweep in anything demo-related or at the congress.
- **Why:** finding other people's devices on a network one does not own is not consent.
- **Binds:** `crates/crawler/src/crawl/scan.rs`, `rdns.rs`; congress role files carry no scan.
- **Status:** decided (the maintainer, P21 point 7 2026-10-27; consent by address accepted 2026-10-29, P30 2.16; no scan at
  demos 2026-10-29, P30). PQ17 stays as the general question.
- **Source:** P21 point 7, P30, WO 2.10, O6, row 17.

### D0031 Unverified certificates: one global switch, off

- **Decision:** `MYRIAD_ACCEPT_UNVERIFIED_TLS` (`0`, `1`, `true`, `false`; anything else stops startup) lets the crawl
  index pages served with a certificate it cannot verify; global, not per range; off by default; startup warns; the
  dashboard shows it; TLS failures count as fetch error `tls`. The crawler's client to its own index stays verified.
- **Why:** self-signed certificates are common on the congress network.
- **Binds:** `crates/crawler/src/net.rs` (`client`), `crawl/fetch.rs`, congress role files (on).
- **Status:** decided (the maintainer, P21 point 8; values accepted with review point 3.20). Provisional: a single boolean
  form for every `MYRIAD_*` switch was not chosen (engine flags take only `true`/`false`).
- **Source:** P21 point 8, WO 2.11, A2/27, O3.

### D0032 Volunteered sites through "Index your webpage"

- **Decision:** anyone may submit a site through the web's `/submit`, behind a proof-of-work the browser solves: a
  challenge signed by the node (id, difficulty, expiry), 19 bits, doubled for each further submission from the same
  address within two minutes, at most 3 an hour and 50 a day per address, solved ids cached until expiry. Nothing is
  stored before an answer; the limits persist in `submissions.json` with its key in `submit.key`. The crawler takes
  seeds through `POST /seeds` (loopback only, no secret), keeps them across restarts, never expires them, refuses
  names resolving to private addresses. The dashboard lists and removes volunteered sites; removing stops the crawl.
- **Why:** people volunteer their own sites at the stand; compute must not buy past the address limit.
- **Binds:** `crates/web/src/submit.rs`, `crates/crawler/src/seeds.rs`, `config/web.toml` (`submit_bits`, `submit_*`).
- **Status:** decided (the maintainer, 2026-10-29, PQ22 (d); 19 bits, disk state, loopback-only `/seeds`, no expiry confirmed
  2026-10-30). Provisional: the 3/50 values (spike 2026-10-29); the "Remove and delete pages" button (night
  2026-10-30, N7), built although her answer to decision 16 was "later".
- **Source:** PQ22, row 41, S1.3/29, E8, E12, E13, decisions-open 5, 15, 16, 17, review-2026-10-29c item 7, N7/30.

### D0033 Shared crawl responsibility among high-trust nodes

- **Decision:** a node offers its shared seeds (`MYRIAD_SHARED_SEEDS`) with its bandwidth to its high-trust peers
  only (`POST /federation/crawl-offer` every 30 s, offers expire after 90 s; others get the refusal an unknown key
  gets; nothing in `/federation/info`). Sites (the host without `www.`) are split by weighted rendezvous hashing on
  bandwidth; a site goes only to a node that offered it; the crawler does not follow links into another node's
  sites. Own, volunteered and scanned seeds stay unshared. Double crawls when trust views differ are accepted.
- **Why:** trusted nodes should not crawl the same site twice, and each takes what fits it.
- **Binds:** `crates/engine/src/shares/`, `common/src/shares.rs`, crawler `POST /crawl/share`, `docs/design-crawl-shares.md`.
- **Status:** decided (the maintainer, 2026-10-29: high trust only, not in public info; 2026-10-30: bandwidth only, the host
  as site, double crawls accepted, a revocation removes a pinned peer from the split, logged).
- **Source:** row 44, E9/29, E17, E41, review-2026-10-29c items 1 to 4.

### D0034 PDF documents are crawled like pages

- **Decision:** the crawler reads `application/pdf` with `pdf-extract`: text, title (metadata else first line),
  links followed like HTML links; one PDF at a time from download to index; `MYRIAD_MAX_PDF_BYTES` 6 MiB,
  `MYRIAD_PDF_PARSE_SECS` 30; scanned, encrypted, damaged or bomb-like files are skipped and counted. A switch
  `MYRIAD_CRAWL_PDF`, on by default and off in the Pi's role, is decided and not built.
- **Why:** documentation and papers are often PDFs; a hostile PDF must not stall a Pi.
- **Binds:** `crates/crawler/src/extract/pdf.rs`, `crawl/fetch.rs`, `config/crawler.toml`, Pi role file (row 73).
- **Status:** decided (the maintainer, 2026-10-30, rows 67 and 73). Provisional (afternoon 2026-10-30, lane B): the crate,
  the limits, following links, the inflate pre-check covering Flate streams only. Provisional (2026-12-29): one PDF at
  a time from download to index, and 6 MiB instead of 8 MiB, to bound a Pi's memory.
- **Source:** rows 67, 73, `log-lane-b-row67.md`.

### D0035 A seed may be a bare host name

- **Decision:** a seed without a scheme becomes `https://<host>/`, falling back once to `http://` on a connect or TLS
  failure; host names pass the same address and range checks; a crawler whose seeds are all invalid refuses to start.
- **Why:** `make live-demo SEEDS=de.wikipedia.org` ran a crawler with no seeds.
- **Binds:** `crates/crawler/src/settings.rs::parse_list`, Makefile messages, `docs/operator.md`.
- **Status:** decided (the maintainer, 2026-10-31); not built. Open: the same for volunteered seeds.
- **Source:** row 77.

### D0036 The crawler keeps its crawl across restarts

- **Decision:** the crawler writes its frontier and counters to its data directory (coalesced, bounded) and continues
  from them; pages the index holds are not fetched again before the revisit interval; new seeds join the saved queue.
- **Why:** every restart re-fetched what the index already held.
- **Binds:** `crates/crawler/src/crawl/`, its data directory; `make reset WHAT=live` deletes it.
- **Status:** decided (the maintainer, 2026-10-31); not built. Replaces P27 point 6's "the crawler stays stateless".
- **Source:** row 79.

## Index and ranking

### D0005 Plan defaults accepted; M1 scope

- **Decision:** the defaults accepted at the start: Rust workspace, services over HTTP
  and JSON with wire types in `common`, no protocol crate, trait per service or mock layer; tantivy with BM25 and one
  stemmed field per language; `reqwest` with rustls, `texting_robots`, `governor`, `whatlang`; label multipliers and
  adjacency penalty from settings; block before indexing, never at query time except for federated results; lookups
  always local; Wikipedia testbed data from Kiwix ZIM files; Shinigami Eyes data not used in the M1 test except as
  D0063; biased newspapers labelled, never blocked; Pi on 64-bit OS only. After M1: encrypted tag submissions,
  agreement of several filters before a block, peer exchange, karma, routing and forwarding, delta releases.
- **Why:** the research round of 2026-10-24, accepted as one package to start building.
- **Binds:** the workspace shape and dependency set.
- **Status:** decided (the maintainer, 2026-10-24).
- **Source:** ADR 0005, plan sections 2 and 6.

### D0037 Index layout; schema upgrades in place

- **Decision:** the public and private indexes are separate stores with separate handlers. Per-slot BM25 statistics
  and a `title_key` field (schema 2), `crawled_at` as a fast field, URL words (schema 4, `MYRIAD_URL_WORDS`, off),
  `filters`, `body_text` and `anchor_text` (schema 5) were added by upgrading the schema in place on first start; an
  upgraded index does not open with an older build. Merges run at 30 % deleted documents.
- **Why:** no re-crawl after an upgrade.
- **Binds:** `crates/index/src/store/` (`schema.rs::upgrade`).
- **Status:** decided for schema 5's fields (the maintainer, 2026-10-30, row 64 plan answers); provisional for the in-place
  rule (runs of 2026-10-28 to 2026-10-30). Provisional (2026-11-09): the on-disk version is a `schema-version`
  marker next to `meta.json`, written on every open; an index without one is dated by the earliest version whose
  fields its schema starts with, which also covers the overnight-run indexes whose field options differ; a newer
  marker or a schema no version starts with is refused with the way out, not a bare schema error (the live index
  of 2026-11-08 was such a refusal).
- **Source:** R3/29, O5.2, E16, row 64, `log-lane-opus-row64.md`.

### D0006 Snippets, query privacy and remote caches

- **Decision:** a snippet is the publisher's description, else a query-dependent extract cut at a word boundary,
  at most `MYRIAD_SNIPPET_MAX_CHARS` (160); `nosnippet`, `max-snippet` and `data-nosnippet` win. Peers get title, URL,
  snippet and rank only. Snippets from peers are shown, never indexed or written. Remote caches are memory only with
  a time limit. No node writes query text anywhere: not logs, caches, files or errors (client errors logged
  `without_url`). A removal request becomes a block entry in a filter the operator publishes. Strict mode (no
  snippets to peers) is an option, not built.
- **Why:** press publishers' right, personal data in pages and queries (README value 6).
- **Binds:** index snippet code, engine peer cache, every `tracing` call; the sentinel tests in `feature-test`.
- **Status:** decided (the maintainer, 2026-10-24). Open: news-page cap, delisting verification, legal review timing.
- **Source:** ADR 0006.

### D0038 Queries are AND with an OR fallback; classic syntax

- **Decision:** terms are ANDed; when AND finds nothing the query runs as OR and the answer says so. `+term`, `-term`,
  `AND`, `OR`, `"phrase"` and a trailing `*` (at least 3 characters before it) work; no leading wildcards. The same
  rules apply to user and federation searches.
- **Why:** ORed terms let keyword-stuffed slop match everything and crowded out single-source pages.
- **Binds:** `crates/index/src/store/query.rs`, `common::query_guard`, `SearchResponse` and `FederationAnswer`.
- **Status:** decided (the maintainer, 2026-10-25); the fallback flag provisional (a D0013 proposal).
- **Source:** ADR 0013 choice 13, ADR 0012 Q3.

### D0039 Favored results come first; factors multiply

- **Decision:** every favored result among the top 1,000 comes before any result that is not favored; then by score.
  A page's factor is the product over every favor (`MYRIAD_FAVOR_MULTIPLIER`, 1.5) and disfavor
  (`MYRIAD_DISFAVOR_MULTIPLIER`, 0.3) filter that holds it; favored means a factor above 1. The index and the engine's
  merge apply the same rule.
- **Why:** README, as changed by the maintainer on 2026-10-30.
- **Binds:** `crates/index/src/ranking.rs`, `store/search.rs::top_ranked`, `crates/engine/src/peers/merge.rs::fuse`.
- **Status:** decided (the maintainer, 2026-10-30, README).
- **Source:** README, ADR 0013 choice 5 (multipliers), plan 2.3.

### D0040 Favor and disfavor are chosen per search

- **Decision:** the search form's "Ranking" toggle and the engine's `favor=`/`disfavor=` parameters choose, per
  search, which subscribed label filters favor or disfavor; the choice replaces the node's default roles (D0052)
  for that search and weights local and peer results alike. Without a choice the default roles apply; a user's own
  filters have none. An unknown or block filter is a 400.
- **Why:** users choose how filters act on their results (P18).
- **Binds:** `crates/engine/src/filters/`, index `favor`/`disfavor` parameters, `templates/search/ranking.html`.
- **Status:** decided (the maintainer, P18 point 4 2026-10-26; P30 change 6). Provisional (O16): the 400 rule.
- **Source:** P18 point 4, O16, P30.

### D0041 Merge: best weighted rank plus a source bonus; low trust apart

- **Decision:** a merged page scores its best `w/(60+rank)` over all sources plus 10 % of that per extra source
  (`MYRIAD_MERGE_SOURCE_BONUS`). Weights: local 1.0, high 1.0, low 0.5 (`MYRIAD_RRF_WEIGHT_*`), scaled by the re-fetch
  check. With "include low-trust peers" ticked, up to `MYRIAD_LOW_TRUST_SHOWN` (5) low-trust results the merge lacks
  are shown in their own section. Title and snippet come from the local index if it holds the page, else from the
  highest-weight peer. Favored first (D0039) and match classes (D0042) order before the score.
- **Why:** summed RRF let consensus pages crowd out results only a peer holds.
- **Binds:** `crates/engine/src/peers/merge.rs`.
- **Status:** decided (the maintainer, 2026-10-25).
- **Source:** ADR 0013 choice 14, ADR 0011 choice 6 (weights), ADR 0012 Q1, Q2.

### D0042 Ranking signals without models

- **Decision:** match classes (`MYRIAD_MATCH_CLASSES`: exact title, all words in the title, the rest, before the
  fusion score) and "did you mean" (`MYRIAD_DID_YOU_MEAN`, from the index's own terms, keeping query syntax; at most
  4 words, 50 ms) are on by default. Anchor text, a boost by distinct linking hosts and URL words are built and off.
  No PageRank: the ranking assumes a partial link graph and results merged from other nodes. No query logs, clicks or
  learned ranking.
- **Why:** search quality first ("water" must find Water); measured gains for classes and suggestions, none for the
  others on the sample.
- **Binds:** `crates/engine/src/peers/merge.rs` (`match_class`), `crates/index/src/store/suggest.rs`,
  `config/{engine,index}.toml`, `docs/design-ranking.md`, `make search-quality`.
- **Status:** decided (the maintainer, P29 2026-10-28; defaults 2026-10-29 live; no PageRank P30 point 2). Provisional: URL
  words off (evening 2026-10-29, E16), the suggestion's limits (E25).
- **Source:** P29, P30, rows 28 and 40, R3/29, S1.4, S1.5, E3, E16, E25, O33, plan 2.3.

### D0043 Adjacency penalty from slop counts the index keeps

- **Decision:** a page on a host with blocked pages scores `× (1 − p)^share`, `p` = `MYRIAD_ADJACENCY_PENALTY` (0.5),
  share = blocked / (blocked + ingested) from the node's own crawler. The crawler sends per-host counts (`PUT
  /slop-counts`, touched hosts only); the index persists them in `slop-counts.json`, answers `GET /slop-counts`, and
  after a restart each count is the larger of the two, a floor. Slop signals never tag on their own.
- **Why:** README's adjacency penalty; a crawler restart wiped the penalty.
- **Binds:** `crates/index/src/slop.rs`, `crates/crawler/src/crawl/blocks.rs`.
- **Status:** decided (the maintainer, 2026-10-25; counts at the index P27 point 6; floor accepted P30 2.13). Provisional
  (O2): write on every PUT, a corrupt file stops startup, the 100,000-host cap order.
- **Source:** ADR 0013 choice 16, P27 point 6, O2.2, N2.2/27, plan 2.3 and 2.4 (slop signals).

### D0044 A favor and the host's slop penalty cancel

- **Decision:** a favored page on a locally penalized host ranks as if neither applied (no favored-first, no
  penalty) and shows "host penalized locally for slop" next to the favoring badge. A disfavored page there keeps both.
  A favored result from a low-trust peer may be lifted like any other.
- **Why:** a trusted favor and a local slop count disagree; neither should win silently.
- **Binds:** `crates/index/src/ranking.rs` (`Factors::net`), `SearchResult.slop_host`, `peers/merge.rs`.
- **Status:** decided (the maintainer, 2026-10-30). Provisional (afternoon 2026-10-30, lane A): a peer result is cancelled
  only when the local index returned the same page (PQ37); any share above 0 marks the host (PQ43).
- **Source:** row 71, `log-lane-a-row71.md`.

### D0045 Filter membership is stored in the index

- **Decision:** the index stores one `filters` term per filter holding a page, for the node's own filters (exact, from
  the filters service's `PUT /own-filters` after each release) and the configured filters it delegated votes to at a
  high-trust peer (tested against the Bloom filter, "probably"). Domain entries are never stamped on pages; they are
  a condition on the `domain` field at query time. A release that changes membership rebuilds exactly those pages
  from stored fields, no re-fetch; a favoring search then runs in two passes. No other filter is stored.
- **Why:** favoring and labelling large filters per query was slow; stored terms are exact for own filters.
- **Binds:** `crates/index/src/store/filters.rs`, `engine_filters.rs`, `crates/filters/src/release.rs`, `own-filters.json`.
- **Status:** decided (the maintainer, 2026-10-30, row 64 and its plan answers). Provisional (afternoon 2026-10-30, lane
  Opus): push instead of pull, chunk size and free-space check, the two-pass rule.
- **Source:** row 64, plan-row-64, `log-lane-opus-row64.md`.

### D0046 Index commits are batched

- **Decision:** the index commits every `MYRIAD_INDEX_COMMIT_INTERVAL_MS` (2,000) or `MYRIAD_INDEX_COMMIT_PAGES`
  (100), whichever first; deletes commit at once; `/documents` answers once a page is in the writer. A crash before
  the next commit loses those pages until they are crawled again; a graceful stop commits. Container tests poll until
  a page is searchable.
- **Why:** a commit per page capped ingest at about 200 pages/s.
- **Binds:** `crates/index/src/store/`, `config/index.toml`, `crates/testbed/tests/support` (`searchable`).
- **Status:** decided (the maintainer, P12, 2026-10-26). Provisional: the test helper rule (R1/26).
- **Source:** P12, WO 1.1, R1/26, Run1-1.1.

### D0047 Paging through results

- **Decision:** "Next" and "previous" as plain links keep the query and switches; the engine merges once and serves
  later pages from a cached merged ranking; a deepest page is set so a Pi is not asked for deep result sets.
- **Why:** visitors saw only the first 20 results.
- **Binds:** `crates/engine/src/peers/merge.rs` (`SHOWN_RESULTS`), web results page.
- **Status:** decided (the maintainer, 2026-10-30); not built.
- **Source:** row 74.

### D0048 Semantic search after the congress, with a static model first

- **Decision:** semantic search is a configuration option whose default is a small static embedding model; a
  transformer encoder only if measurement shows it improves results. Nothing ships before the congress.
- **Why:** the README rules out LLMs; a static model needs no AI library. Stage 1 measured a gain on paraphrases only.
- **Binds:** `docs/design-semantic-search.md`, `make search-quality SEMANTIC=1`.
- **Status:** decided (the maintainer, 2026-10-30, decision 23). Open: stage 2, and PQ21.
- **Source:** decisions-open 23, row 33, N8/30, O31.

### D0049 Search load limits

- **Decision:** the web limits `GET /search` per client address (120 a minute, burst 40); the index runs at most
  `index_max_searches` (32; 16 on the Pi) at once and answers 503 beyond; a share of index capacity can be reserved
  for the node's own users (`MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT`, 0 to 100 in steps of 20; 20 at the congress).
- **Why:** an open search page and federation share one index on a small machine.
- **Binds:** `config/web.toml`, `config/index.toml`, `crates/index/src/config.rs`.
- **Status:** decided (the maintainer, 2026-10-30: keep, measure the 32 on the Pi; the reserve as built).
- **Source:** E28/29, E41, N5/30, review-2026-10-29c items 14 and 24.

## Filters, votes and releases

### D0003 Two filter tiers; a release is a signed manifest and a Bloom filter

- **Decision:** block tier: at most 20 MB for all levels of the filter, about 10⁻³, used only to keep pages, domains
  and nodes out of the index and to screen federated results. Label tier: about 2 MB (`MYRIAD_LABEL_TIER_MAX_BYTES`),
  about 10⁻⁶, for labels and the per-search favor and disfavor, and the only tier the extension ships. Each tier
  serves only its own use (D0052). A release is the signed manifest and the Bloom filter, nothing else; every use,
  blocking included, accepts the filter's "probably".
  A subscriber refuses a filter with more set bits than `k·n`; the builder refuses more than `n` ids. Accepted risk:
  a group that gets about ten crafted entries through the verdict rules can make an unlisted page test positive in a
  block filter.
- **Why:** README: false positives are in the nature of Bloom filters; the hash list revealed nothing more and cost
  five times the space.
- **Binds:** `crates/common/src/bloom.rs`, `releases.rs`, `subscription.rs`, crawler and engine block checks.
- **Status:** decided (the maintainer, 2026-10-24; amended 2026-10-30, row 69). Open: label cap, per-node budget for all
  subscriptions, whether marked federated results keep their rank.
- **Source:** ADR 0003 as amended, row 69, plan 2.4, `log-lane-opus-row69.md`.

### D0021 Bloom stays the filter structure; assertion 5 bounds chance hits

- **Decision:** filters stay Bloom filters (binary fuse filters do not hit the tiers' rates with `xorf`'s
  fingerprints, cannot be merged by OR, and the README says Bloom). Assertion 5: unlisted legitimate pages may hit a
  filter at most twice the expected count plus 3, every filter, every hit printed.
- **Why:** with no exact check left, a test can only bound chance hits.
- **Binds:** `crates/testbed/tests/filters.rs` (assertion 5). Another structure needs a README change.
- **Status:** decided (the maintainer, P9 2026-10-26; amended 2026-10-30, row 69).
- **Source:** ADR 0021 as amended, P9, plan open decision 11.

### D0050 Release format and checks

- **Decision:** a filter is sized from capacity `n` and rate `p` (`m = −n·ln p/(ln 2)²`, `k = round(m/n·ln 2)`);
  positions from `SHA-256(seed ‖ id)` by double hashing; each release has a fresh random seed. The manifest (filter
  id, tier, version, `expires_at`, `n`, rate, seed, file hash, levels) is signed with the filters service's Ed25519
  key (`ed25519-dalek`, not minisign). Subscribers refuse a bad signature, a lower version, an expired manifest, a hash
  or size mismatch, an over-full filter. Snapshots only; deltas after M1. Releases every hour by default (30 s in the
  test compose, 2 minutes in `make demo`) and live 7 days.
- **Why:** rollback and freeze attacks; anyone may mirror a release since the signature carries the trust.
- **Binds:** `crates/common/src/releases.rs`, `subscription.rs`, `crates/filters/src/release.rs`,
  `MYRIAD_RELEASE_INTERVAL_SECS`, `MYRIAD_RELEASE_TTL_SECS`.
- **Status:** decided (the maintainer, 2026-10-25, and P22 point 8 for the demo cycle). Provisional: the hashing and manifest
  details (a D0013 "proposal", built on since).
- **Source:** ADR 0013 choice 4, P22 point 8, plan 2.4.

### D0051 Block releases carry a filter cascade

- **Decision:** at each block release the holder tests every id it knows that is not listed against the filter; hits
  go into a second filter, its false hits among the listed into a third, until a level is empty (at most 9 levels).
  A checker reads "listed" when the run of hits from level 1 is odd. The manifest names each level's size and hash;
  one file holds the levels. Labels, favor and disfavor keep one filter.
- **Why:** removes chance false positives for every page the holder knows; unknown pages keep the plain rate.
- **Binds:** `common::bloom::build_cascade`, `ReleaseManifest::levels`, `crates/filters/src/rules.rs::known_unlisted`.
- **Status:** decided (the maintainer, 2026-10-30, row 70). Provisional (afternoon 2026-10-30, lane B): the same rate at every
  level, the single file, "known" = settled records of the filters service only (PQ36).
- **Source:** row 70, `log-lane-b-row70.md`.

### D0052 Two kinds of filter, by tier, and precedence

- **Decision:** a filter's kind is its tier (D0003). A block filter (large) only keeps pages out of the index and
  screens federated results. A label filter (small) only labels results and, per search, favors or disfavors them
  (D0040); label, favor, disfavor and informative are one kind, not separate uses. A subscription and its releases
  must be of the same tier: a label release is never used to block, a block release never to label. A badge shows
  every subscribed label filter that holds a result; the role changes the weight, not whether it shows.
  Precedence: local overrides beat subscriptions; a page in both a favor and a disfavor filter gets no label; a
  denylist of unlabelable ids applies to every label. Node-wide subscriptions are `MYRIAD_SUBSCRIPTIONS` entries
  `url key use`, `use` one of `block`, `label`, `favor`, `disfavor`: `favor` and `disfavor` are label filters with
  that default role for searches that make no choice, `label` one without. The engine fetches and verifies
  releases and serves them to its own index and crawler.
- **Why:** README's uses are what a search does with a label, not kinds of filter; with the role chosen per search,
  a fixed use per subscription only differed in its default.
- **Binds:** `common::Tier`, `common::Role`, `crates/engine/src/filters/`, `subscription.rs`.
- **Status:** decided (the maintainer, 2026-10-25; unified into two kinds 2026-10-31); subscriptions through the engine
  provisional (a D0013 proposal).
- **Source:** ADR 0013 choices 5 and 6, plan 2.4, ADR 0003 open item 2.

### D0053 Blocking acts at crawl and index time; federated results are screened

- **Decision:** the crawler tests page and domain ids against block filters before fetching and before ingesting;
  a new release that blocks indexed pages or domains has the index delete them. Federated results are tested against
  the local block filters: from a low-trust peer a blocked result is dropped; from a high-trust peer it is shown
  marked "locally blocked" with an allowlist action. The allowlist is a local override that only shows the result;
  the crawler does not index it.
- **Why:** README: block keeps sources out of the index; a peer may not subscribe to the node's block filters.
- **Binds:** `crates/crawler/src/crawl/blocks.rs`, index `/delete`, `crates/engine/src/filters/lookup.rs`.
- **Status:** decided (the maintainer, 2026-10-24/25); show-only allowlist provisional (a D0013 proposal).
- **Source:** ADR 0003, ADR 0004, ADR 0013 choice 12, plan 2.3.

### D0013 Verdicts and domain culls

- **Decision:** a page verdict is the majority of its counted votes, needing `MYRIAD_VERDICT_MIN_VOTES` (3; 2 on the
  two congress nodes) from distinct issuers (D0055); a tie gives none. A domain is culled when at least
  `MYRIAD_CULL_MIN_PAGES` (100) pages have verdicts, slop share ≥ 0.99 and useful share ≤ 0.01 (Wilson lower bound as
  an option, off). A veto sends the domain to review instead: a "useful" verdict with a high-trust vote, or the
  domain on a favor filter. A filter entry leaves or gets a conflicting label only through a verdict with a
  high-trust vote. The filters service applies the rules and signs each release automatically. Filters in the
  testbed: `slop` (block), `useful` (favor), `transphobic` and `trans-friendly` (label).
- **Why:** README's culling rule with configurable parameters; hostile tagger groups must not cull a clean domain.
- **Binds:** `crates/filters/src/rules.rs`, `config/filters.toml`.
- **Status:** decided (the maintainer, 2026-10-25; D0013 marks the minimum of 3 as a proposal, since built on). Open:
  PQ40 (culls while verdicts wait for evidence).
- **Source:** ADR 0013 choice 9, plan 2.4.

### D0007 Tag content and the vote store's privacy

- **Decision:** a tag carries only the page or domain id, the filter id, the direction (belongs or does not belong),
  the day and the tagger's certificate and signature; no context, URL, referrer or client data. IP addresses live in
  memory for rate limits only. The maintainer stores `tagger_ref = HMAC(filter secret, tagger key)`, separate vote
  and authorship records, one vote per tagger, page and filter (a resubmission replaces, a signed retraction deletes),
  and logs only "accepted" or "rejected". A tag applies on the tagger's own node at once; sending it to a maintainer
  needs consent once per maintainer, showing what is sent. A label's origin is answered with the maintainer and the
  counts, never with taggers. No routine rotation of a filter secret.
- **Why:** a tag joined to its author is special-category data and what the README's threat actors want.
- **Binds:** `common` tag type (a new field raises the protocol major, D0066), `crates/filters/src/tags.rs`, the
  sentinel-key test.
- **Status:** decided (the maintainer, 2026-10-25; retention as D0054). Open: issuer and maintainer on one node (PQ11),
  appeal procedure, validator fetch timing, same-day vote order.
- **Source:** ADR 0007, ADR 0005 ("not belonging" is a counter-vote), plan 2.4.

### D0054 Vote classes, retention "none", tagger limits

- **Decision:** a vote is *accepted* when its certificate comes from a high-trust node or the maintainer's own node,
  past `MYRIAD_TAG_PROBATION_DAYS` (7); any other vote is an *anonymous report* that never forms a verdict;
  `MYRIAD_REVIEW_AFTER_REPORTS` (3) reports put a page in review. Lowering an issuer's trust turns its votes into
  reports. Per-vote and authorship records collapse into counts when the verdict is signed; what stays is the
  verdict, its counts, the day signed and the issuers. A wrong verdict is reopened and voted again; verdicts can be
  reopened in bulk by period, domain or issuer. Limits: `MYRIAD_TAG_RATE_PER_IP` (`2,20`), `MYRIAD_TAG_DOMAIN_CAP`
  (50 counted votes per certificate, domain and day). Tagger trust is normal or high, set per `tagger_ref`.
- **Why:** an appeal window is a governance attack vector (the maintainer); bulk reopening undoes slow poisoning.
- **Binds:** `crates/filters/src/tags.rs`, `rules.rs`, `store.rs`; maintainer routes `/taggers`, `/bans`, `/review*`,
  `/reopen` (no dashboard control, `docs/operator.md`).
- **Status:** decided (the maintainer, 2026-10-25). Provisional amendment (run 2026-10-31, O6): `MYRIAD_TAG_PROBATION_DAYS`
  is 0 to 14 in the filters service and the web alike (before: any number in the filters service, 0 to 3650 in the
  web). Open: PQ25 (probation at the stand), PQ20.
- **Source:** ADR 0013 choices 8 and 11, ADR 0007 (amended), P-13.

### D0055 One counted vote per issuer; evidence before verdicts and culls

- **Decision:** a page verdict counts at most `MYRIAD_VOTES_PER_ISSUER` (1) vote per issuing node. A page id counts
  only when the hosting node's own index or a high-trust peer other than the voters' issuers holds it (`POST
  /evidence` on the engine, `POST /federation/known` between nodes); unreachable evidence lets no new verdict
  through. Before a domain cull the hosting node fetches 5 of the domain's slop pages through its crawler; 3 must
  exist. One evidence path (the engine's); on for the hosted node and the congress filters, off in the test compose
  and the live demo.
- **Why:** any accepted node mints certificates without limit, and tags may name pages that do not exist.
- **Binds:** `crates/filters/src/rules.rs`, `evidence.rs`, `crates/engine/src/evidence.rs`,
  `MYRIAD_EVIDENCE_ENGINE_URL`, `MYRIAD_EVIDENCE_CRAWLER_URL`, `compose/hosting.yml`.
- **Status:** decided (the maintainer, P19 2026-10-26; enabling 2026-10-29, row 56). Provisional: peer evidence only from
  high-trust peers (O26). Open: PQ40, evidence from low-trust nodes.
- **Source:** P19, PQ1, PQ2, O20, O26, P-11, rows 8, 56, 61.

### D0056 Any node may host filters; a filter is its host's key and name

- **Decision:** any node may run a filters service and host label filters; its operator is their maintainer; votes
  go to the host, which counts certificates from issuers it accepts. A filter is identified by the host's signing key
  and its name, so one name from two hosts can be subscribed side by side (the second shown as `name@<8 key
  characters>`). The filters service serves `GET /filters` (its signed index) on the public port.
- **Why:** labels need no central server; a badge must name its source.
- **Binds:** `crates/filters/`, `crates/engine/src/filters/` (`local_name`), `common::SubscribedRelease`.
- **Status:** decided (the maintainer, P17 2026-10-26; display form accepted with review point 3.21).
- **Source:** P17 points 1 and 2, O15, O17, ADR 0013 choice 7, WO 2.3b.

### D0057 Filter metadata: title, description, criteria, tone

- **Decision:** each filter carries a title (≤ 80 characters), a description and criteria (≤ 2,000, what belongs and
  what does not) and a tone (red, green, yellow, blue, purple, grey; unknown is grey), signed in its host's index.
  The first texts come from `MYRIAD_FILTERS_META`; afterwards the service's store is the record; the dashboard and
  `make filters-meta` edit them on a running service. The engine keeps a host's index only if signed by the subscribed
  key.
- **Why:** subscribers must see what a filter means; a tone never reaches a `style` attribute.
- **Binds:** `crates/filters/src/store.rs`, `PUT /filters/{filter}/meta`, `config/filters-meta.json`, web badge classes.
- **Status:** decided (the maintainer, P20 point 4, P22 point 7; texts as written and easy to edit, P30 1.5). Open: PQ18.
- **Source:** P20, P22 point 7, P25 point 1, O15, R2.3/29.

### D0058 Labels are created and retired on the dashboard; block filters are configuration

- **Decision:** a maintainer creates a label (name, title, description, tone) and retires or reopens it on the
  dashboard, without a restart; `MYRIAD_FILTERS` seeds only the first start; labels persist across restarts and
  upgrades. A retired label builds no release; its last release lives out its TTL; votes stay on disk. Engines
  subscribed to a host follow its new labels (up to `MYRIAD_MAX_FILTERS`, 32) unless excluded. Block filters are never
  created or retired there.
- **Why:** a new label used to mean editing compose and restarting.
- **Binds:** `crates/filters/src/store.rs` (`filters.json`), maintainer `POST /filters`, `/retire`, `/reopen`,
  `crates/engine/src/filters/follow.rs`.
- **Status:** decided (the maintainer, P24 2026-10-27; reopen and no cap accepted; review points 3.11, 3.22).
- **Source:** P24, WO 2.14, O19, row 21.

### D0059 Users subscribe to filters themselves

- **Decision:** a logged-in user subscribes to any label filter whose host is trusted (configured,
  the node's own, or named by a peer that is high trust now), like following on Mastodon: the browser carries a
  locator (filter URL with `#key=`) to the home node's `/subscribe`, which previews it and asks to confirm. The node
  stores subscriptions with the login, fetches each filter once however many users share it, at least every
  `MYRIAD_USER_FILTER_POLL_HOURS` (1). A user's filters badge and rank only that user's results. Block is never a user
  option. A key change stops the subscription until the user confirms again. While a host is not trusted its
  subscriptions pause. Per-user and per-node caps (`MYRIAD_MAX_USER_FILTERS` 20, `_NODE` 100).
- **Why:** users choose their labels; the host sees the node, not the person.
- **Binds:** `crates/engine/src/user_filters/`, `crates/web/src/subscribe.rs`, `static/js/filters.js`.
- **Status:** decided (the maintainer, P18 and P28 2026-10-26/28; built flow accepted P30 2.18; locator flow and fallback P30
  change 4; pause PQ24 2026-10-29).
- **Source:** P18, P28, P30, PQ24, WO 2.18, O21, row 27.

### D0060 Trusted users may subscribe outside the trusted network

- **Decision:** every user with a login may subscribe to up to `MYRIAD_OUTSIDE_FILTERS_PER_USER` (5) filters whose host
  is outside the trusted network; they are applied on this node only and never sent to peers; the maintainer can bar
  a user. Anonymous visitors keep the node's filters. Outside fetches are hardened: one URL form, the address check at
  connect time, no redirects, no proxy, 10 s per request, `MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR` (20) and
  `_PER_HOUR` (200), one refusal text for every unroutable outcome; `MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS` stays off.
- **Why:** a login is the node's handle on abuse; whatever a user names, the engine fetches.
- **Binds:** `crates/engine/src/user_filters/{outside,address}.rs`, web dashboard bar panel.
- **Status:** decided (the maintainer, 2026-10-30, PQ35, rows 66 and 72). Provisional (afternoon 2026-10-30): the exact URL
  rule, the budgets, outside filters counted inside the cap of 20. Open: PQ38.
- **Source:** PQ35, rows 66, 72, `log-lane-b.md`, `log-lane-opus-row72.md`.

### D0061 One holder per block filter, by a root-signed order

- **Decision:** block filters are node-wide and come from one holder per community, named by the community root in
  the signed revocation list: an order of holders (`engine delegate <filter> <key> <url> [<key> <url>]…
  [--compromised <key>]`). A later holder releases only after the earlier ones were silent for
  `MYRIAD_HOLDER_SILENCE_SECS` (21,600; 7,200 at the congress); engines follow the first holder that answers and go
  back to holder 1; queued votes follow. A move can mark the former holder compromised, and its releases are dropped
  at once; otherwise subscribers keep the last release past expiry and the dashboard says something is wrong. A
  handover moves the signed record (verdicts, reference set, culls; no tagger refs). "Adopt an orphaned label" is on
  the root's dashboard only.
- **Why:** a filter must survive its holder; no election protocol.
- **Binds:** `common::Delegation`, `crates/engine/src/filters/failover.rs`, `crates/filters/src/handover.rs`,
  `holders.rs`, `tests/succession.rs`.
- **Status:** decided (the maintainer, P17 point 4 2026-10-26; P30 change 8; the full plan 2026-10-29; "revoke with the move"
  2026-10-30). Open: PQ26, PQ27, PQ28, PQ29.
- **Source:** P17 point 4, P30, O18, R5.5/29, rows 39, decisions-open 12 and 14, N2/30.

### D0062 A search's filter choice goes to high-trust peers

- **Decision:** a federation search names the filters it favors and disfavors (holder key and name, the node's and
  the visitor's own, at most 32) for high-trust peers only (pinned high, or certified at their address). The peer
  applies exactly those, overriding its own choice for that search, and reports which it applied and which it
  skipped. A filter it does not hold it fetches from trusted origins and caches (one new filter about every 20 s per
  node, `MYRIAD_PEER_FILTER_FETCH_SECS`; 16 cached, `MYRIAD_PEER_FILTERS_MAX`); one over the limit is reported skipped. No
  versions on the wire; outside filters (D0060) are never sent. The peer cache is keyed by query, peer and filters.
- **Why:** a search should rank the same with the visitor's filters wherever the results come from.
- **Binds:** `common::SearchFilters`, `FiltersReport`, `crates/engine/src/peer_filters.rs`, `filters/sent.rs`, protocol 1.1.
- **Status:** decided (the maintainer, 2026-10-30, PQ34, row 65 and its ten plan answers). Provisional: a signer that is not
  high trust gets only the node's own subscriptions applied, narrower than plan answer 3 (PQ39).
- **Source:** row 65, PQ34, plan-row-65, `log-lane-opus-row65.md`, `log-lane-sonnet-2.md`.

### D0063 Reference filters from Shinigami Eyes, local only

- **Decision:** `make testbed-data` downloads the two pinned Shinigami Eyes filter files and derives the labelled
  testbed ids; nothing derived is committed (the data has no licence). The `transphobic` and `trans-friendly` filters
  are the reference set plus pages with a "belongs" verdict; reference entries change only by the maintainer. The
  live demo labels every indexed page with the whole filter (a `shinigami-1` service). A filter's source shows as a
  badge suffix ("(Shinigami Eyes)"), on phones too.
- **Why:** a proven system whose labels are known correct; the maintainer is confident its maintainer would not mind local use.
- **Binds:** `crates/testbed` (Shinigami port with MIT notice), `compose/live.yml`, web badge rendering.
- **Status:** decided (the maintainer, 2026-10-25; live use 2026-10-29; source on the badge 2026-10-30). Open: asking the
  maintainers for a licence.
- **Source:** ADR 0013 choices 1 and 2, R2.2/29, row 35, E24, decisions-open 9, review-2026-10-29c item 10.

### D0014 Campaign filters are named after the campaign; no AI-text detector

- **Decision:** a filter is either a quality (`slop`, `useful`) or an information manipulation set named as EU
  DisinfoLab names it (`doppelganger`), block tier like `slop`. No AI-text or slop detector is built or relied on;
  only human tagging, verdicts and culls put a page on a filter (amended by D0117: a node operator's classifier may
  add to label filters the operator names). Two gaps are recorded in `ARCHITECTURE.md`: no
  coordination signal in the vote store, and a re-fetch cannot tell cloaking from a lying peer. A `doppelganger`
  fixture from Meta's MIT indicators is planned, not built.
- **Why:** detectors are evaded at will, and a false "AI" label on a human author is the harm labels should prevent.
- **Binds:** filter naming, `ARCHITECTURE.md` "Known gaps".
- **Status:** provisional (main session, 2026-10-26; D0014 stayed "proposed").
- **Source:** ADR 0014.

## Federation and peer trust

### D0004 Federation and peer trust

- **Decision:** two trust levels. High: pinned in the node's configuration, or a member of its community (D0073),
  one hop only. Low: every other peer. Filter outcomes scale a peer's weight; they never move it between levels.
  Per-query switches: query low-trust peers, local only (forwarding after M1). A node works alone; unreachable peers
  back off; releases sync when the network returns. Peers not used are not kept; configured and community peers stay.
  Node denylists are block filters of node ids. After M1: routing by signed one-hop summaries through hubs, karma,
  peer exchange, iroh.
- **Why:** README: communities insulate themselves, users know who sees their query, partitions are survived, cost
  grows at most linearly.
- **Binds:** `crates/engine/src/peers/`, `MYRIAD_PEERS`.
- **Status:** decided (the maintainer, 2026-10-24). Open items in D0004 (summaries, karma, temporary peers, enrichment
  meaning) stay open; native TLS pinned to the node key stays open (D0015).
- **Source:** ADR 0004, plan 2.5.

### D0011 The federation wire

- **Decision:** one Ed25519 key per node (`ed25519-dalek`; `$MYRIAD_DATA_DIR/node.key`, 0600; unpadded base64url).
  The engine serves peers on its own listener (`MYRIAD_FEDERATION_BIND`, 29174); the user API is not reachable by
  peers. Requests are signed (`Myriad-Key`, `Myriad-Signature` over the body with `sent_at` and a nonce): unsigned 401,
  more than 60 s off or a nonce seen within 122 s refused. Answers are signed and echo the nonce. `MYRIAD_PEERS` entries
  are `url trust [key]`; `high` needs a key; a `low` peer's key is saved on first answer (`peers.json`) and a later
  other key is a mismatch. `MYRIAD_ANSWER_FROM` is `anyone` (default) or `peers`. Rate limits per key (`2,10`), per IP
  (`4,20`, IPv6 by /64) and for all unknown keys together (`10,30`). Fan-out runs beside the local search: 800 ms per
  peer, 1.5 s overall, late answers dropped. Peer answers are cached in memory for 600 s. Backoff 30 s doubling to 1 h.
- **Why:** authorship and integrity without TLS; a peer must not use the user API on its own behalf.
- **Binds:** `crates/engine/src/federation.rs`, `peers/`, `keys.rs`, `common::peers::parse_peers`.
- **Status:** decided (the maintainer, 2026-10-25; "anyone may query the federation port" kept for now, P30 2.15). The
  separate listener and wire format were D0011 proposals she did not discuss; provisional in that sense.
- **Source:** ADR 0011 choices 1 to 7, ADR 0006 open item (cache time), PQ19 (open).

### D0012 Federation details settled during C2

- **Decision:** an answer carries up to 100 results and the engine fetches 100 from its own index; the engine's
  `/search` takes `limit` (default 20, at most 100). The web reads the switch defaults (`MYRIAD_LOCAL_ONLY`,
  `MYRIAD_QUERY_LOW_TRUST`) too and always sends explicit values. Admission order: signature, clock, nonce lookup,
  403 checks, rate limits, then the nonce is stored (store of at most 100,000, 503 when full). The peer client follows
  no redirects, reads at most 1 MiB, cuts titles to 200 characters, drops URLs over 2,048 bytes. Timeouts: engine to
  index 10 s, web to engine 12 s.
- **Why:** deeper lists for the merge; a form must not override a node's privacy defaults; replays must not drain
  budgets.
- **Binds:** `crates/engine/src/federation.rs`, `peers/http.rs`, `crates/web/src/state.rs`.
- **Status:** decided (the maintainer, 2026-10-25, D1 to D8); the timeouts were chosen by a fix agent (provisional).
- **Source:** ADR 0012 "Decided during the run", ADR 0011 amendments.

### D0064 The re-fetch check of peer results

- **Decision:** after answering, the engine samples one result per peer answer (at most `MYRIAD_REFETCH_PER_MIN`, 10)
  and asks its crawler's `POST /verify` under public crawl rules. The query without syntax is stemmed with the page
  language's stemmer (`frostem`); pass: every stem under AND, any stem under OR or the fallback. Fail: 404/410, a page
  without the terms, a private address. Anything else is unverifiable. A fail halves the peer's weight, a pass
  doubles it up to its level; three fails in a row suspend it for `MYRIAD_PEER_SUSPEND_SECS` (1 day, saved). With
  `MYRIAD_ENRICH_FROM_PEERS` (off) a passing page is ingested.
- **Why:** YaCy peers could return anything; the check catches dead, private and unrelated pages, not slop.
- **Binds:** `crates/engine/src/peers/`, `crates/crawler/src/crawl/verify.rs`.
- **Status:** decided (the maintainer, 2026-10-25). Open: honest peers with stale pages get suspended; cloaking (PQ4).
- **Source:** ADR 0011 choice 8, ADR 0013 choice 15, ADR 0012 Q4 and Q11.

### D0015 TLS comes from a reverse proxy; authenticity from node signatures

- **Decision:** hosted nodes and the congress use Caddy with a certificate from a public CA: the web on 443 behind
  Caddy logins (`make web-user`), federation 29174 and the filters public port 29175, port 80 for the challenge; 29171 to
  29173 and 29176 never proxied; Caddy's access logs off. Peers stay pinned by key. TLS pinned to the node key is not a
  precondition for hosting.
- **Why:** friends' nodes and the congress need confidentiality now; signatures already give authenticity.
- **Binds:** `docker/Caddyfile`, `docker/Caddyfile.congress`, `compose/hosting.yml`, `docs/hosting.md`.
- **Status:** decided (the maintainer, P7, 2026-10-26). Unverified: a real public name and certificate.
- **Source:** ADR 0015, P7, ADR 0011 choice 2.

### D0016 Request and listener limits

- **Decision:** query 8,192 bytes (400 beyond), 1,024 bytes parsed, 32 groups, 32 words, 4 prefixes of at least 3
  characters; 512 connections per listener; request head within 10 s, body within 10 s, idle keep-alive 150 s; 32
  federation connections per address; federation body 50,176 bytes (grown with D0062); 1,000 cached peer answers;
  100,000 reported ids and 8 MiB per filter. A value changes only when a real crawl or the demo hits it.
- **Why:** one address could keep index threads or file descriptors busy.
- **Binds:** `crates/common/src/query_guard.rs`, `limits.rs`, `crates/engine/src/federation.rs`, `crates/filters/src/store.rs`.
- **Status:** decided (the maintainer, P8, 2026-10-26).
- **Source:** ADR 0016, P8, ADR 0012 Q12.

### D0065 Client addresses: trusted proxies, proxied-only services, per-address caps

- **Decision:** a service takes a client's address from `X-Forwarded-For` only when the connection comes from
  `MYRIAD_TRUSTED_PROXIES` (the rightmost entry that is not a proxy), else from the socket; the web forwards it to the
  engine, which limits per client again. With `MYRIAD_REQUIRE_PROXY` a service refuses (503) a request without a real
  client address, except from `MYRIAD_INTERNAL_CLIENTS` (exact addresses, never a range, gateway and own address
  refused) without a forwarded header. Per-address connection caps `MYRIAD_CONNECTIONS_PER_ADDRESS` (web 64, filters
  32; 503 with `Retry-After`); test targets raise them to 512, deployments never.
- **Why:** limits must count people, not the proxy; rootless podman's forwarder showed every visitor as one address.
- **Binds:** `crates/common/src/limits.rs` (`client_address`, `ClientPolicy`), `serve_with_address_cap`,
  `compose/hosting.yml`, systemd roles, `make config-check`, `make congress-preflight`.
- **Status:** decided (the maintainer: P27 point 3 2026-10-27; rows 63 and 68 2026-10-30). Provisional (lane A, afternoon
  2026-10-30): a forwarded header present means a visitor; loopback allowed on the internal list; the cap values.
- **Source:** ADR 0015 point 4, P27 point 3, O1.1, N26/30, N35/30, rows 63, 68, `log-lane-a.md`.

### D0066 Protocol 1 is a versioned draft

- **Decision:** the protocol has one number, its major (1): `Myriad-Protocol: 1` on every header-signed request and
  every federation answer, `protocol: 1` in node info; another value or none is incompatible (426), shown as
  "incompatible" on `/peers` and the dashboard. Protocol 1 stays a draft: every change goes into it in place, nodes
  of a community are recreated together, until a community of contributors signs it off. After that the evolution
  rules of `docs/protocol.md` 4.4 apply (readers tolerant; a field the two strict readers see, such as a tag field,
  raises the major; a rise is a decision here).
- **Why:** an old build looked like an attacker; the draft can still change cheaply.
- **Binds:** `common::signing::PROTOCOL`, `docs/protocol.md`.
- **Status:** decided (the maintainer, 2026-10-29 and 2026-10-30). Provisional (lane B, 2026-10-30): a missing header counts
  as incompatible. Route-bound signatures (P-12) wait for her, after the congress.
- **Source:** row 54, P-9, protocol 4.4, row 57.

### D0067 One implementation per protocol rule

- **Decision:** one signed-request client in the engine (`peers/http.rs::signed_request`); federation wire types in
  `common::federation`; one `MYRIAD_PEERS` parser; one delegation rule, subscription parser and bounded reader
  (`common::limits::read_bounded`); one "high trust now" function (suspended peers excluded); the sibling certificate
  inside node info (no `GET /federation/certificate`); renewal inside the revocation poll (no `/federation/renew`);
  one refusal rule per port (federation and filters public: status only, the signed 410 excepted; user API,
  maintainer, crawler: status and a reason; "not the root" is 404); a public filters URL `MYRIAD_PUBLIC_FILTERS_URL`.
- **Why:** copies of security checks drift; each found difference was a bug.
- **Binds:** `crates/engine/src/peers/`, `crates/common/src/{federation,peers,community,limits}.rs`.
- **Status:** provisional (evening 2026-10-29, built from `docs/protocol.md` section 5 without her decision; "not the
  root" 404 confirmed 2026-10-30).
- **Source:** P-1 to P-8, P-13, P-14, rows 46 to 53, 58, 59, E23, E30, E31, E33.

### D0068 Tags reach a filters service only through an engine

- **Decision:** `POST /federation/certificates` issues node certificates only; tagger certificates come only from
  `/users/register` and `/users/recertify`. A filters service accepts a tag only when an engine forwards it signed
  with its node key, from the node that issued the tag's certificate and that the service trusts.
- **Why:** a printed invite could yield a certificate outside the user layer, bypassing suspension and limits.
- **Binds:** `crates/engine/src/issuer.rs`, `crates/filters/src/tags.rs`, `common::signing::request_headers`.
- **Status:** decided (the maintainer, 2026-10-29, row 55).
- **Source:** P-10, row 55, protocol 4.8 point 5.

### D0069 Node info, the peers page and who sees peers

- **Decision:** `POST /federation/info` answers any admitted requester with the node's key, page count, subscribed
  filters, version, uptime, protocol and membership certificate, signed; polled every 60 s. The engine's `GET /peers`
  and the web's `/peers` show each peer's address, trust, weight, state and info. Logged-in users and the maintainer
  see peers; anonymous visitors see "N peers, M answering", on the results page too (`MYRIAD_PEERS_SHOWN_TO=users`,
  the default and on hosted nodes); congress nodes show peers to everyone.
- **Why:** a trust graph names communities; at the stand the peers are part of the show.
- **Binds:** `crates/engine/src/peers/info.rs`, `crates/web/src/peers.rs`, `search.rs`, compose files.
- **Status:** decided (the maintainer, P25 point 2; P30 change 5; decision 19 2026-10-30). Open: PQ15 (what info tells a
  stranger).
- **Source:** P25, P30, WO 2.15, A3/27, O8.2, O9, E18, E19, decisions-open 19, PQ14.

### D0070 The engine's user port stays unauthenticated until after M1

- **Decision:** web and engine share no request authentication; port 29173 is an internal interface bound to the node
  network or loopback. A test pins the compose gap (another engine on the `federation` network reaches 29173). Closing
  it is after M1. Certificate requests stay unbound to the recipient until TLS.
- **Why:** a signed token per request costs more than the hop deserves.
- **Binds:** `crates/testbed/tests/adversarial.rs` (the pin), compose networks.
- **Status:** decided (the maintainer, P27 points 2 and 13, 2026-10-27).
- **Source:** P27, N10/27, ADR 0011 "Open", ADR 0012 Q7.

### D0071 Peers are paced

- **Decision:** searches to a peer draw from a token bucket (`MYRIAD_PEER_SEARCH_RATE`, `1,8`); an empty bucket skips
  that peer for the search; a peer's 429 pauses it for 10 s.
- **Why:** a busy stand must not turn a peer's limits against its own users.
- **Binds:** `crates/engine/src/peers/fan_out.rs`, `config/engine.toml`.
- **Status:** provisional (night 2026-10-30, N26).
- **Source:** N26/30, E30 (429 backoff, replaced).

### D0022 A hung peer is tested without `pause`

- **Decision:** container tests never use `docker compose pause` on podman; a one-off container on the `federation`
  network accepts TCP on 29174 and never answers, and node 1 still answers within its peer timeout and reports it.
- **Why:** podman 5.6 left paused containers frozen; congress Wi-Fi produces hung peers.
- **Binds:** `crates/testbed/tests/partition.rs`.
- **Status:** decided (the maintainer, P10, 2026-10-26); built (N10/27).
- **Source:** ADR 0022, P10, N10.1/27.

## Community, certificates and revocation

### D0072 One certificate format with a role; never one key for two roles

- **Decision:** tagger and node keys stay separate. One certificate type carries a role (`tagger` or `node`), a
  depth (0), permissions (`certify_taggers`, `certify_nodes`) and an expiry day, signed under a role-specific prefix;
  every check names the role it accepts; an issuer never certifies one key in both roles; a filters service refuses a
  tag signed by a known node key. Node certificates live 30 days and renew when under 7; tagger certificates 90 days.
- **Why:** a node key is public; linking it to its operator's votes, or letting one leak sign for the other, breaks
  both.
- **Binds:** `crates/common/src/community.rs`, `signing.rs`, `crates/engine/src/community/`.
- **Status:** decided (the maintainer, P15 2026-10-26; lifetimes accepted with review points 3.13 and 3.16).
- **Source:** P15, ADR 0004 open item 1, O14.1.

### D0073 M1 has a one-level trust pyramid

- **Decision:** the root node issues node certificates of depth 0 by invite (`engine invite node`, `engine join
  <code>`, `--renew`, `engine revoke`); a certified node is high trust to the root and to every sibling listed as
  `url community` in `MYRIAD_PEERS`, without a pinned key; it may certify taggers, not nodes. Pinning stays for peers
  outside the community. A deeper pyramid breaks "a sibling's sibling is not high trust" and needs its own decision.
- **Why:** a congress visitor can start a node, redeem an invite and be trusted without exchanging keys.
- **Binds:** `crates/engine/src/community/`, `MYRIAD_ROOT`, `MYRIAD_ROOT_POLL_SECS` (600).
- **Status:** decided (the maintainer, P16, 2026-10-26). Post-M1 direction (several cross-signed pyramids) recommended, not
  decided.
- **Source:** P16, WO 2.3b, O14, rows 6, 51, 52.

### D0074 Revocation

- **Decision:** the root serves a signed revocation list of node keys and tagger-key hashes only to nodes holding a
  valid node certificate; it carries reserved `reason` (`suspended`, `compromised`) and `successor` fields, unused. A
  revoked member gets a 410 signed for that member and request; a member ignores an unsigned or forged one and counts
  it (in memory). Root and members upgrade together. A user whose tagger key was revoked is suspended. A revoked
  pinned node stays refused and the dashboard asks the operator to remove it from the configuration. A filters
  service reads the root's list through its own engine's `GET /revocations`.
- **Why:** a revoked key marks a person the community distrusts; the list must not be public.
- **Binds:** `common::RevocationList`, `RevokedAnswer`, `crates/engine/src/community/`, `crates/filters/src/community.rs`.
- **Status:** decided (the maintainer: PQ13 and P27 points 9 and 15 2026-10-27; P30 change 7; decisions 10 and 11
  2026-10-30). Open: PQ20 (pending votes of a revoked key).
- **Source:** PQ13, P27, P30, O14.2, O23, S1.6/29, row 34, decisions-open 10, 11.

### D0075 A member's certificate names its address

- **Decision:** a node certificate may carry one federation address (`engine join <code> --address host:port`,
  `--renew` keeps it); a `community` peer is high trust only at its certified address; no address, no high trust;
  the root does not dial it back. An old certificate stays valid at the former address until it expires.
- **Why:** a machine at a configured `community` address could relay to a member and read its queries.
- **Binds:** `common::Certificate.address`, `crates/engine/src/community/`, filters service certificate whitelist.
- **Status:** provisional (night 2026-10-30, N9): the maintainer put it after the congress, for open deployments; the run
  built it anyway. Open: PQ30, PQ31.
- **Source:** row 60, N9/30, E35, review-2026-10-29c item 21.

## Tagging, users and sessions

### D0076 Tagger keys live in the browser; certificates come with a user-name login

- **Decision:** each browser holds a tagger key (WebCrypto Ed25519, non-extractable in IndexedDB) with its
  certificate; the browser signs `Tag::signed_bytes`, the engine verifies on receipt and forwards unchanged; the
  node's own tagger key is retired. Certificates are issued by the user's own node to a user name and password: the
  browser derives with PBKDF2 (600,000 rounds) an encryption key that never leaves it and a login secret the issuer
  stores as an HMAC under a server secret. Key storage at the issuer needs both the operator's switch
  (`MYRIAD_KEY_STORAGE`, off) and the user's; the stored copy is encrypted in the browser with a per-user pepper. One
  active certificate per user; a new one revokes the old; a backup file is always offered. Without a key a vote is an
  anonymous report. E-mail login after M1.
- **Why:** votes per person on a shared node; the issuer holds only ciphertext.
- **Binds:** `crates/web/static/js/tagger.js`, `crates/engine/src/users/`, `users.json`, shared test vectors.
- **Status:** decided (the maintainer, P14 2026-10-26; the built choices of N5 and N5b accepted, P27 point 10). Open: PQ11.
- **Source:** P14, WO 2.3a, N5/27, N5b, N12.1/27.

### D0077 Account pages look like a normal login

- **Decision:** `/account` offers log in and register (user name, invite, password twice) side by side, a "forgot
  your password" path, and key handling inside a closed "Keys and backups"; logging out forgets the browser's key
  after a backup reminder; a certificate expiry notice at 14 days. Account routes are limited per client address
  (30 a minute) and per name (10 a minute); one recertification a day. Restoring an old key backup checks it against
  the node's certified key.
- **Why:** the certificates page was confusing (the maintainer).
- **Binds:** `crates/web/src/account.rs`, `templates/account/`, `crates/engine/src/users/checks.rs`.
- **Status:** decided (the maintainer, P27 point 14; review points 3.6, 3.7; backup restore 2026-10-30).
- **Source:** P27 point 14, WO 2.17, O13, N5b.3, E13, review-2026-10-29c item 8.

### D0078 Users have web sessions

- **Decision:** a login opens a session (`myriad-session`, HttpOnly, SameSite=Lax, random id stored hashed,
  `MYRIAD_SESSION_DAYS` 30 sliding, `MYRIAD_SESSIONS_PER_USER` 10); logout ends this browser's session, "log out
  everywhere" all; a password change ends the others. Per-user pages are `private, no-store`.
- **Why:** voting with one's key from any browser; subscriptions follow the login.
- **Binds:** `crates/web/src/session.rs`, `config/web.toml`.
- **Status:** decided (the maintainer, P28 point 1; both values as settings, P30 2.17).
- **Source:** P28, O21.2, O27.

### D0079 Tagging: one click per label, sent at once after a hold

- **Decision:** a label the result lacks: one click says "belongs". A label it carries: "this label is wrong" and,
  for one's own tag, "undo". The local override applies at once; the browser signs at once and the engine sends the
  tag after a 15 s hold, also when the tab is gone; a toast offers Cancel, then "Sent" with Counter-vote. Anonymous
  votes get the same hold, "sent anonymously", no counter-vote. Batch mode collects votes until Send. Consent before
  the first submission to a maintainer is a `<dialog>` with the server's consent fragment; without JavaScript, the
  full consent page. One queue per user (per visitor cookie without a login), at most 100 tags; every user signs
  their own tags; a failing engine shows as such and never downgrades a vote to anonymous silently.
- **Why:** a tag took a menu, three buttons, a page and two confirmations (README: "fast tagging").
- **Binds:** `crates/web/static/js/tagging.js`, `crates/engine/src/local/`, `crates/web/src/tagging.rs`.
- **Status:** decided (the maintainer, P22 2026-10-27; PQ12; P27 points 7 and 8; review points 3.1 to 3.5). Provisional
  (overnight 2026-10-28, O12): a held tag without consent waits, a full queue is 409, tags in flight are lost on a
  crash.
- **Source:** P22, PQ12, P27, WO 2.12, O1, O12, T2/run 2.3.

### D0080 The pending tags page is gone

- **Decision:** `/tags` and its header link are removed. Votes without JavaScript are held 15 s and sent like the
  others; a first vote without consent goes to the consent page; batch mode keeps `/tags/queue`, `/tags/submit`,
  `/tags/consent`; tags queued before per-browser queues are sent once more, then the legacy queue is gone.
- **Why:** the page was the old batch path and confused the vote flow.
- **Binds:** `crates/web/src/tagging.rs`, `templates/tags/`, `static/js/tagging.js`.
- **Status:** decided (the maintainer, 2026-10-31, step 0a); in progress.
- **Source:** row 76, consolidation plan step 0a.

### D0081 Local overrides and what a visitor may store

- **Decision:** a tag applies at once as a node-wide local override; the allowlist is node-wide. Visitors are capped:
  `MYRIAD_MAX_OVERRIDES` 2,000, `MYRIAD_MAX_VISITOR_QUEUES` 500, `MYRIAD_MAX_QUEUED_TAGS` 5,000,
  `MYRIAD_MAX_ALLOWLIST` 2,000; the oldest visitor entry goes first, users' entries never. Writes to `local.json` are
  coalesced (one writer, 1 s window; a crash loses up to a second). The web limits writes per client
  (`MYRIAD_WRITE_PER_MINUTE` 30, burst 10).
- **Why:** an anonymous visitor could write tens of GB an hour to a Pi's SD card.
- **Binds:** `crates/engine/src/local/`, `config/engine.toml`, `config/web.toml`.
- **Status:** decided (the maintainer, 2026-10-30, PQ33 (d), row 62; write limit review point 3.8). Open: PQ16, PQ42.
- **Source:** PQ33, row 62, N26/30, O23, `log-lane-b-row62.md`.

### D0082 The vote toast names the page

- **Decision:** the toast and the no-JavaScript confirmation name the result voted on (its title, else its host, cut
  to about 80 characters), for every direction.
- **Why:** a misclick on the wrong result must show at once.
- **Binds:** `templates/search/result.html`, `static/js/tagging.js`, `crates/web/src/tagging.rs`.
- **Status:** decided (the maintainer, 2026-10-31); not built.
- **Source:** row 75.

### D0083 Per-user label sets wait until after the congress

- **Decision:** the node's filters stay the defaults for everyone; per-user hiding and adding of labels, and tags
  visible only to their author until the filter decides, are not built before the congress. Visitors use the kiosk
  node from their phones; invite holders experiment with tags.
- **Why:** two to three days of work for a stand that is mostly a display.
- **Binds:** the stand's deferred part (display extras); nothing in the code yet.
- **Status:** decided (the maintainer, 2026-10-29).
- **Source:** decisions-open 13, row 38, P30 change 6.

## Web frontend

### D0018 Mostly HTML and CSS; Bulma vendored; nothing loaded from outside

- **Decision:** pages work as plain HTML forms; JavaScript only where it clearly helps, as minimal vanilla scripts
  served by the service (no Node.js, package manager, dependencies or build step). Styling with pre-compiled Bulma
  (1.0.4, full with dark mode) vendored with its licence; icons from Lucide as a hand-picked SVG sprite. No CDN, no
  external fonts, icons or scripts; every asset comes from the service that serves the page. "Without JavaScript"
  means "works without it, may be enhanced".
- **Why:** README "mostly HTML + CSS"; a deployment may run entirely inside the congress network.
- **Binds:** `crates/web/static/`, `assets.rs`, `templates/`; tests that no page loads an outside asset.
- **Status:** decided (the maintainer, P3 and P4 2026-10-26; full Bulma P20 point 1; Lucide P23 point 4). Open: Cache-Control
  on `/static/`, serving the licence text.
- **Source:** ADR 0018, P3, P4, P20, P23, WO 2.3, WO 2.4, R2/26.

### D0084 Content-Security-Policy on every response

- **Decision:** every web response carries `default-src 'self'; script-src 'self'; style-src 'self'; object-src
  'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'` (plus `worker-src 'self'` for the proof of
  work), set outermost so refusals carry it too. No inline scripts, styles or event handlers; every `<script>` has a
  `src` under `/static/`.
- **Why:** indexed content must never run as script; an injected script could sign with a browser key.
- **Binds:** `crates/web/src/assets.rs`, `assert_scripts_are_files_under_static`, adversarial tests.
- **Status:** decided (the maintainer, P3 open point and P14: the CSP is a precondition). Provisional (run 2.3, T1):
  `frame-ancestors 'none'`, no `X-Content-Type-Options: nosniff`.
- **Source:** T1/run 2.3, N0/27, P3, P14.

### D0085 Visual style

- **Decision:** Bulma's primary is violet; dark mode follows the system with a purple tint and a neon glow; labels sit
  next to the title at tag size with their tone; the tag toggle is a `<details>` right of the labels; stats under the
  title link to the filters and peers pages; up to three answering peers above the results, the rest behind a
  toggle; low trust is a small warning tag. Phones: menus inside the viewport, about 44 px touch targets, the
  dashboard's tables as cards.
- **Why:** the maintainer's visual rounds against a running node.
- **Binds:** `crates/web/static/css/style.css`, `templates/`.
- **Status:** decided (the maintainer, P20 and P23, 2026-10-26/27). Provisional: the phone layout (evening 2026-10-29, E1,
  E4).
- **Source:** P20, P23, P25 point 3, E1, E4, E34.

### D0086 The maintainer dashboard

- **Decision:** every node's web serves `/maintainer` behind a login with the node's maintainer token
  (`MYRIAD_MAINTAINER_TOKEN_FILE`, at least 32 characters; node 1's is `keys/maintainer.token`, shared with its
  filters service). The session cookie is HttpOnly, SameSite=Strict, 8 h, Secure when hosted; logout ends this
  browser's session, "log out everywhere" all; ten login attempts a minute per address; no search form on maintainer
  pages. Content: the node's figures, the public crawl first (pace, bytes, errors by reason, recent pages, next
  revisit), the private crawl as counts only, releases one line each, events behind a closed toggle, labels panel,
  volunteered sites, warnings (holders, revoked pins, incompatible peers). It polls the crawler's `/status` and the
  engine's `/filters` and `/stats`.
- **Why:** watch the crawl as it happens; a projected screen must not show private URLs.
- **Binds:** `crates/web/src/maintainer/`, `templates/maintainer/`, `common::CrawlStatus`.
- **Status:** decided (the maintainer, P2, P11, P23, P27 points 5 and 11). Provisional (N3/27): the cookie path trade-off
  under `__Host-`.
- **Source:** ADR 0017, P2, P11, P23, P27, WO 2.2, WO 2.13, N3/27, O1, O7.

### D0087 The filters page and the subscribe flow

- **Decision:** `/filters` shows each filter the node uses with its tone, title, use, host, release and criteria, a
  locator with a copy button and "Subscribe from your node" (home node kept in the browser). `/subscribe` previews an
  arriving filter as an overlay with Accept and Decline and all its metadata; a preview arriving from another site
  fetches nothing until one more click. No QR codes for subscribing to filters; the display's QR code for the node's
  own address stays.
- **Why:** subscribing works like following on Mastodon; a link must not make the node fetch silently.
- **Binds:** `crates/web/src/filters.rs`, `subscribe.rs`, `static/js/filters.js`.
- **Status:** decided (the maintainer, P25 point 1; P30 change 4; no QR 2026-10-29, row 34 part 3).
- **Source:** P25, P28, P30, O21.3, O27, O30, R5.3/29, row 34.

### D0088 The public display page

- **Decision:** `/display` is login-free and read-only, dark, large type, for the kiosk monitor and visitors' phones:
  figures, the public crawl, "Just indexed" (hosts only by default, `MYRIAD_DISPLAY_TITLES`; no links; hosts a block
  filter holds left out; cut at 64 characters), peers per D0069, a "Try it on your phone" panel with a QR code of the
  node's address. `display.js` polls `/display/data` every 5 s and reloads the page every 6 h. Never the private
  crawl, refusals or events. On a hosted node Caddy asks no login for `/display`.
- **Why:** P21's kiosk: a self-running display over breadth.
- **Binds:** `crates/web/src/display.rs`, `templates/display/`, `static/js/display.js`, `docker/Caddyfile`.
- **Status:** decided (the maintainer, P21 point 5; kiosk panel P30 2.20; hosted exemption 2026-10-30). Provisional (night
  2026-10-30, N15, N23): hosts only, the English "what is this" text, the 6 h reload. Open: PQ32.
- **Source:** P21, WO 2.6, O8, O30, N15/30, N23/30, decisions-open 20, row 30.

### D0089 Footer and About page

- **Decision:** below the search and results: "Index your webpage" (D0032), "About this project", the project's
  repository link and the operator's contact, each from a setting and hidden when unset. The maintainer's nodes show the
  `myriad` repository once it exists and no contact yet; a contact is personal, never a company one.
- **Why:** visitors at the stand need a way in and a way to reach the operator.
- **Binds:** `crates/web/src/footer.rs`, `MYRIAD_PROJECT_URL`, `MYRIAD_OPERATOR_CONTACT`.
- **Status:** decided (the maintainer, 2026-10-29 and 2026-10-30).
- **Source:** row 41, P30, decisions-open 21.

## Configuration and operation

### D0090 Settings: variables and TOML files

- **Decision:** every service reads `MYRIAD_*` variables and a TOML file, `/etc/myriad/<service>.toml` or
  `MYRIAD_CONFIG`; precedence default < file < variable; keys are the variable names without the prefix, lowercase,
  no sections; an unknown key stops startup. Images carry the default files from `config/`. `<service> config`
  prints the effective settings with their source. Parsed with `toml_edit`. Every variable the code reads is
  documented (a drift test).
- **Why:** a Linux install needs a regular configuration file with sane defaults.
- **Binds:** `crates/common/src/config.rs`, `config/*.toml`, `docker/Dockerfile`.
- **Status:** decided (the maintainer, P26 2026-10-27; `toml_edit` accepted, P30 2.14). Provisional (O11): a blank variable
  cannot clear a file value; rate limits are TOML strings. Provisional amendments (run 2026-10-31, O3 and O5):
  every switch takes `0`, `1`, `true` or `false`; a blank value, in a variable or in the file, counts as unset;
  one reader (`common::config::Vars`) parses every setting and words every error as
  `MYRIAD_NAME: expected <what>, got "<value>"`, a URL without its user name and password; durations must fit the
  clock.
- **Source:** P26, WO 2.16, O11, row 23.

### D0091 The project is the Collective of Myriads; technical names are `myriad`

- **Decision:** the project is "Collective of Myriads", one node "MyriadNode" in prose; every technical name is
  myriad-something: compose projects, paths, images, the `MYRIAD_*` prefix and the signed context strings. The
  public repository will be `myriad` in KayleeTheMech's account, created by her after the clean-up.
- **Why:** "SwarmSearch" names a TU Delft research system.
- **Binds:** every name; renaming signed contexts recreated all keys, backups and releases.
- **Status:** decided (the maintainer, 2026-10-29).
- **Source:** decisions-open 25, row 24, P26 point 5, plan open decision 12.

### D0092 Linux install with systemd; images from a registry

- **Decision:** `make install` installs one node as systemd units (a fixed `myriad` system user, binaries under
  `libexec/myriad`, `/etc/myriad`, `/var/lib/myriad`, loopback binds; the filters service installed, not enabled);
  `make uninstall` keeps configuration and data unless `PURGE=1`; `ROLE=pi|strong` installs a congress role. Both
  congress nodes run this install. Container images go to the new repository's registry (ghcr.io);
  the Pi builds and installs the arm64 binaries with `make release` and `make install`.
- **Why:** a Pi runs best without containers; rootless podman hid visitors' addresses.
- **Binds:** `systemd/`, Makefile `release`, `install`, `uninstall`, `install-check`.
- **Status:** decided (the maintainer, 2026-10-29 and 2026-10-30, rows 16, 24, 63). Provisional (N10/30): unit details.
- **Source:** rows 16, 24, 63, N10/30.

### D0093 New ports

- **Decision:** the web on 8080 (behind Caddy anyway); index 29171, crawler 29172, engine user API 29173, federation
  29174, filters public 29175, filters maintainer 29176; testbed nodes 2 and 3 web 8081 and 8082, the rest 29181 to
  29186 and 29191 to 29196; mock web hosts 29900 to 29902; the TLS rehearsal's Caddy 8880 and 8443. Everything that
  names a port follows. The federation port is registered with IANA once the protocol is stable.
- **Why:** 7000 to 7101 are IANA-assigned and macOS's AirPlay listens on 7000.
- **Binds:** compose, `config/`, Makefile, systemd, Caddyfiles, firewall files, `crates/testbed/tests/support`, docs.
- **Status:** decided (the maintainer, 2026-10-31); not built. The 8080 clash with other projects is accepted.
- **Source:** row 81.

### D0094 Make targets

- **Decision:** everything runs through the Makefile: `make` lists the everyday targets, `make help-all` all of them.
  Families are merged (`down` stops every `myriad` project and keeps volumes; `reset WHAT=nodes|live|congress`
  deletes one project's volumes; `status`; `config-check`). `make down-all` stops every container in the shared VM
  and keeps them. Built 2026-10-31 (rows 78 and 80): `make build` is the only target that builds the images
  (`SERVICE=<name>` for one); the start targets and the container tests refuse to start without an image and warn
  about one built from another commit. CI builds and pushes the six test images to GHCR on opened PRs and on
  `v*`/`ci-*` tags (`make publish`) and pulls them again (`make pull`); until the repository moves to `myriad`
  (D0091), the registry prefix is the current `swarmsearch` repository. `make invites` works for the live demo
  (`WHAT=live`) and the systemd install (`SYSTEMD=1`). CI logic stays in the Makefile. `make -n` is dry for every
  target.
- **Why:** one entry point that runs the same locally and in CI.
- **Binds:** `Makefile`, `.github/workflows/ci.yml`, `docs/operator.md` target table.
- **Status:** decided (the maintainer, B1 2026-10-29; rows 78 and 80 2026-10-31). Provisional (evening 2026-10-30):
  `down-all` stops and keeps, where the plan said stop and remove.
- **Source:** B1/29, rows 78, 80, consolidation step 0, `log-main.md` of 2026-10-30 evening.

### D0095 The podman VM is shared

- **Decision:** containers run on podman through the `docker` CLI. The VM is shared with other projects: never prune
  volumes or tagged images. Before image builds and container tests, check free space; below 10 GB run `docker image
  prune -f` once (dangling images only); nothing else is pruned. Two sessions never run myriad containers at once.
- **Why:** a full VM disk breaks podman and looks like test failures; other projects live in the same VM.
- **Binds:** Makefile `prune`, every run.
- **Status:** decided (the maintainer; plan section 5, CLAUDE.md).
- **Source:** plan section 5, WO Rules.6, timetable "How to pick up" 4.

### D0096 Defaults for unattended operation

- **Decision:** background tasks are supervised (`common::service::first_to_end`); compose logs rotate (json-file,
  10 MB × 3); live, node and hosted overlays restart always; a failing source warns once, reminds every 10 minutes and
  reports recovery (`common::outage`); the index and crawler warn on low disk (`MYRIAD_DISK_WARN_BYTES`, 2 GB); a
  failed commit restarts the index writer; state files are rewritten only when they changed; files are written
  atomically with mode 0600; the Pi's index commits every 15 s.
- **Why:** five unattended days on a Pi.
- **Binds:** `crates/common/src/{service,outage,disk}.rs`, `docker-compose.yml`, `config/congress/pi/`.
- **Status:** provisional (night 2026-10-30, N12, N17, N34; overnight 2026-10-27, N5b). Open: container memory limits.
- **Source:** N12/30, N17/30, N34/30, N5b.2/27, O29.

## Demo and congress

### D0017 The demo crawls the Wikipedia testbed live

- **Decision:** `make demo` runs three nodes with the Wikipedia server; `make demo-crawl` starts a slow live crawl
  of each node's Wikipedia language (1 page/s per host, 500 pages per host, nothing pre-crawled) so ordinary words in
  English, German and French find results. `make demo` is the experimentation harness; `docs/demo.md` is a smoke test
  a fresh agent walks through on empty volumes, not the deliverable.
- **Why:** the 64-word mock hosts make the UI look broken; a finished crawl shows nothing.
- **Binds:** Makefile `demo`, `demo-crawl`, `compose/demo.yml`, `docs/demo.md`, `crates/testbed/tests/demo.rs`.
- **Status:** decided (the maintainer, P1 and P2 2026-10-26; P21 point 6 2026-10-27).
- **Source:** ADR 0017, P1, P2, P21, WO 2.1, Run1-2.1, N11/27.

### D0020 `make live-demo` crawls the real web

- **Decision:** its own target and compose project (`myriad-live`): one node, no testbed, no peers, port 29174
  unpublished; `SEEDS` and `CONTACT` required; the user agent is `MyriadNode/0.1 (+<contact>)` with a personal
  contact, never a company one. It crawls a domain in depth (no per-domain stop), one domain hop by default, revisits
  daily, and runs a filters service with the Shinigami Eyes based labels. `make config-check` refuses a testbed range,
  network, peer or 29174 in its configuration.
- **Why:** `make up-node` seeds the testbed and its range holds the host gateway.
- **Binds:** Makefile `live-demo`, `compose/live.yml`, `MYRIAD_CRAWLER_CONTACT`.
- **Status:** decided (the maintainer, P6 2026-10-26; P30 change 1). Provisional: an overlay rather than a standalone file,
  `RUST_LOG=info,crawler=debug` (R3/26); unlimited depth and pages (R2.1/29). Open: the contact value.
- **Source:** ADR 0020, P6, P30, WO 1.3, R3/26, R2/29.

### D0097 The congress: a kiosk and two nodes crawling continuously

- **Decision:** no talk: a Pi with a monitor showing the display, flyers, and printed invite codes for people the maintainer
  chooses. Two nodes on two machines, each other's high-trust peer, crawl the congress web and a few outside sites
  continuously; the strong node revisits every 8 h; its bandwidth stays polite; the Pi is paced for the display. The
  base compose's test cadences (5 s polls, 30 s releases) stay, measured over a day on the Pi. The maintainer runs the 24-hour
  test of both nodes herself.
- **Why:** recruit collaborators with a self-running stand.
- **Binds:** `config/congress/{strong,pi}/`, `compose/congress.yml`, Makefile `congress-*`.
- **Status:** decided (the maintainer, P21 2026-10-27; cadences 2026-10-30, row 63; row 11). Provisional: the strong node at
  1 MiB/s (`bandwidth_kbps = 1024`) after her question of 2026-10-29, against P21 point 4's 120 KiB/s.
- **Source:** P21, row 11, row 63, N29/30, O22, review-2026-10-29 1.8.

### D0098 HTTPS for the congress; plain HTTP only by flag

- **Decision:** the congress nodes run behind Caddy with Let's Encrypt for public names of the maintainer's (`TLS_NAME`); the
  web listens on loopback; `make congress-node` without `TLS_NAME` stops unless `PLAIN_LAN=1`. Caddy's admin API is
  off. The forged-header check runs at bring-up.
- **Why:** the congress network has public addresses and no firewall; WebCrypto needs HTTPS.
- **Binds:** `compose/congress-tls.yml`, `docker/Caddyfile.congress`, Makefile.
- **Status:** decided (the maintainer, 2026-10-29, P30; decisions 2 and 4 2026-10-30; public names 2026-10-30).
- **Source:** P30, row 36, S1.1/29, E26, decisions-open 2 and 4.

### D0099 Congress deployment: every exposed port through Caddy

- **Decision:** the Pi and the strong node run the systemd role; every exposed port goes through Caddy (80, 443,
  29174, 29175); every service listens on 127.0.0.1 and refuses a request without a real client address (D0065). Every
  phone has its own address, so no shared budget: the role files keep default visitor limits, `make config-check`
  refuses a raise, `make congress-preflight` fails on a rewritten address. The Pi's monitor opens the display
  locally.
- **Why:** rootless podman's default forwarder made all visitors one address.
- **Binds:** systemd role files, `make install ROLE=`, `make congress-preflight`, `config/congress/*`.
- **Status:** decided (the maintainer, 2026-10-30, row 63). The compose congress paths still publish 29174 and 29175 plainly
  (not yet changed); the host-network overlay (`HOSTNET=1`) is not the chosen route.
- **Source:** row 63, N33/30, N13/30, review-2026-10-30 item 3.

### D0100 Filters at the congress

- **Decision:** the strong node runs the filters service as holder 1 and community root; the Pi is holder 2 with its
  own key (`make congress-keys`, `make congress-order`); a verdict needs two votes; evidence checks are on. Holder
  silence 7,200 s.
- **Why:** votes cast at the stand must reach a filter.
- **Binds:** `config/congress/*/filters.toml`, `compose/congress.yml`, Makefile `congress-order`.
- **Status:** decided (the maintainer, 2026-10-29, row 37). Provisional (night 2026-10-30, N3): the strong node as root, the
  7,200 s. Open: PQ25, PQ28, PQ29.
- **Source:** row 37, R4/29, N3/30, decisions-open 1.

### D0101 The Pi holds only its own secrets and a firewall

- **Decision:** the Pi's host firewall allows only loopback, established, ICMP, SSH by key, 80, 443 and 29174, and
  drops a source above 200 new connections a second; the strong node's file adds 29175. The Pi carries only its node
  key, its filters key, its own dashboard token and public keys (`make congress-keys-pi DEST=`).
- **Why:** the Pi is the exposed machine at the stand.
- **Binds:** `config/congress/{pi,strong}-host/nftables.conf`, Makefile `congress-keys-pi`, `congress-keys-check-pi`.
- **Status:** decided (the maintainer, 2026-10-30, decision 3). Provisional (night 2026-10-30, N26, N28): the rate rule and
  the key split.
- **Source:** decisions-open 3, E26, E29, N26/30, N28/30.

### D0102 Congress inputs are given at setup time

- **Decision:** the year's network ranges, outside sites, contact and hardware are configuration chosen at setup, not
  fixed now. Seeds come from what people published (congress hub, wiki, schedule) and from volunteered sites, crawled
  by following links.
- **Why:** the 2026 network is not documented yet; no scan (D0030).
- **Binds:** `config/congress/`, `docs/operator.md` "Congress setup".
- **Status:** decided (the maintainer, 2026-10-29, P30).
- **Source:** P30 change 3 and "decided later" 3.

### D0103 Printable invites

- **Decision:** an invite is the code itself: 80 random bits as 16 Crockford base32 characters in groups of four,
  read in any case with or without separators. `engine invite --count N`, `engine invite-sheet <public url>` and
  `make invites` write `target/invites.txt` and A4 cards with a QR code that fills in the code (`/account#invite=`).
- **Why:** printed codes for people the maintainer chooses.
- **Binds:** `crates/engine/src/issuer.rs`, `invite_sheet.rs`, `common::qr`, Makefile `invites`.
- **Status:** decided (the maintainer, P21 point 1). Provisional (O10, N16): no mapping table, the card size.
- **Source:** P21, WO 2.8, O10, N16/30, row 15.

### D0104 The testbed

- **Decision:** ten mock hosts from fixed seeds (two newspapers with opposite bias, a blog, two mixed, two slop, the
  three Wikipedia hosts), `.test` names on a podman network the crawler treats as local; `intranet.test` as the
  private host; at most 200 pages per host in tests. Wikipedia: the pinned Kiwix `top_mini` ZIMs, 0.2 % of each
  language sorted by title hash (a set below 0.1 % stops), links rewritten to the sample, CC BY-SA attribution as
  plain text, data in git-ignored `testbed-data/`. `news-a`/`news-b` hold 4,400 pages with 50 % stance; clean twins of
  the mixed hosts' useful pages on `blog.test`. Scripted taggers vote 5 times per page with 5 % noise; high-trust
  scripted taggers are noise-free. Hostile scenarios H1 to H5 must hold.
- **Why:** the README's feature test, reproducible and free of downloads in `make check`.
- **Binds:** `crates/testbed/`, `docker-compose.yml`, `make testbed-data`.
- **Status:** decided (the maintainer, 2026-10-25, D0008, D0013); the network exception and
  hosts of D0009 provisional like the rest of D0009.
- **Source:** ADR 0005, ADR 0008 choice 5, ADR 0009 choices 3 to 5 and 8, ADR 0013 choices 3, 10, 11, plan 3.

### D0105 Test policy

- **Decision:** tests talk to real servers on `127.0.0.1:0`, no mocks. Container tests are `#[ignore]`d and run by the
  Makefile; a test that needs other settings gets its own phase that recreates a service and restores it (vote path
  with probation 0, one vote per issuer). A test name says what it checks; what a container cannot observe is said
  in a comment. JavaScript has no automated test; manual browser checklists instead. No key material is committed:
  test certificates are made at test time. Agents run the gates and a fresh demo walk-through; the maintainer runs the
  hardware tests.
- **Why:** tests that claim more than they check hid failures (D0012).
- **Binds:** `crates/testbed/tests/`, Makefile `feature-test`.
- **Status:** decided (the maintainer: CLAUDE.md; vote-path phase 2026-10-30, decision 22; row 11). Provisional: the naming
  rule (WO Rules.8), certificates at test time (A2/27), the per-issuer phase (E22).
- **Source:** decisions-open 22, E6, E21, E22, WO Rules.8, A2/27, R1.3/26, ADR 0012.

## Project rules

### D0106 Sources of truth and how decisions are taken

- **Decision:** `REQUIREMENTS.md` is the requirement and wins every conflict; only the maintainer edits it. This file holds the
  decisions; a run adds its choices here as provisional entries and logs its work in the git-ignored
  `docs/history/run-<date>/` (D0111).
  Policy and trust questions go to `docs/policy-questions.md` with options; no run decides one. Attended, open
  choices are asked one at a time with options and a recommendation; unattended, the run builds the recommendation and
  logs it for her review. Every claim about current behaviour names its file.
- **Why:** the owner's choices must not be made silently.
- **Binds:** `CLAUDE.md` "Sources of truth", the timetable's "How to pick up".
- **Status:** decided (the maintainer, 2026-10-31, consolidation plan step 1; unattended rule in the timetable).
- **Source:** WO Rules.1, Rules.2, Rules.4, ADR 0008 choice 4 (replaced), consolidation plan step 1.

### D0107 Runs never commit; edits through the editor

- **Decision:** nothing is committed, amended, rebased or pushed on the maintainer's behalf; changes stay in the working tree
  for her review. Files are edited with the editor tools, never by shell scripting. `REQUIREMENTS.md`, `deny.toml` and
  `.github/` are not changed without her.
- **Why:** she reviews every change as a working-tree diff.
- **Binds:** every session.
- **Status:** decided (the maintainer).
- **Source:** CLAUDE.md, WO Rules.3, Rules.5, Rules.6, ADR 0008 stop rules.

### D0108 One stack; dependencies pass `make deny`; no LLMs

- **Decision:** one library per concern in each language's stack (Rust: axum, reqwest with rustls, serde_json,
  askama, tokio, tracing; versions once in the workspace). New dependencies pass `make deny`; licences are widened
  only per crate and with her (MPL-2.0 for scraper's crates, Zlib globally). Code goes in the crate that uses it and
  moves to `common` only for a second user. Minimal abstractions. No LLM and no learned model in the product; a static
  embedding model only as D0048.
- **Why:** README: no mixed styles, frameworks or libraries; LLMs are out of scope.
- **Binds:** root `Cargo.toml`, `deny.toml`.
- **Status:** decided (the maintainer).
- **Source:** README, CLAUDE.md, ADR 0008 choice 1, ADR 0009, plan 1.

### D0109 Every service has the same shape

- **Decision:** `main.rs` only starts the service; `config.rs` reads its settings; `routes.rs` lists every endpoint
  by area; handlers live in files named for their area (a large area is a folder); unit tests beside their module;
  imports in four blocks (`std`, external, `common`, `crate::`). `common`'s wire types live in modules by area,
  re-exported. Templates are grouped by page area; static files in `css/`, `js/`, `vendor/`; compose overlays in
  `compose/`.
- **Why:** a newcomer finds any route in the same place.
- **Binds:** every crate, `CLAUDE.md` "Layout".
- **Status:** decided (the maintainer, 2026-10-29, readability run).
- **Source:** B2/29, B3/29.

### D0110 Lanes

- **Decision:** one lane per crate; shared types in `common` changed by the main session only; container gates by
  the main session only, from a snapshot while lanes edit; at most three agents at once; no git worktrees for lanes.
- **Why:** lanes must not edit the same file; worktrees were made from an old commit.
- **Binds:** run orchestration.
- **Status:** provisional (work order and timetable): runs on 2026-10-28 and 2026-10-29 used up to five agents, once
  at her request.
- **Source:** WO Rules.7, timetable "How to pick up" 5, S2/29.

### D0111 Run logs and retired process documents live in the git-ignored `docs/history/`

- **Decision:** logs of runs and retired process documents live in `docs/history/run-<date>/` and beside it. The
  folder is git-ignored: local to whoever ran the run, never published. The decisions the runs led to are in
  `docs/decisions.md`.
- **Why:** a newcomer should read decisions, not 5,000 lines of logs.
- **Binds:** `.gitignore` (`/docs/history/`); `operator_docs.rs` skips the folder.
- **Status:** decided (the maintainer, P13 2026-10-26; consolidation plan 2026-10-30). Provisional amendment (run
  2026-10-31, O9): ignored by git instead of kept in the repository, nothing deleted from disk.
- **Source:** P13, WO 3.3, N9/27, consolidation plan.

### D0112 "Filter", not "list"; the Bloom structure is `common::bloom::Bloom`

- **Decision:** the published, voted, Bloom-shipped thing is a **filter** everywhere: the `lists` crate, service,
  binary, keys, variables (`MYRIAD_*LIST*` naming these), routes (`/lists…` → `/filters…`, the Bloom file at
  `/filters/{filter}/bloom`), wire fields and signed contexts, types, UI words and docs. Genuine lists keep their
  names (allowlist, revocation list, peer list, listeners, a filter's entries listing). The Bloom structure is
  `common::bloom::Bloom`, so "filter" keeps one meaning. Nodes start from empty volumes after the rename.
- **Why:** one word for one thing.
- **Binds:** the whole tree.
- **Status:** decided (the maintainer, 2026-10-30 evening). Provisional (main session, 2026-10-31): the table's names, among
  them the engine's `GET /filters/subscribed` and no `common/src/filter.rs` beside `bloom.rs`.
- **Source:** consolidation plan step 0b, run 2026-10-31 `log-main.md`.

### D0113 Drift tests keep the documents in step with the code

- **Decision:** `make check` fails when `docs/protocol.md` misses a route or names a `file.rs::name` that does not
  exist, or when the operator documents (this one included once listed) miss a `MYRIAD_*` variable the code reads, a
  `make` target or a path. Adding a variable or target means documenting it.
- **Why:** documents went stale within a day of each run.
- **Binds:** `crates/testbed/tests/protocol_doc.rs`, `operator_docs.rs`.
- **Status:** provisional (night 2026-10-30, N18, N30); stated in `CLAUDE.md`.
- **Source:** N18/30, N30/30, consolidation plan step 5.

### D0114 Abstractions where they make the code shorter and easier to follow

- **Decision:** an abstraction is added where it makes the code shorter and easier to follow, never speculatively:
  at least two real occurrences, or a long function split into named steps; production code no longer, behaviour,
  wire types, signed bytes, file formats, endpoints and `MYRIAD_*` names unchanged; a plain function before a type,
  a type before a trait; in the crate that uses it, in `common` only for a second crate. Built so far:
  `common::config::Vars` (D0090), `startup`, `test_support`, `disk::read_json`, `client::internal`.
- **Why:** five services had written the same parsing five times, with drift between the copies.
- **Binds:** `CLAUDE.md` "Minimal abstractions"; `common::config`, `common::disk`, `common::client`.
- **Status:** provisional (run 2026-10-31, from the maintainer's rule for the run). Open: whether the splits that made
  files longer (`merge.rs`, `fan_out.rs`, web `search.rs`, the dashboard) stay.
- **Source:** run 2026-10-31 instruction, Part C.

### D0115 State documents live in SQLite, one `state.db` per data directory

- **Decision:** the services keep their JSON state documents (`peers.json`, `users.json`, `invites.json`,
  `local.json`, `sessions.json`, the filters' votes, verdicts and culls, the crawl state, `slop-counts.json`,
  `own-filters.json`, `submissions.json`, and the like) as rows of `state.db` in the directory the file was in
  (`common::store`, `rusqlite` with the bundled SQLite). A document is addressed by its old path and is the same
  JSON; an old file is imported when first read and renamed `<name>.migrated`. Commits are durable (rollback journal,
  full sync) and a replaced document is overwritten with zeros (`secure_delete`), so a dropped vote record is not kept
  in the file (D0054). A filter's documents change in one transaction. Secrets (keys, tokens), the releases' Bloom and
  manifest files and `volunteered-seeds.txt` stay files. Real tables for the stores that need queries (users,
  queues, votes) are a later step, one store at a time.
- **Why:** a whole-file rewrite per change cannot update several records together or survive a crash between two
  files; SQLite is the one embedded store that gives transactions, runs on a Pi and has tools (`sqlite3`).
- **Binds:** `crates/common/src/store.rs`; every `read_json`/`write` of a state document; `docs/operator.md` "State
  lives in SQLite"; `Cargo.toml` (`rusqlite`).
- **Status:** provisional (run 2026-10-31, at the maintainer's request; scope "documents first" chosen by her). Open: the
  move to real tables; hand-editing a state file no longer works (use `sqlite3`).
- **Source:** run 2026-10-31, after SP10.

### D0116 The Pi's arm64 binaries are cross-built in a bookworm container and released from CI

- **Decision:** `make release-arm64` cross-builds the five services for `aarch64-unknown-linux-gnu` in a pinned
  `debian:bookworm-slim` container, with `gcc-aarch64-linux-gnu` for the C the services carry (bundled SQLite,
  zstd, aws-lc-sys's cmake build) and the rest Rust, so the binaries' glibc is no newer than the Pi OS
  generation that runs them. The result is `target/arm64/` (the five binaries beside `myriad-arm64.tar.gz` and
  its `.sha256`); the Pi installs from there with `RELEASE_DIR=<dir> make install` (D0098's on-the-Pi build
  stays the fallback). CI's `binaries` job attaches the tarball to a `v*` tag's release and to a manual run's
  artifacts.
- **Why:** a Pi 3's 1 GB RAM makes its own release build slow and fragile, and the repository is private, so
  GitHub's free arm64 runners are unavailable; the pinned container replaces both the runner's and the Pi's
  toolchain.
- **Binds:** `Makefile` `release-arm64`; `.github/workflows/ci.yml` job `binaries`; `CLAUDE.md`.
- **Status:** provisional (run 2026-12-28). Open: the cross-build is verified by compiling and inspecting the
  ELF, not by running the binaries; the first Pi install is their real test.
- **Source:** run 2026-12-28, the congress Pi setup.

### D0117 A crawler classifier may label pages; no-follow filters crawl upwards

- **Decision:** `MYRIAD_CLASSIFIER` names one program the crawler feeds every public HTML page (a JSON line each way).
  Its labels are added, without a vote, to the label filters the filters service names in
  `MYRIAD_CLASSIFIER_FILTERS` (`POST /classifier/{filter}`, its own token), never to a block filter. A page verdict
  against an entry removes it from the release. A page of a `MYRIAD_NOFOLLOW_FILTERS` filter, by the classifier or a
  held release, is indexed, its links are neither queued nor sent to the link graph, and its parent folders are
  queued instead at its depth. All off by default. `adblock` (MPL-2.0) is allowed for the example classifier only.
- **Why:** one node's vote never publishes a label (D0055); ad and tracker loading can be read off a page.
- **Binds:** `crates/crawler/src/crawl/classify.rs`, `urls.rs::parents`, `crates/filters/src/classifier.rs`,
  `rules.rs::entries`, `plugins/crawler/classifier`, `deny.toml`. Amends D0014.
- **Status:** provisional (2026-12-31, plan accepted by the maintainer). Open: PQ44.
- **Source:** the maintainer's request of 2026-12-31.

### D0118 No per-domain page limit; volunteered domains have a budget of their own

- **Decision:** `MYRIAD_MAX_PAGES_PER_DOMAIN` is `unlimited` by default and `MYRIAD_MAX_PAGES_PER_HOST` 50,000, against
  traps. Volunteering only widens the crawl: `MYRIAD_MAX_PAGES_PER_VOLUNTEERED_DOMAIN` (500) counts, per domain, the
  submitted pages and the links followed from them on that domain. A link found any other way is never limited by it;
  a page already fetched under it is then read again, so its links are not limited either. `/status` and the dashboard
  show pages per domain with its origin, and the links the frontier dropped.
- **Why:** at 40C3 the limits kept being raised for useful sites. One submitted page made a whole large domain a seed
  domain. A site spread over many hosts (`itch.io`) is no longer bounded by any page limit.
- **Binds:** `crates/crawler/src/crawl/config.rs`, `page.rs::within_limits`, `config/crawler.toml`. Amends D0009.
- **Status:** provisional (2027-01-01, plan of the maintainer).
- **Source:** the post-congress follow-ups, tasks 7, 20 and 22.

### D0119 The results page shows local results first and swaps in the peers'

- **Decision:** With the script, a search from the form shows the local results, then fetches the full page and replaces
  the results with it, merged and re-ranked. A visitor who has scrolled, clicked or typed in them gets a button instead.
  Without the script one page waits for the peers. Both requests count against the search limit per address; the engine
  logs the second as a follow-up, not as a search.
- **Why:** at 40C3 a search took about 2 s, most of it waiting for plugins.
- **Binds:** `crates/web/static/js/search.js`, `web/src/search.rs`, `engine/src/search.rs`.
- **Status:** provisional (2027-01-01, plan of the maintainer).
- **Source:** the post-congress follow-ups, task 9.

### D0120 Filter badges come from filters services only

- **Decision:** The `shinigami-proxy`, which badged results from the Shinigami Eyes files without any filters service,
  is removed. The `transphobic` and `trans-friendly` filters of the maintainer's Pi node get no Shinigami Eyes entries
  until they are reconstructed once from a large enough index. `shinigami-labels`, which `make live-demo` runs, and the
  testbed's use stay (D0063).
- **Why:** the proxy was for 40C3 only.
- **Binds:** `crates/testbed`, `docs/operator.md`.
- **Status:** decided (the maintainer, 2027-01-01).
- **Source:** the post-congress follow-ups, wave 3b.

### D0121 Variants of a page are one search result

- **Decision:** Results whose ids differ only in a trailing slash or in the `set-locale` parameter are merged into one,
  the best ranked local one first. A disfavor on any variant weighs the result, and a blocked or more labelled variant
  is the one shown. Page ids keep both (D0001).
- **Why:** the congress queries showed the same page several times; new ids would re-key every published filter.
- **Binds:** `crates/engine/src/peers/merge.rs::same_page_key`.
- **Status:** provisional (2027-01-01).
- **Source:** the post-congress follow-ups, task 14.

### D0122 Contained seeds lead to no other host

- **Decision:** `contained_seeds` are public seeds whose hosts are crawled as any other, but no link or redirect from
  them leads to another host. A seed that redirects takes the containment to the new host, kept across restarts. The
  scope is the host, not the registrable domain.
- **Why:** documentation sites are to be indexed in full without growing the crawl from them; a domain would take in
  forums and other subdomains.
- **Binds:** `crates/crawler/src/crawl/run.rs`, `crates/crawler/src/crawl/frontier.rs`.
- **Status:** provisional (2027-01-02).
- **Source:** the maintainer's request after 40C3.

## Superseded

One line each: old id, what it said, what replaced it.

- ADR 0003 (original), plan 2.4 "block-from-index second check", plan open decision 3 and 10, P9 (exact check): a
  sorted list of 8-byte id hashes confirms block hits → D0003, D0021 (no hash list since 2026-10-30).
- ADR 0004 "exact hash check" for node denylists → D0003.
- ADR 0007 appeal window and per-vote records kept until it passes → D0054 (retention "none").
- ADR 0008 choice 4: a task stops at an open ADR item → D0106 (unattended runs build the recommendation and log it).
- ADR 0008 stop rules and status files → D0107, D0111.
- ADR 0009 choice 3: `MYRIAD_TESTBED_CIDRS` → D0019 (`MYRIAD_LOCAL_CIDRS`).
- ADR 0011 choice 2: TLS pinned to the node key before hosting for friends → D0015.
- ADR 0011 choice 6: summed RRF, top 20 → D0041.
- ADR 0011 choice 10: single-node targets `node-info`, `recrawl-node`, `down-node`, `reset-node` → D0094.
- ADR 0012 D3: federation judged by the top 100 → D0041.
- ADR 0012 D4: re-fetch passes on any word → D0064.
- ADR 0013 choice 8: one tagger key per node, `tagger.key`; certificates by invite at `/federation/certificates` →
  D0076, D0068.
- ADR 0013 choice 17: a separate submit step on the pending tags page → D0079, D0080.
- ADR 0017 and P1, P2: an eight-minute talk with a live demo → D0097 (kiosk, no talk).
- ADR 0020 limits depth 2, 200 hosts, 50 pages per host → D0020 (domain in depth, site hops).
- ADR 0005: Wikipedia data in `/data/` and sampled `nopic` dumps → D0104.
- Plan 2.3: PageRank by power iteration → D0042 (no PageRank).
- Plan 2.4 and 2.5: minisign manifests → D0050; deltas → after M1 (D0005).
- P21 point 4: strong node at 120 KiB/s → provisional 1 MiB/s (D0097).
- P21 point 7: the seed scan as a congress option → D0030 (never at demos).
- P22 point 3: the pending tags page stays as the batch view → D0080.
- P27 point 6: "the crawler stays stateless" → D0036.
- N4/27 point 6: deny file with `#` comments only → D0019.
- N3/27 points 3, 5, 6, 7: logout ends every session, no login limit, no minimum secret, dashboard on web-1 only →
  D0086.
- A2/27: `MYRIAD_ACCEPT_UNVERIFIED_TLS` takes only `1` → D0031.
- O8/28: peers public on `/display`; hosted `/display` behind Caddy's login → D0069, D0088.
- O12/28, O23/28: 10,000 visitor queues and 50,000 overrides → D0081.
- O18/28: a block filter whose holder is down has no release → D0061.
- O23/28: an unsigned 410 for revoked members → D0074.
- O30/28: a QR code per filter on `/filters` → D0087.
- R1/29: the congress web on one bind on every address → D0098, D0099.
- R5.3/29 and decision 18: QR codes need one press → D0087.
- R5.5/29: a former holder's release kept until the new holder answers, also when compromised → D0061.
- E24: the badge's source hidden below 768 px → D0063.
- E30: a peer's 429 backs it off 30 s doubling to 1 h → D0071.
- N13/30, N35/30 (raised visitor limits and 512 connections per address in the congress roles) → D0099.
- N29/30 recommendation (30 s polls, 120 s releases at the stand) → D0097 (5 s and 30 s stay).

## Mapping from old ids

Step 4 of the consolidation plan rewrites references with these lines. Where an old id splits, the first D id is the
default and the parts are named. Timetable rows (`row N`) stay as they are.

**ADRs.** ADR 0001 → D0001. ADR 0002 → D0002 (rules 2 to 5 too; the scan exception of rule 4 → D0030). ADR 0003 →
D0003 (open item 2 → D0052, open item 4 → D0053). ADR 0004 → D0004 (open item 1 → D0072, item 3 → D0074, open item
5 → D0041, open item 16 → D0015, open item 18 → D0064 and D0006). ADR 0005 → D0005. ADR 0006 → D0006. ADR 0007 →
D0007 (retention → D0054). ADR 0008 → D0008 (choices 1 to 3 → D0008, choice 4 superseded → D0106, choice 5 and
gate 6 → D0104). ADR 0009 → D0009 (choices 1, 2, 6 → D0009, choice 3 → D0019, choices 4, 5, 8 and gate 5 → D0104,
choice 7 → D0008, choice 9 → D0105). ADR 0010 → D0010 (all choices and gates). ADR 0011 → D0011 (choices 1 to 5 and
7 → D0011, choice 2 → D0015, choice 6 → D0041 and D0011, choice 8 → D0064, choice 9 → D0026, choice 10 → D0094,
gates 5 and 6 → D0105). ADR 0012 → D0012 (D1 to D8 → D0012, Q1 and Q2 → D0041, Q3 → D0038, Q4 and Q11 → D0064, Q5
→ D0027, Q6 → D0010, Q7 → D0070, Q8 → D0012, Q9 → D0095, Q12 → D0016, Q13 → D0094, Q14 → D0026). ADR 0013 → D0013
(choices 1 and 2 → D0063, 3 → D0104, 4 → D0050 and D0023, 5 → D0052 and D0039, 6 → D0052, 7 → D0056, 8 → D0054
and D0007, 9 → D0013, 10 and 11 → D0104 and D0054, 12 → D0053, 13 → D0038, 14 → D0041, 15 → D0064, 16 → D0043,
17 superseded → D0080, gate 8 → D0105). ADR 0014 → D0014. ADR 0015 → D0015 (point 4 → D0065). ADR 0016 → D0016.
ADR 0017 → D0017. ADR 0018 → D0018 (CSP → D0084). ADR 0019 → D0019. ADR 0020 → D0020. ADR 0021 → D0021. ADR 0022 →
D0022.

**P entries.** P1 → D0017. P2 → D0017, D0086. P3 → D0018, D0084. P4 → D0018. P5 → D0019. P6 → D0020. P7 → D0015.
P8 → D0016. P9 → D0021. P10 → D0022. P11 → D0086. P12 → D0046. P13 → D0111. P14 → D0076. P15 → D0072. P16 →
D0073. P17 → D0056 (points 1, 2), D0059 (point 3), D0061 (point 4). P18 → D0059 (point 4 → D0040). P19 → D0055.
P20 → D0085 (point 1 → D0018, point 4 → D0057). P21 → D0097 (point 1 → D0103, point 3 → D0028, point 5 → D0088,
point 6 → D0017, point 7 → D0030, point 8 → D0031). P22 → D0079 (point 7 → D0057, point 8 → D0050). P23 → D0086
(point 4 → D0018). P24 → D0058. P25 → D0087 (point 2 → D0069, point 3 → D0085). P26 → D0090 (point 5 → D0091). P27
→ by point: 1, 7, 8 → D0079; 2, 13 → D0070; 3 → D0065; 4, 12 → D0019; 5, 11 → D0086; 6 → D0043 (its stateless
crawler → D0036); 9, 15 → D0074; 10 → D0076; 14 → D0077. P28 → D0078, D0059. P29 → D0042. P30 → by point: change 1
→ D0020; 2 → D0042; 3 → D0102; 4 → D0087, D0059; 5 → D0069; 6 → D0040, D0083; 7 → D0074; 8 → D0061; accepted 1.5 →
D0057, 2.3 → D0098, 2.4 → D0065, 2.6 → D0048, 2.13 → D0043, 2.14 → D0090, 2.15 → D0011, 2.16 → D0030, 2.17 →
D0078, 2.18 → D0059, 2.20 → D0088; decided later 1 → D0098, 2 → D0030, 3 → D0102, 4 → D0032. The P file's "Open:
from pinned peers to a pyramid" → D0073; "Open: evidence for a cull" → D0055.

**Protocol simplifications.** P-1 to P-8, P-13, P-14 → D0067 (P-13's maintainer routes also D0054). P-9 → D0066.
P-10 → D0068. P-11 → D0055. P-12: dropped here, open (row 57, after the congress).

**Decided policy questions.** PQ1, PQ2 → D0055. PQ8 (succession part) → D0061. PQ12 → D0079. PQ13 → D0074. PQ14 →
D0069. PQ22 → D0032. PQ23 → D0024. PQ24 → D0059. PQ33 → D0081. PQ34 → D0062. PQ35 → D0060. The others stay open.

**Open decisions of 2026-10-29.** 1 → D0100. 2, 4 → D0098. 3 → D0101. 5, 15, 16, 17 → D0032. 6 → D0042. 7, 8 →
D0024. 9 → D0063. 10, 11 → D0074. 12, 14 → D0061. 13 → D0083. 18 → superseded (D0087). 19 → D0069. 20 → D0088. 21
→ D0089. 22 → D0105. 23 → D0048. 24: dropped, unanswered (a page for people without a node; QR codes for filters
are gone, D0087). 25 → D0091.

**Plan.** The first full-auto plan's section 2 → D0005 (2.2 → D0002, D0026, D0037; 2.3 → D0039, D0042, D0043, D0053; 2.4 →
D0001, D0003, D0013, D0050, D0052; 2.5 → D0004, D0011; 2.6 → D0018, D0079); section 5 guards → D0095; section 6
decisions → D0005 (3, 10 superseded → D0003; 11 → D0021; 12 → D0091).

**Overnight 2026-10-26 log.** D2.4 → D0021. D3.3 → D0022. D3.4 → D0055 and D0016. D3.5, D3.6, D3.8, D4.4, D4.6,
D4.8 → D0016. D4.3, D4.5 → D0015.

**Work order.** Rules.1, 2, 4 → D0106. Rules.3, 5, 6 → D0107 (6 also D0095). Rules.7 → D0110. Rules.8 → D0105. 1.1
→ D0046. 1.2 → D0027. 1.3 → D0020. 2.1 → D0017. 2.2, 2.13 → D0086. 2.3 → D0084. 2.3a → D0076. 2.3b → D0072, D0073,
D0056, D0059. 2.4 → D0018. 2.5 → D0019. 2.6 → D0088. 2.7 → D0025. 2.8 → D0103. 2.9 → D0028. 2.10 → D0030. 2.11 →
D0031. 2.12 → D0079. 2.14 → D0058. 2.15 → D0069. 2.16 → D0090. 2.17 → D0077. 2.18 → D0059, D0078. 3.1 → D0055. 3.2:
dropped, a documented gap (PQ9). 3.3 → D0111. Stage 4 → D0070, D0022. Checklist → D0105.

**Evening 2026-10-26, run 2.3, run 1.** R1/26 → D0046. R2/26 → D0018. R3/26 → D0020. T1 → D0084. T2 → D0079. T3
→ D0085. Run1-1.1 → D0046. Run1-1.2 → D0027. Run1-2.1 → D0017 (its penalty reset superseded → D0043).

**Overnight 2026-10-27.** N0 → D0084. N1: dropped, doc sync. N2 → D0027, D0043. N3 → D0086. N4 → D0019. N5, N5b →
D0076, D0077. N6: dropped, built later as D0073. N9 → D0111. N10 → D0022, D0070. N11 → D0017. N12 → D0076, D0086,
D0002. Afternoon: A1: dropped, test wording. A2 → D0031, D0105. A3 → D0069.

**Overnight 2026-10-28.** O1 → D0065, D0086, D0079. O2 → D0019, D0043. O3 → D0031. O4 → D0025. O5 → D0028, D0037.
O6 → D0030. O7 → D0086. O8 → D0088. O9 → D0069. O10 → D0103. O11 → D0090. O12 → D0079. O13 → D0077. O14 → D0072,
D0073, D0074. O15 → D0057. O16 → D0040. O17 → D0056. O18 → D0061. O19 → D0058. O20 → D0055. O21 → D0059, D0078. O22
→ D0097, D0098. O23 → D0074, D0081. O24: dropped, docs. O25 → D0095. O26 → D0055. O27 → D0078, D0087. O28: dropped,
fixes (their caps sit in D0016, D0030, D0061). O29 → D0096. O30 → D0088, D0087. O31 → D0048. O32 → D0017. O33 →
D0042. O34: dropped. "ADR changes to ask for": dropped, replaced by this file.

**2026-10-29.** Midday: R1/29 superseded (D0099). R2/29 → D0020, D0063, D0057. R3/29 → D0042, D0037. R4/29 →
D0100. R5/29 → D0085, D0088, D0087, D0078, D0061, D0069. Readability: B1 → D0094. B2, B3 → D0109. B4: dropped.
Spike: S1 → D0098, D0024, D0032, D0042, D0074, D0105. S2 → D0110. S3 → D0032. Browser checks → D0032. Evening: E1,
E4 → D0085. E2 → D0029. E3 → D0042. E6, E7, E21, E43 → D0105. E8, E12 → D0032. E9, E17 → D0033. E13 → D0077. E15
→ D0066, D0067, D0068. E16 → D0037, D0042. E18, E19 → D0069. E22 → D0105, D0055. E23, E30, E31 → D0067 (E31 also
D0059). E24 → D0063, D0088. E25 → D0042. E26, E29 → D0098, D0101. E28 → D0049. E32 → PQ42. E33 → D0067, D0055. E35
→ D0075. E36 → D0079. E39, E40 → D0015, D0088. E41 → D0049, D0033, D0029. Dropped as fixes, audits, reviews or doc
checks: E5, E10, E11, E14, E20, E27, E34, E37, E38, E42. Review 2026-10-29c: items 1 to 4 and 25 → D0033; 5 →
D0029; 7 → D0032; 8 → D0077; 10 → D0063; 14, 24 → D0049; 16 → D0067; 19 → D0055; 21 → D0075; 22 → D0079; 23 →
D0088.

**Night 2026-10-30.** N2 → D0061. N3 → D0100. N4 → D0055. N5 → D0049. N7 → D0032. N8 → D0048. N9 → D0075. N10 →
D0092. N12, N17, N34 → D0096. N13 superseded (D0099). N14 → D0101. N15, N23 → D0088. N16 → D0103. N18, N30 →
D0113. N20 → PQ41. N25 → D0105, D0055. N26 → D0081, D0065, D0071, D0101. N27, N33 → D0099. N28 → D0101. N29 →
D0097. N35 → D0065. N36 → D0098, D0093. Dropped (gates, reviews, measurements, drafts, or waiting in
the review of 2026-10-30 unanswered): N1, N6, N11, N19, N21, N22, N24, N31, N32. Review 2026-10-30: item 1 →
PQ25; 2 → D0081; 3 → D0099; items 4 to 13 dropped (publication, stand texts and hardware questions, unanswered,
they stay in that review); R1 to R23 sit as provisional parts of their entries.

**Lane logs of 2026-10-30 and 2026-10-31.** `log-lane-a.md` (row 68) → D0065. `log-lane-a-row71.md` → D0044.
`log-lane-a-flaky.md`: dropped, a test timeout. `log-lane-b-row62.md` → D0081. `log-lane-b.md` (row 66) → D0060.
`log-lane-b-row67.md` → D0034. `log-lane-b-row70.md` → D0051. `log-lane-opus-row64.md` → D0045, D0037.
`log-lane-opus-row65.md` → D0062. `log-lane-opus-row69.md` → D0003, D0021. `log-lane-opus-row72.md` → D0060.
`log-lane-sonnet.md` → D0044, PQ40. `log-lane-sonnet-2.md` → D0062. Evening `log-main.md` → D0094.
`run-2026-10-31/log-main.md` → D0112.
