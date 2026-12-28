# Demo: eight minutes of the Collective of Myriads

A script for showing the three-node testbed to people who have not seen it. It uses the generated test web and a
sample of Wikipedia in English, German and French, both served from containers on the presenter's machine; never the
real web. Each step names the container test that proves the same behaviour, so the demo shows what CI checks.

**State: walked through three times**, on 2026-10-26 and twice on 2026-10-27 from empty volumes on a MacBook with
podman, by agents with `curl` against the engines' and web UIs' HTTP APIs, not in a browser; the two of 2026-10-27
by agents that had not seen the code. The "Expected" lines and times below are what those runs saw.

The visitor-facing pages were looked at again in headless Firefox on 2026-10-29 (home, footer, `/submit`, steps 1, 3,
5 and 6, the Tag menu, the dashboard, the search limit), on a three-node testbed without the Wikipedia server and
without the scripted votes, so step 2, step 4 and the badge of the extra step were not run in a browser.

On 2026-10-30 `make demo` and `make demo-crawl` ran from empty volumes after the rename to Collective of Myriads,
with the sheet's links, the step 2 and 6 commands and steps 1 to 6 and the extra step in headless Firefox (the
`docker compose stop` of step 5 included). Every "Expected" line held; no page, log line or the sheet shows the old
name. Not run in a browser: the events of the dashboard.

## Before the audience arrives (6 to 8 minutes once the images are built)

`make demo` took 7 min 17 s on 2026-10-26 and 6 min 1 s on 2026-10-27 with images already built: about 2 minutes to
start the nodes and crawl the test web, 4 minutes of votes (103,585 from 670 certificates), under a minute for
releases and checks. With an image rebuild it took 9 min 48 s.

Needs the Wikipedia sample in `testbed-data/` (`make testbed-data` once, about 563 MB of downloads; or point
`MYRIAD_TESTBED_DATA` at a copy). `make demo` stops at once with a message if it is missing.

`make demo` does not build images: run `make build` after a code change first (`make demo` stops with a message if
an image is missing). To use the images CI built for a commit instead, `make pull IMAGE_TAG=<commit>`.

```bash
docker context use podman      # once per machine; see ONBOARDING.md, Setup
make build                     # after a code change; skip when the images are current
make demo
```

`make demo` does this:

1. deletes this project's compose volumes (`make reset`) and starts the three nodes, `filters-1`, the test web
   and the Wikipedia server (`make up WIKIPEDIA_SERVER=1`). The crawlers crawl the test web only; nothing is fetched
   from Wikipedia yet, so step 4 shows that crawl from its first page;
2. checks the step 4 words against the Wikipedia sample (below), so wrong words fail here and not in front of the
   audience;
3. waits until the three crawls of the test web have finished;
4. replays the scripted taggers of `crates/testbed/tests/filters.rs`, phase B: about 103,600 votes from about 670
   minted tagger certificates, five votes per page, 5 % of them wrong on purpose. No hostile taggers and no probe
   documents;
5. releases the filters and waits until every engine has the new releases and node 3's index has dropped the culled
   pages;
6. picks one query per step below that works on this crawl, checks it, and writes the queries and links to
   `target/demo-sheet.md`;
7. prints the URLs and leaves everything running.

If a check fails, `make demo` says so and leaves the nodes running for `make logs`. Run it again from the start;
it begins with empty volumes each time.

Open `target/demo-sheet.md` next to the browser. The queries of steps 1 to 3, 5 and 6 are page titles of the
generated web, which depend on the crawl, so they are only in the sheet; the step 4 words are fixed and below.

| What | URL |
|---|---|
| Node 1 (the presenter's node: trusts node 2 high, node 3 low; labels with the trans filters; crawls English Wikipedia in step 4) | <http://localhost:8080/> |
| Node 2 (trusts both high; favors and disfavors with the trans filters; German Wikipedia) | <http://localhost:8081/> |
| Node 3 (trusts both low; crawls the two slop hosts; French Wikipedia) | <http://localhost:8082/> |
| `filters-1`, public API | <http://localhost:29175/filters/slop/manifest> |

Optional: to open the test web's result links in the browser, add
`127.0.0.1 blog.test news-a.test news-b.test mixed-a.test mixed-b.test slop-a.test slop-b.test` to `/etc/hosts`.
Wikipedia result links do not open that way: they name port 29900, where the test web answers, and the Wikipedia
server is published on 29901.

## Timetable

| Step | Length | Starts at |
|---|---|---|
| 0. Setting | 0:30 | 0:00 |
| 1. A federated result | 1:00 | 0:30 |
| 2. A slop domain culled across nodes | 1:00 | 1:30 |
| 3. A mixed host penalised | 1:00 | 2:30 |
| 4. Live Wikipedia crawl | 2:00 | 3:30 |
| 5. A node stopped, search still working | 1:00 | 5:30 |
| 6. The private index never answers a peer | 1:00 | 6:30 |
| Extra: bias labels | 0:30 | 7:30 |

The Wikipedia crawl of step 4 runs about 8 minutes at its defaults, so it is still running at the end and during
questions.

## The script

### 0. Setting (30 s)

If the image builds print `gcloud.auth.docker-helper … Reauthentication failed` lines, they come from a credential
helper in the host's docker configuration and are harmless.


Three people each run a node: crawler, index, search engine and web UI, one container each
(`ARCHITECTURE.md`). They crawl different parts of the test web:

| Node | Crawls |
|---|---|
| 1 | `blog.test`, `news-a.test`, `mixed-a.test`, plus the private `intranet.test` |
| 2 | `blog.test`, `news-b.test`, `mixed-b.test` |
| 3 | `blog.test`, `slop-a.test`, `slop-b.test` |

The `mixed` hosts hold useful pages and SEO slop side by side. The `slop` hosts are pure slop.

If the audience asks about the rest of the page: the header has "Account", the stats strip counts
pages, high- and low-trust peers and filters (the peers tiles open `/peers`), and every page's footer links "Index your
webpage" (`/submit`: the browser solves a small puzzle first, so it needs JavaScript; 3 submissions an hour per
address) and "About this project". The demo does not use them. The web also limits searches to 120 a minute per
address (`MYRIAD_SEARCH_PER_MINUTE`), far above a presenter's pace; past it the page says "Too many searches from this
address in the last minute. Wait a moment and try again." with the query and switches still in the form.

### 1. A federated result (1 min)

- Open the sheet's step 1 link: node 2, the sheet's `news-a.test` page title.
- **Expected:** the `news-a.test` page in the results, at the rank the sheet names (the rank holds before `make
  demo-crawl`; show step 1 before step 4). Node 2 never crawled
  `news-a.test`; the page came from node 1. Above the results, the peer list shows `http://engine-1:29174 high trust:
  answered` and the same for `engine-3` (the demo nodes show peer addresses to everyone,
  `MYRIAD_PEERS_SHOWN_TO=everyone`; a node without it shows visitors "N peers, M answering").
  Nothing on a result names the node it came from; "Local only" below is what shows it.
  In the first ten minutes after `make demo`, a `slop-b.test` result may show with a "locally blocked" badge: node 2's
  cache of node 3's answer from before the cull. `docker compose restart engine-2` clears it.
- Tick "Local only" and search again (the sheet's second link). **Expected:** the page is gone. Only node 1 holds it.
  The peer line reads "2 peers, none answered": no peer was asked.
- Say: every query goes, signed, to the peers this node trusts. Results are merged by rank. Peers see the query,
  never who typed it in the browser (D0006).
- Proved by: `federation.rs` `node_2_finds_pages_only_node_1_and_only_node_3_hold` (the page in node 2's default
  20); `demo.rs` checks the sheet's page the same way.

### 2. A slop domain culled across nodes (1 min)

- Node 3 crawled `slop-a.test` before anyone had tagged it:

  ```bash
  curl -s localhost:29192/status | jq '.public.hosts["slop-a.test"]'
  ```

  **Expected:** `{"fetched":200,"ingested":200,"blocked":200,"queued":0}`: 200 fetches (the crawl's per-host limit),
  all of them blocked by now.
- Taggers marked its pages as slop; `filters-1` turned that into a domain cull (at least 100 page verdicts on the
  domain, at least 99 % of them slop and at most 1 % useful, from at least 3 taggers; `MYRIAD_CULL_*`):

  ```bash
  curl -s -H "Authorization: Bearer $(cat keys/maintainer.token)" localhost:29176/filters/slop/entries \
    | jq -c '.[] | select(.source == "cull")'
  ```

  **Expected:** `{"id":"domain:slop-a.test","source":"cull"}` and the same for `slop-b.test`.
- The release is a signed manifest and a bloom filter. Every engine fetches it and hands it to its index and
  crawler: the index deletes the domain's pages, and the crawler never fetches them again:

  ```bash
  curl -s localhost:29175/filters/slop/manifest | jq '.manifest | {filter, version, tier}'
  curl -s localhost:29193/filters | jq -c '.releases[].manifest | {filter, version}'   # node 3's engine
  ```

  `filters-1` issues a release every 2 minutes in the demo (`DEMO_RELEASE_INTERVAL_SECS`, D0079), so the two versions
  differ if one lands between the commands.

- Open the sheet's step 2 link: node 2, the title of a `slop-a.test` page node 3 had crawled; node 2 asks both
  peers at high trust.
  **Expected:** no `slop-a.test` result, although node 3 answered (peer list).
- Say: one maintainer's filter, every subscriber's index. Hostile taggers cannot cull a clean domain: votes are
  capped per certificate and domain, new certificates wait out a probation, and a "useful" verdict carrying a
  high-trust vote sends a cull to the maintainer's review instead (`filters.rs` H2, H3, H5).
- Proved by: `filters.rs` `assertion_1_slop_hosts_are_culled_and_in_no_index` and
  `no_crawler_request_to_a_blocked_page_or_culled_domain_after_the_release`; `demo.rs` checks the sheet's page on
  all three nodes.

### 3. A mixed host penalised (1 min)

Show this before step 4. Step 4 restarts the crawlers. The index keeps the blocked and ingested page counts per host
in `slop-counts.json` (`crates/index/src/slop.rs`) and derives the slop shares from them; a restarted crawler reads
the counts back (`GET /slop-counts`) and sends the larger of the stored and its own count per field (`flush`,
`crates/crawler/src/crawl/blocks.rs`), so the penalty and the order survive the restart (2026-10-27, before the
counts were kept: blog twin rank 1, `mixed-a.test` rank 2, 2.5 minutes into `make demo-crawl`; the caveat below
applies).

- Open the sheet's step 3 link: node 1, "Local only", `useful` set to "none" under Ranking, the title of a page that
  exists twice with the same title and text: once on `mixed-a.test` and once as a clean twin on `blog.test`.
- **Expected:** the `blog.test` twin directly above the `mixed-a.test` original (2026-10-28: ranks 1 and 2; the
  sheet names the ranks it saw, but cannot tell a penalty win from a tie). Without the link's "none", the pair ties:
  `useful` favors both pages, and a favor cancels the host's slop penalty (row 71). Switching `useful` back to
  "favor" and searching again shows that live.
- Say: the slop pages of `mixed-a.test` are blocked one by one, and the rest of the host stays findable. But its
  remaining pages pay an adjacency penalty: score × (1 − 0.5)^(share of the host's pages that were slop). On the
  walk-through 85 of the host's 200 pages were blocked, a share of about 0.4, so its other pages scored about 25 %
  lower. Same text, lower rank (D0043, `MYRIAD_ADJACENCY_PENALTY`).
- Proved by: `filters.rs` `assertion_3_clean_twins_rank_above_their_mixed_originals`; in-process, index
  `slop_counts_lower_a_hosts_public_results_by_the_penalty` and `an_index_restart_keeps_the_counts_and_the_penalty`.
- Caveat: twin and original tie in BM25, so their order without the penalty is whatever the index's tie order is.
  `demo.rs` waits for the slop counts to arrive but cannot tell a penalty win from a tie won by chance; the
  in-process index test can.

### 4. Live Wikipedia crawl (2 min)

- In a terminal:

  ```bash
  make demo-crawl
  ```

  Each node's crawler restarts with its node's Wikipedia host as the only seed: node 1 `en.wikipedia.test`, node 2
  `de.wikipedia.test`, node 3 `fr.wikipedia.test`. One request per second per host, at most 500 fetches per host,
  every URL in the log. Node 1 does not crawl `intranet.test` again, so no private URL appears in the log.
- Show it arriving, in two more terminals, started after `make demo-crawl` (it recreates the crawler containers, so
  a `logs -f` started before ends without a word; the longer log command `make demo-crawl` prints shows the same):

  ```bash
  while sleep 2; do curl -s localhost:29172/status | jq -c '.public.hosts'; done
  docker compose logs -f crawler-1 | grep ingested
  ```

  **Expected:** `fetched` and `ingested` of `en.wikipedia.test` count up by one per second
  (`{"en.wikipedia.test":{"fetched":58,"ingested":57,"blocked":0,"queued":12474}}` after a minute; the one in flight is fetched, not yet
  ingested). The log shows one `ingested url=…` line per second. The crawl fetches the host's home page, its article
  listings (30 in English, 13 in German, 12 in French), then the articles of the first listing in order.
- Or, in a browser, node 1's maintainer dashboard <http://localhost:8080/maintainer>, logged in with the content of
  `keys/maintainer.token` (the form's one field): the node's figures, the peers, the public crawl with a table of
  hosts (fetched, ingested, blocked, queued, done) and its last 20 pages, the volunteered sites (none in the demo), the
  active releases and the last events, reloaded every 10 s. On the demo the events are all `release` (four every 2 minutes):
  the restarted crawler holds no block events of the first crawl, which live in memory only. The private crawl
  shows as counts only (hosts, fetched, ingested; no names), 0 after `make demo-crawl`, which does not crawl
  `intranet.test`. 2026-10-27, with `curl`:
  `en.wikipedia.test 63 62 0 12469` about a minute in.
- From the first seconds, with "Local only" ticked (the sheet's links do not tick it), type these words, and again
  a little later. Without it, node 1's `water` showed 19 to 20 results at 2 minutes, a German listing at rank 2.

  | Node | Query | Expected with "Local only" (walk-throughs of 2026-10-26 and 2026-10-27) |
  |---|---|---|
  | 1, <http://localhost:8080/> | `water` | 1 after 5 s, 15 after 1 min, 18 after 2 min |
  | 2, <http://localhost:8081/> | `Wasser` | 2 after 16 s, 5 after 1 min, 7 after 2 min |
  | 3, <http://localhost:8082/> | `eau` | 2 after 11 s, 7 after 1 min, 10 after 2 min |

  The first hits are the listing pages ("Articles 0", …), which carry article titles; articles follow from about
  15 s (German, French) and 33 s (English) and rank above the listings. The index stems, so `water` also finds
  "waters". The sheet lists, per word, the fetches whose article contains the exact word, read from the sample in
  `testbed-data/`.
- After at least a minute, once: `amsterdam` on node 2 (<http://localhost:8081/>), which trusts both peers high.
  **Expected:** the Amsterdam article in German (node 2's own index), English (from node 1) and French (from
  node 3) as the first three results. Ask it only once and not earlier: each engine keeps a peer's answer to a query
  for 10 minutes, an empty one too (`MYRIAD_REMOTE_CACHE_TTL_SECS`), so a search before the peers had crawled the
  article shows only node 2's own page until the cache runs out. `docker compose restart engine-2` empties it.
- Say: each node crawls its own part of the web and answers for it; nobody holds the whole index. A page is
  searchable about 2 s after the crawler hands it over (the index commits every 2 s or 100 pages).
- Proved by: `wikipedia.rs` `each_node_finds_an_article_of_another_nodes_wikipedia` (`make wikipedia-test`). The
  pace and the words of this step are checked only against the sample (`demo.rs`), not by a test that crawls live.

### 5. A node stopped, search still working (1 min)

- In a terminal:

  ```bash
  docker compose stop engine-2
  ```

- Open the sheet's step 5 link: node 1, low-trust peers on. Each engine caches a peer's answer to a query for 10
  minutes (`MYRIAD_REMOTE_CACHE_TTL_SECS`), so a query node 1 asked its peers before the stop would show `engine-2`
  as answered from the cache. The sheet reuses step 1's title, which is safe: step 1 asked it on node 2 and the
  extra step's link is "Local only". Do not search it on node 1 with peers before this step.
- **Expected:** results from node 1's own index and node 3; the peer list shows `engine-3` and "1 more peer": open it
  and `engine-2` shows `error` (seen on podman on 2026-10-28) or `timeout` (2026-10-29). Search once more:
  `backing off`. Node 1 skips a failed peer for 30 s, then 60 s, up to an hour.
- Bring it back:

  ```bash
  docker compose start engine-2
  ```

  Node 1 asks `engine-2` again once the backoff has run out (`docker compose restart engine-1` clears it at once).
  Wait about 30 s after the start before step 6, or step 6 shows `engine-2` as `backing off` (2026-10-27: answered
  again 32 to 34 s after the first failure).
- Say: no central server for search. Each node answers from its own index, whatever the others do (README,
  resilience).
- Proved by: `partition.rs` `node_1_answers_alone_while_its_peers_are_down_and_asks_them_again_after_the_backoff`
  (stops `engine-2` and `engine-3`) and
  `node_1_answers_within_its_peer_timeout_while_a_peer_hangs_and_reports_the_timeout` (a peer that accepts and never
  answers); in-process, `peers.rs` `a_peer_that_accepts_and_drops_the_connection_backs_off` and
  `overall_timeout_bounds_peers_but_never_local_results`.

### 6. The private index never answers a peer (1 min)

- Node 1 also crawled `intranet.test`, a host on a private network, into a separate private index:

  ```bash
  curl -s 'localhost:29171/private/search?q=intranetonly9c4e1f' | jq '.results | length'
  ```

  **Expected:** 20 (the index's default limit; all 100 pages of the host carry the word).
- Open the sheet's step 6 link: node 1, the same word, low-trust peers on. **Expected:** no results, with both
  peers answered. The same on nodes 2 and 3. A stopped `engine-2` still showed as answered on 2026-10-30, about
  10 minutes after `make demo`'s own check of the same word (the peer-answer cache, not verified).
- Say: private documents get their own index. The engine searches only the public index, for the user and for
  peers alike; there is no route from the federation port to the private index (D0002).
- Proved by: `crawl.rs` `intranet_word_is_found_only_through_node_1s_private_index`,
  `neither_crawl_follows_a_link_into_the_other_scope`; `demo.rs` checks every node with every peer answering.

### Extra, if time allows: bias labels (30 s)

- The sheet's "Extra" link: a `news-a.test` page on node 1 with a `transphobic` badge. Node 1 subscribes to the
  `transphobic` and `trans-friendly` filters with use `label`; node 2 subscribes to the same filters with `disfavor`
  and `favor` as default roles, so the same verdicts reorder its results unless a search chooses otherwise (README, "ways these bloom filters should be able to
  be used").
- Every result has a "Tag" menu with the filters that result carries no label of (`slop` block, `useful` label
  favored by default, `transphobic` and `trans-friendly` label), each with its use and host. A click tags the page on this node at once,
  for every user of the node, and queues the vote; the first one asks for consent to send it to the filter's
  maintainer, and without a login it goes out as an anonymous report. Only a label filter shows the tag on a local
  result (a badge with "This label is wrong"); a tag on `slop` or `useful` changes no result there, but says what
  it does: a toast line ("slop: hidden in results from peers", "useful: ranked higher by default"), or with JavaScript off a
  blue line above the results. The demo's filter titles name no source, so the badges carry none; a title such as
  "Transphobic (Shinigami Eyes)" adds "Shinigami Eyes" to the badge, on phones too. Do not tag live in front of the
  audience unless the consent dialog is wanted: the first tag opens it. A page another user already labelled
  offers only "This label is wrong" to the next user.
- Proved by: `filters.rs` `labelled_news_pages_carry_their_badge_on_node_1`,
  `node_2_favors_and_disfavors_by_the_multipliers`.

## Afterwards

```bash
make down          # stop; volumes stay, so the next make up starts with the indexes and filters of this demo
make reset         # stop and delete the nodes' volumes (build caches and the Wikipedia dump stay); keys/ stays
```

`make demo-crawl` can be run again: it restarts the crawl from the Wikipedia home pages. `DEMO_INTERVAL_MS` and
`DEMO_PAGES` change its pace and length (`make demo-crawl DEMO_PAGES=300`).

## What the demo does not show

- One filter server: `filters-1` on node 1 maintains every filter and every engine polls it; no decentralised filter service.
- No routing: every query goes to every peer the switches allow (`fan_out`, `crates/engine/src/peers/fan_out.rs`).
- No TLS between nodes: queries and results cross in clear text unless the Caddy setup of `docs/hosting.md` is used.
