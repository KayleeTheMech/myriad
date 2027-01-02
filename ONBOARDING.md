# Onboarding

A guide for people joining the project: what Collective of Myriads is, what each part does, how to set it up, test it and
play with it. `REQUIREMENTS.md` is the requirement; this file only explains what exists today. The project was called
"swarmsearch" until 2026-10-30 and is now Collective of Myriads (technical name `myriad`: `MYRIAD_*` variables,
`myriad-*` compose projects).

## Your first hour

1. Read "What Collective of Myriads is" and "The components" below (10 minutes), then the "Overview" part of
   `ARCHITECTURE.md` (services and ports, a search and a vote in brief, ways to run it). Its "Reference" part holds the
   per-service detail and "Follow one request" (function by function); come back to it when you know what to change.
2. Set up (next to "Setup"): Rust only is enough for the first steps. `make check` builds everything from scratch and
   runs every test without containers; expect several minutes on a cold build.
3. `make config-check` renders the deployment configurations without starting anything (needs the `docker compose`
   binary, not a running podman machine). `make help-all` lists every target.
4. With podman set up, `make build` then `make up` starts three federated nodes; open `http://localhost:8080` and
   search "harbor". See "Experimenting".
5. Know where decisions live: `docs/decisions.md` holds what is decided (numbered `D NNNN`), `docs/policy-questions.md`
   what is still open. Check both before proposing a change to how something behaves.
6. Pick something to work on: "Contributing" at the end names the places to start.

## Words used here

- **D NNNN**: an entry of `docs/decisions.md` (the text still says "ADR 00NN" in places: the same decision, now D00NN).
  **P NN** and **work order N.NN** are historical notation for decisions taken between runs; the mapping table at the end
  of `docs/decisions.md` gives their entries. **Row N**: an item of the backlog to
  the CCC demo, which is not part of this repository. **PQ NN**: an open policy question, `docs/policy-questions.md`. **Run**: one session of
  Claude Code agents working on the repository, attended or overnight; most of the code was written that way. The
  logs of the runs stay on the machine that ran them.
- **CCC, M1, C1 to C3**: CCC is the Chaos Communication Congress in late December 2026, where the project is shown
  as an unattended display (a Raspberry Pi and a monitor). M1 is the README's first milestone (its test scenario);
  C1 to C3 are the checkpoints on the way to it, in the table below.
- **Slop**: pages made for search engines or by generators instead of for readers. Shared filters keep them out.
- **filters-1, holder**: `filters-1` is the one filters service of the compose setup, on node 1. The **holder** of a block
  filter is the filters service that takes its tags and signs its releases; the community root can name further holders
  (`docs/operator.md`, "Community").
- **Node**: index, crawler, engine and web of one operator. **Peer**: another node's engine this one queries,
  **high** trust (pinned key, always asked) or **low** (asked only on request).
- **Root, member, sibling**: in a community, the engine that certifies nodes (root), a node it certified (member),
  and a member's peer certified by the same root (sibling, high trust while certified).
- **Tagger key, issuer**: a user's signing key, kept in the browser; the node that certified it.
- **Filter, label, role**: a filter published by a filters service; a block filter (large) keeps pages out of the index;
  a label filter (small) marks results, and each search may favor or disfavor it (its role); a node subscription
  may give a label filter a default role (`favor`, `disfavor`) for searches that make no choice.
- **Verdict, cull**: a page put on a filter by enough votes; a whole domain put on the block filter by its share of slop
  verdicts.
- **Release, tier**: a filter's signed manifest and Bloom filter, fetched by subscribers; the size class that
  caps it (label about 2 MB, block 20 MB).
- **Locator**: one string for a filter, its URL with the host key, `<filter URL>#key=<key>`. **Tone**: a filter's colour
  (red, green, yellow, blue, purple, grey).
- **Adjacency penalty, slop share**: a host's remaining pages rank lower by the share of its pages blocked as slop.
- **RRF**: reciprocal rank fusion, how local and peer results are merged by rank, with weights per trust level.
- **Sentinel**: a query the feature test sends and then searches for in every log and volume; it must appear nowhere.
- **Strong and Pi roles, rehearsal**: the two congress nodes (a fast crawler; the slow one behind the monitor), and
  both run at home against the test web (`make congress-node … REHEARSAL=1`).

## What Collective of Myriads is

Collective of Myriads is a decentralised web search engine. Each person runs a **node**: their own crawler, their own index and
their own search engine. Nodes federate. A query on one node returns its local results merged with results that only
other nodes hold. The aim is search that does not depend on a hyperscaler. It indexes private network documents
without ever sharing them, and it keeps SEO and AI slop out through shared filters.

Where it stands:

| Checkpoint | Content | State |
|---|---|---|
| C1 | One node: crawler, index, search, web UI, test web with slop and Wikipedia | done |
| C2 | Three federated nodes: signed queries, trust levels, merging, re-fetch checks, crawl preferences | done; every gate item passed except the manual two-machine check. Open questions in D0012 |
| C3 | Bloom-filter subscriptions against slop and for bias labels (D0003, D0007, D0013) | done |
| overnight 2026-10-26 | Real-web readiness offline, hardening, hosting for friends behind a TLS reverse proxy (`docs/hosting.md`) | done |
| runs to the CCC demo | Batched commits, `make live-demo`, Bulma, CSP and scripted tagging, live demo crawl, maintainer dashboard, address ranges, browser tagger keys | in progress |
| after M1 | Firefox extension, peer exchange, native TLS between nodes | not started |

Decisions live in `docs/decisions.md`. Read D0001 (page ids), D0002 (private networks), D0004 (federation), D0006
(snippets and query privacy), D0011 (C2) and D0012 (C2's amendments and open questions) first.
A default the README leaves open counts as settled once decided in `docs/decisions.md`.

## The components

Every service is one Rust binary in one container. They talk HTTP and JSON; the wire types live in `crates/common`.

```
                       ┌──────────── node ─────────────┐
 browser ── web :8080 ── engine :29173 ── index :29171
                          │  :29174 ◄──► other nodes' engines (signed)
                          ├── crawler :29172 ── the web / test web
                          └── releases in, tags out ◄──► filters :29175 public, :29176 maintainer (node 1)
```

| Crate | Port | What it does |
|---|---|---|
| `common` | – | Wire types (`SearchResponse`, `IngestDocument`, `FederationRequest`, `NodeInfo`, `Certificate`, `RevocationList`, `CrawlOffer`, …), the `MYRIAD_PEERS` parser used by engine and filters, canonical page ids (D0001), signing, the configuration-file loader (`config.rs`), startup helpers |
| `index` | 29171 | Tantivy index. English, German and French are stemmed; other languages go into a neutral field. Two indexes: public (`/documents`, `/search`) and private (`/private/…`), so intranet pages never leave the node. Builds snippets per D0006. `GET /pages` lists the public pages oldest first with their fetch validators, the crawler's revisit list; `PUT`/`GET /slop-counts` keeps the crawler's blocked and ingested counts per host in `slop-counts.json` |
| `crawler` | 29172 | Fetches pages politely (robots.txt, per-host interval, one global bandwidth limit), extracts text and language, and posts the result to the index. Public crawl from `MYRIAD_SEEDS`, private crawl from `MYRIAD_PRIVATE_SEEDS`; the address check of D0002 keeps the public crawl off private networks, with the operator's local, allow and deny ranges and allowed host names (`MYRIAD_LOCAL_CIDRS`, `MYRIAD_ALLOW_CIDRS`, `MYRIAD_ALLOW_HOSTS`, `MYRIAD_DENY_CIDRS`, D0019). With `MYRIAD_REVISIT_INTERVAL_S` the public crawl never ends and revisits the index's oldest pages; `MYRIAD_SCAN_CIDRS` (off by default) probes the allowed ranges for web servers no page links to. `MYRIAD_MAX_SITE_HOPS` bounds the links that leave a domain. With `MYRIAD_SHARED_SEEDS` it offers those seeds to its engine every 30 s and crawls only the share the engine names, keeping out of the sites other nodes own (`docs/operator.md`, "Shared crawl seeds"). Its requests to the index end after 120 s. The API answers only local `Host` names and refuses cross-site requests, as the engine's user API does. `GET /status` reports progress per host, refusals by reason, the last block events, and per scope the pace, bytes, fetch errors by reason and the public crawl's last 20 pages; `POST /verify` re-fetches a page for the engine; `POST /seeds` queues a site volunteered through the web's `/submit` (202, 400 or 503), `GET /seeds` lists the volunteered seeds and `DELETE /seeds` removes one (204 or 404; no login, so the port stays on `127.0.0.1` only) |
| `engine` | 29173, 29174 | 29173 is the user API: `GET /search?q=…&local_only=…&low_trust=…&limit=…` (20 results by default, at most 100); `GET /peers` lists each configured peer with trust, public key, current weight, suspension end, the outcome and time of the last query sent, and what the peer last said of itself (in memory, empty after a restart); the tag routes keep one queue per caller and send held tags themselves. 29174 is the federation port: `POST /federation/search`, signed with the node's Ed25519 key; `/federation/info` and the info poll every 60 s feed the peers page (a member's info carries its node certificate, which its siblings check; renewals ride in the revocation poll); the port's refusals are a bare status; `/federation/crawl-offer` answers high-trust peers with the crawler's offered seeds, and `POST /crawl/share` on 29173 gives the crawler its share. `GET /community/status` counts the revocation answers the node could not verify. It merges local and peer results by reciprocal rank fusion, rate-limits peers, and spot-checks peer results through the crawler, suspending peers that fail. It fetches each subscribed host's signed filter index (titles, descriptions, criteria, tones), follows the host's label filters, and names a second host's filter of a taken name `<name>@<key8>`; a search may choose its own favor and disfavor filters (`favor=`, `disfavor=`). Subcommands: `config`, `keygen`, `invite [node] [--count N]`, `join <code>`, `join --renew`, `revoke`, `delegate` (`docs/operator.md`) |
| `filters` | 29175, 29176 | The filter maintainer (`filters-1` on node 1): takes tags on 29175, forms page verdicts (at most `MYRIAD_VOTES_PER_ISSUER` votes per issuer, the page checked against the node's index) and domain culls (a sample fetch through the crawler), and signs releases and a daily filter index (`GET /filters`). Its store `filters.json` is the record of hosted filters; on 29176 (bearer token) the maintainer reviews, creates, retires and reopens labels, and exports or imports a block filter's record for a handover. Follows the community root's revocations and delegations through its node's engine |
| `web` | 8080 | The search page. HTML and CSS, styled with Bulma 1.0.4 (MIT, pre-compiled, vendored in `crates/web/static/vendor/bulma/`; `make deny` does not see it); JavaScript only where it clearly helps, minimal vanilla without dependencies or build step (`CLAUDE.md`, Conventions). Two checkboxes (local only, ask low-trust peers) and the peer list. Scripts, all in `static/js/`: `tagging.js` on the results page (a click on a label button tags at once with a 15 s hold and a toast to cancel, a counter-vote, batch mode behind a toggle, the consent dialog; without it the same forms post and reload the page); `tagger.js` holds the user's tagger key in the browser (register, login, backup file, signing tags; D0076, `docs/operator.md` step 8), without it tags go out as anonymous reports; `display.js` updates the display page; `filters.js` sends "Subscribe from your node" to the user's home node; `submit.js` solves the proof-of-work of `/submit`. A login on `/account` opens a web session (30 days by default, `MYRIAD_SESSION_DAYS`, kept in `sessions.json` in the web's `MYRIAD_DATA_DIR`), so a user's queue and own filters follow them to any browser and the header shows their name. Every response carries a Content-Security-Policy that allows only the service's own files, so templates hold no inline script, style or event handler. `/maintainer` is the maintainer dashboard (D0086): a login with the node's token file (`MYRIAD_MAINTAINER_TOKEN_FILE`, at least 32 characters; unset turns it off), then the crawl first (start, pace, bytes, fetch errors by reason, the public crawl's recent pages), a "Volunteered sites" panel (the sites volunteered through `/submit`, each with a Remove button), block events, the engine's releases and the node's figures, reloaded every 10 s. Private crawl hosts appear only as a count. Compose turns it on for every node |
| `testbed` | 29900–29902 | `mock-sites` serves the generated test web: a blog, two newspapers, two mixed and two slop hosts, `intranet.test`, plus Wikipedia samples. `wiki-sample` builds the Wikipedia samples. The crate also holds the container tests |

Every service has the same shape. `src/main.rs` only starts it, `src/config.rs` reads its settings (the crawler's
`src/settings.rs`), and
`src/routes.rs` lists every endpoint, grouped by area, so any request is found there first. The handlers live in
files named for their area. A large area is a folder: `area.rs` or `area/mod.rs` with its parts beside it. A module's
unit tests sit next to it, inline when short or in `area/tests.rs`, with shared helpers in `src/testutil.rs`.

- **Crawler:** `crawl/` holds the crawl: `run.rs`, `page.rs`, `fetch.rs` (HTTP, time and bandwidth limits),
  `frontier.rs` (the link queue and the domain-hop table), `robots.rs`, `ingest.rs`, `revisit.rs`, `blocks.rs` (block
  filters, purges, slop counts), `verify.rs` (re-fetch and existence checks), `scan.rs`, `volunteer.rs` (volunteered
  seeds), `share.rs` (the crawl share), `activity.rs` (`/health`), `config.rs` (the crawl's own limits), and
  `counts.rs`, `urls.rs`, `rdns.rs` (status counters, link and scope checks, the seed scan's reverse lookups). `net.rs` holds the D0002 address
  check, `extract.rs` the text extraction, `status.rs` `/status` and `seeds.rs` `/seeds`.
- **Index:** `store/` holds the tantivy store (schema, analysis, query, search, listing). `ingest.rs`, `search.rs`,
  `pages.rs` and `slop.rs` are the endpoints; `engine_filters.rs` polls the engine's filters.
- **Engine:** `search.rs`, `federation.rs` (the 29174 endpoint), `peers/` (fan-out with its back-off, merge, re-fetch, info poll, the
  one signed-request client in `http.rs`, `peers.json`), `filters/` (subscriptions, releases, followed labels, `/filters`), `local/` (tag queues and holds),
  `issuer.rs` (invite codes, certificates), `users/` (accounts), `user_filters/` (users' own filters), `community/` (root,
  member, revocation lists, sibling checks, delegations, `GET /community/status`), `shares/` (crawl shares: the
  crawler's offer, peers' offers, the split), `evidence.rs` and `keys.rs`; `cli.rs` holds the subcommands.
- **Filters service:** `tags.rs` (taking votes), `rules.rs` (verdicts, culls), `release.rs`, `store.rs`, `state.rs`,
  `evidence.rs`, `community.rs`, `handover.rs`, `holders.rs` (a block filter's further holders) and `maintainer.rs`.
- **Web:** `search.rs`, `tagging.rs` (with the queue, consent and submission), `account.rs`, `session.rs`, `filters.rs`, `subscribe.rs`,
  `peers.rs`, `display.rs`, `submit.rs` (`/submit`), `footer.rs` (footer and `/about`), and the dashboard in `maintainer/`. Templates are grouped by page area under
  `templates/`. Our own CSS and scripts are in `static/css/` and `static/js/`, and Bulma and Lucide in
  `static/vendor/`. `static/js/dashboard.js` keeps what the maintainer opened on the dashboard open across its 10 s
  reload; `static/js/vectors.js` drives `vectors.html`.
- **Common:** the wire types shared by every service (the federation requests and answers, the crawl shares, the
  `MYRIAD_PEERS` parser in `peers.rs`), signing, settings files, and `subscription.rs`, which fetches and verifies
  releases for engine, index and crawler.

Peers have a trust level (D0004). **High** peers are pinned with their key and asked on every query. **Low**
peers are asked only when the user ticks "low trust"; their key is saved on first answer (`peers.json`). A
**community** peer is high while it holds a valid node certificate of the same root, else low
(`docs/operator.md`, "Community").

### Pages a newcomer sees

| Page | What it shows |
|---|---|
| `/` and `/search` | The search form with a closed "Ranking" toggle (Favor, Disfavor or Neither per filter, for this search), the peer list above the results (a visitor without a login sees "N peers, M answering" unless `MYRIAD_PEERS_SHOWN_TO=everyone`), results with label badges in the host's tones (a filter title ending in a parenthesis, such as "Transphobic (Shinigami Eyes)", adds that text to the badge, hidden below 768 px) and tag buttons, and "Did you mean ...?" above the results when the node's index has `MYRIAD_DID_YOU_MEAN` on (the default) and few pages match. An amber notice above the results says they come from the peers only when this node's index was busy, failed or timed out. A search started from another site (a link) runs local only. Over `MYRIAD_SEARCH_PER_MINUTE` (120) from one address the page is a 429 notice with the form refilled |
| `/filters` | The subscribed filters with the host's title, description, criteria ("What belongs on it"), key fingerprint and locator (`<filter URL>#key=<key>`; the node's own filters show the public address `MYRIAD_PUBLIC_FILTERS_URL` when set, the one other nodes can reach); until the host's index is verified, the node's presets. "Subscribe from your node" on filters of other hosts, Unsubscribe on the logged-in user's own |
| `/subscribe` | "Add a filter": paste a locator; the filter opens as an overlay with its tone, title, description, criteria, use, host and key, and Accept or Decline when logged in; the filter then badges and ranks only that user's results. A link from elsewhere (another node's "Subscribe from your node") first shows only the locator and "Show the filter", so no other site makes this node fetch anything |
| `/peers` | Every configured peer: trust shield, URL, state, weight, and what it last said of itself (pages indexed, version, uptime, filters it hosts and uses); visitors without a login see only counts unless `MYRIAD_PEERS_SHOWN_TO=everyone`; the stats strip's two peer tiles open it |
| `/display` | The monitor's page, no login: the node's figures, the public crawl's progress and last 20 pages, the peers and their state (counts only unless `MYRIAD_PEERS_SHOWN_TO=everyone`); never the private crawl, refusals or events. Updates every 5 s with JavaScript, reloads every 30 s without |
| `/submit` | "Index your webpage" (linked in every page's footer): paste a URL; the browser first solves a small proof-of-work (about half a second, more after each submission from the same address within two minutes), then the web hands the URL to the crawler's `POST /seeds`. Limits: 3 an hour per address, 50 a day per node. Needs JavaScript |
| `/about` | What the project is, a link to `/submit`, and the project link when `MYRIAD_PROJECT_URL` is set |
| `/account` | Log in or register with an invite code (both open a web session, at most 10 per user by default; "Log out" ends this browser's, "Log out everywhere" all; a password change ends the others); "Keys and backups" (backup file, key storage, password, new certificate) behind a closed toggle. Needs JavaScript and `localhost` or HTTPS |
| `/tags` | Redirects to `/` (the page of pending tags is gone). Behind it: `GET /tags/queue` (JSON, for batch mode), `GET /tags/consent` (the consent content for the dialog) and `POST /tags/submit`, which answers a form with a page saying what was sent and a script with the counts; with JavaScript a toast with an Account link also says when the maintainer rejected tags (for example for a replaced certificate), which are then no longer queued |
| `/maintainer` | The dashboard behind the node's token: the crawl's pace, bytes, fetch errors and recent pages, the volunteered sites with Remove, releases, block events, the node's figures; on node 1 the Labels panel (create, retire, reopen labels); "Log out" and "Log out everywhere" |

The web answers only `localhost`-like and single-label host names unless `MYRIAD_WEB_HOSTS` names more; `make up-node
WEB_ON_LAN=1` publishes it on the LAN address for phones (signed votes still need HTTPS).

## Setup

You need:

- **Rust** stable (edition 2024; no minimum version is pinned, the last runs used 1.99), with `rustfmt` and `clippy`: `rustup` or Homebrew. Enough for
  `make check`, `make config-check` and the unit tests; the other targets need the containers below.
- **GNU make** and, for the examples below, `jq`.
- **podman** with the `docker` CLI and `docker compose`, used through `docker context use podman` (on macOS:
  `podman machine init`, `podman machine start`, then check `docker context ls` shows a `podman` context; the
  Makefile calls plain `docker compose`). The setup has been run on macOS only; on Linux expect surprises, see the
  two-machine tips. Give the podman
  machine enough memory: `make up` runs 13 service containers (four per node and filters-1) plus the mock hosts, and it has run on a machine with
  8 GB (memory use is not measured).
  - Disk: every build leaves untagged builder images behind. If a build fails with `no space left on device`,
    `docker image prune` frees them. It removes the untagged images of every project in that podman machine, so on a
    shared machine check with its other users first. Never prune volumes or tagged images there.
- **cargo-deny** for `make deny`: `cargo install cargo-deny`.
- `curl` (the Makefile's readiness checks use it).
- Optional, for the Wikipedia hosts: about 1.5 GB free and one run of `make testbed-data`. It downloads three pinned
  Kiwix files (about 560 MB), verifies their SHA-256 and unpacks and samples them in containers.

Then:

```bash
git clone https://github.com/KayleeTheMech/myriad.git && cd myriad
make            # the everyday targets; make help-all lists every target with one line of explanation
make check      # format check, lint and unit/integration tests; no containers (first run: a full build)
```

## Running the tests

Everything goes through the `Makefile` at the repository root; CI runs the same targets.

| Command | What it runs | Needs |
|---|---|---|
| `make check` | `cargo fmt --check`, clippy with warnings as errors, every unit and integration test | Rust only |
| `make deny` | Licences, advisories and sources of all dependencies | cargo-deny |
| `make feature-test` | Starts the three nodes from empty volumes, waits for their crawls, then runs in this order: `crates/testbed/tests/{crawl,feature,federation,filters,membership,adversarial,hosted,partition,crawl_share}.rs`; `peer_filters.rs` with engine-3 restarted holding engine-2 high (a search on node 2 sends its filters to engine-1, which applies them, and engine-3, which fetches them one per 20 s); `per_issuer.rs` with filters-1 restarted at one counted vote per issuer, a verdict minimum of 2 and probation 0 (three users of node 1 form no verdict, one user of node 2 completes it); `{pyramid,revocation,succession,tagger,volunteer}.rs`; `vote_path.rs` with filters-1 restarted in probation 0. Filters-1 goes back to compose's settings after each of its two phases, engine-3 after its one. `crawl_share` posts each node's offer to its engine as a crawler would and checks that only the two high-trust nodes split the sites; `revocation` has node 2 join the root, be revoked and accept the signed 410; `succession` has a silent block-filter holder replaced by the next one in the root's order; `volunteer` hands node 1 a page through "Index your webpage" and removes the seed again; `vote_path` takes three users' votes, two sent to the engine and one through the web's `/tag`, until a verdict badges the page on node 1 and ranks it down on node 2 (the browser's JavaScript is not run). Then it checks that the sentinel query appears in no container log and no data volume and deletes the nodes and their volumes | containers |
| `make wikipedia-test` | Like `feature-test`, with each node also crawling one Wikipedia host, but it runs `crates/testbed/tests/{wikipedia,crawl,federation,filters,shinigami}.rs`. Without `feature.rs` no sentinel query is sent, so its sentinel check proves nothing | containers, `make testbed-data` |
| `make evidence-hosted-test` | Three fresh nodes with filters-1 on the hosted overlay's evidence variables: a verdict needs a held page, a cull the crawler's sample (`crates/testbed/tests/evidence_hosted.rs`); deletes all nodes' data; not in CI | containers |
| `make revisit-test` | One node revisiting every 15 s: a changed page re-indexed, a gone one deleted (`crates/testbed/tests/revisit.rs`); deletes all nodes' data; not in CI | containers |
| `make demo` | Sets up the three-node demo with the Wikipedia server and checks the demo sheet (`crates/testbed/tests/demo.rs`); leaves the nodes running (`docs/demo.md`) | containers, `make testbed-data` |
| `make search-quality` | Known-item search on the Wikipedia sample: rank 1, top 10 and MRR; `SEMANTIC=1` adds the static-embedding comparison (`make semantic-model` once) | Rust only, `make testbed-data` |
| `make install-check` | Stages the Linux systemd install (`systemd/`, `make install`) under `target/install-stage` and checks the files | `make release` |
| `make node-test` | The single-node targets: start, LAN address, `NODE`/`MAX_PAGES`, reset | containers, a LAN address |

The three container targets **delete all nodes' volumes** (indexes, `peers.json`) before and after, so that
leftovers of earlier runs cannot change results. The keys in `keys/` stay.

Container tests are `#[ignore]`d so that `make check` stays container-free; the Makefile runs them with `--ignored`.

Single tests:

```bash
cargo test -p engine federation::tests           # one module
cargo test -p crawler verify -- --nocapture      # by name, with output
make up && cargo test -p testbed --test federation -- --ignored node_2   # one container test against running nodes
make down
```

Unit and integration tests start real servers on `127.0.0.1:0` and talk to them with reqwest; there are no mocks.

## Experimenting

### Three nodes on one machine

```bash
make build                       # build the images once (the only target that builds)
make up                          # creates node keys in keys/, starts everything from those images
                                 # (make up warns when an image was built from another commit)
make pull IMAGE_TAG=<commit>     # or fetch the six test images CI built for that commit
open http://localhost:8080       # node 1; node 2 is :8081, node 3 is :8082
make logs                        # follow all logs
make down                        # stop; the volumes (indexes, peers.json) stay
make reset                       # stop and delete the volumes too
```

Node 1 trusts node 2 high and node 3 low. Node 2 trusts both high. Node 3 trusts both low, so by default it searches
alone. Tick "Include low-trust peers" in its UI to see the difference. The peer list above the results shows who was asked
and what happened.

Useful requests while it runs:

```bash
curl 'localhost:29173/search?q=harbor&low_trust=true' | jq          # node 1's engine, with the peer list
curl 'localhost:29173/search?q=harbor&local_only=true' | jq '.results | length'
curl localhost:29172/status | jq                                    # node 1's crawl progress per host
curl localhost:29172/health | jq                                    # crawler activity (D0010)
curl 'localhost:29171/private/search?q=intranetonly9c4e1f' | jq     # node 1's private index; no engine returns it
curl -H 'Host: blog.test:29900' localhost:29900/manifest.json | jq '.[0]'   # ground truth of a test host
curl -H 'Host: blog.test:29900' localhost:29900/requests.json | jq '.[0]'   # every request it served, with client IP
```

To open result links (they point at `*.test` hosts) in a browser, add this line to `/etc/hosts`:
`127.0.0.1 blog.test news-a.test news-b.test mixed-a.test mixed-b.test slop-a.test slop-b.test`.

### One node, and federation between two machines

`make up-node` starts only node 1's services with the test web and publishes the federation port 29174 on the LAN
address. Everything else stays on `127.0.0.1`, since none of the other ports has authentication. To crawl the real
web instead, use `make live-demo SEEDS=… CONTACT=…` (`docs/operator.md`, "First real-web crawl"): one node, no peers,
its own project `myriad-live` and volumes, so the real-web index never mixes with a test-web one. It uses the
same host ports, so stop the other nodes first.

```bash
# machine A
make up-node NODE=1               # prints the web URL, federation URL, public key and MYRIAD_PEERS lines
# machine B (a different NODE, so it crawls different hosts)
make up-node NODE=2 PEERS="http://<A's address>:29174 high <A's key>"
# machine A again, with the line machine B printed
make up-node NODE=1 PEERS="http://<B's address>:29174 high <B's key>"
```

| Variable | Default | Meaning |
|---|---|---|
| `NODE` | 1 | Which node's seeds to crawl (1, 2 or 3) |
| `WIKIPEDIA` | unset | `1` adds that node's Wikipedia host (after `make testbed-data`) |
| `MAX_PAGES` | 200 | Fetches per host; works for `make up` too |
| `PEERS` | empty | The engine's `MYRIAD_PEERS`: `url trust [key]`, comma-separated |
| `LAN_IP` | detected | Address 29174 is published on; `127.0.0.1` keeps the node local |

Other targets: `make status` (print the details again), `make down` (stop, keep data), `make reset` (delete the
node's volumes; the key in `keys/` stays and is installed again by the next `make up-node`). To crawl again, restart
the crawler: `docker compose restart crawler-1`. Machines whose clocks differ by more than 60 s refuse each other's
requests.

Tips for the two-machine setup. Nothing in this list has been tried on two machines yet.

- **Both machines must be reachable on the LAN.** A machine forced into a full-tunnel VPN, such as a company laptop,
  usually is not, and setting `LAN_IP` does not change that. Use two machines outside any VPN. The single-node
  targets have only run on macOS so far, so on Linux expect first-run surprises:
  - `LAN_IP` is detected with `ip route get`;
  - with rootless podman and pasta, the per-IP limits may see every client as one address (D0011 "Open");
  - with `WIKIPEDIA=1`, D0095's Linux items apply.
- **Same commit on both machines.** The test hosts are generated by code. If the pages differ, re-fetch checks get
  404s, and three fails suspend the peer for 24 h. The suspension is saved in `peers.json`; `make reset` clears it.
- **Check the port first.** From machine B, run
  `curl -s -o /dev/null -w '%{http_code}\n' -X POST http://<A's address>:29174/federation/search`. 401 means A is
  reachable (the request is unsigned). A timeout means a firewall or a wrong address. If the detected address is
  wrong, set `LAN_IP` by hand, and pass the same `LAN_IP` to `make status`.
- **Paste one `PEERS` entry, with the `<…>` placeholders replaced.** A bad value stops the engine at startup. `make
  up-node` then fails after up to 60 s, printing the containers' state and their last log lines, the engine's reason
  among them.
- **Why a peer did not answer** shows in the peer list above the results, and in `docker compose logs engine-1` at
  warn level: request failed, timed out, the HTTP status it answered (401 from a peer often means the clocks
  differ), bad signature, key mismatch, incompatible (the peer runs another protocol version, `Myriad-Protocol`; upgrade
  the older node). A peer that was unreachable, timed out or answered 429 is skipped for 30 s, then 60 s and so on up to 1 h, logged
  as "not asked for … s"; `docker compose restart engine-1` clears that.
- **Remote results are easy to miss.** The web UI shows the top 20, where `blog.test` pages that both machines hold
  come first (D0041). Search for the exact title of a page only the other machine crawled. Or ask for more:
  `curl 'localhost:29173/search?q=…&limit=100' | jq '.results[].url'`.
- **`peers.json` is read only at startup** and rewritten from memory, so edits while the engine runs are lost.

### Configuration

Services read `MYRIAD_*` environment variables; compose sets them per node. Each variable can also be a key in a TOML
file (`MYRIAD_CONFIG`, else `/etc/myriad/<service>.toml`): the name without `MYRIAD_`, lowercase. A variable beats
the file, the file beats the default; `config/<service>.toml` lists every setting with its default, and
`<service> config` prints what is in effect (`docs/operator.md`, "Configuration files"). The most useful ones to try:

| Service | Variables |
|---|---|
| crawler | `MYRIAD_SEEDS`, `MYRIAD_PRIVATE_SEEDS`, `MYRIAD_CONTAINED_SEEDS` (public seeds whose hosts lead to no other host), `MYRIAD_MAX_PAGES_PER_HOST` (50,000), `MYRIAD_MAX_PAGES_PER_DOMAIN` (unlimited), `MYRIAD_MAX_PAGES_PER_VOLUNTEERED_DOMAIN` (500), `MYRIAD_MAX_DEPTH` (5), `MYRIAD_MAX_SITE_HOPS` (unlimited; domain changes from a seed, `make live-demo` sets 1), `MYRIAD_BANDWIDTH_KBPS`, `MYRIAD_HOST_INTERVAL_MS`, `MYRIAD_MAX_CRAWL_DELAY_SECS` (60), `MYRIAD_ALLOW_DOMAINS`, `MYRIAD_DENY_DOMAINS`, `MYRIAD_LANGUAGES`, `MYRIAD_ENRICH_FROM_PEERS`, `MYRIAD_LOCAL_CIDRS`, `MYRIAD_ALLOW_CIDRS`, `MYRIAD_ALLOW_HOSTS`, `MYRIAD_DENY_CIDRS`, `MYRIAD_DENY_CIDRS_FILE` (address ranges, `docs/operator.md`), `MYRIAD_ACCEPT_UNVERIFIED_TLS`, `MYRIAD_REVISIT_INTERVAL_S` (continuous crawl), `MYRIAD_SHARED_SEEDS` (seeds offered to the high-trust nodes' split; needs `MYRIAD_ENGINE_URL`), `MYRIAD_MAX_VOLUNTEERED_SEEDS` (10,000) |
| web | `MYRIAD_ENGINE_URL`, `MYRIAD_CRAWLER_URL` (dashboard and display page), `MYRIAD_MAINTAINER_TOKEN_FILE` (dashboard login; unset turns `/maintainer` off), `MYRIAD_WEB_SECURE_COOKIE`, `MYRIAD_TRUSTED_PROXIES`, `MYRIAD_WEB_HOSTS` (further host names it answers), `MYRIAD_FILTERS_MAINTAINER_URL` (the Labels panel), `MYRIAD_DATA_DIR` (`sessions.json`), `MYRIAD_SESSION_DAYS`, `MYRIAD_SESSIONS_PER_USER`, `MYRIAD_PEERS_SHOWN_TO` (`users` or `everyone`), `MYRIAD_SEARCH_PER_MINUTE` (120 searches a minute per address, then a 429 page) |
| crawler memory | `MYRIAD_MAX_HOSTS` (100,000), `MYRIAD_MAX_QUEUED_LINKS` (100,000; a host with spaced requests holds one worker and parks at most this divided by the workers), `MYRIAD_MAX_SEEN_LINKS` (1,000,000; also bounds the slop page record), `MYRIAD_ROBOTS_CACHE_ORIGINS` (1,000), `MYRIAD_MAX_NESTING` (512, depth of the parsed tree) |
| index and crawler | `MYRIAD_ENGINE_URL` (filters from the node's engine), `MYRIAD_FILTER_POLL_SECS` (60), `MYRIAD_FILTER_WAIT_SECS` (crawler only, 60: how long the first crawl waits for the block filters) |
| index | `MYRIAD_FAVOR_MULTIPLIER` (1.5), `MYRIAD_DISFAVOR_MULTIPLIER` (0.3), `MYRIAD_ADJACENCY_PENALTY` (0.5), `MYRIAD_INDEX_MAX_SEARCHES` (32 searches at once, then 503) |
| engine | `MYRIAD_PEERS`, `MYRIAD_ANSWER_FROM` (`anyone` or `peers`), `MYRIAD_RRF_WEIGHT_{LOCAL,HIGH,LOW}`, `MYRIAD_MERGE_SOURCE_BONUS` (0.1), `MYRIAD_LOW_TRUST_SHOWN` (5), `MYRIAD_PEER_TIMEOUT_MS`, `MYRIAD_FEDERATION_TIMEOUT_MS`, `MYRIAD_RATE_PER_{KEY,IP}`, `MYRIAD_RATE_UNKNOWN_KEYS`, `MYRIAD_REFETCH_PER_MIN`, `MYRIAD_PEER_SUSPEND_SECS`, `MYRIAD_SUBSCRIPTIONS`, `MYRIAD_SUBSCRIPTION_POLL_SECS` (600), `MYRIAD_TRUSTED_PROXIES`, `MYRIAD_ROOT`, `MYRIAD_ROOT_POLL_SECS` (600; community, `docs/operator.md`), `MYRIAD_HOSTED_FILTERS_URL`, `MYRIAD_PUBLIC_FILTERS_URL`, `MYRIAD_MAX_FILTERS` (32, users' filters included), `MYRIAD_EXCLUDED_LABELS`, `MYRIAD_MAX_USER_FILTERS` (20), `MYRIAD_USER_FILTER_POLL_HOURS` (1), `MYRIAD_FAVOR_MULTIPLIER`/`MYRIAD_DISFAVOR_MULTIPLIER` (as the index's) |
| filters | `MYRIAD_FILTERS`, `MYRIAD_FILTERS_META` (seed the store), `MYRIAD_VOTES_PER_ISSUER` (1), `MYRIAD_VERDICT_MIN_VOTES` (3), `MYRIAD_EVIDENCE_ENGINE_URL`, `MYRIAD_EVIDENCE_CRAWLER_URL`, `MYRIAD_ROOT`, `MYRIAD_REVOCATIONS_URL` |
| engine | `MYRIAD_LOCAL_ONLY`, `MYRIAD_QUERY_LOW_TRUST`: the switches' defaults. Compose and the Makefile set neither, so both are off. The web reads them from the engine's `GET /defaults` (D0012) |
| index | `MYRIAD_DATA_DIR`, `MYRIAD_SNIPPET_MAX_CHARS` |
| all | `MYRIAD_BIND` (listen address), `RUST_LOG` (default `info`; the PDF parser's warnings show only if it names `pdf_extract`) |

Invalid values stop the service at startup with the variable's name. The decisions (`docs/decisions.md`) give each variable's meaning and
default (0009 for the crawler limits, 0011 for federation).

## Rules of the code

From `CLAUDE.md` (the repository's guidance file for coding agents; it applies to people as much):

- One library per concern: axum, reqwest with rustls, serde_json, askama, tokio, tracing. Versions are declared once in
  the root `Cargo.toml`. New dependencies must pass `make deny`.
- Minimal abstractions: no trait per service, no mock layers, no wrapper types for one value.
- Code lives in the crate that uses it; it moves to `common` only when a second crate needs it.
- Comments are short and say why.
- **Queries are never logged or written to disk** (D0006). The feature test sends a sentinel query and fails if it
  shows up anywhere.

## Contributing

Where to start, from small to large:

- **Run it and read a test.** `crates/testbed/tests/federation.rs` is the shortest path from "three nodes" to the
  code. Anything that surprised you in this guide is a fix worth sending.
- **Take an evening-sized change.** `docs/good-first-changes.md` lists a few, easiest first, each with the files to open and the test to run.
- **Pick an open problem.** `docs/open-problems.md` lists the unsolved parts (query routing, release distribution,
  the browser extension, discovery of peers, TLS between nodes, a node on a Raspberry Pi, ...), each with where to start
  in the code and a rough size (an evening, a weekend, weeks).
- **Ask the maintainer** what is in flight, since the repository is worked on by agent runs too.
- **Open policy questions** (`docs/policy-questions.md`) need opinions, not code: who may list a page, what a user
  learns, what the system claims. What is already decided is in `docs/decisions.md`; read the entry before changing
  the behaviour it covers.

A change that adds a figure to the display page, as an example of how far one change reaches: the figure's wire type
in `crates/common/src/crawl.rs` (or `stats.rs`), the service that counts it (the crawler's `crawl/counts.rs`, or the
index's `/stats`), `crates/web/src/display.rs` (`collect`), `crates/web/templates/display/display.html` and
`crates/web/static/js/display.js` (which rebuilds the same list from `/display/data`), then the tests that pin the page's
figures: `crates/web/tests/display.rs` and, for a crawler figure, `crates/crawler/src/crawl/tests/status.rs`. Run just those with
`cargo test -p web --test display` and `cargo test -p crawler status` before the full `make check`.

How to submit: the repository has no public remote yet, so there is no pull-request flow. Until there is one, send
your change as a patch (`git format-patch`) or a branch to whoever recruited you, and say which `make` targets passed.

Before a change: `make check` must pass (CI runs it and `make deny` on every PR update; `make feature-test` runs on opened PRs and `v*`/`ci-*` tags); a route or a `file.rs::name` in `docs/protocol.md` that no longer exists
fails it (`crates/testbed/tests/protocol_doc.rs`), and so does a `MYRIAD_*` variable, `make` target or repository path in this guide and the other operator documents that does not exist (`crates/testbed/tests/operator_docs.rs`). Decisions go into
`docs/decisions.md` as provisional entries that the maintainer confirms; propose one to her. Never edit `REQUIREMENTS.md`
without asking, since it is the requirement and wins every conflict.

## Where to look next

- `ARCHITECTURE.md`: an overview first (services, ports, a diagram, how a search and a vote flow), then per-service
  detail, data flows, where each filter acts, and the trust and privacy boundaries, with links to the decisions and a
  section "Follow one request" that names the function of each step.
- `docs/protocol.md`: the wire protocol between nodes (signed requests, info, certificates, revocations), with the
  code that implements each part.
- `docs/demo.md`: an eight-minute demo on three nodes with a live Wikipedia crawl; `make demo` sets it up and leaves
  the nodes running, `make demo-crawl` starts the crawl during the demo (needs `make testbed-data` once).
- `docs/operator.md`: running your own node and federating it with node 1 (keys, peers, invites, reset), the
  configuration files, the dashboard, display and peers pages, the congress setup and congress nodes, the community
  root, followed labels and per-search ranking, the filters service's evidence checks and handover, and installing a
  node as systemd services without containers (`make release`, `make install`).
- `docs/design-stand-display.md`: the display design for the unattended CCC stand; `make invites` prints the invite
  cards.
- `docs/hosting.md`: putting node 1 on the internet for friends: Caddy with TLS, web UI logins, the filters' public port
  (`make up-hosted`, `make web-user`; unverified).
- `docs/decisions.md`: every decision, numbered `D NNNN`: what is decided and why. `docs/policy-questions.md`: the
  open policy choices.
- `docs/history/`: logs of runs and retired process documents; local to whoever ran them and git-ignored, so a fresh
  clone has none. Not a source for current decisions.
- `crates/testbed/tests/`: the container tests are also the best executable description of how the system behaves.
