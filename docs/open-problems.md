# Open problems

**Draft for the maintainer to edit.** The problems the Collective of Myriads has not solved yet, written for people who might help. M1 (the
README's test scenario and a node on a laptop) works: crawling, a public and a private index, federated search between
nodes, shared filters against slop, browser-held tagger keys, a one-level community of nodes. What follows is what
it does not do yet, and where to start.

Each entry: the problem, why it matters for the README's goals, where to start, a rough size, and what is decided.
Sizes are guesses: **an evening**, **a weekend**, **weeks**. Policy questions are listed in
`docs/policy-questions.md` (PQ1 to PQ24); design decisions in `docs/decisions.md`.

## 1. Query routing: every query goes to every peer

Today a node sends each query to all the peers its switches allow (`fan_out` in `crates/engine/src/peers/fan_out.rs`). That
is fine for three nodes and impossible for three thousand.

- **Why it matters:** the README asks that costs grow no faster than linearly with the number of nodes, and that
  communities can form around trusted nodes. Routing is what lets a query find the few nodes that hold answers.
- **Start:** D0004 "Open", items 6 to 12 (summaries of what a node indexes, hubs, hop limits, temporary peers);
  `crates/engine/src/federation.rs`, `crates/engine/src/peers/`.
- **Size:** weeks; a research question before it is a coding one.
- **Decided:** nothing beyond the open items' framing. Summaries also reveal what an operator indexes (item 7), so
  privacy and routing pull against each other.

## 2. Sub-linear cost: partitioning and duplicating the index across nodes

Each node crawls and indexes on its own; nothing organises which node holds what, or keeps copies where they are
needed.

- **Why it matters:** the README's best case is a cost for central nodes that falls as more nodes connect and
  "self-organize index partition and duplication", and resilience on fractured networks.
- **Start:** README, "Who is the user"; D0004 "Open"; the BitTorrent and Mastodon inspiration the README names.
- **Size:** weeks to months.
- **Decided:** nothing.

## 3. Release distribution: every subscriber downloads every filter from one server

A filter's release (a signed manifest and a bloom filter, up to 20 MB for a block filter) is fetched whole by every subscribed
engine whenever its version changes.

- **Why it matters:** the filter server's traffic grows linearly with subscribers and release frequency, which is the
  scaling the README wants to avoid for central nodes.
- **Start:** `docs/policy-questions.md` PQ9 (options: delta files, peer distribution); `crates/common/src/subscription.rs`,
  `crates/filters/src/release.rs`; D0003 (filter tiers).
- **Size:** a weekend for delta releases; weeks for peer-to-peer distribution.
- **Decided:** documented as a gap only.

## 4. A filter service that survives its maintainer

Filters are hosted by one filters service each. A block filter can now move to a new holder by a signed record and a
delegation from the community root (D0056), but there is no way for a community to fork a filter it disagrees with, and
no answer for a lost or captured root key.

- **Why it matters:** the README asks for a "decentralized and federated subscription service" and for communities
  that can insulate themselves from hostile influence, including a captured maintainer.
- **Start:** PQ8; D0056 in `docs/decisions.md`; `crates/filters/src/handover.rs`,
  `crates/engine/src/community/`.
- **Size:** weeks.
- **Decided:** handover within a community (built); forking and root-key loss are open.

## 5. Evidence from nodes beyond the trusted ones

A page verdict needs votes from several issuers and the page held by a node other than the voters' issuers (D0055):
the filters service asks its engine (`POST /evidence`), which asks its own index and its high-trust peers
(`POST /federation/known`). Low-trust and unknown nodes are not asked, so a small community's evidence is only as
wide as its trusted peers' crawls.

- **Why it matters:** organised brigading is the README's named threat; evidence that the page exists, from someone
  other than the voters, is the brake. Wider evidence means asking nodes that may lie about what they hold.
- **Start:** D0055 in `docs/decisions.md`; `crates/engine/src/evidence.rs`,
  `crates/filters/src/evidence.rs`; PQ4 (what a fetch from one vantage point proves).
- **Size:** a weekend to a week, once it is decided how much an untrusted node's "I hold it" may count.
- **Decided:** the check through the node and its high-trust peers is built; anything beyond them is open.

## 6. Ordering two votes of one key on the same day

A tag signs the page, the filter, the direction and the day. Signatures are deterministic, so a replayed "belongs" and
the same user's genuine return to "belongs" later that day are the same bytes, and a counter-vote can be overridden
by a replay the same day.

- **Why it matters:** vote integrity, with the vote store's privacy rules (D0007) kept.
- **Start:** D0007; `common::Tag::signed_bytes`; `crates/filters/src/tags.rs`.
- **Size:** a weekend, plus an ADR change the maintainer decides.
- **Decided:** nothing; needs something finer than the day in the signed tag.

## 7. Pending votes of a revoked tagger key

Revoking a tagger key stops its new votes, but its pending votes stay counted: the vote store keeps a per-filter HMAC
of the key, the revocation list a SHA-256 of it, and neither maps to the other.

- **Why it matters:** a revoked brigade's earlier votes should not keep pushing a verdict; at the same time a
  cross-filter tagger identifier is what D0007 avoids.
- **Start:** `docs/policy-questions.md` PQ20; `crates/filters/src/community.rs`, `store.rs`.
- **Size:** a weekend once the policy is chosen.
- **Decided:** open (PQ20).

## 8. An issuer that cannot link users to their votes

A node certifies its users' tagger keys. Where the same node also maintains a filter (node 1 today), it can link a user
name to a key and a key to its votes.

- **Why it matters:** the README's threat model: vulnerable groups with specific attackers; a person-to-vote record
  is the most sensitive data the system could hold.
- **Start:** D0007 "Open" (blind-signed certificates, Privacy Pass style); PQ11.
- **Size:** weeks; cryptography design first.
- **Decided:** nothing; no proposal yet.

## 9. What a failed re-fetch proves

Engines spot-check peer results by fetching the page themselves and suspend peers that fail repeatedly. Cloaking and
geofencing make an honest peer fail and let a lying one pass.

- **Why it matters:** trust between nodes rests on these checks; two honest nodes in two countries see different
  pages.
- **Start:** PQ4; D0011 "Open" (honest peers suspended); `crates/crawler/src/crawl/verify.rs`.
- **Size:** a weekend for the counting rules; weeks for anything smarter.
- **Decided:** nothing.

## 10. Peers beyond configuration: discovery and sybil-resistant reputation

Peers are configured by hand, or certified by the community root. There is no peer exchange, no expiry for unused
peers, and a misbehaving node can return under a fresh key.

- **Why it matters:** loose communities forming around trusted nodes, at a scale beyond friends.
- **Start:** D0004 "Open", items 12 to 15 (peer exchange, whose filters to accept, local karma that is earned slowly
  and lost fast).
- **Size:** weeks.
- **Decided:** a proposal for local karma exists in D0004; nothing is built.

## 11. Semantic search

Search is BM25 over stemmed text in English, German and French, plus filters and federation. Queries that share no
words with the page miss it.

- **Why it matters:** "make web-search useful again"; also a candidate for routing summaries (problem 1).
- **Start:** `docs/design-semantic-search.md` (a design draft for the maintainer's decision, written in the overnight run
  of 2026-10-28; read it first); `crates/index/src/store/`. The README rules out LLMs.
- **Size:** weeks.
- **Decided:** what the draft says; nothing built.

## 12. The browser extension

The README asks for a Firefox extension for quick additions to filters, in the spirit of Shinigami Eyes. Tagging
exists in the web UI only.

- **Why it matters:** tagging where people read, not only on the search page, is how filters get trained.
- **Start:** README, "Frontend Components"; the web's tagging protocol (`crates/web/static/js/tagging.js`, `tagger.js`,
  the engine's `/tags` routes); browser tagger keys (D0076).
- **Size:** weeks for a first version.
- **Decided:** after M1, its own stack (`CLAUDE.md`, Conventions); not started.

## 13. The engine's user API trusts whoever reaches it

The engine's user API (port 29173) is meant for the node's own web only; it takes the user or visitor named in a
request without proof. In compose it is reachable from other engines on the shared federation network, and nothing
enforces that a deployment exposes only port 29174.

- **Why it matters:** the private index stays private regardless (no route reaches it), but tag queues, users'
  subscriptions and account limits rely on this boundary.
- **Start:** D0011 "Open" ("The engine's user API"); `ARCHITECTURE.md`, "Known gaps"; `docker-compose.yml`
  networks.
- **Size:** an evening for the compose networks; a weekend for an authenticated hop between web and engine.
- **Decided:** nothing.

## 14. TLS between nodes pinned to the node key

Without a reverse proxy, nodes talk plain HTTP: signatures stop forgery, not reading. With Caddy in front (D0015)
the certificate comes from a CA, not from the node's own key.

- **Why it matters:** queries cross the network in clear text today; the README makes the user aware of who sees
  their query, which assumes nobody else does.
- **Start:** D0015; `docs/hosting.md`.
- **Size:** a weekend to weeks.
- **Decided:** reverse-proxy TLS for hosted nodes; native pinned TLS is open.

## 15. The browser end of a vote's path

`crates/testbed/tests/vote_path.rs` (run by the last phase of `make feature-test`) carries votes of three registered
users through filters-1 to a label on node 1 and a ranking change on node 2. Two votes go to the engine directly, as
`tagger.rs` does; the third goes through the web's `/tag`, signed in Rust over the bytes `tagger.js` signs, with a
session cookie and the CSRF header token as `tagging.js` sends them. A second test there sends three votes through the
web's pending-tags path (`/tag` form post, `GET /tags`, the consent page, `POST /tags/submit` with certificate and
signatures) and asserts the queue at each step, the redirect with filters-1's counts and the resulting verdict. Written
2026-10-29, compiled, not yet run in a container gate. What no container test runs is the browser's own JavaScript
(WebCrypto signing, DOM handling, `fetch`), so a drift between it and the Rust copy goes unseen; the Rust side signs
over the `li[data-id]` rows it parses from the page, as `signForm` does.

- **Why it matters:** this path is the project's core claim (shared filters trained by users); the browser's signing
  is checked only by hand (`/static/js/vectors.html`) and by unit tests.
- **Start:** `ARCHITECTURE.md`, "Follow one request" (the vote's six steps); `crates/testbed/tests/vote_path.rs`,
  `crates/web/static/js/vectors.js`.
- **Size:** a weekend: a headless browser through the web, which the project has no tooling for. The `/tags/submit`
  path is covered (see above).
- **Decided:** nothing.

## 16. A node on a Raspberry Pi, measured

The README's best case is a node on a Raspberry Pi 3+. Every Pi figure so far is an estimate, and the
kiosk setup has not run on a Pi.

- **Why it matters:** cheap hardware is what lets many people run a node.
- **Start:** `make congress-node ROLE=pi REHEARSAL=1`.
- **Size:** an evening with a Pi, a weekend with cross-built images.
- **Decided:** the knobs exist; nothing is measured on a Pi.
