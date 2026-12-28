# Architecture

How Collective of Myriads fits together. Read the "Overview" part (services, diagram, a search, a vote, ways to run it)
first; the "Reference" part after it is for when a part concerns you, and "Reference notation" below only when a `D`,
`PQ` or row reference puzzles you. `REQUIREMENTS.md` is the requirement; decisions and their reasons are in
`docs/decisions.md`; `ONBOARDING.md` explains setup and day-to-day use; `docs/protocol.md` is the wire protocol between nodes.

Contents: overview (services, diagram, a search, a vote) · the services one by one · data flows · follow one request
(function by function) · where each filter use acts · trust and privacy · decisions.

## Reference notation

References to decisions and questions appear where they justify something. They mean:

- **D NNNN**: an entry of `docs/decisions.md`. "ADR 00NN" in the text below is the same decision, now entry D00NN.
- **P N** and **P-N** are historical notation; the mapping table at the end of `docs/decisions.md` gives the entry of
  each. **P N** (no hyphen): a decision the maintainer took, formerly in a decision log that is no longer in the repository. Used here: P11 (the maintainer
  dashboard is a separate path behind a login), P14 (tagger keys live in the browser), P15 (tagger and node certificates
  share a format, never a key), P16 (a one-level trust pyramid), P17 (labels hosted by any node; block filters move by
  signed handover), P18 (users subscribe to filters; favor and disfavor chosen per search), P19 (evidence for verdicts and
  culls), P22 (tagging: one click, a hold, batch mode), P24 (labels created and retired on the dashboard), P27 (answers
  to the overnight run's open points), P28 (a web session for users). **Work order N.NN** is an item built from one of
  them, in the same file.
- **P-N** (with hyphen, only P-10 here): a simplification proposal in `docs/protocol.md` section 5. P-10 drops the
  tagger role from `POST /federation/certificates`, so that route issues node certificates only.
- **PQ N**: an open policy question, `docs/policy-questions.md`. Used here: PQ8 (one filters server: forking, mirroring),
  PQ9 (release distribution cost), PQ11 (what an issuer keeps about its users), PQ12 (whose vote a tag is on a shared
  node), PQ13 (who may read the revocation list), PQ14 (who may see a node's peer list), PQ15 (what `/federation/info`
  tells a requester), PQ16 (local overrides on a shared node), PQ20 (pending votes of a revoked tagger key), PQ24
  (users' subscriptions to a host no longer trusted).
- **Row N**: an item of the backlog to the CCC demo, not part of this repository. Row 39 is block filters with several holders
  (D0061); row 44 is shared crawl responsibility (`docs/design-crawl-shares.md`).
- **Root, member, tagger, issuer, holder**: the community root is the one engine that signs node certificates and the
  revocation list; a member is a node with such a certificate; a tagger is a browser key that signs votes; the issuer
  is the node that certified a tagger (the user's own node); a holder is a filters service that hosts a block filter.

# Overview

## Services and ports

Every service is one Rust binary in one container (`docker/Dockerfile`, build arg `SERVICE`). Services talk HTTP and
JSON; the wire types live in `crates/common`. A **node** is index, crawler, engine and web.

| Service | Crate | Port | Role |
|---|---|---|---|
| web | `web` | 8080 | Search page and account pages in HTML and CSS; the browser talks only to it |
| index | `index` | 29171 | Tantivy full-text index, a public one and a private one |
| crawler | `crawler` | 29172 | Fetches pages and posts them to the index |
| engine | `engine` | 29173 user API, 29174 federation | Searches the index and the peers, merges, applies labels, holds tags, certificates and community state |
| filters | `filters` | 29175 public, 29176 maintainer | Collects tags, forms verdicts, signs filter releases; runs once, on node 1 (`filters-1`) |
| mock-sites | `testbed` | 29900 to 29902 | The generated test web, Wikipedia samples and `intranet.test`. Testbed only |
| gateway-node | `gateway-node` | 29180 (curated), 29181 (open) | Optional: answers peers' searches from outside sources through plugins |

```
 browser ──► web :8080 ──► engine :29173 ──► index :29171  (public | private)
                             │                  ▲
                             │                  │ pages, deletions, slop counts (back: due pages, stored counts)
                             ├── /verify ──► crawler :29172 ──► web servers
                             │   ◄── /filters ── index, crawler (poll their engine)
                             │
                           engine :29174 ◄──► other nodes' engines (signed queries, info, certificates,
                             │                                     revocation list from the root)
                             │
                             └── releases in, tags out ◄──► filters :29175 (node 1)

 engine :29173 ── signed query, as to any peer ──► gateway-node :29180 ──► plugins ──► outside sources   (optional)
```

## A search and a vote in brief

**A search.** The browser asks the web, the web asks its engine. The engine queries its own public index and, in
parallel, the peers' federation port 29174 with a signed request; it merges the answers by reciprocal rank fusion,
badges results with the labels of the filters it follows, and spot-checks peer results by having its own crawler re-fetch
the page. Details: "Query" under data flows; function by function: "A search, with peer results".

**A vote.** A user clicks a label on a result. The browser signs the tag with the user's tagger key; the web hands it
to the engine, which applies a local override at once and, after a hold and with the user's consent, sends it signed
to the filters service. The filters service counts votes into verdicts, signs a release every interval, and every
subscribed engine polls the release; that node's index, crawler and merge step then act on it. Details: "Filters"
under data flows; function by function: "A vote, from the browser to a label on another node".

## Ways to run it

- Compose runs three nodes (host ports 8080 and 29171–29174, 8081 and 29181–29184, 8082 and 29191–29194) plus `filters-1` and the test web; `make up-node`
  runs one.
- `make install` installs one node as systemd services without containers (`systemd/`: a unit per service,
  `myriad.target`, `sysusers.conf`, the engine's wrapper; `make release` builds the binaries; `make install-check`
  stages and checks the files).
- `make live-demo` runs node 1 on the real web instead (`compose/live.yml`, project `myriad-live`): no test web, no
  testbed address exception, no peers, no subscriptions, and a user agent `MyriadNode/0.1 (+<contact>)` from
  `MYRIAD_CRAWLER_CONTACT`.

Configuration is `MYRIAD_*` environment variables over an optional TOML file per service (`MYRIAD_CONFIG`, else
`/etc/myriad/<service>.toml`; defaults in `config/<service>.toml`; `common::config`): default < file < variable,
unknown keys fail startup, `<service> config` prints the effective settings (`docs/operator.md`, "Configuration
files").

# Reference

## The services one by one

### web (8080)

Pages and forms:
- The search page in HTML and CSS. A closed "Ranking" toggle in the search form chooses favor or disfavor per filter for
  one search.
- Tagging forms, the consent page, and `/account` (log in, register, keys and backups; `/certificates`
  redirects there); `/account/*` relays logins to the engine's `/users/*`.
- `/peers`: every configured peer with its trust, state and what it last said of itself, to logged-in users or, with
  `MYRIAD_PEERS_SHOWN_TO=everyone`, to anyone.
- `/display`: the public, login-free monitor page, fed by `/display/data` from a 2 s cache.
- `/filters`: the subscribed filters with the host's titles, descriptions, criteria, key fingerprint and locator
  (`<filter URL>#key=<key>`); `/subscribe` shows a filter as an overlay with Accept and Decline and subscribes the logged-in
  user.
- `/maintainer`: the maintainer dashboard behind a login on every node (D0086), from the crawler's `/status`,
  the engine's `/filters` and `/stats`. A "Volunteered sites" panel lists the crawler's `GET /seeds` with a Remove button
  per site (`DELETE /seeds`). On node 1 its Labels panel creates, retires and reopens labels on the filters service's
  maintainer port (`MYRIAD_FILTERS_MAINTAINER_URL`).
- Every page's footer links `/submit` ("Index your webpage": a signed, address-bound proof-of-work challenge solved in
  `submit.js`, limits per address and per node, then a `POST` of the URL to the crawler's `/seeds`) and `/about`, plus
  the operator's `MYRIAD_PROJECT_URL` and `MYRIAD_OPERATOR_CONTACT` when set.

Scripts (in `/static/js/`): `tagging.js` on the results page (label buttons, toasts with a hold, batch mode, consent
dialog), `tagger.js` (the browser's tagger key: login, certificate, signing, backup) on the account and
consent pages, `display.js` on the display page, `filters.js` on `/filters` ("Subscribe from your node"), `dashboard.js` on
the dashboard; `/static/js/vectors.html` checks the signing by hand.

Sessions and limits:
- A login on `/account` opens a web session (`myriad-session` cookie, `MYRIAD_SESSION_DAYS` sliding, `sessions.json` in
  the web's data directory); the web names that user, not the visitor, to the engine on searches and tag routes, and the
  header's name comes from the session.
- Answers only `localhost`-like and single-label `Host` names plus `MYRIAD_WEB_HOSTS`; limits tag actions to 30 a
  minute per client address.

Assets: styled with Bulma 1.0.4 (MIT), vendored pre-compiled in `crates/web/static/vendor/bulma/` and embedded in the
binary; no page loads an asset from outside the service, and every response carries a Content-Security-Policy that
allows only the service's own files.

### index (29171)

- Tantivy. A public index (`/search`, `/documents`, `/pages`, `POST /pages/known`: which of up to 1,000 canonical page
  ids are committed pages) and a private one (`/private/…`).
- With `MYRIAD_DID_YOU_MEAN`, a search with few matches may carry a corrected query (`store/suggest.rs`: an automaton
  over the term dictionary, at most 4 words, 5,000 near terms per word and 50 ms per query).
- Ranking: BM25 plus favor, disfavor (by the filters' uses, or by the search's own choice of `favor` and `disfavor`
  filters, label filters included) and the adjacency penalty, whose slop counts it keeps in `slop-counts.json`
  (`PUT`/`GET /slop-counts`).
- Filter membership as terms (row 64, `store/filters.rs`): the filters the engine marks `in_index` in `/filters` (the
  node's own and those of a high-trust peer its users vote into) put one `filters` term into each page their page entries
  hold, decided by the entries the node's filters service sends after each release (`PUT /own-filters`, kept in
  `own-filters.json`) or else by the Bloom filter; domain entries stay a query condition on `domain`. A release that changes
  a filter's pages rebuilds exactly those pages from their stored fields (`body_text` and `anchor_text` keep what
  `snippet_text` lacks), chunked; segments with over 30 % deleted pages are merged. A search whose favoring filters are
  all stored runs in two passes, the pages that can be favored first; `/stats` lists the stored filters.
- Commits in batches, so a page is searchable within the commit interval.

### crawler (29172)

Fetching:
- Fetches HTML pages and PDFs within robots.txt, per-host interval and one bandwidth limit; extracts text and
  language; posts to the index. PDFs can be switched off (`crawl_pdf`); `/verify` and the re-fetch checks do not read
  them. Its requests to the index time out after 120 s.
- `MYRIAD_MAX_SITE_HOPS` bounds the domain hops from the seeds' domains.
- With `MYRIAD_REVISIT_INTERVAL_S`, revisits the index's oldest pages with conditional requests and never finishes.
- With `MYRIAD_SCAN_CIDRS` (off by default), probes the allowed IPv4 ranges' web ports for hosts no page links to and
  crawls them as seeds.
- With `MYRIAD_SHARED_SEEDS` (needs the engine) it offers those seeds to its engine every 30 s, crawls only the share
  the engine answers and keeps out of the sites other nodes own (`crawl/share.rs`).

Volunteered sites:
- `POST /seeds` takes a site volunteered through the web's `/submit` into the public crawl (checked, capped by
  `MYRIAD_MAX_VOLUNTEERED_SEEDS`, kept in `volunteered-seeds.txt` under `MYRIAD_DATA_DIR`); `GET /seeds` lists them and
  `DELETE /seeds` removes one (204 or 404, and the running crawl drops the host's waiting links).
- No login, so the port is published on `127.0.0.1` only, and the router answers only local `Host` names and refuses
  cross-site requests like the engine's user API.

Endpoints: `/status` (per scope: progress, pace, bytes, fetch errors by reason, the public crawl's last 20 pages,
revisit state), `/health`, `/verify` (re-fetch for the engine; with `exists: true` an existence check for the filters
service's cull sample, blocked pages included, nothing ingested).

### engine (29173 user API, 29174 federation)

Search and peers:
- Queries its index and its peers, merges, applies labels and screening, fetches filter releases, keeps local tags (one
  queue per caller, held tags sent by the engine itself) and overrides, issues tagger certificates.
- Polls its peers' `/federation/info` every 60 s.
- Writes `local.json` through one coalescing writer (a change is written after 1 s, with everything changed by then).

Filters:
- Fetches each subscribed host's signed filter index, follows the host's label filters, and names a second host's filter of a
  taken name `<name>@<key8>`.
- Keeps each user's own subscriptions (`user-filters.json`) and applies them to that user's searches only.
- For a block filter with several holders it follows the first holder that answers with a manifest signed by its key,
  moves to the next after `MYRIAD_HOLDER_SILENCE_SECS` of silence and back when an earlier one answers again
  (`filters/failover.rs`); the root's dashboard can sign a new holder order ("Adopt", `web/src/maintainer/adopt.rs`).

Community:
- As the community root it issues and renews node certificates, and signs the revocation list with the block-filter
  delegations; as a member it holds a node certificate and the root's list (`MYRIAD_ROOT`).
- `GET /community/status` (user API) counts the revocation answers it could not verify.

Crawl shares: the crawler posts its offered seeds to `POST /crawl/share` (user API) and gets its share back; engines
pull each other's offers on `POST /federation/crawl-offer` (answered to high-trust peers only;
`docs/design-crawl-shares.md`).

### filters (29175 public, 29176 maintainer)

- Collects tags, forms verdicts and culls, signs filter releases and a daily signed filter index (`GET /filters`: names,
  uses, titles, descriptions, criteria, tones).
- Its store (`filters.json`) is the record of hosted filters; labels are created and retired on the maintainer port.
- Counts at most `MYRIAD_VOTES_PER_ISSUER` votes per issuer, checks page verdicts against its node's index and domain
  culls by a sample fetch (`MYRIAD_EVIDENCE_*`).
- Counts votes of taggers whose node the root certified, follows the root's revocation list and delegations through its
  node's engine (`MYRIAD_REVOCATIONS_URL`), and exports and imports a block filter's signed record for a handover.
- A block filter may have several holders in the root's order: each takes the tags, but only the first not silent for
  `MYRIAD_HOLDER_SILENCE_SECS` releases (`holders.rs`; a holder after the first asks earlier holders for the manifest
  and accepts only answers signed by their keys).
- Writes a filter's state files only when that filter changed (`state.rs`). A `POST /tags` refused with 409 says why in
  `common::Conflict` (`delegated` or `stale`).
- Serves the public port with at most 32 connections per client address (`serve_public`).
- Runs once, on node 1 (`filters-1`).

### mock-sites (29900 to 29902)

The generated test web, Wikipedia samples and `intranet.test`. Testbed only.

### gateway-node (29180, 29181)

A thin peer that bridges outside search sources into the federation. It is not part of a node's install.
- Serves `/federation/search`, `/federation/info` and `/health`; a node uses it by adding it to its peers.
- A search runs every enabled plugin of its register (`config/gateway-curated.toml` or `gateway-open.toml`) as a
  subprocess that reads the query as JSON and prints results as JSON (`examples/gateway-plugins/`).
- Each plugin has a timeout and a rate limit, and the whole plugin phase has a hard limit; late plugins are left out.
- The query text leaves the federation: every outside source a plugin asks sees it.

## Data flows

### Crawling

**Crawl.** The crawler starts from `MYRIAD_SEEDS` (public scope) and `MYRIAD_PRIVATE_SEEDS` (private scope). The public
scope refuses private addresses at every DNS lookup (D0002); the scopes never follow links into each other.
- The operator's address ranges go into the same check (D0019, `docs/operator.md`, "Address ranges"): local ranges
  counted as public, allow ranges the public crawl stays inside (plus the names in `MYRIAD_ALLOW_HOSTS`, judged by the
  name each connection resolves), deny ranges neither crawl connects to.
- The bandwidth limit is spent one KiB at a time, so a long page queues alike with the short pages of the other workers.
- Pages go to the matching index. Ids are canonical page and domain ids (D0001).
- A link to another registrable domain is one domain hop, a redirect to one too; a link is queued and a redirect
  followed only within `MYRIAD_MAX_SITE_HOPS` (unset: no limit), and a domain keeps the fewest hops of any path to it
  (`crawl/frontier.rs`, `crawl/run.rs`).
- The index answers `/documents` once the page is in its writer and commits every `MYRIAD_INDEX_COMMIT_INTERVAL_MS`
  (2,000) or `MYRIAD_INDEX_COMMIT_PAGES` (100), whichever comes first, and on graceful shutdown; a page is searchable
  within the commit interval. Deletions and block purges commit at once. Pages not yet committed are lost if the index
  dies or its writer fails.

**Revisits.** The index is the record of what was fetched when: every ingest carries the response's `ETag` and
`Last-Modified`, and `GET /pages?crawled_before=<unix>&limit=<n>` (public index only) answers committed pages crawled
before the time, oldest first and by id among equal times, at most 1,000, each with id, URL, `crawled_at` and the
validators; `after_crawled_at` and `after_id` continue a list.
- With `MYRIAD_REVISIT_INTERVAL_S`, a crawler without links left takes the due pages and fetches them with
  `If-None-Match`/`If-Modified-Since`: 304 leaves the page, 200 re-ingests it, 404 and 410 delete it.
- The crawler stays stateless; a page answered 304 is skipped in memory for one interval, since the index's
  `crawled_at` stays old.

**Slop counts.** The crawler counts blocked and ingested public pages per host and sends the counts of the hosts it
touched (`PUT /slop-counts`); the index keeps them in `slop-counts.json` and derives the slop share blocked / (blocked
+ ingested). A restarted crawler reads them back (`GET /slop-counts`) and sends the larger of the stored and its own
count per field, so a recrawl counts no page twice.

**Crawl shares** (row 44, `docs/design-crawl-shares.md`). A crawler with `MYRIAD_SHARED_SEEDS` posts its offer (the
seeds, `MYRIAD_MAX_SITE_HOPS`, its bandwidth) to its engine's `POST /crawl/share` every 30 s; the engine also asks every
high-trust peer for its offer on `POST /federation/crawl-offer` while it holds a live one (offers expire after 90 s;
memory only).
- A site goes to one of the nodes offering it by weighted rendezvous hashing over their bandwidth, so every node
  computes the same split; the engine answers the crawler with its seeds and the sites other nodes own, and the crawler
  queues the seeds and stops following links into the other sites.
- The answer is kept within `common::shares::MAX_SHARE_BYTES`, the most the crawler reads: over it, sites other nodes
  own are left out from the end of the sorted list (the crawler may crawl them too); if the seeds alone are over it, the
  node withholds its offer from its peers' answers and its crawler gets no shared seeds.

### Searching and peers

**Query.** Browser → web → engine `/search`. The engine asks its own public index for 100 hits and, in parallel, sends
the query signed with the node's Ed25519 key to its peers' port 29174: high-trust peers always, low-trust peers only
when the user ticks the box (D0004, D0011).
- Peers answer with title, URL, snippet and rank; the snippet follows the answering node's snippet rules and is cut to
  the asking node's cap (D0006).
- The engine merges by weighted reciprocal rank fusion with a small bonus per extra source, shows the top 20, and lists
  pages only low-trust peers returned in a separate section (D0012, D0013).
- It spot-checks peer results by having its own crawler re-fetch the page (`/verify`); peers that fail repeatedly are
  suspended (D0011).
- A peer that is unreachable, times out or answers 429 is not asked for 30 s, doubling up to 1 h
  (`peers/fan_out.rs::back_off`).
- The engine's `GET /peers` (user API only) shows each peer's weight, suspension and last outcome with its time, and its
  last `info`.
- With `MYRIAD_ENRICH_FROM_PEERS`, a page that passes is also indexed locally.

**Search load.** The web limits `GET /search` per client address (`MYRIAD_SEARCH_PER_MINUTE`, 120, burst a third of it;
`/display` never searches and is not counted) and answers a 429 page that keeps the query and the switches without
searching.
- Each index bounds the searches running at once (`MYRIAD_INDEX_MAX_SEARCHES`, 32) and answers 503 with
  `Retry-After: 1` to one more.
- The engine turns that 503, or a timeout, into `SearchResponse.local_index` when a peer answered, and the results page
  shows a notice above them that these come from the peers only; with no peer answering the search is a 502.
- Federation searches are limited per key, per address and for unknown keys together; the engine also paces its own
  searches to each peer (`MYRIAD_PEER_SEARCH_RATE`, default `1,8`).

**Peer info.** `POST /federation/info` answers a signed stamp (`sent_at`, `nonce`, `to`, admitted like a search) with
the node's `NodeInfo`, signed like a search answer and echoing the nonce: its key, public page count (from the index
`/stats`), the filters it subscribes to, the filters service it hosts (`filters_url`, the node's `MYRIAD_PUBLIC_FILTERS_URL`
when set), protocol major and version and uptime and, for a community member, its node certificate; nothing of the
private index.
- Each engine asks every peer not suspended every 60 s within `MYRIAD_FEDERATION_TIMEOUT_MS` and keeps the last
  verified answer and its time in memory, for the web's `/peers` page.
- An info answer never saves a peer's key; trust on first use stays with the first search answer.

### Filters and evidence

**Filters.** A web user tags a result → the engine applies a local override at once and queues the tag in the caller's
own queue → after the caller's consent, the engine sends it to the filter's maintainer (`filters`, `POST /tags`), signed in
the user's browser with the user's tagger key and checked by the engine on receipt, or anonymously → `filters` counts
votes into page verdicts and domain culls and signs a release every 30 s in compose (a signed manifest and a bloom
filter, nothing else) → every subscribed engine polls, verifies the signature, version, expiry and the filter's hash,
and keeps the release (`MYRIAD_SUBSCRIPTIONS`) → the node's index and crawler poll their own engine's `/filters`
(D0003, D0007, D0013). Every use takes the filter's test. A block release is a cascade of bloom filters (as CRLite;
`common/src/bloom.rs`): the filters service puts the ids it knows are not listed that level 1 falsely holds into a level
2, the listed ids that level falsely holds into level 3, and so on, so those ids always test right; any other page
tests positive at about one in 1,000 in a full filter and is kept out of the index (D0003 and D0021, amended
2026-10-30; the cascade is row 70).

**Filters across hosts** (D0056, D0059, D0058). With each subscription poll the engine also fetches every subscribed host's
signed filter index (`GET /filters`, verified with the subscription's key; titles, descriptions and criteria bounded) and
follows the host's label filters: a label the host adds is subscribed, one it retires is dropped when its release expires
(`followed-filters.json`; `MYRIAD_EXCLUDED_LABELS`, `MYRIAD_MAX_FILTERS`).
- Names identify filters on a node, so a second host's filter of a taken name is held as `<name>@<first 8 characters of its
  key>` everywhere on the node (filters, badges, overrides, ranking fields, queue); its tags leave under the host's
  name, which is also the name the browser signs.
- A block filter the community root delegates to another holder is fetched from that holder and verified with its key,
  and its tags go there (D0061: block filters move by signed handover).
- A search may choose its own favor and disfavor filters among the label, favor and disfavor filters (`favor=`,
  `disfavor=`): the index ranks its pages by the choice, the engine weights peer results by it.

**Users' own filters** (D0078, D0059: a web session for users, subscriptions polled by the node). A logged-in
user subscribes to label, favor or disfavor filters of high-trust hosts (`/users/subscriptions*` on the user API; a host
is high trust when its key signs a configured filter, the node's own filters, or the filters service a high-trust peer names
as `filters_key` in its `/federation/info`).
- The engine keeps them in `user-filters.json`, holds each distinct filter once and fetches it every
  `MYRIAD_USER_FILTER_POLL_HOURS`.
- `GET /search?user=` and `GET /filters/subscribed?user=` add that user's filters: badges on that user's results only, and
  favored or disfavored only when a search chooses them in `favor`/`disfavor` (the engine weights local results by them itself, since the index never holds them). Users'
  filters are never in `/filters`.
- While a filter's host stops being trusted (peer suspended, demoted, removed, or another `filters_url`), the subscription
  is kept but paused: not fetched, applied, tagged or chosen, with a reason on the user's `/filters` page; it resumes when
  trust returns (PQ24, `user_filters::paused`).

**Evidence** (D0055: a verdict needs proof the page exists). A page verdict counts at most `MYRIAD_VOTES_PER_ISSUER` votes
per issuer (default 1).
- With `MYRIAD_EVIDENCE_ENGINE_URL` the filters service asks its node's engine (`POST /evidence`), which asks its own
  index and every high-trust peer other than the tally's issuers (`POST /federation/known`, answered from each peer's
  committed public pages, `POST /pages/known`); the page must be held by one of them.
- With `MYRIAD_EVIDENCE_CRAWLER_URL`, a domain cull waits until three of five sampled slop pages exist (`/verify` with
  `exists: true`, which fetches blocked pages too and ingests nothing); otherwise it goes to review as
  `cull_unconfirmed`.
- No deployment sets either yet; whether the hosted node and the live demo should is an open choice for the maintainer. The
  compose test nodes cannot, since the filters tests vote on pages node 1 never crawled.

### Tagging

**Tagging with and without JavaScript.** Every tag and allowlist action is a plain form: it posts to the web, which
calls the engine's `POST /tags` or `POST /allowlist` and redirects back to the results page (post, redirect, get).
- With JavaScript, `/static/js/tagging.js` sends the same form with `fetch`, the CSRF token in the `X-CSRF-Token`
  header; the web then makes the same engine call, runs the search again and answers with that one result, rendered from
  the template the results page uses, and the script swaps it in.
- Anything else (a refusal, an error, a network failure) falls back to the plain submission (D0018).

**Tag queues and holds** (D0079: one click per label, sent after a hold; PQ12: whose vote a tag is on a shared node). Each
caller has its own queue and consents in the engine's `local.json`: a browser without a web session by its visitor id (a
hash of its visitor cookie, never the cookie), a logged-in user by name (from the web session, the same queue on every
browser).
- With JavaScript, a click signs the tag in the browser at once (with a key this node certified) and the web hands it to
  the engine with a 15 s hold; the engine sends it itself when the hold ends, if the caller has consented to the
  maintainer, also when the tab is gone.
- Cancel within the hold is an untag; a counter-vote is the opposite signed tag with no hold.
- Without JavaScript the web asks for the same 15 s hold, so the vote sends itself, anonymously (nothing signs it).
- Without consent the tag waits: with JavaScript the consent dialog opens (the toast keeps "Consent" and "Cancel"),
  without it the vote answers with the full consent page. Batch mode (a toggle) queues without hold until Send.
- A queue holds at most 100 tags (409 beyond) and one submission sends at most 100 (413 for more signed tags).
- Tags in the legacy queue (from before per-caller queues) are due when the engine loads: the next hold round sends
  them anonymously to their filter's maintainer, once, and drops the queue; ones for a filter this node no longer
  subscribes to are dropped unsent.
- There is no page of pending tags; `/tags` redirects to the search. `/tags/queue`, `/tags/consent` and
  `/tags/submit` serve batch mode and the consent dialog.

## Follow one request

Where each step lives, as `file::function` (paths under `crates/`). Line numbers change; search for the function.

**A search, with peer results.**
1. `web/src/search.rs::search` → `query_engine`: asks the engine's `/search`, adding `user=` from the web session and the
   client address; a search started from another site runs local only. Over `MYRIAD_SEARCH_PER_MINUTE` it answers the 429
   page before asking the engine (`state.rs::admitted`).
2. `engine/src/search.rs::search`: joins `query_index` (the index's `/search`, 100 hits; 503 when its search slots are
   taken) and `peers/fan_out.rs::fan_out` → `request` (signed, one per peer; a 429 backs the peer off). A failed index
   with a peer answering sets `local_index`; with none it is a 502.
3. Each peer: `engine/src/federation.rs::search` → `admit` (protocol major, signature, clock, nonce, limits) → its own
   index. A peer on another `Myriad-Protocol` major (or none) is refused 426 and shows as `incompatible` at its asker
   (`peers/http.rs::signed_request`).
4. Index: `index/src/search.rs::search` → `store/search.rs::search_with`; favor, disfavor and the penalty in `ranking.rs`.
5. Back in the engine: `peers/merge.rs::merge` → `fuse` (RRF, favored first; factors from
   `filters/lookup.rs::Lookup::factor`); badges from `filters/lookup.rs::Lookup::labels`; spot
   checks `peers/refetch.rs::sample` → `verify` (the crawler's `/verify`).

**A crawl, into the index and back for revisits.**
1. `crawler/src/main.rs::main` loads the settings, starts `crawl/blocks.rs::follow_engine` (block filters) and
   `sync_index` (deletions, slop counts), then `crawl/run.rs::crawl` with the seeds.
2. Per page: `crawl/page.rs::crawl_page` (redirect hops) → `fetch_page` (preferences, `net.rs` address check,
   robots.txt in `crawl/robots.rs`, host limits) → `crawl/fetch.rs::request` (bandwidth) → `crawl/page.rs::finish_page`
   → `extract.rs::extract` → `crawl/ingest.rs::ingest`.
3. Index: `index/src/ingest.rs::ingest` → `store/mod.rs::ingest`; committed in batches.
4. Revisits: `crawl/revisit.rs::queue_revisits` reads the index's `pages.rs::pages` (`store/listing.rs::pages_before`);
   `crawl/fetch.rs::fetch_if` sends the validators; 404 and 410 go to `crawl/revisit.rs::delete_gone`;
   `schedule_check` waits for the next due page.
5. Slop counts: `crawl/blocks.rs::flush` → the index's `slop.rs::put_slop_counts`.

**A crawl share.**
1. Crawler: `crawl/share.rs::follow_share` → `poll_share` posts `Crawler::offer` to the engine every `ROUND_SECS`.
2. Engine: `shares/endpoints.rs::share` → `shares/mod.rs::current_share` → `shares/split.rs::share_of` (cached while
   the live offers stay the same). `shares/exchange.rs::run` → `exchange` asks the high-trust peers; each answers in
   `shares/endpoints.rs::offer` (403 to anyone else).
3. Crawler: `take_share` queues the new seeds in `found`, which wakes `crawl/run.rs`; `owned_elsewhere` keeps links out
   of the other nodes' sites and the loop drops their queued hosts.

**A volunteered site.**
1. Browser: `web/src/submit.rs::form` issues a challenge (`Submissions::issue`, signed, bound to the client address);
   `web/static/js/submit.js` finds the nonce in a worker.
2. Web: `submit.rs::submit` → `Submissions::answer` (signature, expiry, address, difficulty, hash, replay, then the
   hourly and daily limits; nothing is stored before a correct answer) → `send_to_crawler` (`POST /seeds`, 5 s).
3. Crawler: `crawler/src/seeds.rs::seeds` → `crawl/volunteer.rs::Crawler::volunteer` → `check_volunteered` (scheme,
   address check, domain preferences), then `keep` (appends to `volunteered-seeds.txt`; `load_volunteered` reads it in
   `Crawler::new`) and the URL joins `found`, which wakes the public crawl (`crawl/run.rs`).
4. From there it is an ordinary crawl at depth 0 (see "A crawl"); only the volunteered host is exempt from the allow
   ranges.

**A vote, from the browser to a label on another node.**
1. Browser: `web/static/js/tagging.js` signs with the key from `tagger.js` and posts `/tag` with a 15 s hold.
2. Web: `web/src/tagging.rs::tag` → the engine's `/tags` (as the session's user, else the visitor id).
3. Engine: `engine/src/local/tags.rs::tag` (override, queue) → `local/submit.rs::run_holds` → `send_due` (or
   `local/submit.rs::submit` from the consent page or batch Send) → `send`, which attaches the member's node certificate
   (`community/member.rs::own_certificate`) and posts to the filter's `/tags` (`common/src/subscription.rs`), the body
   signed with the node key (`keys::sign`: `Myriad-Key`, `Myriad-Signature`), the user's own signature inside it.
4. Filters: `filters/src/tags.rs::submit` (no valid node signature is 401; only an engine forwards, D0068) → `accept` →
   `verify_signer` (the forwarder must be the node that issued the tag's certificate) → `trust` (issuer accepted or
   chain to the root, revocations; else 403) → store; every release interval `evidence.rs::gather`, then
   `release.rs::run` with `rules.rs::majority` and `sign_verdicts`, and `publish`.
5. Another node's engine: `engine/src/filters/poll.rs::run` → `poll` → `fetch_releases` (verified by
   `common/src/subscription.rs::fetch`), served on `/filters` (`filters/endpoints.rs::filter_set`); its index
   (`index/src/engine_filters.rs::follow_engine`) and crawler (`crawl/blocks.rs::follow_engine`) take them.
6. That node's searches badge the page at merge (`filters/lookup.rs::Lookup::labels`).

Test coverage of this path: `crates/testbed/tests/vote_path.rs` (the last phase of `make feature-test`, with filters-1
restarted in probation 0) covers steps 2 to 6: two votes go to the engine and one through the web's `/tag`, signed in
Rust over the bytes `tagger.js` signs. The browser's JavaScript (WebCrypto, DOM, fetch) and the web's `/tags/submit`
path are not in a container test (`docs/open-problems.md`).

**The display page's data.**
1. `web/src/display.rs::page` (the HTML) and `json` (`/display/data`) → `data` (2 s cache) → `collect`.
2. `collect` polls in parallel through `web/src/poll.rs::poll` (3 s): the crawler's `/status`
   (`crawler/src/status.rs::status`), the engine's `/stats` (`engine/src/status.rs::stats`, which asks the index's
   `/stats`) and `/peers` (`engine/src/peers/list.rs::list`).
3. `web/static/js/display.js` asks `/display/data` every 5 s; without it the page reloads every 30 s.
4. A figure is made twice and pinned once: `web/templates/display/display.html` (first paint), `display.js` (the same
   list rebuilt from the JSON) and `web/tests/display.rs` (the page's figures and the JSON); change all three together.

**A node joins the community, and is revoked.**
1. Root: `engine invite node` → `engine/src/issuer.rs::invites`.
2. Member: `engine join <code>` → `community/member.rs::join` → the root's `/federation/certificates`
   (`issuer.rs::certificates`), which issues node certificates only (D0068); renewals ride on the member's revocation poll
   (`MemberRequest.renew`, step 3), answered by the root's `community/endpoints.rs::revocations` with the list.
3. Member poll: `community/poll.rs::poll` → `refresh` → the root's `/federation/revocations`
   (`community/endpoints.rs::revocations`, the list from `community/root.rs::root_list`, signed by
   `common/src/signing.rs::sign_revocations`), checked with `verify_revocations`; `community/poll.rs::check_siblings`
   reads the certificate in each community peer's last `/federation/info` answer (also run after every info round,
   `peers/info.rs::refresh_info`).
4. Votes through the member count at a filters service while `common/src/signing.rs::chain_reaches` holds
   (`filters/src/tags.rs::trust`).
5. Root: `engine revoke <key>` → `community/root.rs::revoke` (`revoked.json`). The member's next poll gets 410, signed by
   the root for that member and request (`community/endpoints.rs::admit_member`, `common/src/signing.rs::sign_revoked`);
   `community/poll.rs::refresh` stops attaching the certificate only if `revoked_body` verifies it (`verify_revoked`),
   and counts and warns about other 410s (`GET /community/status`). A filters service with `MYRIAD_REVOCATIONS_URL` reads
   the list from its own node's engine (`/revocations`, `community/endpoints.rs::held`) in `filters/src/community.rs::follow`
   → `take`, and `filters/src/state.rs::reclassify` turns the revoked node's pending votes into reports.

## Where each filter use acts

A block filter (block tier) only blocks; a label filter (label tier) always labels and, per search, favors,
disfavors or does neither: the search's choice, else the node's default role from `MYRIAD_SUBSCRIPTIONS`.

| Use | Applied by | When | Effect |
|---|---|---|---|
| `block` | crawler | crawl time: seeds, links, every redirect hop, before robots.txt | never fetched |
| `block` | index and crawler | on each new release | pages already in the public index that the release holds are deleted |
| `block` | engine | merge | a blocked result from a low-trust peer is dropped; from a high-trust peer it is shown with a "locally blocked" badge and an allowlist action |
| `favor` / `disfavor` | index | query time | score × 1.5 per favor filter holding the page × 0.3 per disfavor filter (`MYRIAD_FAVOR_MULTIPLIER`, `MYRIAD_DISFAVOR_MULTIPLIER`); a page whose product is above 1 is favored and ranks before every page that is not, then by score (`store/search.rs::top_ranked`); a search that chooses its filters sets the roles itself, label filters included |
| `favor` / `disfavor` | engine | merge | every result, local and peer, gets the same product in its fusion score (`filters/lookup.rs::Lookup::factor`), from the search's choice or else the node's default roles; favored before not favored, then match class, then score (the engine's multipliers must equal the index's). High-trust peers are sent the search's filters by key and name and rank their answer by exactly those (row 65, `docs/protocol.md` 1.1); low-trust peers are not and rank by their own |
| adjacency penalty | index | query time | score × (1 − 0.5)^(slop share of the host); see below |
| `label` (any role) | engine | merge | badge on the result |
| local overrides, allowlist | engine (from the web UI) | merge and query | beat every subscription for this node only; node-wide, so on a shared node every user sees them (PQ16) |

Adjacency penalty: the crawler sends blocked and ingested page counts per host (`PUT /slop-counts`), the index keeps
them in `slop-counts.json` in its data directory, derives the share blocked / (blocked + ingested) and answers
`GET /slop-counts` so a restarted crawler continues from them.

Lookups are always local: no query or URL is sent to a filters server to ask about it. The private index gets no filters,
no favor, disfavor or penalty.

## Trust and privacy boundaries

### Data and keys

- **Private index.** The engine has no route to `/private/…`; neither the user API nor the federation port can reach
  it (D0002). Tested by `crawl.rs` `intranet_word_is_found_only_through_node_1s_private_index`.
- **Queries** are never written to disk or logs by any service (D0006). Peers do see the query text; that is the
  price of federation, and the "Local only" switch is the user's control. High-trust peers also see which filters the
  search favors and disfavors, the visitor's own included, never one held from outside the trusted network (PQ34,
  PQ35). Peer answers are cached in memory only, 10 minutes, by query and the filters sent.
- **Tags** carry no user identity. A tagger key is certified by a node through a single-use invite code; the
  maintainer counts votes by the issuer's trust and keeps no file linking a tagger to the domains it tagged (D0007,
  D0013). The maintainer sees the submitting node's address, which the consent page states.
- **Tagger keys** (D0076) are made and kept in the user's browser (WebCrypto Ed25519, IndexedDB, non-extractable).
  - The issuer, the user's own node, keeps per user name a MAC of a login secret derived from the password in the
    browser (PBKDF2), the active certificate and earlier tagger keys (`users.json`); the password never leaves the
    browser.
  - Only with the operator's `MYRIAD_KEY_STORAGE` and the user's choice does it also keep the key, encrypted in the
    browser under the password and a per-user secret the node derives from its own (`login.secret`), so a copy of
    `users.json` alone allows no password guessing. Account routes are rate-limited per name and per address.
  - So the issuer can link a user name to a tagger key, and node 1, which is also the maintainer, to that key's votes
    (`docs/policy-questions.md`, PQ11).
  - The engine forwards only tags signed under a user's active, unexpired certificate; at the maintainer, a tagger key
    is refused once it is on the root's revocation list (revoked keys, and the replaced keys of the root's own users; a
    member's replaced keys rely on its own check and on expiry).

### Peers and the community

- **Peers** are pinned by key at high trust, or keyed on first answer at low trust (D0004). Every federation
  request is signed, time-stamped, carries a nonce and the protocol major (`Myriad-Protocol`, `docs/protocol.md` 4.4);
  per-key and per-IP limits apply (D0011, D0012).
  - A `community` peer (no key) is high trust while its signed `/federation/info` answer carries a valid, unrevoked
    node certificate of the same root for the signing key (checked after every 60 s info round and every
    `MYRIAD_ROOT_POLL_SECS`), whose key is then expected; otherwise, unreachable included, it is low (D0004's
    sibling rule).
  - `/federation/info` tells any admitted requester the node's page count, subscribed filters, version, uptime and, for a
    member, its node certificate (PQ15).
  - Refusals have one shape per port: the federation and the filters public ports answer a status and nothing else (the
    root's signed 410 aside), the user API, the maintainer API and the crawler a status and a plain-text reason; a
    request only the root answers (a node certificate, the revocation list) is 404 at every other node.
- **Community pyramid, one level** (D0072, D0073). One engine is the root (`MYRIAD_ROOT` names its URL and key).
  - It issues node certificates (30 days, may certify taggers, no deeper level) through node invites
    (`engine invite node`, `engine join`) and renews a valid, unrevoked one inside the revocation poll (a member asks
    when fewer than 7 days remain, or by hand with `engine join --renew`); a key certified as a tagger never joins as a
    node. A certificate may carry the node's federation `address` (`Certificate.address`, signed when present, row 60;
    `engine join --address`); siblings count a member high trust only at that address (D0075).
  - A member attaches its node certificate to every signed tag it forwards, and a filters service with `MYRIAD_ROOT`
    counts the vote when the chain reaches the root (`chain_reaches`).
  - Tagger certificates last 90 days; older ones without an end date are not valid.
- **Revocation.** `engine revoke` on the root adds a node key, or a tagger key as its SHA-256 hash, to `revoked.json`.
  - The root signs the list fresh per request, with the block-filter delegations (`engine delegate`) and a version (the
    second of signing, never reused), and serves it on `POST /federation/revocations` only to members holding a valid,
    unrevoked node certificate (PQ13); a revoked member gets 410 and stops attaching its certificate.
  - Members take only a list newer than the one held, keep the union of revoked keys and the latest list in
    `revocations.json` (checked again at startup), and serve it on the user API (`GET /revocations`) to their own filters
    service, which keeps it in its `revocations.json`, turns the revoked node's pending votes into reports and refuses
    new tags through it. A tagger's pending votes stay (PQ20).
  - The root suspends its own users whose key is on the list. Everyone keeps the last list when the root does not
    answer (fails open).

### Web, sessions and addresses

- **Maintainer API** 29176 needs the bearer token from `make keys`. The web's maintainer dashboard runs on every node:
  node 1's takes the same secret, nodes 2 and 3 their own (`keys/dashboard-N.token`), at least 32 characters.
  - It keeps a signed session cookie (8 hours, `HttpOnly`, `SameSite=Strict`) with a random id: "Log out" ends that
    session, "Log out everywhere" every session, a restart of the web all of them.
  - Ten login attempts a minute per client address. It shows public host names and block events; private crawl hosts
    only as a count. Whitespace in a pasted secret is ignored.
- **Public pages.** `/display` and `/peers` need no login. Peer URLs, trust and last state show to logged-in users only,
  unless `MYRIAD_PEERS_SHOWN_TO=everyone` (congress nodes and the compose demo); visitors otherwise see "N peers, M
  answering" (on the results page too), and the dashboard always lists the peers. On a hosted node Caddy's login covers
  every page except `/display`, `/display/data` and `/static/*`. `/display` also shows the public crawl's figures and
  last 20 page titles, never the private crawl, refusals or events (PQ14); with `MYRIAD_DISPLAY_TITLES=hosts` (the
  default) the recent pages show their host only. It carries a QR code (`common/src/qr.rs`); the stand's design is
  `docs/design-stand-display.md`.
- **User sessions.** A web session lasts `MYRIAD_SESSION_DAYS` (30) without use and renews while used; at most
  `MYRIAD_SESSIONS_PER_USER` (10) per user, a new login ending the oldest. A password change ends the user's other
  sessions; "Log out everywhere" ends all of them.
- **Subscribing across sites.** `/subscribe` fetches a filter for preview only when the request carries the form token of
  this node's own page, so a link from another site, or another node's "Subscribe from your node" first shows the
  locator and a "Show the filter" button. `Sec-Fetch-Site` alone is not enough: browsers do not send it to a plain-HTTP
  node.
- **Client addresses.** The web and the engine read `X-Forwarded-For` only from `MYRIAD_TRUSTED_PROXIES` (addresses or
  networks, no names). The web forwards the client's address to the engine, which trusts the web's fixed compose
  address, so account and login limits count per client, not per proxy.
- **Connections and limits.** `common::serve_with_address_cap` caps open connections per client address (web
  `MYRIAD_CONNECTIONS_PER_ADDRESS`, default 64; filters' public port 32; trusted proxies exempt). The web limits writes
  per address (`MYRIAD_WRITE_PER_MINUTE`) and the engine account requests (`MYRIAD_ACCOUNT_PER_MINUTE`). The index and
  the dashboard warn when a data directory has less than `MYRIAD_DISK_WARN_BYTES` free (`common/src/disk.rs`).
- **Web pages** load scripts and styles from the web service only: the Content-Security-Policy on every response
  (`crates/web/src/assets.rs`, `CONTENT_SECURITY_POLICY`) allows no inline script, style or event handler, no framing
  and no form posting elsewhere, so markup that indexed content smuggles into a page does not run.
- **Networks in compose.** Each node has its own network (fixed subnets `10.99.21.0/24` to `10.99.23.0/24`, web-N at
  `10.99.2N.10`); only engines and `filters-1` share `federation`. Every port is published on 127.0.0.1; `make up-node`
  publishes 29174 on the LAN address and nothing else. The web UI and the user API answer only to `localhost`-like
  `Host` headers.

### Known gaps

Source: D0012.
- HTTP between nodes unless the TLS reverse proxy of `docs/hosting.md` is used (native TLS pinned to the node key is
  D0015).
- The engine's user API 29173 is reachable from other engines on the compose network `federation` (D0011 "Open";
  separate machines share no such network).
- One filters server (`filters-1`) for every filter, and no query routing: every query goes to every peer the switches allow
  (`fan_out` in `crates/engine/src/peers/fan_out.rs`), so neither cost is sub-linear yet (`docs/demo.md`, last
  section).
- Release distribution in particular: every subscribed engine polls each filter's manifest from `filters-1` every
  `MYRIAD_SUBSCRIPTION_POLL_SECS` and fetches the whole filter (up to 20 MB for a block filter,
  `BLOCK_TIER_MAX_BYTES`, 2 MB for a label filter) whenever its version changed, which `filters-1` may do every
  `MYRIAD_RELEASE_INTERVAL_SECS` (3,600 by default, 30 in compose). The filters server's traffic grows linearly with
  subscribers and release frequency; there are no delta releases and no mirrors (`docs/policy-questions.md`, PQ8 and
  PQ9; work order 3.2, documented only).
- The web's CSRF token is per visitor (a cookie-bound HMAC).
- From D0014: the vote store has no coordination signal (no vote-timing clustering, no same-issuer burst detection),
  and a federated re-fetch cannot tell a cloaked or geofenced page from a lying peer.
- Policy choices still open are listed in `docs/policy-questions.md`.

## Decisions

Every decision is an entry of [`docs/decisions.md`](docs/decisions.md).
