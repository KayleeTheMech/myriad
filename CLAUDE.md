# CLAUDE.md

Guidance for Claude Code in this repository.

## Sources of truth

- `REQUIREMENTS.md` is the requirement and wins every conflict. Do not edit it unless asked.
- What the requirements leave open is settled by an entry in `docs/decisions.md`. Do not invent defaults; list open
  choices for the human instead.
- Runs log to `docs/history/run-<date>/`, which git ignores. Decisions go to `docs/decisions.md` as provisional
  entries; the maintainer confirms them later.
- `docs/policy-questions.md` holds the open policy and trust choices (who can list a page, what a user learns, what
  the system claims). Add new ones there with options; never decide one in a run.

## Build and test

Everything runs from the repository root through the `Makefile`: `make` lists the everyday targets, `make help-all`
every one, grouped.

```bash
make check          # fmt check, clippy -D warnings, all unit/integration tests (no containers)
make deny           # cargo-deny: licences, advisories, sources (cargo install cargo-deny)
make feature-test   # three federated nodes from empty volumes; crawl, feature, federation, evidence, filters,
                    # membership, adversarial, hosted, partition and crawl_share tests; the peer_filters test with engine-3
                    # trusting engine-2; the per_issuer test with filters-1 at one vote per
                    # issuer; pyramid, revocation, succession (block-filter holders), tagger and volunteer tests; then the vote-path test with
                    # filters-1 in probation 0; sentinel check
make evidence-hosted-test  # three fresh nodes, filters-1 with the hosted overlay's evidence variables; evidence_hosted test; not in CI
make wikipedia-test # the Wikipedia hosts too; wikipedia, crawl, federation, filters, shinigami tests (make testbed-data once)
make revisit-test   # one node revisiting every 15 s (continuous crawl); deletes all nodes' data; not in CI
make node-test      # the single-node targets (up-node, status, reset) and config-check; not in CI
make config-check   # render and check the live demo's, the hosted node's and both congress roles' configuration;
                    # nothing starts
make build          # build the service images (SERVICE=<name> for one); the only target that builds. The start
                    # targets (up, up-node, up-hosted, live-demo, congress-node) refuse to start without the images
                    # and warn about one built from another commit: run make build after a code change.
make pull           # pull the six test images from IMAGE_PREFIX tagged IMAGE_TAG and tag them for compose
make publish        # build and push the six test images to IMAGE_PREFIX tagged IMAGE_TAG
make live-demo      # node 1 on the real web, SEEDS and CONTACT required; own project myriad-live
make demo           # three nodes, Wikipedia server, scripted tags, demo sheet; make demo-crawl starts the live Wikipedia crawl
make up             # the three nodes and filters-1
make up-node        # one node with the testbed, federation port 29174 on the LAN address (NODE, PEERS, MAX_PAGES,
                    # WEB_ON_LAN=1 also publishes the web there, …)
make congress-node  # a congress node (ROLE, SEEDS, CONTACT, ALLOW_CIDRS, TLS_NAME or PLAIN_LAN=1; project
                    # myriad-congress)
make congress-keys  # the Pi's own filters key and maintainer token in keys/ (congress-node runs it)
make congress-keys-pi DEST=dir  # copy exactly the Pi's key files (own secrets, others' public keys) to carry to its keys/
make congress-keys-check-pi      # what ROLE=pi needs in keys/; reports, never makes (congress-node runs it)
make congress-order # on the strong node once both run: sign the holder order of the block filter (PI_FILTERS_KEY, FORCE=1)
make congress-preflight ROLE=strong|pi  # read-only ok/WARN/FAIL/skip checklist of a running congress node, containers or systemd units (REHEARSAL, TLS_NAME, PORT_OFFSET, SYSTEMD)
make status         # what runs, the single node's URLs, key and MYRIAD_PEERS lines (PUBLIC_NAME: the hosted node's)
make down           # stop every myriad project that runs; volumes stay
make down-all       # make down, then stop every other running container in the VM (kept, not removed)
make reset          # stop one project and delete its volumes: WHAT=nodes (default), live or congress; keys/ stays
make invites COUNT=50   # invite codes of the running engine-1 in target/invites.txt and QR cards in target/invites.html
                    # (PUBLIC_URL, INVITE_NODE; WHAT=live for the live demo, ROLE=strong|pi [REHEARSAL=1] [TLS_NAME]
                    # for a congress node, SYSTEMD=1 for the installed engine, as root)
make search-quality # known-item search measurement on the Wikipedia sample, no containers (make testbed-data once);
                    # SEMANTIC=1 adds the static-embedding comparison (make semantic-model once, 512 MB)
make semantic-model # download the static embedding model into testbed-data/models/
make release        # release build of the five services (as yourself, not root)
make release-arm64   # the five services' arm64 binaries, cross-built in a pinned Debian bookworm container into
                    # target/arm64/ (the binaries and myriad-arm64.tar.gz): what the Pi installs through RELEASE_DIR
make install        # one node as systemd services from systemd/ (root; DESTDIR=dir stages only; starts nothing); ROLE=pi|strong
                    # makes it a congress node: role files, site values, keys, Caddyfile and firewall file (same variables as congress-node)
make uninstall      # remove binaries, units and wrapper; config and data stay unless PURGE=1
make install-check  # stage the install under target/install-stage and check the files; no root (needs make release);
                    # ROLE=pi|strong stages and checks the congress role, plain and with TLS
make filters-meta   # apply config/filters-meta.json (FILTERS_META=…) to a running filters service's titles and descriptions
<service> config    # inside a container (docker compose exec engine-1 engine config): effective settings and source
```

- Containers run on podman through the `docker` CLI and `docker compose` (`docker context use podman`). The podman
  VM is shared with other projects: never prune volumes or tagged images there. When its disk runs low, follow the
  disk guard in `docs/operator.md`, the disk guard.
- CI (`.github/workflows/ci.yml`) runs `make check` and cargo-deny on every PR update and `main` push; it runs
  `make publish` and `make feature-test` only on opened PRs and `v*`/`ci-*` tags. A PR
  updated after opening is not integration-tested again: push a `ci-*` tag or run the workflow by hand. Keep CI
  logic in the `Makefile`, not in workflow YAML, so it runs the same locally.
- Container tests are `#[ignore]`d so `make check` stays container-free; the Makefile runs them with `--ignored`.
  `crates/testbed/tests/support` holds the node table (ports, seeds, crawler addresses) they share.
- `make check` also runs the doc drift tests: `crates/testbed/tests/protocol_doc.rs` (routes and `file.rs::name`
  in `docs/protocol.md`) and `operator_docs.rs` (`MYRIAD_*` variables, `make` targets and paths in the operator docs,
  this file included). Adding a variable or target means documenting it.
- `make keys` creates the compose nodes' Ed25519 keys in the git-ignored `keys/`; the Makefile copies them into the
  engine volumes and pins them in `MYRIAD_PEERS`.

## Layout

```
crates/common    shared wire types in modules by area (search, crawl, peers, federation, filters, releases, tags,
                 community, shares, index, stats, health), re-exported from lib.rs as common::Type; peers.rs also
                 holds the MYRIAD_PEERS parser; releases.rs also the tier rates and caps and the release checks;
                 ids.rs also page_id, domain_of and the unlabelable denylist; snippet cut, signing, config.rs (TOML files under the
                 variables; Vars: the one typed reader of every setting; startup: a service's start), subscription.rs (fetch and verify releases), service.rs (tracing,
                 graceful shutdown, first_to_end: supervises a service's background tasks, serve_with_address_cap: per-address
                 connection cap), disk.rs (free bytes of a data directory, write_atomic), limits.rs (listener and body limits, bounded reads), local_host.rs (Host and cross-site
                 guards), bloom.rs (the Bloom structure and its cascade), query_guard.rs, qr.rs (SVG QR codes for the display and
                 invite cards), test_support.rs (the `test-support` feature, enabled in the services'
                 [dev-dependencies] only: default-file checks, serve a router, wait until true)
crates/index     index service      :29171 (store/: tantivy schema, analysis, query, search, listing; ingest.rs,
                                           search.rs, pages.rs, slop.rs: slop counts, engine_filters.rs;
                                           store/suggest.rs: "did you mean")
crates/crawler   crawler service    :29172 (crawl/{run,page,fetch,frontier,robots,ingest,revisit,blocks,verify,
                                           scan,activity,volunteer,share}.rs; frontier.rs: queue and domain
                                           hops; seeds.rs: POST/GET/DELETE /seeds;
                                           net.rs: address check, extract.rs, settings.rs)
crates/engine    search engine      :29173 user API, :29174 federation (search.rs, federation.rs, peers/: fan_out,
                                           merge, info, http.rs: the one signed-request client, local/: tag
                                           queues, filters/: subscriptions, followed labels, delegations, failover.rs:
                                           a block filter's next holder, sent.rs: a search's filters for peers,
                                           peer_filters.rs: filters peers' searches name, metadata.rs:
                                           hosts' filter indexes, user_filters/, issuer.rs, users/, evidence.rs:
                                           /federation/known, community/: root, member, revocations, GET
                                           /community/status; shares/: crawl shares, POST /crawl/share and
                                           /federation/crawl-offer; keys.rs;
                                           cli.rs: subcommands config, keygen, invite [node] [--count N],
                                           invite-sheet <public url> (invite_sheet.rs: printable cards),
                                           join <code> [--address a] | --renew, revoke, delegate)
crates/filters   filters service    :29175 public, :29176 maintainer (tags, rules, release, store: filters.json register,
                                           state, evidence.rs: index and sample checks, handover.rs: filter records,
                                           community.rs: revocations and delegations, holders.rs: block-filter holders and succession, maintainer.rs)
crates/web       search UI          :8080  (search, tagging, pending, account, session, filters, subscribe, peers,
                                           display, submit.rs: /submit with proof-of-work, footer.rs: footer and
                                           /about, maintainer/ (dashboard with the volunteered-sites panel and
                                           community warnings, login, Labels panel, adopt.rs: taking over a block filter); assets.rs embeds
                                           static/{css,js,vendor} and sets the Content-Security-Policy; templates/
                                           grouped by page area)
plugins/         programs a service runs, as plugins/<service>/ with a README for the protocol; crawler/classifier:
                 the example `MYRIAD_CLASSIFIER` crate (filter lists as uBlock Origin reads them); gateway-node/: the
                 search source scripts
crates/testbed   mock web servers, Wikipedia sampler, container tests; shinigami_id.rs: the extension's id rules;
                 tests/semantic_quality/: the static-embedding search comparison (make search-quality SEMANTIC=1)
systemd/         units, sysusers.conf and the engine wrapper `make install` copies (Linux, no containers)
                 (`make install ROLE=` adds drop-ins, /etc/myriad/*.env and docker/Caddyfile.congress-fronted)
config/          default settings per service (<service>.toml), copied to /etc/myriad/ in the images;
                 filters-meta.json (filters-1's titles and criteria); congress/{strong,pi}/ role files
compose/         compose overlays on top of docker-compose.yml (live, congress, congress-tls, demo, node, hosting,
                 revisit)
docker/          one Dockerfile for every service (build arg SERVICE), the hosted node's Caddyfile,
                 Caddyfile.congress (TLS for congress-tls.yml)
docs/decisions.md  decisions
docs/history/    logs of finished runs and retired process documents; local and git-ignored
```

Every service has the same shape: `main.rs` only starts it, `config.rs` reads its settings (the crawler's
`settings.rs`, beside the crawl's own `crawl/config.rs`), `routes.rs` lists every
endpoint grouped by area, handlers live in files named for their area (a large area is a folder), and a module's
unit tests sit beside it (`area/tests.rs` when long, helpers in `testutil.rs`; the web's HTTP tests in
`tests/local/` with `support.rs`). Imports come in four blocks: `std`,
external crates, `common`, then `crate::`/`super::`. Keep new code in that shape.

A service is one binary in one container. Services talk HTTP + JSON; types on the wire live in `common`. Compose runs
three nodes (`index-N`, `crawler-N`, `engine-N`, `web-N`; host ports 8080 and 29171–29173 for node 1, 8081 and 29181–29183 for node 2,
8082 and 29191–29193 for node 3). Only engines share the `federation` network; 29174 is published only by
`make up-node`. `docker-compose.yml` at the root holds the three nodes and the testbed; the overlays live in
`compose/`: `live.yml` turns node 1 into the real-web node of `make live-demo` (no testbed, its own filters-1, project
`myriad-live`), `congress.yml` and `congress-rehearsal.yml` the congress roles, `demo.yml` restarts the three
crawlers for the demo's live Wikipedia crawl (`make demo-crawl`), `node.yml`, `hosting.yml` and `revisit.yml` the
single, hosted and revisiting node. `ONBOARDING.md` is the human guide.

## Conventions

- One library per concern within each language's stack. The Rust stack, shared by every crate: axum (server), reqwest
  with rustls (client), serde_json, askama, tokio, tracing. Versions are declared once in the root
  `[workspace.dependencies]`; crates use `workspace = true`. Components in another language (a JavaScript frontend,
  the Firefox extension after M1) have their own stack.
- Frontend: mostly HTML + CSS (`REQUIREMENTS.md`). JavaScript only where it clearly helps, such as a live view, and then minimal
  modern vanilla JavaScript served as static files by the service itself: no Node.js, no package manager, no
  dependencies, no build step. Search and tagging keep working without it.
- Styling: Bulma, pre-compiled CSS vendored in `crates/web/static/vendor/bulma/` with its licence and served by the
  service (D0018). Icons: Lucide, a hand-picked SVG sprite in
  `crates/web/static/vendor/lucide/` with its licence, used through `<use href="/static/lucide.svg#name">` (D0018).
  Our own assets: `static/css/`, `static/js/`; templates grouped by page area under `templates/`. No CDN, no externally hosted fonts,
  icons or scripts, no Sass; a page loads every asset from the service that serves it.
- Minimal abstractions: no trait per service, no mock layers, no wrapper types or config structs for a single value.
  Before adding a type, layer, flag or parameter, check whether a plain function or a caller-side `if` does it.
  An abstraction goes in where it makes the code shorter and easier to follow (D0114), none for its own sake.
- Put code in the crate that uses it; move it to `common` only when a second crate needs it.
- Configuration comes from `MYRIAD_*` variables over a TOML file per service (D0090), read through
  `common::config::Vars`; a service's parser has no helper of its own.
- Tests talk to real servers on `127.0.0.1:0` with reqwest rather than mocking.
- Comments are short and say why, never what changed or how it was arrived at.
- When citing "the convention", check several examples in the code and say how many.
- New dependencies must pass `make deny`; do not widen `deny.toml` without asking.

## Working rules

- Never commit; leave changes in the working tree for review.
- Edit files with the editor tools, not with shell scripting.
