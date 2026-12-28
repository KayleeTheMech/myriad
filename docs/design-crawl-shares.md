# Shared crawl responsibility among trusted nodes (design note, row 44)

- Status: **draft for the maintainer**, written unattended on 2026-10-29 (lane O). Built in the same run: the wire types
  (`crates/common/src/shares.rs`), the engine's exchange and split (`crates/engine/src/shares/`), the crawler taking
  its share (`crates/crawler/src/crawl/share.rs`), a container test (`crates/testbed/tests/crawl_share.rs`, not run
  here). Every choice not
  marked **decided** is the lane's, not yet confirmed.
- Belongs in `docs/protocol.md` (row 42) once that exists; this note is its first section.

## 1 What is decided (the maintainer, 2026-10-29, timetable row 44)

1. Each node announces what it can crawl: its seeds, its domain hops (row 43, `MYRIAD_MAX_SITE_HOPS`), its crawl
   bandwidth and its largest index size.
2. Only high-trust nodes share responsibility; low-trust peers never take part.
3. The announcement and split endpoints answer only high-trust peers (signed requests from pinned keys or community
   members); anyone else gets the same refusal as an unknown key.
4. The announcement is not in the public `/federation/info`.
5. Prefer a deterministic rule every node computes the same way from the same announcements over a negotiation round.

Her examples: one node crawls the German Wikipedia plus 1 hop, one only Reddit, one a scientific journal plus 3 hops.

## 2 What a node announces: the offer

The crawler is the source of what it can crawl, so the offer comes from it. Wire type `common::shares::CrawlOffer`:

| Field | From | Meaning |
|---|---|---|
| `seeds` | crawler `MYRIAD_SHARED_SEEDS` | seed URLs the node puts into the shared pool; at most 1,000, each at most 2,048 bytes, `http` or `https` |
| `site_hops` | crawler `MYRIAD_MAX_SITE_HOPS` | domain hops it follows from them; absent for unlimited |
| `bandwidth_kib_per_sec` | crawler `MYRIAD_BANDWIDTH_KBPS` | its crawl bandwidth |
| `max_index_pages` | crawler `MYRIAD_SHARE_MAX_INDEX_PAGES` | the most pages its index should take; absent for no limit |

Only `MYRIAD_SHARED_SEEDS` enters the pool. `MYRIAD_SEEDS` stays the node's own, unshared crawl, as do volunteered seeds
and scan-found hosts. Private seeds (`MYRIAD_PRIVATE_SEEDS`) never leave the node (D0002). Without
`MYRIAD_SHARED_SEEDS` the crawler sends no offer and the node takes no part.

## 3 How it is sent

1. **Crawler to its engine.** Every 30 s the crawler posts its offer to its own engine's user API, `POST /crawl/share`
   (port 29173, body a `CrawlOffer`), and the answer is its share (section 6). The engine holds the offer in memory
   with its time; an offer not renewed within 90 s (three rounds) expires, and the node then takes no part.
2. **Engine to engine, pull only.** While its own offer is live, every 30 s the engine asks each of its high-trust
   peers for theirs: `POST /federation/crawl-offer` on port 29174. The body is the signed stamp of every federation
   request (`sent_at`, `nonce`, `to` the peer's key), admitted like a search (`federation::admit`: per-IP limit,
   signature, clock, recipient, nonce, suspension, per-key limits). The answer is `common::shares::OfferAnswer`
   (`nonce` echoed, `key` the answering node's, `offer` its live offer or `null`), signed with the node key like a
   search answer. The asking engine keeps it only when the signature is the peer's expected key (pinned, or the
   certified key of a community peer) and the nonce is its own.
3. **Who counts as high trust, on the receiving side.** After admission, the signer must be the key of a
   `MYRIAD_PEERS` entry whose trust is high right now: a `high` entry (always pinned, D0004), or a `community` entry
   while it holds a valid node certificate of the root (D0073; `peers::trust`), and not suspended, and its key not
   revoked by the community root (a pinned `high` entry included). The check is `peers::high_trust_now` and then
   `shares::sharing_peers`.
4. **Everyone else** (an unknown key, a low-trust peer, a community peer without a valid certificate) gets **403 with
   an empty body**, the answer an unknown key gets under `MYRIAD_ANSWER_FROM=peers`. Unsigned, stale and replayed
   requests get admission's 401 like on every federation route, before the trust check.
5. **Mutual by construction.** A holds B's offer only when A asked B (B is high trust to A) and B answered (A is high
   trust to B). A one-sided trust never moves offers.
6. Nothing goes into `/federation/info`.

There is no split endpoint between nodes: every node computes the split itself (section 4), so no node tells another
what to crawl.

## 4 The split

Unit: a **site**, the seed's host without a leading `www.`, with its port when not the default
(`common::shares::site_of`; `de.wikipedia.org`, `reddit.com`, `blog.test:29900`). Every seed of a site goes to the same
node.

Rule (`engine::shares::split`), from the node's own live offer and its high-trust peers' live offers:

1. A site goes only to a node that offered it (a **claimant**). A node never gets a site its operator did not name.
2. A site with one claimant is that node's.
3. A site with several claimants goes to the one with the highest score. A node's score for a site is the largest of
   `slots` values, value `j` the first 8 bytes (big-endian) of SHA-256 over `site, 0, key, 0, j`. `slots` is the
   bandwidth in units of 64 KiB/s, rounded up, at least 1, at most 64. More bandwidth, more draws, so a node wins
   shared sites in proportion to its bandwidth (weighted rendezvous hashing). Equal scores go to the smaller key.
4. The owner crawls every claimant's seeds of its sites, so no entry point another operator chose is lost.

Why rendezvous hashing rather than a greedy fill by load:

- **No coordination.** Integers and SHA-256 only, no floating point, so a Raspberry Pi and a laptop compute the same
  scores.
- **Stable.** A node's score for a site does not depend on who else is there. When a node leaves, only its sites move
  (each to the next-highest claimant); when one joins, only the sites it wins move. A greedy fill can reshuffle every
  site when one node changes.
- **Nothing is dropped when views differ.** Trust is not transitive, so two nodes may hold different sets of offers
  (A trusts B and C, B and C do not trust each other). A node skips a site only for a claimant with a higher score
  that it holds an offer from; that claimant holds this node's offer too (point 5 of section 3) and either wins in its
  own view or skips for a still higher score. Scores only rise along that chain, so it ends at a node that crawls the
  site. Different views can make two nodes crawl one site, never none. A greedy fill gives no such bound.

`site_hops` and `max_index_pages` are announced and passed on, but the split does not weigh them (log, "Needs
the maintainer"). A site's size is unknown before it is crawled, so a pages bound has nothing to compare with yet.

## 5 Changes over time

- **A node goes away.** Its offer is not renewed: its peers drop it after 90 s (three missed rounds), recompute, and
  its sites go to their next-highest claimants. A site only it offered is crawled by nobody until it returns.
- **A node withdraws.** Its crawler stops sending an offer (or sends one with no seeds); after the own offer expires
  its engine answers `offer: null` and its peers drop its claims at their next round.
- **A peer loses high trust** (certificate expired, revoked, entry changed, suspended): its held offer stops
  counting at once, since the split re-checks the peer's trust each time, and it gets 403 from then on. A revoked
  `community` peer loses its certificate at the next sibling check (`MYRIAD_ROOT_POLL_SECS`) and drops out. A peer
  pinned `high` stays high after a revocation for searches, evidence and users' filters (pinned trust is the operator's
  own, D0004), but a key the community root revoked takes no part in the split: this node neither asks it for an
  offer, counts a held offer of it, nor answers its offer request (403). The revocation is read from the root's own
  `revoked.json` at the root and from the keys taken from the root's lists at a member; it is logged once per key
  (`shares::sharing_peers`).
- **Two nodes claim one seed or site.** Rule 3: the higher score wins on every node that holds both offers.
- **Stale views.** A withdrawn site can stay unclaimed for up to one round (30 s) at a node whose held offer of the
  winner is older than the withdrawal.

## 6 How a node learns its share

The answer to the crawler's `POST /crawl/share` is `common::shares::CrawlShare`:

- `seeds`: the seeds of the sites this node owns, its own and other claimants', sorted;
- `elsewhere`: the sites other nodes own;
- `nodes`: the keys whose offers counted, this node's included.

The crawler (`crawler::share`):

1. crawls `MYRIAD_SEEDS` as before, and from `MYRIAD_SHARED_SEEDS` only the seeds in `share.seeds`;
2. does not queue links into `elsewhere` sites, so a hop from its own sites does not enter another node's
   (an own `MYRIAD_SEEDS` seed on such a site is still crawled: the operator named it);
3. until the first answer, crawls nothing of the shared seeds; when the engine is unreachable it keeps the last share.
   Sites the next share adds are queued; sites it removes stop being entered (their waiting links are dropped, as
   for a removed volunteered seed), pages already indexed stay.

Known gaps of the crawler side: a site that leaves the share and comes back within one crawler run is not resumed
(its seeds and dropped links count as seen until the crawler restarts or revisits them); a redirect into another
node's site is still followed (only links are checked).

## 7 Limits

Offers: at most 1,000 seeds of at most 2,048 bytes. `POST /crawl/share` and the federation answer read at most
`MAX_OFFER_BYTES` (about 2 MB); the crawler reads a share answer of at most eight times that. Peers are bounded by `MYRIAD_PEERS`; one request per high-trust peer every 30 s, within
`MYRIAD_FEDERATION_TIMEOUT_MS`.
