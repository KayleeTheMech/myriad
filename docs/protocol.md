# The Collective of Myriads protocol

- Status: **draft for the maintainer**, first written unattended on 2026-10-29 (lane O, timetable row 42) and revised since
  against the working tree (the cascade, D0066 and PQ24 of 2026-10-30, the filter rename and the new ports of
  2026-10-31). Every statement cites the code as `crate/src/file.rs::function` (paths under `crates/`); what
  could not be checked is marked **unverified**. Section 5 proposes simplifications; those marked **Built** are in
  the tree, and the sections they changed describe the new state.
- Decisions behind it: D0004 (federation, trust), D0011 and D0012 (federation wire, limits), D0013
  (filters, lists, certificates), D0055, D0056, D0059, D0061, D0072, D0073, D0076 and D0078 in `docs/decisions.md`. The shared crawl design
  of row 44 is `docs/design-crawl-shares.md`; section 1.4 summarises it.
- Where this document and the code differ, the code is what runs; where the code and a decision differ, section 4 says so.

## 0 Conventions

### 0.1 Encoding

- Every body is JSON unless marked otherwise; filter and hash files are `application/octet-stream`.
- Keys and signatures are Ed25519, unpadded base64url: 43 and 86 characters (`common/src/signing.rs::encode_key`,
  `sign`; `engine/src/keys.rs` tests). Verification is strict (`signing::verify_with`, `verify_strict`).
- Nonces are 16 random bytes, unpadded base64url (`signing::nonce`).
- Times: `sent_at`, `at`, `version`, `expires_at` are unix seconds; `day`, `expires` are days since the epoch
  (`common/src/wire.rs::today`).
- Ids: tags, filters and overrides write `page:<canonical page id>` or `domain:<domain id>` (D0001); the index's
  and the federation's known-page routes take bare page ids without `page:` (section 4.5).

### 0.2 Two signing schemes

| Scheme | Used by | What is signed | Where the signature travels |
|---|---|---|---|
| **H, header** | every `POST /federation/*` request and the answers of search, info, known and crawl-offer | the exact body bytes, nothing else (no route, no kind) | headers `Myriad-Key` (signer's key) and `Myriad-Signature` (`common/src/signing.rs::sign`, `signed_by`); `Myriad-Protocol` beside them names the protocol major (4.4), unsigned |
| **E, embedded** | `Certificate`, `Tag`, `FilterIndex`, `RevocationList`, `RevokedAnswer`, `ReleaseManifest` (inside `SignedManifest`), `FilterRecord` | a line `myriad <kind> v1\n` followed by the JSON of the object's fields without the signature (`common/src/wire.rs::signed_bytes`, public as `common::signed_bytes`, which `filters/src/handover.rs::FilterRecord::signed_bytes` calls too, D0067) | a `signature` field in the object |

Kinds of scheme E: `tagger-certificate`, `node-certificate` (`common/src/community.rs::Certificate::signed_bytes`; it covers `tagger_key`, `issuer_key`, `day`, `expires`, `depth`, `permissions` and, only when present, `address`, so a certificate without one signs byte for byte as before row 60),
`tag` (`common/src/tags.rs::Tag::signed_bytes`), `filter-index` (`common/src/filters.rs::FilterIndex::signed_bytes`),
`revocations` (`RevocationList::signed_bytes`), `revoked-answer` (`RevokedAnswer::signed_bytes`), `release`
(`common/src/releases.rs::ReleaseManifest::signed_bytes`), `filter-record` (`filters/src/handover.rs`).

A third and fourth scheme exist inside the web only (browser facing, not node to node): HMAC-SHA-256 for CSRF tokens
(`web/src/csrf.rs`), the maintainer session cookie (`web/src/maintainer/auth.rs`) and the submit challenge
`v1.<id>.<bits>.<expiry>.<address>.<mac>` (`web/src/submit.rs::Submissions::issue`).

### 0.3 The request stamp

Every scheme-H request body carries the stamp fields (`common/src/federation.rs::Stamp`, flattened into the other
request types):

| Field | Type | Meaning |
|---|---|---|
| `sent_at` | u64 | unix seconds at the sender |
| `nonce` | string | 16 random bytes, base64url; echoed by the answer |
| `to` | string, optional | the recipient's key; set whenever the sender knows it (pinned, saved or certified), so the recipient refuses a request passed on to it (D0070) |

`CertificateRequest` (`common/src/community.rs`) embeds the stamp, and `engine join` sets `to` to `MYRIAD_ROOT`'s key
(D0067, built 2026-10-29), so a join is bound to the root like every other request. `FederationRequest` still repeats
the three fields instead of embedding the type; the JSON is the same.

### 0.4 Admission on the federation port

`engine/src/federation.rs::admit` runs on every `POST /federation/*` route, in this order. The first failing check
answers; every refusal has an **empty body**, as every refusal on this port after admission too (the port's rule,
4.3; the signed 410 of 1.7 the one exception).

| # | Check | Answer |
|---|---|---|
| 1 | per-IP limit, `MYRIAD_RATE_PER_IP` (default 4/s, burst 20; IPv6 per /64; client address from `X-Forwarded-For` only behind `MYRIAD_TRUSTED_PROXIES`, `common/src/limits.rs::client_address`, `address_key`) | 429 |
| 2 | `Myriad-Protocol` is exactly the node's major, `1` (`common::signing::same_protocol`); another value, an empty one or no header is not read (D0066, 4.4) | 426 |
| 3 | `Myriad-Key` and `Myriad-Signature` present and the signature valid over the body | 401 |
| 4 | body parses as the route's type and as a `Stamp` | 400 |
| 5 | `nonce` decodes to 16 bytes | 400 |
| 6 | `sent_at` within 60 s of the node's clock | 401 |
| 7 | `to`, if present, is this node's key | 421 |
| 8 | nonce not seen in the last 122 to 244 s (`Nonces`, two rotating windows) | 401 |
| 9 | signer not a suspended peer; with `MYRIAD_ANSWER_FROM=peers`, signer a known key (pinned, saved in `peers.json`, or a certified community key, `engine/src/peers/peer_state.rs::is_known_key`) | 403 |
| 10 | per-key limit `MYRIAD_RATE_PER_KEY` (2/s, burst 10); unknown keys also share one bucket `MYRIAD_RATE_UNKNOWN_KEYS` (10/s, burst 30) | 429 |
| 11 | nonce stored (store full at 100,000 nonces) | 401 replay, 503 full |

Every answer of the federation port, refusals and the listener's own 413 and 408 included, carries `Myriad-Protocol: 1`
(`federation::announce_protocol`, a layer on `federation_router`), so a peer on another major learns ours from
whatever it asked.

Before `admit`, the listener itself answers (`common/src/limits.rs`): 413 over the router's body limit, 408 for a body
slower than 10 s, at most 512 connections and 32 per client address (`engine/src/federation.rs::CONNECTIONS_PER_ADDRESS`,
`engine/src/main.rs::main`), a request head within 10 s, idle connections closed after 150 s. The federation port has
no `Host` check (`engine/src/routes.rs::federation_router`).

Body limits on 29174 (`engine/src/routes.rs::federation_router`): 55,296 bytes for every route
(`federation::MAX_BODY_BYTES`, six times the 8,192-byte query plus 1 KiB, plus 160 bytes for each of the at most 32
filters a search names, 1.1) except `/federation/known`, 2,621,440 bytes (`evidence::MAX_BODY_BYTES`).

### 0.5 Trust levels

| Level | Who | Code |
|---|---|---|
| unknown | a key not pinned, not saved, not certified | `peers/peer_state.rs::is_known_key` false |
| low | a `MYRIAD_PEERS` entry `url low [key]` (key saved on the first valid search answer, trust on first use), or `url community` without a valid certificate | `common/src/peers.rs::parse_peers`, `peers/peer_state.rs::trust` |
| high | `url high key` (always pinned), or `url community` while it serves a root-signed node certificate, valid today, not revoked, and this node is the root or a member | `peers/peer_state.rs::trust`, `community/poll.rs::check_siblings` |
| suspended | three failed re-fetch checks in a row, for `MYRIAD_PEER_SUSPEND_SECS` (1 day), saved in `peers.json` | `peers/refetch.rs::record_outcome`, `peer_state.rs::is_suspended_key` |
| root | the node whose own key `MYRIAD_ROOT` (`url key`) names | `common/src/community.rs::parse_root`, `Engine::is_root` |
| member | a node holding a root-signed node certificate for its own key, valid today, not refused by the root | `community/member.rs::own_certificate` |
| accepted issuer (filters service) | `MYRIAD_MAINTAINER_NODE_KEY`, or the key of a `high` entry of the filters service's own `MYRIAD_PEERS`; or any issuer whose certificate chain reaches `MYRIAD_ROOT`. Since D0068 also the set of nodes whose engines may forward tags (1.13) | `filters/src/config.rs::accepted_issuers`, `filters/src/tags.rs::trust`, `known_forwarder` |

## 1 Node to node

Each interaction lists direction, route, messages (with the `common` type where there is one), signing, who is
admitted, limits, and every failure answer. "Peer" means another node's engine.

### 1.1 Federation search

| | |
|---|---|
| Direction | engine A → engine B, on each user search; high-trust peers always, low-trust ones only with the user's `low_trust` switch, none with `local_only` (`engine/src/peers/fan_out.rs::fan_out`) |
| Route | `POST /federation/search` on 29174 (`engine/src/federation.rs::search`) |
| Request | `common::FederationRequest`: `query` (string, at most 8,192 bytes), stamp fields; `to` set when B's key is known (`fan_out.rs::request`); `filters` (`common::SearchFilters`, the search's filters, to high-trust peers only; below) |
| Answer | `common::FederationAnswer`: `nonce` (echo), `results` (at most 100 `FederationResult`: `title`, `url`, `snippet`, `rank` from 1), `or_fallback` (omitted when false), `filters` (`common::FiltersReport`, exactly when the request named filters; below). From B's public index only (`search::query_index`) |
| Signing | H both ways (`federation::signed`) |
| Admitted | section 0.4 (anyone with a key under `MYRIAD_ANSWER_FROM=anyone`, the default) |
| Limits | A waits `min(MYRIAD_PEER_TIMEOUT_MS, MYRIAD_FEDERATION_TIMEOUT_MS)` (800 ms, 1,500 ms) per peer; reads at most 1 MiB; drops URLs over 2,048 bytes and results without a canonical id, cuts titles to 200 characters and snippets to its own cap; ranks never better than position (`fan_out.rs::checked_hits`); caches answers in memory 600 s, 1,000 entries; an unreachable or slow peer backs off 30 s doubling to 1 h; A paces its searches to each peer with a local token bucket (`MYRIAD_PEER_SEARCH_RATE`, default 1/s, burst 8, under B's per-key 2/s, burst 10) and a search finding it empty goes without that peer (reported `backing_off`, `fan_out.rs::fan_out`, `PeerRuntime::take_search_token`) |
| Failures at B | section 0.4; 400 empty for a query over 8,192 bytes or malformed `filters` (below), after admission (D0067; the user API's search names the limit in a text); 502 empty when B's index fails or is busy (its 503 under `MYRIAD_INDEX_MAX_SEARCHES`): no answer rather than an empty one, which A would cache for 600 s as B holding nothing. A's own user search, when A's index fails but a peer answered, returns the peers' results with `local_index` (`timeout` or `error`) in `common::SearchResponse`, and the web shows a notice above them; with no peer answering it stays 502 with a text (`engine/src/search.rs::search`) |
| A's reading | through the engine's one signed-request client (`peers/http.rs::signed_request`, D0067): transport error: `error` and back-off; 429: `error` and a fixed 10 s pause without doubling (`RATE_LIMIT_PAUSE`); timeout: `timeout` and back-off; 421 with `to` set: `key_mismatch`; other non-2xx, a body cut off or over 1 MiB: `error`; bad or missing signature: `bad_signature`; unparsable or wrong nonce: `error`; signer differs from the certified, pinned or saved key, or the answer names a `key` other than its signer's: `key_mismatch`; no key known yet: the signer is saved (trust on first use) (`fan_out.rs::request`, `common::PeerOutcome`) |
| After | one random result per fresh answer goes to A's crawler `/verify` (section 3), at most `MYRIAD_REFETCH_PER_MIN` (10) a minute; a fail halves B's weight, three in a row suspend B (`peers/refetch.rs`) |

**The search's filters** (row 65, PQ34; part of protocol 1 while it is a draft, 4.4, no version bump):

- *What A sends.* `filters` is `{ "favor": [FilterId], "disfavor": [FilterId] }`, each vector left out when empty; a
  `common::FilterId` is `{ "key", "filter" }`, the key that signs the filter's releases (unpadded base64url) and the
  holder's name of the filter (1 to 64 lowercase letters, digits and hyphens, `common/src/filters.rs::is_filter_name`). The
  filters are the search's choice (`favor=`, `disfavor=` on the user API's `/search`) mapped to identities, else the
  node's label filters by their default role (`engine/src/filters/sent.rs::sent_filters`). A user's own filter goes only when
  it was subscribed inside the trusted network and its host is trusted now (`user_filters::sendable`); a filter the user
  holds from outside the trusted network (1.12) or a paused one never goes. At most `MAX_REQUEST_FILTERS` (32), favor
  first; a name outside the rule is left out. Only peers that are high trust now receive `filters` (a `high` entry, or a
  `community` entry while it is certified at the address A dials); low-trust peers and unknown keys get the query
  alone, also with `low_trust` on (`fan_out.rs::fan_out`). A high-trust peer always gets `filters`, empty when the search
  applies none.
- *What B does.* `filters` absent: B applies its own favor and disfavor selections, as before. `filters` present: B
  applies exactly the named filters for this search, replacing its own selections; both empty means no filter. The ranking
  is B's own (favored first, factors multiply). Each named filter is resolved in turn (`engine/src/peer_filters.rs::resolve`):
  a filter of B's own with the same key and name and a release; else one B cached for peers' searches; else a user's
  filter B holds from a trusted origin, copied into the cache; else a fetch; else `unknown_host`. A fetch goes only to
  `<origin>/filters/<name>` for an origin B trusts for that key (`user_filters/checks.rs::trusted_origins`: a configured
  subscription's origin, `MYRIAD_HOSTED_FILTERS_URL` for the hosted index's key, the `filters_url` of a peer high trust
  to B now whose `filters_key` it is). Nothing in the request names an address. It runs in the background with the
  checks of a user's filter (`common/src/subscription.rs::fetch`, label tier only, within `MYRIAD_LABEL_TIER_MAX_BYTES`;
  no redirects, 5 s connect, 30 s in all). Only a signer that is high trust to B gets more than B's own filters (the
  ones `/federation/info` names): for any other, every filter but those is `not_held`, so it learns neither what B's
  high-trust peers' searches named lately nor what B's users subscribe to (PQ39). B starts at most one new fetch per `MYRIAD_PEER_FILTER_FETCH_SECS` (20) node-wide, failures
  included; a filter over that is `rate_limit`, one being fetched `fetching`, one whose fetch failed in the last 10
  minutes `fetch_failed` without a new attempt. B keeps at most `MYRIAD_PEER_FILTERS_MAX` (16) fetched filters in memory,
  the least recently used going first, and fetches a kept one again when named after `MYRIAD_SUBSCRIPTION_POLL_SECS`,
  applying the old copy meanwhile; an expired one counts as not held. Kept filters reach B's index as label filters named
  `peer.<key>.<name>` in `GET /filters` (section 3), never as terms, and act only where a search names them. B's index
  answers `unheld` for a chosen name it does not hold yet, which B reports as `not_in_index`.
- *What B answers.* `filters`: `{ "applied": [FilterId], "skipped": [{ "key", "filter", "reason" }] }`, every named filter in
  exactly one, in request order (favor first). Reasons (`common::SkipReason`): `rate_limit`, `fetching`,
  `not_in_index`, `unknown_host`, `fetch_failed`, `not_held`; a reader takes any other as `other`. No filter version
  travels; B applies whatever release it holds.
- *400 at B*, empty, after admission: more than 32 filters, a key that does not decode, a name outside the rule, or one
  filter named twice (in one vector or both).
- *A's reading.* The answer cache's key is the query, the peer and a SHA-256 over the sorted identities sent (none for
  a peer sent none), so an answer ranked by one search's filters never serves another's (`fan_out.rs::digest`). An
  answer that skipped a filter as `rate_limit`, `fetching` or `not_in_index` is not cached. A's own merge applies A's
  filters to every result as before (`peers/merge.rs`); B applying them adds recall, as B's top 100 is picked with them.
  The search's `PeerReport` carries `filters` (`common::FiltersSummary` `{ sent, applied, skipped: { reason: count } }`,
  `applied` absent when B sent no report) and `GET /peers` the last one per peer as `last_filters`: counts only, never a
  filter's name, since `/peers` may be shown to every visitor.
- *Mixed builds.* Neither type refuses unknown fields: a B of an earlier build ignores `filters`, applies its own
  selections and sends no report, which A shows as "not reported"; an A of an earlier build sends no `filters`. A
  request or answer without filters is byte for byte as before.
- *Privacy.* A high-trust peer learns, with each query, which filters the search favors and disfavors, the visitor's
  own included, and can link one visitor's queries over a session by that set (accepted, PQ34). B logs a fetch with
  the filter's key and name, never the asking peer or the query.

### 1.2 Node info

| | |
|---|---|
| Direction | engine A → every configured peer not suspended, at start and every 60 s (`engine/src/peers/info.rs::poll_info`) |
| Route | `POST /federation/info` on 29174 (`federation.rs::info`) |
| Request | a `Stamp` alone; `to` when the peer's key is known (for a `community` peer only its certified key: a key saved while it was low does not count, so a sibling that joined again with a new key still shows its certificate) |
| Answer | `common::NodeInfo`: `nonce`, `key` (B's), `pages` (committed public pages, from B's index `/stats`; absent when the index does not answer), `hosts` (lists B's own filters service hosts, `FilterInfo`), `filters_key` and `filters_url` (that service's key, and `MYRIAD_PUBLIC_FILTERS_URL` or else `MYRIAD_HOSTED_FILTERS_URL`, the address B's engine fetches it from; D0067), `subscribes` (B's subscribed filters as `FilterInfo`: name, use, tone, title, description, criteria), `version` (`CARGO_PKG_VERSION`), `protocol` (the protocol major, 1; 0 when absent, from a build before D0066), `uptime_secs`, `certificate` (B's own node certificate while B is a member with a usable one, 1.9; D0067) |
| Signing | H both ways |
| Admitted | section 0.4 |
| Limits | for a `community` peer the certificate in the answer counts only when it names the `host:port` A dials for that peer (1.9); A reads at most 64 KiB within `MYRIAD_FEDERATION_TIMEOUT_MS`; keeps only an answer signed by the key it names, matching the expected key when one is known, with A's nonce (`info.rs::request_info` through `signed_request`); never saves a key from it. A refuses an answer whose `Myriad-Protocol` is another major or missing (4.4) before reading its body |
| Failures | section 0.4; A logs a refusal status, or an unreachable peer at debug level, a bad answer at warn, an incompatible peer at warn when what it announces changes, and keeps the last answer; an incompatible peer shows as `incompatible` (4.4) |
| Used by | the web's `/peers` and `/display` (through the engine's `GET /peers`); users' subscriptions take the `filters_key` at `filters_url` of a peer that is high trust now (`peers::high_trust_now`: not suspended) as trusted (`user_filters/checks.rs::trusted_origin`); the sibling check reads `certificate` (1.9) |

### 1.3 Known pages (evidence for page verdicts, D0055)

| | |
|---|---|
| Direction | filters service → its own engine's `POST /evidence` (user API, section 3) → engine → every peer that is high trust now (`peers::high_trust_now`: high, key known, not suspended; D0067) whose key is not in `exclude`, in parallel (`engine/src/evidence.rs::gather`, `ask_peer` through `signed_request`) |
| Route | `POST /federation/known` on 29174 (`evidence.rs::known`) |
| Request | `common::KnownRequest`: stamp fields flattened, `ids` (at most 1,000 bare page ids of 1 to 2,048 bytes); `to` always set |
| Answer | `common::KnownAnswer`: `nonce`, `known` (the asked ids B's public index holds, from B's index `POST /pages/known`) |
| Signing | H both ways (`federation::signed`) |
| Admitted | section 0.4: anyone with a key, not only high-trust peers |
| Limits | body 2,621,440 bytes; A waits `MYRIAD_FEDERATION_TIMEOUT_MS` and reads at most 2,621,440 bytes; keeps only ids it asked. A's own `POST /evidence` takes 1 KiB less (2,620,416 bytes, `common::federation::MAX_EVIDENCE_BODY_BYTES`), so any body it takes still fits B's cap with the stamp added; `common::limits::limit_body` also raises axum's 2 MiB extractor default to the route's limit, which before cut both routes at 2 MiB. The filters service asks a batch in halves when its body would pass that cap, the engine answers 413, or the `Evidence` answer passes its 4 MiB read cap (`by` grows by a 46-byte key per reporting peer per id, and only the engine knows how many peers it asks); one id splits no further and fails (`filters/src/evidence.rs::known_in_batches`) |
| Failures | section 0.4; 400 empty for more than 1,000 ids or a bad id; 502 empty when B's index does not answer |
| In use | when the filters service sets `MYRIAD_EVIDENCE_ENGINE_URL`; no compose file sets it yet (D0055: enabling waits for the maintainer). Container test `crates/testbed/tests/evidence.rs` asks engine-1's `/evidence` directly, written and compiled, not yet run |

### 1.4 Crawl offers (shared crawl responsibility, row 44)

Designed in `docs/design-crawl-shares.md` (sections 2 to 7); the wire is:

| | |
|---|---|
| Direction | engine A → each peer that is high trust now (`peers::high_trust_now`: high, key known, not suspended) and whose key the community root has not revoked (`shares/mod.rs::sharing_peers`; a revoked pinned peer stays high elsewhere, is logged once and takes no part), every 30 s while A's own crawler offer is live (`engine/src/shares/exchange.rs::exchange`, `ask` through `signed_request`) |
| Route | `POST /federation/crawl-offer` on 29174 (`engine/src/shares/endpoints.rs::offer`) |
| Request | a `Stamp` alone, `to` always set |
| Answer | `common::shares::OfferAnswer`: `nonce`, `key` (B's), `offer` (`CrawlOffer`: `seeds` at most 1,000 http(s) URLs of at most 2,048 bytes, `site_hops` optional, `bandwidth_kib_per_sec`, `max_index_pages` optional; `null` while B takes no part) |
| Signing | H both ways |
| Admitted | section 0.4, then the signer must be the expected key of a peer that is high trust now (`peers/peer_state.rs::high_trust_now`) and not revoked by the community root (`shares/mod.rs::sharing_peers`) |
| Limits | A reads at most `MAX_OFFER_BYTES` + 1 KiB (2,056,120 bytes) within `MYRIAD_FEDERATION_TIMEOUT_MS`; an offer not renewed within 90 s stops counting (`shares/mod.rs::OFFER_TTL_SECS`) |
| Failures | section 0.4; 403 empty for any signer not high trust now or revoked by the community root |
| Split | computed by each node alone, no split route (`shares/split.rs::share_of`); the crawler learns its share from its own engine (section 3) |
| Share bound | the engine's answer to the crawler (`CrawlShare` as JSON) stays within `common::shares::MAX_SHARE_BYTES` (8 × `MAX_OFFER_BYTES`, about 16 MiB), the most the crawler reads (`crawl/share.rs::poll_share`). Over it, the engine drops sites from `elsewhere`, from the end of the sorted list, until it fits (the crawler may then crawl some of them too: twice, never none) and logs it at warn (`shares/mod.rs::fit`). If the seeds alone are over it, the crawler gets an empty share, and `offer` answers `null` for as long as the split stays that way, so peers do not count this node as owner of sites it cannot crawl and take them; the crawler's offer is kept and the split is recomputed when the offers change. Needs offers far beyond today's: ten full offers at once |

### 1.5 Certificates: joining the community

Since D0068 this route issues node certificates only. Tagger certificates come from `POST /users/register` and
`POST /users/recertify` on the user API (section 2), never over federation.

| | |
|---|---|
| Direction | `engine join <code> [--address host:port]` on a member-to-be → the root (`engine/src/community/member.rs::join`, `from_root`) |
| Route | `POST /federation/certificates` on 29174 (`engine/src/issuer.rs::certificates`) |
| Request | `common::CertificateRequest`: `node_key` (the signing node's own key, base64url), `code` (single-use node invite from `engine invite node`; printed `ABCD-EFGH-JKMN-PQRS` Crockford base32 and typed in any case, `issuer.rs::stored_code`), stamp fields flattened; `address` (optional, row 60: the `host:port` of the node's federation port as its siblings dial it, no scheme, path or userinfo, explicit port; `common::community::normalize_address` canonicalises it, the host as `url` serialises it, at most 255 bytes; absent is none); `engine join` sets `to` to `MYRIAD_ROOT`'s key (a node at the root's address with another key answers 421) |
| Answer | `common::Certificate`, issued today, role `node`: `tagger_key` (the node's key; the name stays), `issuer_key`, `day`, `role`, `expires` (day + 29: a node certificate lasts 30 days, `common::signing::NODE_DAYS`; a user's tagger certificate lasts 90, `TAGGER_DAYS`), `depth` 0, `permissions` (`certify_taggers` true, `certify_nodes` false), `address` (the request's, normalised; omitted when none; signed), `signature`. No header signature. The root only checks the form: it does not dial the address back (PQ30) |
| Signing | request H; answer E (`node-certificate`) |
| Admitted | section 0.4; only at the root, and only for the key that signs the request |
| Limits | the joining node reads at most 16 KiB within 10 s and keeps the answer only if it is a node certificate of the root for its own key, valid today and certifying exactly the address it asked for, none if it asked for none (`member.rs::from_root`, `keep`; a root of an earlier build ignores the field, which `keep` reports) |
| Failures | section 0.4; 404 empty: not the root, checked first after admission, as "not the root" on the member routes (D0067); 400 empty: `node_key` not a key or not the signer's, a malformed `address` (before the code is used up), or a body of before D0068 (`tagger_key`, `role`); 403 empty: unknown or used code, a tagger code, a revoked node key; 409 empty: the root's own key, or a key certified as a tagger (the code stays unused); 500 empty on a storage error. `engine join` explains 404, 403, 409 and 421 in its own words (`member.rs::from_root`) |

### 1.6 Renewal of a node certificate

Since D0067 (one member route) a renewal is the revocation poll of 1.7 with `renew` set; `POST /federation/renew` is gone.

| | |
|---|---|
| Direction | member → root, with the member's poll (every `MYRIAD_ROOT_POLL_SECS`, 600) while its certificate is usable and fewer than 7 days remain (`poll.rs::refresh`, `member.rs::due`), or by `engine join --renew [--address host:port]` at any time (`member.rs::renew`) |
| Route | `POST /federation/revocations` on 29174 (`engine/src/community/endpoints.rs::revocations`) |
| Request | `common::MemberRequest` as in 1.7, with `renew: true` (absent is false) and optionally `address` (row 60: the new address of a moved node, form as in 1.5; a malformed one is 400 empty) |
| Answer | `common::RevocationsAnswer`: the signed list of 1.7, flattened, and `certificate`, a fresh `common::Certificate` (role `node`) for the same key, no invite needed; its `address` is the request's, else the held certificate's, so the poll's renewal keeps it |
| Signing | request H; list and certificate E |
| Admitted | `admit_member`: 404 at any node that is not the root (before any signature check), then section 0.4, then the certificate must be issued by this root for the signing key, without chain, valid today, role `node` |
| Member's checks | keeps the certificate as `node-certificate.json` only if it is the root's node certificate for its own key, valid today and certifying the address it asked for, or else the held certificate's (`member.rs::keep`, `expected`); a due renewal that brings none (a refusal, a failure, or a root of an earlier build), brings one that is still due itself, or one that drops or changes the address, sets `renewal_failed_last` on `GET /community/status` (which also shows `certificate_expires`, `renewal_due` and `certificate_address`). The answer is not bound to the request, so an earlier renewal answer replayed on the path (plain http) brings a root-signed, valid but older certificate; the poll refuses it as still due (`poll.rs::renewed`) |
| Failures | as 1.7: 404 empty (not the root); section 0.4; 403 empty (certificate not acceptable, expired included: an expired member needs a new node invite); 410 with a signed `RevokedAnswer` when the key is revoked; 500 empty |
| Mixed versions | a member of an earlier build reads the answer as the list alone (the list's signature covers its own fields only) and still asks `/federation/renew`, which a new root answers 404; a new member asking a root of an earlier build gets the list without a certificate. Root and members upgrade within one renewal window (7 of 30 days) |

### 1.7 Revocation list and the signed 410

| | |
|---|---|
| Direction | member → root, at start and every `MYRIAD_ROOT_POLL_SECS` (`engine/src/community/poll.rs::poll`, `refresh`) |
| Route | `POST /federation/revocations` on 29174 (`community/endpoints.rs::revocations`) |
| Request | `common::MemberRequest`: stamp fields flattened (`to` the root's key), `certificate` (the member's current node certificate), `renew` (1.6) |
| Answer | `common::RevocationsAnswer`: the `common::RevocationList` flattened, plus `certificate` when `renew` was set (1.6). The list: `issuer_key` (root), `day`, `version` (unix second of signing, never reused by the process, `community/root.rs::root_list`), `revoked` (`Revocation`: `role`, `key` as it is for a node, SHA-256 hex of the key for a tagger (`signing::key_hash`), reserved `reason` and `successor`), `delegations` (section 1.8), `signature`. Signed fresh for each request; includes the hashes of every user's replaced tagger keys |
| Signing | request H; answer E (`revocations`), no header signature |
| Admitted | `admit_member`, as in 1.6 |
| Member's checks | reads at most 4 MiB within 10 s; takes the list only if signed by `MYRIAD_ROOT`'s key and with a higher `version` than the one held; keeps the union of revoked keys and the latest list in `revocations.json` (checked again at start, `poll.rs::load_held`). A failure keeps what is held (fails open) |
| Failures | 404, section 0.4, 403, 500 as in 1.6; **410** with body `common::RevokedAnswer` (`issuer_key`, `member_key`, `at`, `nonce` of the request, `signature`, scheme E `revoked-answer`, `signing::sign_revoked`) when the member's key is on the list. The member treats itself as revoked only if the body verifies for the root's key, its own key and its request's nonce, with `at` within 300 s (`poll.rs::revoked_body`, `signing::verify_revoked`); then it stops attaching its certificate. Any other 410 is counted and shown on `GET /community/status` (`community/endpoints.rs::status`). The root counts signed 410s per revoked key (at most 50 keys) |
| Onward | the member serves the held list on its user API `GET /revocations` (section 3) to its own filters service, which keeps its own union (`filters/src/community.rs::follow`, `take`) |
| `GET /community/status` | user API 29173, `common::CommunityStatus` (`community/endpoints.rs::status`). `is_root`: this engine is the root, so the dashboard offers "Adopt" (1.8); absent when false. `unverified_revocation_answers`: 410 answers to the revocation poll that the root's signature did not cover, since the engine started; always present, 0 at first. `unverified_revocation_last`: unix time of the last one; absent while there is none. `revoked_still_polling`: at the root, revoked members that still poll or renew, as a list of `{ fingerprint` (first 8 characters of the key), `count` (signed 410 answers sent), `last` (unix time of the last) `}`, at most 50 entries, since the engine started; absent when empty. `certificate_expires`: at a member, the last day its node certificate is valid (a day number, as in `day`); absent at a root and without a usable certificate. `renewal_due`: at a member, the first day it renews that certificate; absent under the same conditions. `renewal_failed_last`: at a member, unix time of the last failed renewal attempt (1.6); absent when the last attempt succeeded or none failed. `certificate_address`: at a member, the federation address its node certificate carries; absent when the certificate carries none |

### 1.8 Delegation of a block filter (D0061)

No route of its own: `engine delegate <filter> <key> <url> [<key> <url>]... [--compromised <key>]...` at the root
appends a `common::Delegation` to `delegations.json` (`community/root.rs::delegate`), and every revocation list
carries the delegations (1.7). A delegation is an ordered list of holders (row 39): `filter`, `holder_key` and `url` (the
public filters port) of holder 1, `day`, `successors` (`Successor`: `holder_key`, `url`, holders 2, 3, ... in order) and
`compromised` (former holders' keys); the last two are left out of the JSON when empty, so a delegation without them
signs as before. A build from before row 39 fails the signature of a revocation list that carries them. The newest by `day` per
filter is in force, the later of one day; the rules are functions in `common::community` (D0067): `holder` (in force),
`Delegation::holders`/`rank`/`is_compromised`, `acting_rank`, and `holder_answers` (a holder is alive when its
`GET <url>/filters/<filter>/manifest` is 2xx, of that filter, signed by its key and not expired: a live holder re-signs
every release interval, so an expired manifest is a stopped holder or a replay).

- Every holder in the order takes the filter's tags; a filters service the order does not name refuses them with 409 `delegated`
  (`filters/src/tags.rs::check_target`) and builds no release (`filters/src/state.rs::delegated_away`).
- Only the acting holder releases: the first one not silent for `MYRIAD_HOLDER_SILENCE_SECS` (default 21600). A
  holder at rank 2 or later asks the earlier ones every `MYRIAD_ROOT_POLL_SECS` (`filters/src/holders.rs::watch`); one
  not asked since the start counts as answering. It stops releasing as soon as an earlier one answers again.
- An engine with `MYRIAD_ROOT` repoints its `block` subscription of that filter to `<url>/filters/<filter>` of holder 1, or
  keeps the holder it follows if the order names it (`engine/src/filters/follow.rs::apply_delegations`). After each
  subscription poll (`filters/failover.rs::failover`) it follows an earlier holder that answers again (split healed),
  else, once the followed holder has been silent for `MYRIAD_HOLDER_SILENCE_SECS`, the first later one that answers.
  A release held from a former holder stays in use until the new holder's first one (`inherited`; any version taken).
  The followed holder counts as silent also when its manifest is not signed by its key, names another filter or has
  expired (`filters/poll.rs::answered`). `releases/<name>/holder.json` beside the kept release keeps the holder
  followed, its silence so far and the highest version taken from each holder key (`subscriptions.rs::KeptHolder`):
  a restart follows that holder again and keeps counting its silence, and a holder returned to (`inherited`) is
  refused a release at or below its own floor, so an old release of its own cannot be replayed; an earlier holder
  is returned to only when its manifest's version is at least its floor, and a release below the floor counts as
  silence. The kept release is read at start with the key `holder.json` names, not the configured holder 1's, and
  dropped at the first poll if no holder of the order signed it (`follow.rs::drop_outside_order`). Without the file, a
  kept release signed by any holder of the order stays in use (`follow.rs::keep_from_order`).
- A new delegation keeps the `compromised` marks of the one in force, except for a key it names as a holder again
  (`community/root.rs::delegate`).
- A held release signed by a key in `compromised` is dropped at once (`follow.rs::drop_compromised`, decision 12).
- Queued tags recorded for another holder of the order go to the followed one; a due tag stays due only when its
  caller consented to that holder, else it waits for the next submission (`follow.rs::retarget_queued`, PQ26).
- `GET /filters/holders` adds `rank` (0 for holder 1, absent without an order) and `holders` (order length);
  `GET /community/status` adds `is_root` (absent when false).
- `POST /community/adopt` `{ "filter" }` on the engine's user API (`community/endpoints.rs::adopt`, called by the
  web's `POST /maintainer/adopt`): at the root, a new delegation with this node's filters service first (key from its
  hosted index, URL `MYRIAD_PUBLIC_FILTERS_URL` else `MYRIAD_HOSTED_FILTERS_URL`) and the order in force behind it,
  keeping its `compromised` marks; 200 with the `Delegation`, 404 no delegation of the filter, 409 not the root (PQ27)
  or no hosted index, 400 when `delegate` refuses the order (all with a plain-text reason).
- Delegations are taken by the filters service only from a revocation list with a higher `version` than the one held
  (`filters/src/community.rs::Revoked::delegate`).

### 1.9 Sibling certificate

| | |
|---|---|
| Direction | none of its own since D0067: B's certificate comes in B's `/federation/info` answer (1.2); engine A (root or member) checks each `community` peer's last answer after every info round and every revocation poll (`community/poll.rs::check_siblings`, called from `peers/info.rs::refresh_info` and `community/poll.rs::poll`) |
| Route | `POST /federation/info` (1.2); `GET /federation/certificate` is gone |
| Answer | `NodeInfo.certificate`: B's own node certificate (`common::Certificate`) while B is a member with a usable one |
| Signing | the certificate E; the info answer H by B's key, bound to A's nonce, so the answer proves B holds the certified key |
| Admitted | as info (0.4) |
| A's checks | the info answer at most 2 × 60 + 30 s old (`SIBLING_INFO_SECS`); the certificate for the key that signed the answer, the root's, without chain, depth 0, valid today, not revoked, and (row 60) with an `address` equal to the `host:port` A dials for that peer (`common::community::peer_address` of the configured URL, default port filled in; strings compared, nothing resolved; a certificate without an address never matches); that key then becomes B's expected key and B is high trust. The binding closes a wrong or planted URL in `MYRIAD_PEERS`: a machine at another address that relays B's info answer stays low and is not asked. It does not close a path attacker on plain http at the certified address, a `high <key>` entry (URL and key typed together, no binding), a low peer that the user's low-trust option still asks, or the up to 29 days an old certificate stays valid at B's former address after a move Anything else, an info answer that stopped coming or a suspended B (info skips it) included, makes B low until the next check |
| Mixed versions | a certificate with an address fails the signature of a build from before row 60, and one without an address is low at a new A; the community is recreated or upgraded together. A B of an earlier build sends no `certificate` in its info, so a new A sees it as low until B upgrades; an earlier A polls the gone GET, gets 404 and sees a new B as low. Root and members upgrade together (D0067) |
| In use | only with `community` entries in `MYRIAD_PEERS`, which no compose file or Makefile target writes (section 4.6) |

### 1.10 Filter releases (manifest, Bloom file)

| | |
|---|---|
| Direction | engine → the filters service named by each subscription, every `MYRIAD_SUBSCRIPTION_POLL_SECS` (600; `engine/src/filters/poll.rs::run`, `fetch_releases`); users' own filters every `MYRIAD_USER_FILTER_POLL_HOURS` while their host is trusted (`user_filters::run`; a paused filter waits, 1.12) and once at subscription |
| Routes | on 29175: `GET /filters/{filter}/manifest`, `GET /filters/{filter}/bloom` (`filters/src/release.rs::manifest`, `bloom`); a reference release is served as filter `<name>-reference` |
| Answers | manifest: `common::SignedManifest` (`manifest`: `ReleaseManifest` with `filter`, `tier`, `version`, `expires_at`, `n`, `fp_one_in`, `seed`, `filter_sha256`, and for a block release with a cascade `levels`: a list of `{n, sha256}`; `signature`); Bloom file: the filter bytes. A release is these two and nothing else (D0003 as amended 2026-10-30): every use takes the filter's test and accepts its false positives. A label release is one bloom filter. A block release is a **cascade** (as CRLite) of bloom filter levels, all at `fp_one_in`: `n`, `filter_sha256` and `seed` are level 1 (the filter), `levels` are levels 2 and up in order, the filter file is the levels one after another (level `j` is `ceil(m/8)` bytes for its `n`, `m` and `k` from `size(n, fp_one_in)`), each level's bytes bound by its SHA-256, `n` of level 1 a declared capacity, `n` of the others the exact count of entries. The seed of level `j ≥ 2` is `SHA-256(seed ‖ [j])`, `j` as one byte. At each release the filters service puts the listed ids in level 1, then the ids it knows are not listed (`filters/src/rules.rs::known_unlisted`) that level 1 holds into level 2, the listed ids level 2 holds into level 3, and so on until a level has no false hit (`common/src/bloom.rs::build_cascade`; at most `MAX_LEVELS`, 9, else the release is not made; the typical block release has 3). A checker counts the levels the id hits from level 1 on until the first miss; odd means listed (`Bloom::contains`; no hit means not listed). Every listed id and every known unlisted id tests right; any other id is a false positive at about `1/fp_one_in`, as in a single filter. Level 1 alone is a plain bloom filter. A label release has no `levels`; `levels` is left out of the signed JSON when empty |
| Signing | E (`release`) on the manifest; every level of the filter is bound by its SHA-256 in it |
| Admitted | anyone; no rate limit on these GETs |
| Subscriber's checks (`common/src/subscription.rs::fetch`, `common/src/releases.rs::check_manifest`, `check_declared_size`, `common/src/bloom.rs::new`) | manifest at most 64 KiB; names the subscribed filter (`WrongList`); same version as held: nothing fetched; signature by the subscription key (`Signature`); version above the held one (`Rollback`; skipped for an `inherited` release); `expires_at` in the future (`Expired`); the subscription's tier (`WrongTier`); at most 9 levels on a block release and none below level 1 on a label release (`Levels`); the declared filter, all levels together, within the tier cap, 20 MB block, `MYRIAD_LABEL_TIER_MAX_BYTES` (2 MB) label (`Oversize`); the filter read only up to that length; filter length (`FilterLength`), each level's SHA-256 (`Tampered`), at most `k·n` set bits in each level, which refuses a level filled to hit nearly every id (`OverCapacity`). A refused release leaves the held one in use, also past its expiry (logged) |
| Release interval | the filters service makes a release every `MYRIAD_RELEASE_INTERVAL_SECS`: 3600 s by default (`config/filters.toml`, `filters/src/config.rs`), 30 s in the compose files (`docker-compose.yml`) |
| Failures at the host | 404 empty for a filter without a release |
| Client | no redirects, 120 s per request (`filters/poll.rs::run`); users' filters: 5 s connect, 30 s (`user_filters/endpoints.rs::user_client`) |
| Mixed versions | none: the hash list and `hashes_sha256` left protocol 1 in place on 2026-10-30 (draft, no new major). A manifest of before fails a new subscriber's signature check (the signed bytes are re-serialised without the field), a new one an earlier build's parse, so the nodes of a community are recreated together; a kept release of before is refused at load and fetched again. The cascade (`levels`, 2026-10-30) changed protocol 1 in place as well: a label manifest and a single-level block manifest are byte for byte as before, but an earlier build ignores `levels` in a cascade manifest, re-serialises it without them and fails its signature check, so a subscriber on an earlier build refuses it; recreate the nodes together |

### 1.11 Filter index and metadata

| | |
|---|---|
| Direction | engine → each subscribed host's origin with every subscription poll, and → its own `MYRIAD_HOSTED_FILTERS_URL` (`engine/src/metadata.rs::refresh`); at a user's preview or subscription (`user_filters/endpoints.rs::preview`, `index_check`) |
| Route | `GET /filters` on 29175 (`filters/src/status.rs::filter_index`) |
| Answer | `common::FilterIndex`: `host_key`, `day`, `filters` (`FilterInfo`: `name`, `use` (the tier, `block` or `label`), `tone`, `title`, `description`, `criteria`), `signature`; re-signed once a day or when a filter changes (`filters/src/state.rs::signed_filter_index`) |
| Signing | E (`filter-index`) |
| Admitted | anyone |
| Engine's checks | at most 1 MiB; signed by the subscription's key and naming it (`signing::verify_filter_index`); the node's own service only needs to verify under the key it names; titles cut to 80 characters, texts to 2,000, tones outside the six fixed ones dropped (`metadata::bounded`). No freshness check: `day` is not compared, so an older index served again is taken (section 4.2) |
| Effects | label filters a configured host's index names are followed (subscribed with use `label`), up to `MYRIAD_MAX_FILTERS`; a followed label the index no longer names is dropped once its release expires; a second host's filter of a taken name is held as `<name>@<key8>` (`filters/follow.rs::follow_hosts`) |

### 1.12 Subscriptions and who may be subscribed

- **Configured:** `MYRIAD_SUBSCRIPTIONS`, `url key use` entries, `use` one of `block`, `label`, `favor`, `disfavor`
  (the last three a label filter with no, a favor or a disfavor default role, D0052;
  `common/src/subscription.rs::parse_subscriptions`, the one parser since D0067: one filter name may come from two
  hosts, the same URL twice is refused). Every release must be of the subscription's tier
  (`subscription::fetch`, `ReleaseError::WrongTier`, checked after the signature), plus labels
  followed from the hosts' indexes (1.11) and block filters repointed by delegations (1.8).
- **Users' own** (D0078): `POST /users/subscriptions` on the user API (section 3). Apart from outside filters (below), the host must be trusted at that
  origin before anything is fetched: a configured subscription's key at its origin, the node's own hosted index key at
  `MYRIAD_HOSTED_FILTERS_URL`, or a high-trust peer's `filters_key` at its `filters_url` from `/federation/info`
  (`user_filters/checks.rs::trusted_origin`). A URL at the node's own `MYRIAD_PUBLIC_FILTERS_URL` is taken as the same
  filter at `MYRIAD_HOSTED_FILTERS_URL` and kept there (`checks.rs::at_hosted_address`; the mapping swaps the origin only,
  so both variables refuse a path, query or fragment at startup, `common::config::Vars::origin`); the other way round, the engine's
  `GET /filters/subscribed` names each filter's `url` at the public address (`checks.rs::at_public_address`), and the web's `/filters`
  shows that in the host line, the locator and the "Subscribe from your node" form. Existing subscriptions are checked
  again by the same rule (PQ24, built 2026-10-30): while the host is not trusted (its node suspended, demoted to
  `low`, gone from `MYRIAD_PEERS`, or announcing another `filters_url`) the subscription stays stored and its last
  release held, but the filter is neither fetched nor applied to the user's searches, tagged or chosen
  (`user_filters::of` sets `paused`); `GET /users/subscriptions` and `GET /filters/subscribed?user=` carry `paused` with the reason, and the web's
  `/filters` shows it. It resumes at once when trust returns, and the filter is fetched within a minute (`user_filters::poll`
  checks the paused ones every 60 s, the others every `MYRIAD_USER_FILTER_POLL_HOURS`). After a restart the peers' info
  is unknown for the first seconds, so peer-hosted filters are paused until the first info round. Block filters are
  refused (a block-tier release after its signature checked out, or a host index naming the filter `block`); caps
  `MYRIAD_MAX_USER_FILTERS` (20) and `MYRIAD_MAX_USER_FILTERS_NODE` (100). The URL of a user's filter (subscription and
  preview) has one form, `http[s]://<host>[:<port>]/filters/<name>`, else 400 (`user_filters/address.rs::filter_url`: no
  credentials, whitespace, control characters, backslashes, query or percent-encoding; a letter-digit-hyphen host
  name, IDNs as punycode, or an IP address, which is written out, so `0x7f.1` is `127.0.0.1`; no zone, no trailing
  dot, no port 0 or Fetch-standard bad port; the name 1 to 64 lowercase letters, digits and hyphens; at most 512
  bytes). All fetches of one preview or subscription end after 10 s. Answers: 204, 400, 403 with a reason, 409, 429,
  502.
- **Outside the trusted network** (PQ35, row 66): a user of this node (anonymous visitors cannot) may also subscribe to a
  filter whose host `trusted_origin` does not accept, at most `MYRIAD_OUTSIDE_FILTERS_PER_USER` (5) of them, counted
  within `MYRIAD_MAX_USER_FILTERS`. The stored entry carries `outside: true`; the release is verified as for any user
  filter (`common/src/subscription.rs::fetch`) and the host's address must be publicly routable unless
  `MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS` is true (`user_filters/address.rs::routable`). The check runs in the outside
  client's own resolver on every address a name resolves to, at each connection (`user_filters/address.rs::client`: no
  redirects, no proxy, no idle connections kept), and on an IP-literal host from the URL; a host that changes its DNS
  answer after the first check therefore reaches no private address. A refusal reads "the filter's host is not at a
  public address" (403) whatever the address, and every failed fetch the same 502, so the answers tell nothing of what
  an address served. Previews and subscriptions that fetch an outside host count against
  `MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR` (20) and `MYRIAD_OUTSIDE_FETCHES_PER_HOUR` (200, the node's); past either,
  429 for a subscription and `subscribable: false` with the reason for a preview. A URL refused from its form or
  host alone counts nothing. An outside
  filter is fetched and applied while its user is not barred, whatever its host's trust. `GET /users/subscriptions` and
  `GET /filters/subscribed?user=` carry `outside` (`{ "used", "cap" }` on `/filters/subscribed`, `true` on the subscriptions), and
  `GET /users/subscriptions/preview` carries `outside` (`{ "used", "cap" }`) for a user and an outside host; without
  `user` (or with a name that is none) such a filter is `subscribable: false`. The maintainer bars a user with
  `POST /users/outside/bar` `{ "user", "barred" }` (204, 400 for an unknown name; kept in `outside-barred.json`) and
  reads `GET /users/outside` (`[{ "user", "filters", "barred" }]`); a barred user's outside filters are paused
  (`paused` names the bar) and new ones refused with 403. Outside filters are applied on this node only: the filters a
  search names to high-trust peers (1.1) never include one (`filters/sent.rs::sent_filters` maps a chosen name only
  to a node filter or to a filter `user_filters::sendable` returns), and peers' answers are cached by the query and the
  filters sent.
- Nothing is sent to a filter host about a query or a page: lookups are local (ARCHITECTURE "Where each filter use acts").
  One signal remains (row 65, 1.1): when a high-trust peer's search names a filter this node does not hold, the node
  fetches it from its host, which so learns that some node uses the filter now; with little traffic the timing hints
  that a search at one of the node's peers used it.

### 1.13 Tags sent to a filter

| | |
|---|---|
| Direction | engine → the filter's maintainer (`<origin>/tags` of the subscription, or of the delegation's holder), when a user submits (`engine/src/local/submit.rs::submit`) or a held tag's 15 s hold ends (`run_holds`, `send_due`); one request per tag. Only an engine forwards (D0068): a filters service takes no tag that a holder of a tagger certificate posts directly |
| Route | `POST /tags` on 29175 (`filters/src/tags.rs::submit`) |
| Request | the body is `common::Tag`: `id` (`page:` or `domain:` id, at most 2,048 bytes, no whitespace), `filter` (the host's name for the filter), `direction` (`belongs` or `does_not_belong`), `day`; optional `certificate` (the user's tagger certificate, with the member's own node certificate attached as `issuer_certificate` when the node is a member, `community/member.rs::own_certificate`) and `signature` (by the tagger key, signed in the browser). Without both, the tag is anonymous and dated the day it is sent. Exactly these fields: any other field, or a second level of `issuer_certificate`, is 400 (`tags.rs::only_tag_fields`). The forwarding envelope is the header signature H of section 0.4 over the exact body (`Myriad-Key`, `Myriad-Signature`; `common::signing::request_headers`), made with the forwarding engine's node key (`submit.rs::send`). The body is unchanged, so the user's own signature stays inside and the vote still counts per issuer (D0055). No stamp or nonce: the tag's own day window (yesterday to tomorrow) bounds a replay, and a resubmission replaces the tagger's vote |
| Answer | status only, empty body; except 409, which has the JSON body `common::TagConflict`: `{"error":"delegated"}` or `{"error":"stale"}` |
| Signing | E (`tag`) by the tagger key; the certificate E by its issuer; H over the body by the forwarding node. The maintainer sees the sending node's address |
| Admitted | per-IP limit `MYRIAD_TAG_RATE_PER_IP` (2/s, burst 20), then `Myriad-Protocol: 1` (another value or none is 426 and nothing is read; D0066), then a valid H signature (no key or signature header, or a signature that does not verify, is 401). The forwarder is trusted as follows (`tags.rs::verify_signer`, `trust`, `known_forwarder`): a signed tag must be forwarded by the node that issued its certificate (`issuer_key`; a user's tag comes from the user's own node), and that node must be an accepted issuer (the maintainer's own node `MYRIAD_MAINTAINER_NODE_KEY` or a `high` pinned entry of `MYRIAD_PEERS`) or show a certificate chain to `MYRIAD_ROOT` (`signing::chain_reaches`); an unsigned tag must come from an accepted issuer, or from a node whose chain a signed tag showed since this service started. A revoked node is refused in both |
| Maintainer's checks (`tags.rs::accept`, `check_target`, `verify_signer`, `trust`, `record_vote`) | filter known and not retired; `day` from yesterday to tomorrow; block filters and `useful` take no `domain:` ids; signed tag: tagger certificate valid today, the signature verifies, the forwarder is its issuer and trusted as above; a tagger key that is a node key known here is refused; revoked tagger or issuer is refused; the vote counts when the certificate is past `MYRIAD_TAG_PROBATION_DAYS` (7); else, or over `MYRIAD_TAG_DOMAIN_CAP` (50 per certificate, domain and day), it is a report |
| Failures | 202 accepted (votes and reports alike); 400 malformed, unknown or retired filter, bad id or day, bad signature, node key as tagger; 401 no valid node signature on the request; 426 another or no `Myriad-Protocol`; 403 forwarder not trusted or not the certificate's issuer, banned tagger, revoked tagger or issuer; 409 with `{"error":"delegated"}`: block filter delegated away; 409 with `{"error":"stale"}`: a resubmission older than the tagger's pending vote; 413 over 20 KiB; 408 slow body; 429 per-IP limit. Since D0068 a tag from a node this service does not trust is refused (403), where it was stored as a report before |
| Engine's reading | 2xx accepted; 409 `stale` rejected and dropped, any other 409 (`delegated`, an unreadable or empty body of an older filters service, an unknown reason) kept and retried like a held tag, the rest of the batch still goes (the tag is rerouted at the next poll when the filter moved to another holder); any other 4xx but 429 and 426 rejected and dropped from the queue; 429, 426, 5xx and transport errors stop the batch and put the rest back, held tags retried 60 s later (`submit.rs::send`, `restore`); 10 s per request; a tag signed under a certificate that is not a user's active one is dropped before sending |

### 1.14 Handover of a block filter (operator driven)

Not automatic between nodes: the operator moves the record by hand with the bearer token of each maintainer port
(`docs/operator.md`, "Handover of a block filter").

| | |
|---|---|
| Export | `GET /filters/{filter}/record` on the old holder's 29176 (`filters/src/handover.rs::export`): `FilterRecord` (filters crate): `filter`, `holder_key`, `day`, `record` (`verdicts`, `reference`, `culls`, `version`), `signature` (E, `filter-record`). 404 unknown filter, 400 a label filter (text bodies) |
| Import | `POST /filters/{filter}/record` on the new holder's 29176 (`handover.rs::import`), same body, `deny_unknown_fields`. 400 (text): another filter, not signed by the `holder_key` it names, this host's own record, a version more than a day ahead, a label filter; 404 filter not in the register; 403 a record whose `holder_key` the delegation in force marks compromised; 500. Answer `{verdicts_taken, verdicts_kept}`. Any other key may sign a record: whether it was the filter's holder is the operator's judgement |
| Then | `engine delegate` at the root (1.8) |

### 1.15 Through the user's browser

- **Subscribe from your node:** the `/filters` page of node A shows a locator `<filter URL>#key=<key>`; `filters.js` and the
  `/subscribe` page let a user carry it to their own node B's `/subscribe`, which previews only after a form token
  of B's own page (`web/src/subscribe.rs::page`, `show`; ARCHITECTURE "Subscribing across sites").
- **Tagger keys:** made and kept in the browser; the browser signs tags (`web/static/js/tagger.js`, `tagging.js`)
  with a certificate its own node issued at `/account` (section 2.4).

## 2 A node's APIs open to the outside

### 2.1 Published ports by deployment

All ports bind `127.0.0.1` on the host unless the table says otherwise. Every service listens on `0.0.0.0` inside its
container.

| Deployment (files) | 8080 web | 29171 index, 29172 crawler, 29173 engine user API | 29174 federation | 29175 filters public, 29176 maintainer |
|---|---|---|---|---|
| `make up` (`docker-compose.yml`) | 127.0.0.1 (8080, 8081, 8082) | 127.0.0.1 (29171 to 29173, 29181 to 29183, 29191 to 29193) | not published; engines reach each other on the compose network `federation` | filters-1 on 127.0.0.1; reachable by every engine on `federation`, 29176 too (token) |
| `make up-node` (+ `compose/node.yml`) | 127.0.0.1, or the LAN address with `WEB_ON_LAN=1` (`WEB_BIND_IP`) | 127.0.0.1 | `LAN_IP:29174` | no filters-1 |
| `make live-demo` (+ `compose/live.yml`) | 127.0.0.1 | 127.0.0.1 | not published; no peers | filters-1 on 127.0.0.1, node network only |
| `make congress-node PLAIN_LAN=1` (+ `compose/live.yml`, `compose/congress.yml`) | `0.0.0.0:8080` (every address) | 127.0.0.1 | `LAN_IP:29174` | no filters-1 |
| `make congress-node TLS_NAME=` (+ `compose/congress-tls.yml`) | 127.0.0.1; Caddy on the host network serves 80 and 443 for `TLS_NAME`, no login (`docker/Caddyfile.congress`) | 127.0.0.1 | `LAN_IP:29174`, not through Caddy (plain HTTP) | no filters-1 |
| `make install ROLE=pi\|strong` (systemd, `systemd/`, `Makefile` `_install-role`) | 127.0.0.1; Caddy serves 80 and 443 for `TLS_NAME`, or plain HTTP on 80 at the LAN address with `PLAIN_LAN=1` (`docker/Caddyfile.congress-fronted`) | 127.0.0.1, never proxied | 127.0.0.1; Caddy answers `https://<TLS_NAME>:29174` (plain `http://<LAN_IP>:29174`) on `LAN_IP` | 127.0.0.1; Caddy answers `:29175` the same way; 29176 on 127.0.0.1 only |
| `make up-hosted` (+ `compose/hosting.yml`) | 127.0.0.1; Caddy publishes 443 with HTTP basic auth (`keys/web/users`) and 80 for ACME (`docker/Caddyfile`) | 127.0.0.1, never proxied | Caddy publishes 29174 (TLS) to engine-1:29174 | Caddy publishes 29175 (TLS) to filters-1:29175; 29176 on 127.0.0.1 only |

Congress host ports move with `CONGRESS_*_PORT` and the rehearsal's offset (`compose/congress.yml`). The engine trusts
`X-Forwarded-For` from the web's fixed address (and from Caddy's in hosting); the web trusts it from the network
gateway behind congress TLS (`compose/congress-tls.yml`).

A peer's URL (`MYRIAD_PEERS`, the root, `MYRIAD_PUBLIC_FILTERS_URL`, subscriptions) is the URL of its Caddy where one
fronts the node: `https://<name>:29174` and `https://<name>:29175`, or `http://<LAN address>:29174` and `:29175` on a private
network; the signed requests and answers are the same over either transport. A service started with
`MYRIAD_REQUIRE_PROXY=true` (web, engine federation, filters public; the systemd congress role) answers **503** with a text
beginning `deployment error` to a request that does not come from a trusted proxy with a real address in
`X-Forwarded-For` (`common/src/limits.rs::ClientPolicy`), before any check below; `/health` is exempt. A request from an
address of `MYRIAD_INTERNAL_CLIENTS` (the node's own services: `127.0.0.1` on systemd, engine-1 for filters-1 in
`compose/hosting.yml`) without `X-Forwarded-For` is internal and passes; with the header it is a visitor's. The compose
congress overlays still publish 29174 and 29175 in plain HTTP and do not set `MYRIAD_REQUIRE_PROXY`; `compose/hosting.yml`
does.

### 2.2 Federation port 29174: what anyone can call

Under the default `MYRIAD_ANSWER_FROM=anyone`, any machine that reaches 29174 with a key of its own passes admission
(0.4). Congress nodes keep that default (`config/congress/*/engine.toml` sets nothing; PQ19).

| Route | Who gets an answer | What it reveals |
|---|---|---|
| `POST /federation/search` | anyone admitted | the public index's top 100 for any query: title, URL, snippet, rank; whether the index fell back to OR; for a request naming filters, which of them the node holds or can fetch (1.1; its subscribed filters are in `/federation/info` anyway); a high-trust signer can make it fetch one filter per 20 s from a host it already trusts |
| `POST /federation/info` | anyone admitted | node key, public page count, hosted filters with their key and URL, subscribed filters with use and metadata, software version, uptime (PQ15); for a member, its node certificate: that the node is a member, the root's key and the certificate's dates (before D0067 the unsigned `GET /federation/certificate` told the same to anyone, without a key) |
| `POST /federation/known` | anyone admitted | which of up to 1,000 page ids the public index holds |
| `POST /federation/certificates` | anyone admitted holding an unused node invite code, only at the root (404 elsewhere), only for their own key | a node certificate; with a valid code, 409 tells that the key was certified as a tagger (the code is checked first, so nothing without one) |
| `POST /federation/revocations` | non-root: 404 to everyone. Root: members with a valid certificate | the revocation list: revoked node keys, tagger key hashes, delegations with holder keys and URLs; with `renew`, a fresh node certificate for the caller's own key |
| `POST /federation/crawl-offer` | high-trust peers only | the node's shared seeds, site hops, bandwidth, index size bound |

### 2.3 Filters public port 29175 (hosted: public; compose: the `federation` network)

| Route | Who | Reveals or does |
|---|---|---|
| `GET /health` | anyone | service name and version; 503 after a poisoning panic |
| `GET /filters` | anyone | the signed filter index: hosted filters, uses, metadata, host key |
| `GET /filters/{filter}/manifest`, `/bloom` | anyone | the release: version, expiry, capacity, and the filter's content in testable form (any candidate id can be checked against the Bloom file; PQ6) |
| `POST /tags` | an engine whose node key the service trusts (per-IP limit first; D0068) | stores a vote or a report (1.13). A request without a valid node signature is 401, so a holder of a tagger certificate cannot post directly and the engine's user rules always apply |

### 2.4 The web on 8080: pages and forms

Every request passes the `Host` guard (localhost-like and single-label names plus `MYRIAD_WEB_HOSTS`, else 421) and
gets the Content-Security-Policy (`web/src/lib.rs::app`); bodies at most 64 KiB (`MAX_FORM_BYTES`), `/submit` 8 KiB.
`POST /tag`, `/allowlist`, `/tags/submit` and `/subscribe` (confirm) share one write limit per client address:
`MYRIAD_WRITE_PER_MINUTE` a minute (default 30, 1 to 100,000), burst a third of it (`web/src/state.rs::search_quota`,
`tagging::within_write_limit`); searches have their own, `MYRIAD_SEARCH_PER_MINUTE` (default 120), the same burst rule;
over either is 429. `/submit` has its own proof-of-work limits (below). Routes from `web/src/routes.rs::router`.

| Route | Method | Who | Guard | Reveals or does |
|---|---|---|---|---|
| `/`, `/search` | GET | anyone | a search started from another site runs local only; `first=local` (added by `static/js/search.js`) asks the engine for local results alone, `first=peers` for the full page, which the engine gets as `follow_up=true` and logs apart from searches | results; each peer's URL, trust and outcome for this query for logged-in users, the maintainer or `MYRIAD_PEERS_SHOWN_TO=everyone`, else "N peers, M answering" (`web/src/search.rs`, `templates/search/results.html`; section 4.8); stats strip (pages, peers by trust, filters, community nodes, eligible voters, from the engine's `/stats`) |
| `/tag`, `/allowlist` | POST | anyone | CSRF token (form or `X-CSRF-Token`), write limit | a local override and a queued tag for the caller; the allowlist is node-wide (PQ16) |
| `/tags`, `/tags/queue`, `/tags/consent` | GET | the caller | visitor cookie or session | the caller's own queue and consent |
| `/tags/submit` | POST | the caller | CSRF | sends the caller's queue to a maintainer (1.13) |
| `/account` | GET | anyone | | the issuer key, whether key storage is offered |
| `/account/{register,login,storage,recertify,password,logout}` | POST | anyone | CSRF header; engine's per-name (10 a minute per name and address) and per-address limits (`MYRIAD_ACCOUNT_PER_MINUTE`, default 30, at the engine, 429; `users/checks.rs::address_limit`, `name_limit`) | relayed to the engine's `/users/*` with only the fields of that action (`web/src/account.rs::account`); `logout` is the web's own, nothing is sent; register needs an invite code |
| `/certificates` | GET | anyone | | 308 to `/account` |
| `/filters` | GET | anyone | | subscribed filters with titles, criteria, key fingerprints and locators |
| `/filters/unsubscribe` | POST | logged-in user | CSRF | drops the user's subscription |
| `/subscribe`, `/subscribe/show` | GET, POST | anyone; confirm needs a login | form token of this node's own page before any fetch; previews 20 a minute after 5 per address | the engine fetches the host's index for the preview (1.11) |
| `/peers` | GET | details for logged-in users, the maintainer, or everyone with `MYRIAD_PEERS_SHOWN_TO=everyone` (congress); else "N peers, M answering" | | peers' URLs, trust, weight, suspension, last outcome, last info |
| `/display`, `/display/data` | GET | anyone | 2 s cache | public crawl figures and its last 20 page titles; peer rows only when peers are visible as above |
| `/about` | GET | anyone | | the operator's links when set, and `MYRIAD_ABOUT_HTML` in place of the built-in description |
| `/images/{name}` | GET | anyone | only the image names read from `MYRIAD_IMAGES_DIR` at startup | the operator's images |
| `/submit` | GET, POST | anyone | signed, address-bound proof of work (19 bits, more for an address that submitted within 2 min), 3 an hour per address and 50 a day per node (`MYRIAD_SUBMIT_*`, `web/src/submit.rs::Submissions::answer`) | volunteers a URL to the crawler's `POST /seeds` |
| `/maintainer`, `/maintainer/login`, `/maintainer/logout`, `/maintainer/seeds/remove`, `/maintainer/outside/bar`, `/maintainer/adopt`, `/maintainer/labels`, `/maintainer/labels/new`, `/maintainer/labels/{name}/edit`, `/maintainer/labels/{name}/{action}` | GET, POST | the maintainer | token login, 10 tries a minute per address, session cookie; POSTs also CSRF | dashboard; seed removal (`DELETE /seeds`; with `delete_pages=yes` only after a confirmation page, `confirm=yes`); bar a user from filters outside the trusted network or lift the bar (`POST /users/outside/bar` at the engine, 1.12); adopt a block filter (`POST /community/adopt` at the engine, 1.8); labels on node 1's filters service |
| `/health`, `/static/*`, `/favicon.ico` | GET | anyone | | version; the embedded assets; the icon (`/favicon.ico` and `/static/favicon.svg` serve the same SVG) |

**Pages of a search** (row 74). The engine's `GET /search` (user API, section 3) takes `page=N`, from 1 (absent: 1; 0 or
no number: 400), with `limit` results a page (default 20, at most 100). It answers `page` (the page served) and
`has_next` (another page holds results within the deepest page), both in `common::SearchResponse`. The first page
always searches and merges anew, as deep as a peer answers (`federation::MAX_RESULTS`, 100) and keeps that merged
ranking in memory for 300 s, at most 100 rankings (`engine/src/search/pages.rs`: `DEPTH`, `TTL`, `MAX_RANKINGS`),
keyed by query, user, switches, favor and disfavor choice and page size; a later page is cut from it, so neither the
index nor a peer is asked again and page 2 continues page 1. Its labels and blocked marks are read again, so a tag made
meanwhile shows. A later page without a held ranking (expired, or never asked) searches and merges anew. The
deepest page holds result 100 (page 5 at 20 a page); a page past it, or past the last result, is an empty answer
with `has_next` false, and past the deepest page nothing is searched. The low-trust section comes with the first page
only (`peers/merge.rs::merge_deep`). Each page is a request to the web's `/search`, so it counts against
`MYRIAD_SEARCH_PER_MINUTE` like a search. Federation requests are unchanged: a peer answers up to 100 results once.

## 3 Inside a node (service to service)

None of these routes checks who calls: they rely on network placement (each node's own compose network, ports on
`127.0.0.1`), plus a `Host` guard and a cross-site guard on the engine's user API (`engine/src/routes.rs::user_router`,
`same_origin_only`). The web names the logged-in user to the engine in a `user` field or parameter; the engine
believes it. In compose, every engine's 29173 and filters-1's 29176 are also reachable from the shared `federation`
network (ARCHITECTURE "Known gaps").

| Caller → callee | Routes | Purpose |
|---|---|---|
| web → engine 29173 | `GET /search`, `/defaults`, `/stats`, `/peers`, `/filters/subscribed`, `/filters`, `/filters/holders`, `/community/status`, `/users`, `/tags/pending`, `/users/subscriptions`, `/users/subscriptions/preview`, `/users/outside`; `POST /tags`, `/tags/submit`, `/allowlist`, `/users/{register,login,storage,recertify,password}`, `/users/subscriptions`, `/users/subscriptions/remove`, `/users/outside/bar` (`{ "user", "barred" }`, 1.12), `/community/adopt` (`{ "filter" }`, 1.8) | everything the pages show and do; the client address goes along in `X-Forwarded-For` (`web/src/client.rs::forward_client`) |
| web → crawler 29172 | `GET /status` (also `disk_free_bytes` of the crawler's data directory; `public.domains`: `fetched`, `ingested` and `origin` (`seed`, `volunteered`, `outside`) by registrable domain, the 200 most fetched, with `domain_count` and `seed_fetched` over all; `dropped`: `queue_full` and `host_share` links since start; `public.recent` leaves out pages a block release holds by page or domain at the time of the request, `crawler/src/crawl.rs::status`), `POST /seeds` `{url}` (202, 400, 503), `GET /seeds`, `DELETE /seeds` `{url, delete_pages?}` | display, dashboard, volunteered sites. `DELETE /seeds` answers 204, 404 (not a volunteered seed); with `delete_pages: true` the crawler also has the index delete every page of the seed's registrable domain (`POST /delete` `{"domains":[id]}`): 400 when the URL has no domain (nothing changed), 502 when the index fails (the seed is already forgotten) (`crawler/src/seeds.rs::remove_seed`) |
| web → filters 29176 (node 1) | `GET /filters/all`, `POST /filters`, `POST /filters/{filter}/retire`, `/reopen`, `PUT /filters/{filter}/meta`, `GET /community/revoked-pins`, bearer token | the dashboard's Labels panel |
| operator, tests → filters 29176, the routes the dashboard does not call (4.6) | `PUT /filters/{filter}/reference`, `GET /filters/{filter}/entries`, `GET`/`POST /filters/{filter}/record` (1.14), `PUT /taggers`, `POST /bans`, `GET /review`, `POST /review/dismiss`, `/review/accept`, `POST /reopen`, `POST /release`; `GET /health` needs no token (`filters/src/routes.rs::maintainer_router`) | the rest of the maintainer port |
| crawler → filters 29176 (`MYRIAD_FILTERS_MAINTAINER_URL`) | `POST /classifier/{filter}` `{ "id": "page:…" }` (8 KiB), bearer classifier token (`filters/src/classifier.rs::add`): 204, 400 not a labelable page id, 401 (also the maintainer token), 403 a filter not in `MYRIAD_CLASSIFIER_FILTERS` or a block filter, 404 no such or a retired filter, 409 the filter holds 100,000 such entries | a classifier's labels (D0117) |
| engine → index 29171 | `GET /search?q&limit&favor&disfavor&local` (100 hits, favored before not favored, then by score: a page's factor is the favor multiplier for each filter in a favor role holding it times the disfavor multiplier for each in a disfavor role, the roles being the comma-separated `favor` and `disfavor` names when either parameter is present, else the label filters' default roles (`default_role` in `GET /filters`); favored means a factor above 1, `index/src/store/search.rs::top_ranked`; a favor and the host's slop penalty `(1 − p)^share` cancel, so such a page ranks as if neither applied and its result carries `slop_host: true`, which the engine keeps in its own `/search` answer only where it cancelled a favor, `index/src/ranking.rs::net`; the engine sets `local=true` on its own user's search only, never on a peer's `POST /federation/search`, so the user's search may use the reserved slots; the index answers 503 when none is free, `index/src/search.rs`; with a choice, `unheld` names the chosen filters the index holds no release of, sorted, which the engine reports to a peer as `not_in_index`, 1.1), `GET /stats` (`pages`, `free_bytes`: free space of the index's data directory, absent when unreadable; the engine relays it as `index_free_bytes` in its own `/stats` for the dashboard's disk warning, `common/src/disk.rs::free_bytes`; `filters`: each filter the public index holds as terms, row 64, as `common::FilterTerms` `{holder_key, filter, version, source` (`ids` or `filter`)`, applied, pages` (committed pages carrying the term)`, domains` (`domain:` entries, applied at query time)`}`, absent when none, `index/src/store/filters.rs::filter_terms`; the engine reads the answer within 64 KiB), `POST /pages/known` | search, page counts, disk space, evidence |
| engine → crawler 29172 | `POST /verify` (`common::VerifyRequest` → `VerifyOutcome`) | re-fetch check of a peer result |
| crawler → index 29171 | `POST /documents`, `POST /private/documents` (`common::IngestDocument`, 8 MiB), `POST /delete` (`DeleteRequest`), `GET /pages?crawled_before=` (`PageRecord`), `PUT`/`GET /slop-counts` (`SlopCount`) | ingest, purge, revisits, slop shares |
| crawler → engine 29173 | `GET /filters` (`common::FilterSet`, read within 128 MiB by `common/src/subscription.rs::poll_local`), `GET /filters/{filter}/bloom`; `POST /crawl/share` (`CrawlOffer` → `CrawlShare`, every 30 s) | block filters; its share of the shared seeds |
| index → engine 29173 | `GET /filters` and `GET /filters/{filter}/bloom` (`index/src/engine_filters.rs::follow_engine`; each filter read within the length its manifest declares, `common/src/releases.rs::check_declared_size`). Each `SubscribedRelease` also carries `holder_key` (the subscription's key, unpadded base64url) and `in_index` (true for a favor, disfavor or label filter of the node's own filters service, the key of its hosted index at `MYRIAD_HOSTED_FILTERS_URL`, or a configured one of the filters service a high-trust peer names as `filters_key` at `filters_url`; `engine/src/filters/endpoints.rs::in_index`); both are left out when unset or false, so an earlier index ignores them and an earlier engine marks nothing (row 64). The filters the engine keeps for peers' searches (1.1) are in the set too, as use `label` with `local_name` `peer.<key>.<name>`, no `holder_key` and never `in_index`, and their files at `GET /filters/peer.<key>.<name>/bloom` (`filters/endpoints.rs::filter_set`, `bloom`) | favor, disfavor, label filters; a new block release purges the public index; the filters held as terms |
| filters → engine 29173 | `GET /revocations` (`MYRIAD_REVOCATIONS_URL`), `POST /evidence` (`MYRIAD_EVIDENCE_ENGINE_URL`, `common::EvidenceRequest` `{ids, exclude}` → `Evidence` `{known, by}`) | root's revocation list; verdict evidence |
| filters → index 29171 | `PUT /own-filters` (`MYRIAD_INDEX_URL`, `common::OwnFilters` `{key` (the filters key, unpadded base64url)`, filters: [{filter, version, ids}]}`: every label-tier filter released by this run with its `page:` and `domain:` entries, after each release; 204 once kept in `own-filters.json`, 400 for a key that does not decode; 64 MiB; `index/src/own_filters.rs::put_own_filters`, `filters/src/release.rs::run_blocking`) | the node's own filters held exactly as terms (row 64); a failure is logged and the next release sends again |
| filters → crawler 29172 | `POST /verify` with `exists: true` (`MYRIAD_EVIDENCE_CRAWLER_URL`) | a cull's sample fetch |
| shinigami-labels → index, filters 29176 | `GET /pages`, `PUT /filters/{filter}/reference` | live demo reference sets (`testbed/src/shinigami_labels.rs`) |
| nobody in production → index | `GET /private/search` | the private index has no reader but tests and an operator on the host's 127.0.0.1:29171 |

## 4 Judging the complexity

The protocol works and is careful about bounds, replay and logging. It has grown one route at a time, and the
seams show in seven places.

### 4.1 Overlapping endpoints

- **Two ways to ask a node about itself** (three before D0067): `POST /federation/info` (signed, nonce-bound, open; it
  carries a member's certificate since D0067, which removed the unsigned `GET /federation/certificate`) and `POST
  /federation/crawl-offer` (signed, high trust only). Crawl-offer stays separate by the maintainer's decision (row 44: the
  announcement is not in the public info).
- **Two member routes with one body and one admission** (fixed by D0067): `/federation/renew` and
  `/federation/revocations` both took `MemberRequest` through `admit_member`; the renewal now rides on the revocation
  poll (`renew: true`) and `/federation/renew` is gone.
- **Two issuance routes for node certificates** (`/federation/certificates` for joining,
  `/federation/revocations` with `renew` for renewing, since D0067) and **two for tagger certificates** (`/users/register` and `/users/recertify` on the
  user API, used by the web). The tagger role on `/federation/certificates` was the unused third; D0068 removed it.
- **Three layers for "which page ids exist":** index `POST /pages/known`, engine `POST /evidence` (user API) and
  `POST /federation/known`. The filters service's second configuration, `MYRIAD_EVIDENCE_INDEX_URL` straight to the
  index, went with D0055; `MYRIAD_EVIDENCE_ENGINE_URL` is the one path. A leftover `MYRIAD_EVIDENCE_INDEX_URL` stops the
  filters service at startup, naming its successor (`filters/src/config.rs`).

### 4.2 Signing schemes and stamps

- **Two schemes for node-to-node signatures** (0.2). Scheme H signs bare body bytes with no kind and no route, so a
  signed body is valid on every route that parses it: a `Stamp` signed for `/federation/info` passes at
  `/federation/crawl-offer` (a `MemberRequest` signed for `/federation/revocations` passed at `/federation/renew`
  until D0067 removed that route).
  The nonce store is shared, so each body is used once. Practical risk is low (it needs a party on the path, which over
  plain HTTP reads everything anyway), but scheme E solved exactly this with its `myriad <kind> v1` line.
- **The stamp was not one type on the wire** (D0067, built 2026-10-29): `Stamp` now lives in `common` and
  `CertificateRequest` embeds it, so joins carry `to` like every other request. `FederationRequest` still repeats the
  fields (same JSON).
- **Answer self-identification differs:** `NodeInfo` and `OfferAnswer` carry the answering `key`, `FederationAnswer`
  and `KnownAnswer` do not; the header key is authoritative in all four.
- **Answers of the member routes and the certificate routes are not header-signed** (their bodies are scheme E); the
  410 is the only refusal with a signed body.
- **Freshness differs per signed object:** revocation lists and manifests carry rising versions and are refused
  when older; `FilterIndex` has only `day`, which nobody checks, so an older index served again is taken; the sibling
  certificate is not bound to a request.

### 4.3 Error shapes

**The rule** (D0067, built 2026-10-29, run 2026-10-29e): one refusal shape per port.

| Port | Refusals |
|---|---|
| 29174 federation | status only, empty body, admission and handlers alike; the signed 410 (`RevokedAnswer`, 1.7) is the one exception |
| 29175 filters public | status only (`POST /tags`, a release of an unknown filter); the one exception is `POST /tags`'s 409, with the JSON `common::TagConflict` `{"error":"delegated"}` or `{"error":"stale"}` (`filters/src/tags.rs::submit`) |
| 29173 engine user API | status and a plain-text reason |
| 29176 filters maintainer | status and a plain-text reason (`maintainer.rs::NO_SUCH_FILTER`, `FAILED`; the 401 too) |
| 29172 crawler | status and a plain-text reason (`DELETE /seeds` 404, 400 and 502 with `delete_pages`, `/verify` 500, the cross-site 403) |

Answers that are not refusals keep their own shape: `/health` 503 with its JSON on every port, 202 and 204 empty.
The listeners' own refusals before any handler (413 over the body limit, 408 for a slow body,
`common/src/limits.rs::limit_body`) are status only on every port; the `Host` guard's 421 carries "unexpected Host
header" wherever it runs. A 500 names no cause ("the engine failed", "the filters service failed"); the cause is
logged.

What changed with D0067:

- "Only the root does this" is 404 everywhere: on `/federation/revocations` (and the `/federation/renew` D0067 later
  removed; before admission, as before) and now on `/federation/certificates` (first after admission; was 403).
- `/federation/search`'s 400 for a query over 8,192 bytes is empty (was a text); the user API's search keeps the text.
- `POST /evidence` (user API) and `POST /federation/known` (federation) answer the same 400 for the same check
  (`acceptable`), each in its port's shape: with the text "ids: at most 1000 of at most 2048 bytes", and empty.
- Bare statuses on the user API gained texts: the cross-site 403, `search` 400 for a bad switch and 502 (index and
  every peer silent), `/filters/{filter}/bloom`
  404, `GET /revocations` 404 and 500, the users' subscriptions' 500s, the tag and allowlist writes' 500. The web
  shows an engine's 4xx text where it showed "The engine answered …" before (`web/src/notice.rs::engine_message`,
  `subscribe.rs::reason`, `search.rs::query_engine`); no status changed on the user API.
- The joining node explains each status (`member.rs::from_root`): 404 "not the root", 421 "has another key", 403 on
  a join "the code is unknown, used or not a node invite, or this key is revoked", 403 on a renewal "the
  certificate is not the root's, or expired"; a revoked member's renewal gets the signed 410. `Held::refused` now says
  what sets it (a verified 410).

Still different by design: 421 means "unexpected Host" on the user API and the web (`common/src/local_host.rs`) and
"bound to another key" on the federation port. The engine reads the 409 of a filters service as a JSON reason (1.13);
every other body on 29175 stays unread, and a 409 from an older filters service has none.

### 4.4 Versioning

**Built** 2026-10-30 (run 2026-10-29f, lane B; the maintainer's answer, row 54: the full version, starting at 1 with the
rename). Before it there was no protocol version on the wire, and a peer on an incompatible build showed only as 400,
401 or `bad_signature`.

**The wire.** The protocol has one number, its major, `common::signing::PROTOCOL` (1).

- `Myriad-Protocol: 1` is sent on every request that carries the header signature (`signing::request_headers`: the
  federation requests, the root requests of join, renewal and the revocation poll, and the tags an engine forwards to a
  filters service) and on every answer of the federation port (`federation::announce_protocol`, a layer over the whole
  router, so refusals and the listener's own 413 and 408 carry it too). The header is not signed, like the rest of
  the envelope's framing; a path that strips or changes it can only make a peer look incompatible, which it could do
  by dropping the request.
- `NodeInfo.protocol` (`/federation/info`) says the same in the body, which the signature covers; 0 when absent. It is
  for readers and the pages; the header decides.
- Every other version marker stays: the `v1` in scheme E's kind line, the `myriad filter-record v1` line, the web's `v1.`
  challenge prefix. They version one object each, not the exchange.

**What each side does.**

| | Same major (`1`) | Another value | No header |
|---|---|---|---|
| Receiver of a federation request (`admit`, check 2) | goes on | 426, empty body, nothing read, no nonce used | 426, as another value |
| Receiver of a forwarded tag (filters service, `POST /tags`) | goes on | 426, logged at warn; the engine keeps the tag queued and retries (`submit.rs::send`) | 426, as another value |
| Asker, on any answer (`peers/http.rs::signed_request`) | reads it | `Refused::Incompatible(text)`, body unread, whatever the status | an answer (2xx) or a 426 is `Incompatible("none")`; any other status without the header (a proxy's 502) stays that status |

An incompatible answer is `PeerOutcome::Incompatible` ("incompatible"), recorded for the peer whether a search or the
info poll found it (`peers/peer_state.rs::note_protocol`), with what the peer announced (the header text, cut to 16
printable characters, or `none`) as `incompatible` on the engine's `GET /peers`. The web's `/peers` shows it as the
state tag with "Incompatible: the peer announces protocol 2, this node speaks 1"; the maintainer dashboard shows
"incompatible (announces protocol 2, this node speaks 1)". The mark clears when the peer answers with the same major.
A peer asked by a search is not asked less often for being incompatible; nothing is saved from its answer, so a low
peer's key is not saved either.

**A missing header is incompatible.** Chosen unattended on 2026-10-30 with the rename: every node is recreated for it
(the key headers changed name, so no node of before the rename could talk to one after it anyway), so a missing header
can only be a tool, a proxy or a build that predates the number, none of which this node can read safely. The
alternative, treating a missing header as protocol 1 for a transition, would let a node on a future incompatible build
that forgets the header pass as compatible; it is open to anyone who wants it later by changing
`signing::same_protocol` and the asker's rule in one place.

**Protocol 1 is a draft.** Decided by the maintainer on 2026-10-30: every change goes into protocol 1, and nothing raises
the number before a community of contributors has reviewed the protocol draft and signed it off. That sign-off is
the feature freeze of protocol 1. Until then nodes of different builds can be incompatible inside protocol 1, and all
nodes of a community are recreated together. The rules below apply from the freeze on. Changed in place so far:
- the search's filters in `POST /federation/search` (row 65, 1.1), optional fields both ways that an earlier build
  ignores;
- the removal of the hash list and `hashes_sha256` from the release manifest (row 69, 1.10): an earlier manifest fails a
  new subscriber's signature check;
- the cascade, `levels` in a block release's manifest (row 70, 1.10): an earlier build re-serialises it without them and
  fails the signature check.

**Evolution rules.**

1. The major rises only for a change an old reader would misread or an old writer could not satisfy: a changed meaning
   or type of an existing field, a field a reader must understand to act safely, a changed signing scheme or admission
   rule (row 57's route-bound header signatures would be one), a route removed or its status contract changed. A new
   optional field, a new route or a new value of a field readers ignore does not.
2. Readers are tolerant: serde ignores unknown fields, and a node ignores a header or field it does not know. Writers
   put only fields every reader of the same major may ignore.
3. Two readers are strict by design, and a field added to what they read is a major change: the filters service's
   `POST /tags` refuses any field outside D0007's list (`tags.rs::only_tag_fields`), and `FilterRecord` denies unknown
   fields. A field added to `Tag` therefore raises the number, which the filters service reports as 426 where it used to
   be an unexplained 400.
4. A node speaks one major. After a rise, nodes of the two majors show each other as incompatible and exchange
   nothing; a transition needs every node of a community to upgrade at once, which the root's operator announces. No
   negotiation, no list of supported majors: a node that must speak both runs two builds.
5. A rise is a decision (D id), listed here with the row that causes it.

**Not covered.** The filters service's public GETs, the user API and the crawler's routes carry no header: they are the
node's own services, upgraded together with the engine. The root's answers to a member (join, renewal, revocations) are
checked by the member's own rules (scheme E); a root on another major answers 426 to the member, which `engine join`
explains ("the root speaks another protocol version than this node") and the poll logs as a refusal.

### 4.5 Duplicated types and rules

- **Wire types outside `common`:** `FilterRecord` (filters); `Holder` (engine `/filters/holders`). `Stamp`,
  `MemberRequest`, `KnownRequest`, `KnownAnswer`, `EvidenceRequest` and `Evidence` moved to `common::federation` with
  D0067, and the filters service's private copies `Ask` and `Answer` are gone.
- **The `MYRIAD_PEERS` parser twice** (fixed by D0067, 2026-10-29): the engine's and the filters service's copies had
  diverged, the filters copy refusing `community` entries while compose gives filters-1 the same value as engine-1
  (`MYRIAD_PEERS: ${MYRIAD_PEERS_1}`). Both now call `common/src/peers.rs::parse_peers`; the filters service takes the
  keys of `high` entries (`filters/src/config.rs::accepted_issuers`).
- **The delegation rule three times** (fixed by D0067): now `common::community::holder` (1.8).
- **The subscription parser twice** (fixed by D0067): `common`'s refused a filter name used twice; the engine's wrapper
  called it per entry and refused a URL used twice instead, so the common rule never fired for the engine. The wrapper
  is gone and `common`'s parser refuses the same URL twice.
- **`FilterRecord`'s preamble by hand** (fixed by D0067): it signs through `common::signed_bytes`; a unit test pins the
  bytes (`filters/src/handover/tests.rs`), so records signed before still verify. The type itself stays in the filters
  service, its only user.
- **Signing a header-signed answer twice** (fixed by D0067): `evidence::known` now answers through `federation::signed`.
- **The signed-request client four times** (fixed by D0067): `peers/fan_out.rs::request`, `peers/info.rs::request_info`,
  `shares/exchange.rs::ask` and `evidence.rs::ask_peer` each built a stamp, signed, posted, read a capped body and
  checked the header key and the nonce. All four now call `peers/http.rs::signed_request`. `community/member.rs::from_root`
  and `poll.rs::refresh` still do it on their own for the root, since their answers are scheme E bodies without a
  header signature.
- **Bounded body readers six times** (fixed by D0067): `read_capped` and `read_answer` in `peers/http.rs` (both gone), the loop in
  `metadata::fetch`, `common/src/subscription.rs::get_bounded`, the loop in `crawler/src/crawl/share.rs::poll_share`,
  and `filters/src/evidence.rs::read_json`, plus two more found while fixing it (`crawler/src/crawl/revisit.rs::index_json`,
  `web/src/poll.rs::poll_request`). All read through `common::limits::read_bounded` now (refused unread when the
  stated length is over the bound, else as soon as the bytes pass it). The crawler's page fetch keeps its own loop
  (`crawl/fetch.rs`: pages, not answers, under the crawl's own timing).
- **Id forms:** `page:<id>` in tags, filters and overrides; bare ids in `/pages/known`, `/federation/known` and
  `/evidence`; the filters service strips and re-adds the prefix (`filters/src/evidence.rs`).

### 4.6 Endpoints nobody calls in a shipped configuration

| Route | Callers | Note |
|---|---|---|
| `POST /federation/known`, engine `POST /evidence` | unit tests; container test `tests/evidence.rs` (written, not run, not in `make feature-test` yet) | no deployment sets `MYRIAD_EVIDENCE_ENGINE_URL` or `_CRAWLER_URL` yet (enabling waits for the maintainer); the compose test nodes cannot and the congress runs no filters service |
| `NodeInfo.certificate` (the sibling check, D0067) | unit tests (`community/tests.rs`) | only with `community` peer entries, which no compose file or Makefile target writes |
| filters 29176 `PUT /taggers`, `POST /bans`, `GET /review`, `POST /review/dismiss`, `/review/accept`, `POST /reopen`, `POST /release`, `GET /filters/{filter}/entries` | tests and `curl` | no dashboard control; `docs/operator.md` ("Maintainer routes without a dashboard control", D0067) names them with a `curl` line each, so the review queue of D0013 is reachable by hand but still has no dashboard panel |
| index `GET /private/search` | tests | no service reads the private index (by design, D0002); only an operator on the host can |

### 4.7 Admission checks done differently

| Question | Answered in | Differences |
|---|---|---|
| Is peer `i` high trust now? | `peers/peer_state.rs::high_trust_now` (D0067), used by evidence, both sides of the crawl offers and `user_filters/checks.rs::trusted_origin`; `peers::trust` alone still decides fan-out, weights and the `/peers` view | fixed by D0067: before it, shares skipped suspended peers, while evidence and users' filter trust did not |
| Is an issuer accepted? | filters `accepted_issuers` (its own `MYRIAD_PEERS` high keys and `MYRIAD_MAINTAINER_NODE_KEY`) or `chain_reaches` | a community peer that is high trust at the engine is not an accepted issuer at the filters service unless its chain reaches the root, which it does by construction; harmless today, but two notions of "trusted node" |
| Root-only routes | `admit_member` (404 before admission) vs `issuer::certificates` (404 first after admission, since the role is in the body) | the same status since D0067 (4.3) |
| Is the caller allowed at all? | `admit` everywhere on `POST /federation/*` (the per-IP-only `GET /federation/certificate` went with D0067); nothing on 29175 but the per-IP tag limit | expected, but undocumented until now |
| Per-key budget | one bucket per key for every route | info every 60 s, crawl offers every 30 s, evidence batches and searches all draw on 2/s, burst 10, at each peer. Whether a release build with many evidence batches turns a peer's user searches into 429 was not measured (**unverified**) |

### 4.8 Other findings while checking

1. **Peer URLs on the results page.** `MYRIAD_PEERS_SHOWN_TO=users` (the default) hides peer URLs and trust on
   `/peers` and `/display`, but every search answer lists each configured peer's URL, trust and outcome to any
   visitor (`web/src/search.rs::split_peers`, `templates/search/peer.html`). D0004 asks to "show which peers
   received the query", so this may be intended; PQ14's "Today" text predates the gate and is stale. Needs the maintainer. Since run 2026-10-29e the results page follows the
   gate too (decision 19's recommendation, built unasked; revert by dropping `peers_summary` in `search.rs`).
2. **The hosted node announced an internal filters URL** (fixed by D0067). `/federation/info`'s `filters_url` was
   `MYRIAD_HOSTED_FILTERS_URL`, which compose sets to `http://filters-1:29175` (`docker-compose.yml`). A peer on another
   machine could not reach it, and its users' subscriptions to the hosted node's filters were refused by
   `trusted_origin`, which wants that exact origin. `compose/hosting.yml` now sets `MYRIAD_PUBLIC_FILTERS_URL` to
   `https://${MYRIAD_PUBLIC_NAME}:${HOSTING_FILTERS_PORT:-29175}`, which `/federation/info` announces instead (checked
   with `docker compose config` and a unit test; not run in containers).
3. **The filters service refused `community` peer entries** (4.5): a startup failure waiting for the first community
   peer on node 1. Fixed by D0067; a unit test starts the filters configuration with a `community` entry.
4. **Stale comments** (fixed by D0067): `common::RevocationList` said `GET /federation/revocations`; `Held::refused`
   said 403 (4.3); the hosted Caddyfile's body sizes now name 20,480 for `POST /tags` and the exception of
   `/federation/known`'s evidence batches (up to 2,621,440, sent by no deployment). Whether Caddy's `request_buffers`
   refuses or streams a larger body was not checked (**unverified**).
5. **Tags need not pass through an engine.** The engine's rule "only tags signed under a user's active certificate
   leave" is the client's; the filters service enforces certificate validity, issuer trust, probation, caps and
   revocation, not the user layer (suspension, one new key a day). With `/federation/certificates` open for the
   tagger role, a printed tagger invite code can also be redeemed over 29174 for a certificate tied to no user.
   Fixed by D0068: the tagger role is gone from that route, and a filters service takes tags only from engines.

## 5 Proposed simplifications

Each is sized for one agent and independent of the others unless stated. Those marked **Built** are in the tree. "ADR" marks a change to a
decided wire format, which needs the maintainer.

### P-1 One signed-request client in the engine

**Built** 2026-10-29 (run 2026-10-29e). `peers/http.rs::signed_request` builds the stamp with `to`, signs, posts to
`endpoint.join(route)`, reads at most the caller's limit, and checks the header signature, the answer type, the
nonce, a `key` the answer names (`NodeInfo`, `OfferAnswer`) against the signer, and the signer against the expected
key; it returns a `Refused` reason the caller maps and logs. Search keeps its outcomes, its 421 mapping and trust on
first use; info and crawl offers log unreachable peers and refusal statuses at debug, bad answers at warn, as before.
`evidence::known` answers through `federation::signed`. The engine's re-export of `common::Stamp` is gone; every
module imports it from `common`. One check is new for search: an answer that names a `key` other than its signer's
is a `key_mismatch` (`FederationAnswer` has no such field, so no current build sends one).

- **What:** a helper in `engine/src/federation.rs` (or `peers/http.rs`): build the stamp with `to`, sign, post to
  `endpoint.join(route)`, read a capped body, check the header key against the expected key and the nonce, parse.
  Used by `fan_out::request`, `info::request_info`, `shares::exchange::ask`, `evidence::ask_peer`; `evidence::known`
  answers through `federation::signed`. Trust on first use and the 421 mapping stay in `fan_out`.
- **Why:** four copies of the security-relevant client checks (4.5); a fix to one does not reach the others.
- **Cost:** about 150 lines removed; existing tests cover the behaviour. **Risk:** low; the search path's outcomes
  (`key_mismatch` versus `error`) must stay as they are. **Size:** small to medium.

### P-2 Federation wire types into `common`

**Built** 2026-10-29. The JSON of every moved type is unchanged (a unit test pins the flat stamp fields and the old
join body). The one addition, `to` on a join, is compatible both ways: a root of the earlier build already enforces a
`to` it finds, because `admit` parses every body as a `Stamp` too (so "an old root ignores `to`" below was wrong), and
a member of the earlier build sends none, which `to`'s default still accepts. The engine's modules import
`common::Stamp` directly (the re-export in the engine's federation module went with P-1).

- **What:** move `Stamp`, `MemberRequest`, `KnownRequest`, `KnownAnswer`, `EvidenceRequest`, `Evidence` to
  `common::federation`; the lists service uses them instead of its `Ask` and `Answer`; `CertificateRequest` embeds the
  stamp (`#[serde(flatten)]`) and so gains the optional `to`, which `engine join` sets to `MYRIAD_ROOT`'s key.
- **Why:** CLAUDE.md puts wire types in `common`; one stamp type; joins bound to the root like every other request.
- **Cost:** moves and imports; the JSON stays the same except the optional `to`. **Risk:** low; an old root ignores
  `to`. **Size:** small.

### P-3 One `MYRIAD_PEERS` parser, in `common` (fixes a startup failure)

**Built** 2026-10-29 (`common::peers::parse_peers`, `ConfiguredPeer`). The lists service now also refuses what the
engine always refused: a URL listed twice, a URL that does not parse, a scheme other than http and https.

- **What:** `common::peers::parse_peers` returning url, trust, key and the community flag; the engine and the lists
  service both use it; the lists service takes the keys of `high` entries and ignores `low` and `community`.
- **Why:** 4.5 and 4.8 point 3: the copies diverged, and the lists copy would stop lists-1 on the first community peer.
- **Cost:** small; a test with a community entry in lists' config. **Risk:** low. **Size:** small.

### P-4 One copy of the shared rules

**Built** 2026-10-29 (run 2026-10-29e). `common::community::holder` (the delegation rule), `common`'s
`parse_subscriptions` with the engine's URL rule (the engine's wrapper is gone), `ListRecord` through
`common::signed_bytes` (bytes pinned by `lists::handover::tests::a_records_signed_bytes_stay_as_earlier_builds_signed_them`,
green before and after), and `common::limits::read_bounded` for the seven readers left (4.5; `read_answer` had gone
with P-1). Behaviour unchanged apart from
two details: the engine's readers now refuse a stated length over the bound before reading, and an oversized answer
reads "answer larger than N bytes" everywhere.

- **What:** the delegation rule as one function in `common::community` used by the engine and the lists service; one
  subscription parser (keep the engine's URL rule, drop the dead name rule or the wrapper); `ListRecord` signed with
  `common`'s `signed_bytes` (made `pub`); one bounded reader in `common` replacing the six of 4.5.
- **Why:** three copies of the holder rule and six bounded readers drift silently.
- **Cost:** medium, many small call-site changes. **Risk:** low; `ListRecord`'s bytes must stay identical (same
  preamble), or old records stop verifying. **Size:** medium.

### P-5 One "high trust now" function

**Built** 2026-10-29 (run 2026-10-29e). `peers/peer_state.rs::high_trust_now` replaces `is_high_trust_key` and
`shares/mod.rs`'s own filter; evidence, the crawl-offer exchange and route, and `trusted_origin` call it. Two
behaviour changes, both intended: evidence no longer asks a suspended peer, and a suspended peer's `lists_url` no
longer makes its lists subscribable for new subscriptions (existing ones are kept). Unit tests:
`evidence::tests::evidence_counts_this_node_and_high_peers_not_the_excluded_issuers`,
`user_lists::tests::a_lists_host_a_high_trust_peer_names_is_subscribable`.

- **What:** `peers::high_trust_now(engine) -> Vec<(usize, VerifyingKey)>`: trust high, expected key known, not
  suspended. Used by evidence, shares (both sides), info-derived list trust and `is_high_trust_key`.
- **Why:** 4.7: five places answer it, and evidence asks suspended peers.
- **Cost:** small. **Risk:** evidence stops counting a suspended peer's holdings (intended). **Size:** small.

### P-6 The sibling certificate inside `/federation/info`; drop `GET /federation/certificate`

**Built** 2026-10-29 (run 2026-10-29e). `common::NodeInfo.certificate` (optional; `community::own_certificate`);
`check_siblings` is synchronous and reads each `community` peer's last info answer, at most `SIBLING_INFO_SECS` (150 s)
old, and wants the certificate for the key that signed it; it runs after every info round (`refresh_info`) and every
revocation poll. The GET route, its handler and the poll's HTTP request are gone. PQ15 read first: info now tells an
admitted requester that a node is a member (root key, dates), which the open GET told anyone without a key, so
nothing is revealed that was not; PQ15's "Today" names it now, so a later answer to PQ15 covers it. No compatibility
path: no compose file or Makefile target writes `community` entries, so no deployment has siblings to break; mixed
versions would see each other as low (1.9). One configuration lost: two siblings under `MYRIAD_ANSWER_FROM=peers`
no longer find each other (neither admits the other's info request before holding its certificate; the open GET
needed no admission). No deployment sets `peers`; `docs/operator.md` now says siblings must answer anyone, as the
root must, and PQ15 names it for option (b). Tests: `community::tests::a_certified_sibling_is_high_trust_without_a_pinned_key_until_revoked`
(certificate from info, stale info low, revocation low),
`a_peer_showing_another_nodes_certificate_stays_low` (an impostor under its own key or naming the certified one),
`a_restarted_member_applies_the_kept_list_while_the_root_is_down`.

- **What:** `NodeInfo` gains an optional `certificate` (the member's own node certificate); `check_siblings` reads it
  from the info answer, which is signed by the answering key and bound to a nonce, so the certificate is proven to
  belong to the node that holds the key. The GET route and its separate poll go.
- **Why:** one route and one poll loop fewer (4.1); possession proof the GET lacks; the same exposure as today, since
  the GET is open to anyone.
- **Cost:** medium: info polling skips suspended peers and runs every 60 s instead of every root poll, so the trust
  transitions' timing changes; tests in `community/tests.rs` move. **Risk:** medium; mixed versions during an upgrade
  would see siblings as low until both sides run the new build. Touches PQ15 (what info tells strangers). **Size:**
  medium.

### P-7 One member route: renewal folded into the revocation poll

**Built** 2026-10-29 (run 2026-10-29e), with one change to the proposal: the member asks (`MemberRequest.renew`, set
by its poll when fewer than 7 days remain and by `engine join --renew` always) instead of the root judging the days,
so the by-hand renewal at any time stays. The answer is `common::RevocationsAnswer`, the list flattened plus
`certificate`, so a member of an earlier build still reads the list (`common` test
`a_renewal_rides_on_the_revocation_list_unseen_by_earlier_members`). Gone: `/federation/renew`,
the root's separate renewal handler, the member's separate renewal function and its second request. Mixed versions: 1.6. Tests:
`community::tests::a_valid_node_certificate_is_renewed_for_the_same_key_when_due` (by the poll and by hand),
`a_root_that_sends_no_certificate_leaves_the_renewal_failed`,
`status_shows_the_members_certificate_days_and_a_failed_renewal`, and the renewal refusals of
`an_expired_revoked_or_tagger_certificate_is_not_renewed` and `the_root_counts_signed_410s_to_revoked_members_only`.

- **What:** the root's answer to `POST /federation/revocations` becomes `{list, certificate?}`, with a fresh node
  certificate when the member's has fewer than 7 days left; `engine join --renew` uses the same route;
  `/federation/renew` goes.
- **Why:** two routes with one body and one admission (4.1); one request per poll instead of two near expiry.
- **Cost:** medium; the answer type changes, so root and members upgrade together. **Risk:** medium; the lists
  service is not affected (it reads the engine's `GET /revocations`). **Size:** medium. Lowest value of the list.

### P-8 One refusal rule per port

**Built** 2026-10-29 (run 2026-10-29e). The rule is in 4.3. One status changed: a node certificate asked of a
non-root is 404 (was 403; `community::tests::only_the_root_issues_node_certificates`). `/federation/search`'s
over-long query is 400 empty (`federation::tests::a_peers_query_over_the_byte_limit_is_400_not_a_failed_index_request`
checks the empty body). Elsewhere bodies were added, no status moved.

- **What:** write the rule into this document and make the code follow it: federation port and lists public port,
  status only (the signed 410 the one exception); user API, maintainer and crawler, status plus a plain-text reason.
  Make "not the root" 404 on `/federation/certificates` as on the member routes; give `/federation/known` and
  `/evidence` the same 400; fix the stale texts of 4.3 and 4.8 point 4.
- **Why:** 4.3. **Cost:** small. **Risk:** low; `member.rs::from_root`'s messages follow. **Size:** small.

### P-9 A protocol version (ADR)

**Built** 2026-10-30 (run 2026-10-29f, lane B; the maintainer's answer, row 54: the full version, starting at 1 with the
rename). `protocol: 1` in `NodeInfo`, `Myriad-Protocol: 1` on every federation request and answer and on the tags an
engine forwards, `PeerOutcome::Incompatible` on `/peers`, the dashboard and the results page's peer list, the
evolution rules and the choice that a missing header is incompatible in 4.4. No ADR was written (ADRs only on
The maintainer's request; D0011 fixes the wire, so this one adds a header to it). Tests:
`federation::tests::a_request_on_another_protocol_major_or_none_is_426_and_every_answer_names_ours`,
`peers::tests::a_peer_on_another_protocol_shows_as_incompatible_and_the_others_still_answer` (a stub peer announcing 2,
then none, then 1, then 3 by the info poll),
`peers::tests::a_status_without_the_header_is_not_incompatible_but_a_426_is`, the lists service's
`tags::tests::a_tag_without_an_engines_signature_is_refused` (426 for another or no major), `local::tests` (a 426
leaves the tag queued), `signing::tests::only_the_exact_protocol_major_is_the_same`, and the web's `peers` and
`peers::tests` for the pages. The container tests' hand-made requests send the header (`tests/support/hostile.rs`,
`tests/node.rs`); not run.

- **What:** `protocol: 1` in `NodeInfo` and a `Myriad-Protocol: 1` header on every federation request and answer; a
  peer answering another major shows as a new `PeerOutcome::Incompatible`; this document names the evolution rules
  (readers tolerant, the two strict readers of 4.4 listed).
- **Why:** 4.4: no way today to tell an old build from an attacker. **Cost:** small to medium. **Risk:** low.
  **Size:** small to medium. D0011 fixes the wire, so the maintainer decides whether and when.

### P-10 Drop the tagger role from `POST /federation/certificates` (ADR)

**Built** 2026-10-29 (run 2026-10-29f, lane B; the maintainer's answer, row 55: both halves). The route issues node
certificates only (`CertificateRequest` lost `role`, and `tagger_key` is now `node_key`); a lists service takes
`POST /tags` only when an engine forwards the tag, signed with its node key (1.13; `common::signing::request_headers`
and `signed_by`, now shared by the engine and the lists service). Container tests that posted tags straight to lists-1 now sign as the
issuing node (`tests/support/taggers.rs::forward`); compiled, not run.

- **What:** the route issues node certificates only (joining at the root); tagger certificates come only from
  `/users/register` and `/users/recertify`. A lists service accepts a tag only with a valid node signature over the
  body, from the node that issued the tag's certificate and that the service trusts.
- **Why:** 4.6 and 4.8 point 5: an unused second issuance path that lets a printed invite code yield a certificate
  outside the user layer. **Cost:** small. **Risk:** D0013 describes the federation path; low in code.
  **Size:** small.

### P-11 One evidence path, and a decision whether it runs

**Built** 2026-10-29 (run 2026-10-29e), decided unattended.
`MYRIAD_EVIDENCE_INDEX_URL` is gone from the lists service (`evidence.rs::known`, `unknown_pages` and the plain-id
check in `rules::sign_verdicts`); the engine path is the one path. Enabling it where lists-1 takes real votes
(`MYRIAD_EVIDENCE_ENGINE_URL=http://engine-1:7003`, `MYRIAD_EVIDENCE_CRAWLER_URL=http://crawler-1:7002` in
`compose/hosting.yml` and `compose/live.yml`) was built by the run and taken out again: the timetable marks enabling
as the maintainer's choice. The hosted and live overlays drop `docker-compose.yml`'s harness
value `MYRIAD_VOTES_PER_ISSUER=1000`, so one vote per issuer holds there (`make config-check` checks it). Off on the
compose test nodes, whose filters and adversarial tests vote on pages node 1 never crawled and cull an
`.invalid` domain; the congress runs no lists service. Container test `crates/testbed/tests/evidence.rs` (engine-1's
`/evidence` with and without node 2 as an issuer, through `/federation/known`): compiled, not run, not in
`make feature-test`; run it with `make up` and `cargo test -p testbed --test evidence -- --ignored`, then add
`--test evidence` to `feature-test`'s list.

- **What:** drop `MYRIAD_EVIDENCE_INDEX_URL` from the lists service (the engine path reports the node's own index as
  `self`), and either enable `MYRIAD_EVIDENCE_ENGINE_URL` (and `_CRAWLER_URL`) where lists-1 runs, with a container test
  through `/federation/known`, or record that P19 points 2 and 3 stay off for the congress.
- **Why:** 4.1 and 4.6: two code paths for a feature no deployment runs. **Cost:** small (removal) plus a container
  test if enabled. **Risk:** enabling it changes which verdicts form in compose. **Size:** small. The enabling half
  needs the maintainer.

### P-12 Route-bound header signatures (ADR, after the congress)

- **What:** scheme H signs `myriad federation v1\n<route>\n` followed by the body, so a signed body is valid on
  one route only, as scheme E objects are valid for one kind.
- **Why:** 4.2: one rule for every signature. **Cost:** medium; every node must upgrade at once, which P-9 would
  make visible. **Risk:** a breaking wire change for little practical gain today; recommended after the congress.
  **Size:** medium.

### P-13 Name the maintainer routes without a surface

**Built** 2026-10-29 (the documentation half): `docs/operator.md`, "Lists: …", "Maintainer routes without a dashboard
control", with `PUT /lists/{list}/reference` added since it has no control either. The dashboard panel is not built.

- **What:** a table in `docs/operator.md` ("Lists") of the 7006 routes with no dashboard control (4.6), with a `curl`
  line each; or a dashboard panel for the review queue later.
- **Why:** D0013's review queue, bans and re-opening are reachable only by reading the code. **Cost:** small (the
  documentation half). **Risk:** none. **Size:** small.

### P-14 A public lists URL for `/federation/info`

**Built** 2026-10-29 (run 2026-10-29e). `MYRIAD_PUBLIC_LISTS_URL` (`public_lists_url` in `config/engine.toml`, a
commented example) is announced as `lists_url` when set; `MYRIAD_HOSTED_LISTS_URL` stays the address the engine
fetches from and is announced otherwise. `compose/hosting.yml` sets it for engine-1. Unit tests:
`metadata::tests::federation_info_announces_the_public_lists_url_over_the_hosted_one`, and a config test for a URL
that does not parse. Later the same run: the engine's `GET /lists` names each list's `url` at the public address, and
the web's `/lists` page shows it (host line, locator, QR code, "Subscribe from your node"); before, the hosted node's
own page offered `http://lists-1:7005/...` for others to copy. Tests:
`user_lists::tests::the_nodes_own_lists_by_their_public_address_are_kept_at_the_hosted_one`,
`web` `lists::a_hosted_nodes_own_lists_show_their_public_address`.

- **What:** a setting for the URL peers should use (`MYRIAD_PUBLIC_LISTS_URL`, for example `https://<name>:7005`),
  announced as `lists_url`, while `MYRIAD_HOSTED_LISTS_URL` stays the internal address the engine fetches from; set by
  `compose/hosting.yml`.
- **Why:** 4.8 point 2: the hosted node announces `http://lists-1:7005`. **Cost:** small. **Risk:** low. **Size:**
  small. A fix rather than a simplification; listed because the protocol check found it.

Considered and not proposed: merging `/federation/crawl-offer` into `/federation/info` with a field shown only to
high-trust callers. It would remove a route, but the maintainer decided the announcement stays out of the public info.

## 6 Not verified

- Nothing here was run when written: no unit tests, no containers. Every statement comes from reading the code and
  the compose files of 2026-10-29. P-2, P-3 and P-13 were built later that day with unit tests (P-13's `curl` lines run
  once against a lists service from `cargo`), not with containers; P-1, P-4, P-5, P-6, P-7, P-8, P-11 and P-14
  likewise in run 2026-10-29e (unit tests, `cargo test -p testbed --no-run`, no container run; P-11's container test
  `tests/evidence.rs` is written and compiled, not run; its overlay settings checked with `make _hosted-config` and
  `make _live-config`, which render without starting anything).
- P-9, PQ24 and the crawl-share bound (run 2026-10-29f, lane B) have unit tests and `cargo test -p testbed --no-run`
  only; no container run. The container tests' raw federation requests now send `Myriad-Protocol` (compiled, not run).
- Caddy's behaviour with `request_buffers` for bodies above the buffer (4.8 point 4).
- The unreachable hosted `lists_url` (4.8 point 2): read from code and configuration, not reproduced; the fix (P-14)
  is not run against a second machine either. The lists-1
  startup failure with a community entry (4.8 point 3) is fixed and covered by a unit test, not by a container run.
- Whether background federation traffic can exhaust a peer's per-key budget for searches (4.7).
- The web's routes were checked for guards and what they show, not for every refusal status; lane S1 audits the web.
