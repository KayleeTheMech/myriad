# Policy questions and critical design choices

Choices that change who can put a page in a filter, who sees why, and what the system claims. None is decided here.
Each entry states what the code does today, the question, the options, what outside sources say, and who decides.
When one is decided it becomes an ADR and the entry here is replaced by a link.

Who decides: the maintainer while she is the sole developer (README, "Governance"); the maintainer group once one exists.
A run never decides these (D0106).

Sources are EU DisinfoLab as read on 2026-10-26 (D0014 lists the pages) unless named otherwise.

## PQ1 Vote weight: one accepted node can carry any page verdict

- **Decided 2026-10-26** as D0055 in `docs/decisions.md`: option (a), one counted vote per issuer for a
  page verdict. Replaced by a link once its ADR exists.

- **Today:** a vote counts when the tagger's certificate was issued by a key in `accepted_issuers`, which is every
  configured peer plus the node's own key, and the certificate is past probation (`crates/filters/src/tags.rs`,
  `crates/filters/src/main.rs`). A page verdict is a strict majority of `MYRIAD_VERDICT_MIN_VOTES` (default 3)
  distinct taggers. An accepted node mints certificates without limit (`engine invite`); the C3 test minted 660.
  Domain culls need a high-trust vote; page verdicts do not.
- **Question:** is the unit of trust the tagger or the issuer?
- **Options:** (a) at most one counted vote per issuer per id, so a verdict needs `verdict_min_votes` distinct
  issuers; (b) votes weighted by issuer with a cap on one issuer's share of a tally; (c) leave it for M1, where the
  accepted issuers are the three compose nodes, and record the gap.
- **Sources say:** the README names organised brigading as the threat; the CIB detection tree's first signals are
  coordination and source, which per-tagger counting cannot see. The "duck reports" proposal has trusted notifiers
  do due diligence and carry shared liability, which is an issuer-level model.
- **Interacts with:** PQ2 (the same fix surface, `rules::majority` and `rules::sign`), D0054, D0013, D0104.

## PQ2 Evidence for a cull: votes alone, or the page

- **Decided 2026-10-26** as D0055 in `docs/decisions.md`: option (a), tightened (an id counts only if
  crawled by the hosting node or by a node other than the voters' issuers), plus option (d) before a domain cull.
  Replaced by a link once its ADR exists.

- **Today:** a tag may name a page id that does not exist; three accepted taggers past probation can push a small
  site over the cull rule or shield a slop domain (overnight log D3.4, "Review these first" item 1). D0007 makes
  the page the evidence in principle; D0013 put validator fetches out of scope.
- **Question:** what must exist before a domain is culled: a vote count, a page the maintainer has seen, or a page a
  node has crawled?
- **Options:** (a) a cull counts only ids the filters server has seen as crawled by at least one subscribed node
  (nodes already report slop shares, so a seen-set is cheap); (b) the maintainer's review queue holds every cull
  until a human confirms one page; (c) votes only, with the cull rule's sample size as the brake; (d) the
  maintainer fetches a sample of a domain's voted pages before a cull, as D0007 planned (D0013 left these
  validator fetches out of C3, it did not reject them). (a) inherits PQ1's problem, since an accepted node can
  report made-up ids; (d) needs a fetcher on the filters side and can be fooled by cloaking (PQ4).
- **Sources say:** the FIMI toolkit sets evidence thresholds (behaviour, intent, coordination, impact) before an
  incident counts; the ethics course frames "when to expose" as an ethical, not technical, decision. Both argue
  against (c) for anything with consequences beyond one user's view.

## PQ3 Explainability of a block versus tagger privacy

- **Today:** a release is a signed manifest and a bloom filter. A subscriber can test any id and learn nothing else: no
  reason, no count, no date. D0007 keeps no file linking a tagger to a domain; the maintainer sees only counts
  and issuers per verdict. A user who meets a locally blocked result from a high-trust peer sees a badge and an
  allowlist action, nothing about why.
- **Question:** what may a user or a site owner learn about why a domain is in a filter, and from whom?
- **Options:** (a) the filters server publishes per-domain verdict counts and the signing day, no taggers, no
  issuers; (b) the same plus the issuers, which names communities; (c) nothing beyond the filter, and disputes go to
  the maintainer by mail.
- **Sources say:** the Cloudflare v. Arcom analysis faults blocking decided without a hearing and reasoned only
  toward the intermediary; the domain-dispute paper shows that reclaiming a name takes weeks even with a formal
  procedure. A filter with no stated reason has no procedure at all.
- **Interacts with:** D0007 (what the vote store keeps), the bloom enumerability fact in PQ6.

## PQ4 What a failed re-fetch may conclude

- **Today:** the engine re-fetches a sample of peer results through its own crawler; a page that fails (dead,
  private, or without any query word) counts against the peer, and repeated failures suspend it (D0011, D0012).
- **Question:** given cloaking and geofencing, is a failed re-fetch evidence about the peer, about the page, or about
  the fetching node's vantage point?
- **Options:** (a) a failure counts against the peer only when the page is reachable and unrelated; a dead or
  geoblocked page is counted as unknown; (b) a failure is a reason to tag the page, never to suspend the peer; (c)
  leave it, since both honest and lying peers are suspended the same way today.
- **Sources say:** Doppelganger serves different content by country and cloaks against moderators; a reader in
  France could not see what a reader in Germany saw. Two honest nodes in two countries will disagree about the same
  URL.

## PQ5 An impersonation filter and its reference set

- **Today:** filters are `slop`, `useful`, `transphobic`, `trans-friendly` and, with D0014, `doppelganger`. There
  is no filter of "sites that imitate a trusted outlet", and no reference set of trusted outlets to measure against.
- **Question:** should the project offer an `impersonation` label, and who maintains the reference set of real
  outlets it is measured against?
- **Options:** (a) a label filter fed by taggers like any other, with the three "duck" questions as its tagging
  guidance (name confusingly similar to an outlet, design confusingly similar, other signs of intent); (b) the same
  plus a committed reference set of outlet domains per language, maintained in the repository by pull request;
  (c) no such filter; `doppelganger` covers the known cases.
- **Sources say:** the duck-report proposal wants structured reports from trusted notifiers such as media
  associations, with shared liability. A reference set maintained by the project puts the project in that role.

## PQ6 What a filter reveals, and what "private" means for filters

- **Today:** a bloom filter is enumerable by anyone with a candidate set. D0013 measured it:
  24,000 Wikipedia titles probed in one second, 77 hits. A label filter of "trusted sources" or of domains is readable
  from any crawl set. No document claims otherwise, but none says it either.
- **Question:** is the project's statement "the filters are public, only the taggers are private", and does every
  filter type accept that? A community that labels, say, trans-friendly resources publishes that set to its
  adversaries by releasing the filter.
- **Options:** (a) state it in `ARCHITECTURE.md` and the consent page; filter design is unchanged; (b) allow a filter to
  be subscriber-only, released over the federation port to high-trust peers; (c) salt per subscriber (defeats
  sharing and the extension).
- **Sources say:** the README's own threat model (vulnerable groups with specific attackers) makes this the question
  Shinigami Eyes answered implicitly by publishing its filters.

## PQ7 Favor filters against data voids

- **Today:** each favor filter holding a page multiplies its score by 1.5, each disfavor filter by 0.3, at query time
  and in the merge (`MYRIAD_FAVOR_MULTIPLIER`, `MYRIAD_DISFAVOR_MULTIPLIER`); a page whose product is above 1 is
  favored and, as the README now requires, shown before every page that is not, whatever the result set's size. The
  merge is reciprocal rank fusion with a bonus per extra source. Nothing says "few sources" on a thin result set.
- **Question:** when few pages match, should favoured sources be shown ahead of everything else, and should a result
  page say "few sources, treat with care"?
- **Options:** (a) a floor: when the local index returns fewer than N hits, favoured pages rank first regardless of
  score and the page says so; (b) the multiplier only, as today; (c) show the count of distinct domains in the
  result set as a label and leave ranking alone.
- **Sources say:** the strongest finding in the AI hub's material is that slop and propaganda surface where
  authoritative content is scarce, not because they outrank it where it exists. A cheap domain was enough to steer a
  chatbot. The favor filter, not the block filter, is the defence for rare queries.

## PQ8 One filters server: forking, mirroring, succession

- **Today:** one `filters` service, on node 1, with one maintainer token. Nodes subscribe by URL. There is no second
  maintainer, no mirror, no way for a community to fork a filter it disagrees with, and no key rotation for the
  signing key. The README asks for a "decentralised and federated subscription service"; D0013 built the
  centralised version for M1.
- **Question:** what is the minimum that lets a community leave a maintainer without losing the filter, and what
  happens when a maintainer key is lost or captured?
- **Options:** (a) releases are mirrorable by any node (they already are files plus a signed manifest) and a filter's
  identity is its signing key, so a fork is a new key with an imported reference set; (b) multi-signature releases
  with a maintainer group; (c) leave it until the maintainer group exists.
- **Sources say:** the "common operational picture" paper's complaint about fragmented, duplicated tracking is the
  cost of forks without a shared identity; the Cloudflare case shows 27 deciders with no coordination.
- **Partly answered:** D0056 (`docs/decisions.md`) lets any node host label filters and moves a block
  filter between holders by a delegation signed by the community root, which settles succession within a community.
  Forking a filter a community disagrees with, and a lost or captured root key, stay open.

## PQ9 Release distribution cost

- **Today:** every engine polls the full release from one server, up to 20 MB for the block tier, every
  `MYRIAD_RELEASE_INTERVAL_SECS` (30 s in compose, one hour by default). Cost grows linearly with subscribers for the
  one server, which is what the README wants to avoid for central nodes.
- **Question:** document it as an M1 gap, or make deltas or peer distribution part of the design now?
- **Options:** (a) document only; (b) a delta file per release (ids added since version N) with a full file every
  K releases; (c) releases fetched from high-trust peers as well as the server.
- **Sources say:** nothing specific; this is the README's own scaling requirement.

## PQ10 Event networks in a federated public index

- **Today:** hosts on the Congress network have public addresses (39C3 NOC page), so the public crawl admits them,
  and D0019 lets an operator confine a crawl to them. Their pages go into the
  public index and are served to every federation peer, including peers outside the event, and stay there after the
  event, when the hosts are gone and the addresses are reassigned. The crawler only follows links and honours
  robots.txt; it does not scan, so only linked hosts are reached.
- **Question:** may pages from an event network leave the event through federation, and for how long?
- **Options:** (a) treat them as any public page; (b) pages from configured allow ranges are not federated, or are
  federated only to peers configured with the same ranges; (c) pages from configured allow ranges expire after N
  days.
- **Sources say:** nothing specific.
- **Interacts with:** D0019, D0002 (what stays in the private index).

## PQ11 What an issuer keeps about its users

- **Today:** with D0076 (`docs/decisions.md`) certificates are issued to a user name, and after M1 the
  user name is tied to a verified e-mail address. An issuer whose operator offers key storage also stores the tagger
  key of each user who accepts it, encrypted in the browser if D0076's recommendation holds. The issuer therefore links a user name, later an e-mail address, to a
  tagger key. On node 1 the issuer is also the filter maintainer, who sees each vote's `tagger_ref` (D0007
  "Open"), so node 1 can link a person to their votes. Users certified by another node are not linkable by node 1.
- **Question:** what may an issuer keep, for how long, and who may see it; does the maintainer role have to leave the
  issuing node before e-mail addresses are collected?
- **Options:** (a) the issuer keeps user name, e-mail and current tagger key only, and drops a revoked key at once;
  (b) as (a), plus issuer and maintainer on separate nodes before e-mail is introduced; (c) blind-signed
  certificates (D0007 "Open"), so the issuer cannot link a certificate to later votes.
- **Sources say:** the README's threat model (vulnerable groups with specific attackers) makes a linkable
  person-to-vote record the most sensitive data the system would hold; the legal review stays the maintainer's.
- **Interacts with:** PQ1 (vote weight by issuer), PQ3 (explainability versus tagger privacy), D0054, D0007.

## PQ12 Whose vote is a tag on a shared node

- **Decided 2026-10-27 (the maintainer):** one queue per user, never per node, and every user signs their own tags; a
  visitor without a user has a queue of their own too (by visitor cookie) and submits anonymously. Options (b)
  and (c) together; built with D0079 and work order 2.12.

- **Today** (overnight run 2026-10-27, 2.3a): tags wait in one queue per node (`crates/engine/src/local/`, `queue`),
  not per browser. On the pending-tags page, whoever submits a maintainer's group signs every queued tag of it with
  their own browser key, including tags other users of a hosted node made. The vote then counts as theirs, and a
  ban of their key drops it; the tag leaves the queue, so its author cannot vote on it any more. A visitor without
  a key (or without JavaScript) who submits sends every user's queued tags as anonymous reports.
- **Question:** may one user's key vote for tags another user of the same node made, and must the consent page say
  so?
- **Options:** (a) accept for M1: a hosted node is a group of friends, and the consent page names the tags being
  signed; (b) a queue per browser (per visitor cookie or per user name), so each user signs only their own tags;
  (c) sign at tagging time in the browser, so the queue holds signed tags only.
- **Sources say:** nothing specific; it decides what "one counted vote per tagger" (D0055) means on a hosted node.
- **Interacts with:** PQ1, PQ11, D0055 (one counted vote per issuer).

## PQ13 Who may read the revocation list

- **Decided 2026-10-27 (the maintainer):** option (b), served only to nodes holding a valid node certificate, and tagger
  keys listed as hashes rather than keys (D0074; built with item 6).

- **Today:** nothing is revoked beyond the issuing node (2.3a). The draft plan for D0073's revocation list
  (D0074) has node 1 serve a signed list of revoked node keys and tagger keys on its
  federation port, readable by any peer within the per-IP limit.
- **Question:** may anyone read which node keys and (pseudonymous) tagger keys were revoked? A revoked tagger key
  marks a user the community distrusts; matched against votes or a leaked `users.json`, it can point at a person.
- **Options:** (a) public, signed; (b) served only to nodes holding a valid node certificate; (c) tagger keys left
  out, so only node revocations are listed and tagger certificates rely on expiry and on the forwarding node's check.
- **Sources say:** nothing specific; the README's threat model applies (attackers of vulnerable groups would watch
  such a list).
- **Interacts with:** PQ3 (explainability versus tagger privacy), PQ11, D0073.

## PQ14 Who may see a node's peer list and its trust state

- **Open.** Raised by the web lane, overnight run 2026-10-28 (work orders 2.6 and 2.15; A3 "Needs the maintainer" 3).
- **Today:** three pages of the web can show every configured peer: `/peers` its URL, trust level, weight,
  suspension and last outcome, plus what the peer last said of itself (pages, version, uptime, filters); `/display`
  its URL, trust and last state (suspended, timeout, …), next to the public crawl's host count and last 20 page
  titles; and the results page the peers that received the query. `MYRIAD_PEERS_SHOWN_TO` sets who sees the details
  on all three: `users` (default; logged-in users and the maintainer) or `everyone`. Compose and the congress roles
  set `everyone`; hosted nodes (`compose/hosting.yml`) set `users`. Other visitors see one line, "3 peers, 2
  answering". The maintainer dashboard always lists them.
- **Question:** may a visitor learn which nodes this node trusts, how much, and which of them are failing?
- **Options:** (a) as built, anyone who reaches the web; (b) counts only on the public pages ("3 peers, 2
  answering"), the list behind the maintainer login; (c) peer host names without trust or state on the public pages,
  the trust state on the dashboard.
- **Lane's recommendation:** none stated; the pages were built as (a).
- **Sources say:** nothing specific. A trust graph names communities and their alliances, which the README's threat
  model (attackers of vulnerable groups) makes worth guarding; a suspended peer is also a public accusation of
  failing re-fetch checks (PQ4).
- **Interacts with:** PQ4, PQ15, D0097 (the display page faces congress visitors).

## PQ15 What `/federation/info` tells any admitted requester

- **Open.** Raised by the engine lane, overnight run 2026-10-28 (work order 2.15).
- **Today:** `POST /federation/info` on the federation port answers any request admitted like a search (any signed
  requester under `MYRIAD_ANSWER_FROM=anyone`, the default) with the node's key, public page count, the filters it
  subscribes to with their uses, its software version and uptime, signed by the node. Since run 2026-10-29e (D0067 in
  `docs/protocol.md`) a member's answer also carries its node certificate: that the node belongs to a community, the
  root's key and the certificate's dates. The unsigned `GET /federation/certificate` it replaced told the same to
  anyone, without a key, so nothing new is revealed; but an answer here now also decides who learns membership.
  Option (b) would also stop two `community` peers from finding each other: neither admits the other's info request
  before it holds the other's certificate, which only that answer brings (a `community` entry takes no key).
- **Question:** what may a stranger learn about a node by asking it?
- **Options:** (a) as built, everything to anyone admitted; (b) answer peers only (configured or saved keys); (c)
  leave out the version, which helps an attacker pick exploits.
- **Lane's recommendation:** none stated; the risks named are the version (exploit choice) and the subscribed filters
  (they tell what a node filters, and a label filter's use can reveal its community).
- **Sources say:** nothing specific.
- **Interacts with:** PQ6 (what a filter reveals), PQ14.

## PQ16 Local overrides and the allowlist on a shared node

- **Open.** Raised by the engine lane, overnight run 2026-10-28 (work order 2.12, after PQ12's decision).
- **Today:** tag queues and consents are per caller (PQ12), but a tag still applies at once as a node-wide local
  override, and the allowlist is node-wide (`crates/engine/src/local/`). On a hosted node every user and visitor
  sees every other's labels and unblocked results before any maintainer counts them.
- **Question:** whose view does one user's tag change on a node shared by several people?
- **Options:** (a) node-wide, as built; (b) per-user overrides and allowlist (the engine would need the caller on
  `/search` and `/filters`); (c) overrides only from the node's operator, other users' tags act only through the
  filters.
- **Lane's recommendation:** none stated.
- **Sources say:** nothing specific; on a hosted node it lets one visitor relabel or unblock results for everyone,
  which is the brigading the README names, at the scale of one node.
- **Interacts with:** PQ12, D0079.

## PQ17 Is a seed scan consent to crawl hosts by address

- **Open.** Raised by the crawler lane, overnight run 2026-10-28 (work order 2.10).
- **Today:** with `MYRIAD_SCAN_CIDRS` set, the crawler probes the ranges' web ports and crawls every open one by its
  address (`http://<address>/`), since it has no reverse lookup. An address inside the scan ranges passes the public
  crawl's IP-literal rule without `MYRIAD_IP_ALLOWLIST` (`crates/crawler/src/net.rs`, `check_url`); D0002
  says IP hosts need the allowlist. The scan itself needs the network operators' consent (D0030).
- **Question:** does the operators' consent to a scan also cover crawling and indexing the hosts it finds by number,
  including hosts their owners never linked or named?
- **Options:** (a) as built: inside the scan ranges, addresses are crawlable by number; (b) every address must
  also be in `MYRIAD_IP_ALLOWLIST` (which makes the scan useless in practice); (c) found addresses are added to an
  in-memory allowlist (the same effect as (a), more code); (d) a reverse lookup, crawling a found host only under a
  name that resolves back to it (a new resolver dependency).
- **Lane's recommendation:** none stated; built as (a), with (d) logged as an option.
- **Sources say:** nothing specific.
- **Interacts with:** PQ10 (event pages in the federated index), D0002, D0019.

## PQ18 Who writes and approves a filter's criteria

- **Open.** Raised by the filters lane, overnight run 2026-10-28 (item 7 slice A, work order 2.14).
- **Today:** a filters service signs each filter's title, description, criteria ("What belongs on it") and tone into its
  public index (`GET /filters`), and every subscribing node shows them on badges, `/filters` and the tag menus. The
  first texts come from `config/filters-meta.json`, written during the run for `slop`, `useful`, `transphobic` and
  `trans-friendly`; after the first start the store keeps them, and new labels get theirs on the dashboard from
  whoever holds the maintainer token. The `transphobic` and `trans-friendly` criteria are a statement of the
  community, signed with the host's key.
- **Question:** who writes a filter's criteria, who approves them, and how does a change reach subscribers who agreed
  to the old wording?
- **Options:** (a) the hosting node's maintainer alone, as built; (b) the texts are reviewed in the repository by
  pull request before they are signed (the maintainer while she is the sole developer, the maintainer group later); (c) a
  change of criteria is a new filter (a new name), so a subscription never changes meaning under its subscriber.
- **Lane's recommendation:** none stated; it asks the maintainer to read `config/filters-meta.json` before the congress.
- **Sources say:** the duck-report proposal puts the definition of a category with trusted notifiers who carry
  shared liability; the README's threat model applies to filters naming vulnerable groups.
- **Interacts with:** PQ3, PQ5, PQ6, PQ8, D0058.

## PQ19 Whether congress nodes answer strangers on the federation port

- **Open.** Raised by the crawler lane, overnight run 2026-10-28 (congress configuration, C11).
- **Today:** both congress roles keep `MYRIAD_ANSWER_FROM=anyone` and publish 29174 on the congress LAN address, so any
  machine on the congress network with a key of its own can query the nodes' public indexes (within the per-key and
  per-IP limits) and ask `/federation/info` (PQ15). `peers` would refuse community joins and renewals from members
  not in the root's peers.
- **Question:** should a node on an event network answer searches from nodes nobody configured?
- **Options:** (a) `anyone`, as built: strangers may federate with the congress index; (b) `peers` on both nodes,
  each other only (no joins at a congress root); (c) `anyone` on the root, `peers` on the other node.
- **Lane's recommendation:** none stated; built as (a).
- **Sources say:** nothing specific.
- **Interacts with:** PQ10 (event pages leaving the event), PQ15, PQ17.

## PQ20 Pending votes of a revoked tagger key

- **Open.** Raised by the security review and the filters lane, overnight run 2026-10-28 (review item S3, I11).
- **Today:** the root's revocation list names tagger keys by SHA-256 hash (PQ13); the vote store keeps per filter
  only `tagger_ref`, an HMAC of the key under the filter's secret (D0007). Neither maps to the other, so a revoked
  tagger's pending votes cannot be found and stay counted; only its new tags are refused (403). A revoked node's
  pending votes do become reports.
- **Question:** may the vote store keep an identifier that links one tagger's votes across filters, so a revocation
  can reach votes already cast?
- **Options:** (a) leave it: revocation acts on new votes only, pending ones age out with their tallies; (b) keep the
  key's hash per pending vote (a cross-filter tagger identifier in the store, against D0007's per-filter refs); (c) a
  per-filter hash in the revocation list (the root would need each filter's secret, or each filter a keyed hash the root
  can compute).
- **Lane's recommendation:** none stated; not built.
- **Sources say:** nothing specific; the README's threat model weighs against linkable votes (PQ11).
- **Interacts with:** PQ11, PQ13, D0007.

## PQ21 What a semantic match claims, and whose unverifiable matches are shown

- **Open.** Raised by the semantic-search design draft, overnight run 2026-10-28 (`docs/design-semantic-search.md`).
  Nothing is built.
- **Today:** every result holds the query's words (or stems), and a peer's result can be re-fetched and checked for
  them (D0064). A query with no matching page returns nothing.
- **Question:** if a search mode matches by meaning, what does the results page claim about such a hit, and which
  semantic hits may be shown at all? A vector search always returns the nearest pages, so for a rare query (a data
  void, PQ7) it surfaces whatever was written closest to it, propaganda included; a peer's semantic hit cannot be
  checked by words.
- **Options:** (a) semantic hits shown with a "matched by meaning" tag, from the local index and high-trust peers
  only, above a similarity floor; (b) as (a), plus a notice when only semantic hits exist ("no page holds your
  words"); (c) semantic only as re-ranking of pages that hold the words, never as new hits; (d) no semantic mode.
- **Draft's recommendation:** (c) first, then (b) once the floor is calibrated; low-trust peers lexical only.
- **Sources say:** as PQ7: slop and propaganda surface where authoritative content is scarce.
- **Interacts with:** PQ4, PQ7, D0064.

## PQ22 Who may add a site to the crawl through "Index your webpage"

- **Decided by the maintainer, 2026-10-29: (d)**, guarded by a proof-of-work challenge in the browser, no human puzzle: the
  first submission takes under a second on a new Mac, each further one from the same address within two minutes
  doubles the work, and a low per-address rate limit holds even against an attacker with much compute. Challenges
  are signed by the node and held by nobody: the browser hands back the signed challenge (an id, the difficulty and
  a realistic expiry) with its answer, so open challenges cost the node nothing; the ids of solved challenges stay
  in a cache until their expiry, and a second submission with a cached id is declined. Nothing is stored before a
  challenge is answered: issuing one writes nothing; only a correct answer records its id and the submission time
  per address, from which the next challenge's difficulty and the rate limit are computed. Built: web `/submit` with the signed proof-of-work, crawler `POST /seeds` (`docs/operator.md`, "The footer and Index your webpage").
- Raised by the maintainer on 2026-10-29: people volunteer their own site as a seed, from a link in a footer below the
  search.
- **Today:** seeds come only from the operator (`MYRIAD_SEEDS`, read at startup); the crawl follows links from there,
  within its scope (allow ranges and hosts at the congress) and robots.txt.
- **Question:** what makes a submitted URL a seed, given that anyone can submit anything: spam and slop farms,
  someone else's site, a page that should not appear on a public kiosk's "recent pages"?
- **Options:** (a) every submission waits in a queue on the maintainer dashboard until approved; (b) a submission
  proves control of the site (a token file under `/.well-known/` or a meta tag the crawler checks) and is crawled at
  once; (c) (b) for proven sites, (a) for the rest; (d) anyone, unchecked, within the per-address limits.
- **Main session's recommendation:** (c). Proof matches "volunteer their site" (the owner asks), the queue covers
  people who cannot place a file, and at a congress the maintainer sees what reaches the kiosk. A seed outside the
  crawl's scope (allow hosts) is added to it only on approval.
- **Sources say:** nothing specific.
- **Interacts with:** PQ17 (the scan, dropped for demos), PQ14 (what the public pages show).
- **Decided 2027-01-01** (the maintainer, D0118): volunteering a page widens the crawl and never limits it; the
  volunteered budget does not apply to pages reachable from the configured seeds.
- **Open since then:** removing a volunteered seed stops its host until a restart, also if configured seeds lead there.
  The budget covers only links that stay on the submitted domain, so a submitted site that spreads over two domains,
  or a submitted URL that redirects to another domain, has only the host limit there.

## PQ23 Whether one Shinigami Eyes hit on a site's bare domain labels the whole site

- **Decided** 2026-10-29 (the maintainer, live): as built; a bare-domain hit labels the whole site, as the extension does.
  Raised by the whole-filter labeller, spike 2026-10-29.
- **Today:** the live demo's labeller (`crates/testbed/src/shinigami_labels.rs`, `entry_for`) tests every indexed page
  with an extension id against the two filters. A Wikipedia hit becomes a `page:` reference entry. A hit whose id
  equals the page's registrable domain becomes a `domain:` reference entry, which the engine applies to every page of
  that domain. Any other id (a profile, a subdomain, a Mastodon account) becomes a `page:` entry of the crawled page.
  Upstream's own id rules are ported as found: it keeps two path segments of a Wikipedia path, so `/wiki/AC/DC` has
  the id `wikipedia.org/wiki/ac`, and a hit on that id labels the page `AC` and the page `AC/DC` alike; the id also
  ignores the language.
- **Question:** is a hit on a bare domain evidence about every page of that site? A domain label covers pages that
  the filter's verdict never looked at. The filters' bloom false positives (rate not measured) land on whole domains too.
- **Options:** (a) as built: a hit on the bare domain labels the whole site, any other hit only the crawled page;
  every page of a flagged site carries the label, and a false positive reaches all of them. (b) page entries only:
  a bare-domain hit labels only the crawled page that tested positive, so the other pages of the site go unlabelled and the labels stay narrow. (c) domain entries only for some hosts, for example sites that
  are not shared platforms or only domains on a list the maintainer keeps: whole-site labels where a site is one
  author's, page labels elsewhere, at the cost of a list to maintain.
- **Sources say:** nothing specific.
- **Interacts with:** PQ1 (reference entries bypass votes).

## PQ24 Users' subscriptions to a host this node no longer trusts

- **Decided** 2026-10-29 (the maintainer, live): pause. While the host is not trusted, existing subscriptions stay stored
  but are neither polled nor applied; the user's filters page says why; they resume when trust returns. Built 2026-10-30 (run 2026-10-29f, lane B; `user_filters::paused`, `docs/protocol.md`
  1.12); a paused filter is also not tagged to or chosen in a search, and the "Today" paragraph below describes the
  behaviour before it.
  Raised by D0067 (run 2026-10-29e).
- **Today:** a user may subscribe to a filter only while its host is trusted at that address: a configured
  subscription's host, the node's own filters service, or the filters service a peer that is high trust now names in its
  `/federation/info` (`crates/engine/src/user_filters/checks.rs::trusted_origin`). Since D0067 a suspended peer (three
  failed re-fetch checks of its search results, for `MYRIAD_PEER_SUSPEND_SECS`, 1 day) is not high trust now, so its
  filters cannot be subscribed while it is suspended. The check runs only at subscription: existing subscriptions to
  such a host are kept and polled every `MYRIAD_USER_FILTER_POLL_HOURS`, and the same holds when the peer is demoted to
  `low`, leaves `MYRIAD_PEERS`, or announces another `filters_url`. Each release is still verified against the key the
  user subscribed with, and a user's filter only labels and ranks that user's own results (never node-wide, never
  block).
- **Question:** does losing the host's trust withdraw what the user chose while it was trusted?
- **Options:** (a) as built: keep them; the user chose the key, the content stays signed by it, and a suspension
  is about the peer's search answers, not its filters. (b) pause: keep the subscription and its last release, but
  fetch nothing new from that host while it is not trusted, and say so on the user's filters page. (c) drop: remove the
  subscription at the next poll when its host is not trusted, telling the user on the filters page; a one-day
  suspension then costs the user the subscription for good.
- **Sources say:** nothing specific.
- **Interacts with:** D0059 and D0078 (users' own filters), D0067 in `docs/protocol.md`.

## PQ25 Probation of new certificates at the congress stand

- **Today:** the congress filters service (row 37) keeps `MYRIAD_TAG_PROBATION_DAYS` at 7: a certificate's votes count
  only as reports for seven days, longer than the congress. Votes from phones at the stand therefore form no verdict
  unless `PROBATION_DAYS` is lowered at setup (`make congress-node ... PROBATION_DAYS=0`).
- **Question:** may stand visitors' votes count at once?
- **Options:** (a) keep 7: no verdicts at the stand, reports only. (b) 0 for the congress: invite codes are printed for
  people the maintainer chooses, so the invited are the vetted; a leaked code lets one issuer's taggers count at once, bounded
  by one counted vote per issuer and the two-issuer minimum. (c) 1 or 2 days: only the later days count.
- **Sources say:** nothing specific.
- **Interacts with:** PQ1 (one vote per issuer), the two-vote verdict minimum (answer 2.1).

## PQ26 Queued votes after a block filter moves to its next holder (row 39)

- **Today (lane O, 2026-10-30 night):** when an engine follows the next holder of a block filter's root-signed order,
  tags queued for the former holder are pointed at the new one. A tag already due to be sent stays due only if its
  caller consented to the new holder's address before; otherwise it waits for the caller's next submission, which
  asks consent first (D0007).
- **Question:** does a caller's consent to "the filter" cover every holder the root names in its order?
- **Options:** (a) as built: consent is per holder address; a vote reaches holder 2 only after consent to it. Votes
  can stall when visitors never return. (b) consent covers the order: the root signed the holders, so a due tag is
  sent to whichever holder is followed; the consent text would name the filter's community, not one address. (c) send
  each vote to every holder in the order at once, so a later holder has the votes before it acts; more copies of each
  vote, each needing (a) or (b).
- **Sources say:** D0007 (consent per maintainer); plan part 3 open point "votes sent to the old holder are lost
  unless taggers resend".
- **Interacts with:** O18 needs-the maintainer point 2.

## PQ27 Who may adopt an orphaned block filter (row 39)

- **Today:** not built. Planned (D0061): "Adopt" on the root's own dashboard signs a new order
  with the root's filters service first. A member node has no way to ask.
- **Question:** may a member node ask the root to adopt a filter whose holders are silent, and must a person confirm?
- **Options:** (a) root only, by its operator (as planned); a member's operator asks by other means. (b) a member
  sends a signed adopt request over the federation port; the root's dashboard shows it for one-click approval. (c) the
  root approves such requests automatically when every holder in the order has been silent for the set time, as the
  root sees it.
- **Sources say:** plan part 3 point 4 ("asks the root to sign a new succession"; "on a one-root community it is one
  click on the root's dashboard").
- **Interacts with:** D0004 (roles), D0013 (handover).

## PQ28 Which congress node is the community root (row 39)

- **Today (lane S1, 2026-10-30 night):** the strong node's engine is the root (`make congress-node` derives
  `MYRIAD_ROOT` from the strong node's own key; the Pi's from its `PEER` line). The root signs the holder order and
  revocations; its operator runs `make congress-order` and holds the only "Adopt" button.
- **Question:** is the strong node the right root for the stand?
- **Options:** (a) the strong node: it is holder 1, always up, and its engine serves the root's revocation list to its own filters
  service with no network hop; if it is lost, nobody can sign a new order until a new root is set up (a new key and
  every member joining again). (b) the Pi: the stand's node, physically with the operator, but weaker and the first to
  lose power; a root that is also the standby holder cannot fail over from itself. (c) a third machine or the
  operator's laptop as a root that runs nothing else; most robust, one more thing to carry and start.
- **Sources say:** D0097 (two congress nodes), D0061 (the root signs the order).
- **Interacts with:** PQ27, PQ29.

## PQ29 How long a block-filter holder may be silent before the next one acts (row 39)

- **Today:** `MYRIAD_HOLDER_SILENCE_SECS` is 7200 (2 hours) on both congress roles' engines and filters services
  (`compose/congress.yml`); the service default is 21600, the container tests use 15.
- **Question:** how much of an outage of the strong node is waited out before the Pi releases and engines follow it?
- **Options:** (a) 900 s: reacts within a coffee break, but a reboot or network blip causes a move and a split;
  votes taken by the Pi stay there when the strong node returns. (b) 3600 s: an hour-long
  outage is waited out. (c) 7200 s (set): as (b) with a margin for a reboot plus an update; beyond that the Pi covers.
  (d) 21600 s: never moves within a day of the stand, so effectively no failover during a day of visitors. Releases
  live 7 days, so engines keep blocking with the last release whatever is chosen; only new votes and verdicts wait.
- **Interacts with:** PQ26, PQ28.

## PQ30 What the root certifies about a member's address (row 60)

- **Today (lane S2 build, 2026-10-30 night):** a node certificate carries at most one address, `host:port` of the
  federation port, which the member names with `engine join <code> --address host:port` (or `--renew --address`). The
  root checks only the form and does not dial it. A sibling is high trust only when its configured `MYRIAD_PEERS` URL
  has exactly that host:port (after lowercasing).
- **Question:** may a member hold several addresses, and must the root test the address it certifies?
- **Options:** (a) one address, no dial-back (built): simplest, nothing for the root to probe; a node reached at two
  addresses (LAN and public, or a mapped port) is high trust only from siblings that use the certified one. (b) a list
  of addresses: every sibling can use its own route; each is one more string an attacker must not control, certificates
  grow, and the check must compare against the set. (c) the root dials the address back with a signed challenge at join
  and renewal: catches typos and an address that is not the joiner's, but the root becomes a prober of any address an
  invite holder names, members behind a firewall that admits only members cannot join, and a relay passes the challenge
  too. (d) (a) plus a challenge the member signs, answered from the address, only to catch typos: not a security gain.
  (e) the dialled address inside the signed request stamp, refused by a recipient at another address: rejected, a relay
  re-signs with its own key, since answers bind only the nonce.
- **Sources say:** review-o-evening finding 6 ("a node certificate that names the node's address").
- **Interacts with:** PQ31, PQ19 (congress nodes answer strangers).

## PQ31 Members without an address, and the old address after a move (row 60)

- **Today (built):** a certificate without an address stays a valid member certificate, but a sibling that lists the
  node as `community` keeps it low. After a move (`join --renew --address new`) the old certificate stays valid until
  its expiry, up to 29 days.
- **Question:** how strict is the sibling check, and how long may a former address still pass?
- **Options:** (a) strict (built): no address, no high trust; the operator joins again with `--address`. (b) lenient for
  address-less certificates (high trust as before the row): keeps old members working, keeps the relay open for them.
  (c) a configuration switch per node: both, with the risk of the lenient default being left on. For the old address:
  (d) accept the window (built); (e) a certificate that carries an address expires after 7 days (renewal is automatic
  in the poll, so only a node that is down for a week needs a new invite), shortening the window; (f) the root revokes
  the key on a move and the member joins with a new key and invite: no window, but every vote and certified user of the
  member is lost. Members on DHCP should use a reserved IP or a DNS name: a new lease for another device at the old
  IP is the realistic case of the window.
- **Interacts with:** PQ30.

## PQ32 Host names on the stand's "Just indexed" (display, lane S3 review)

- **Today (built):** the default `MYRIAD_DISPLAY_TITLES = hosts` shows only host names of the public crawl's last
  ingested pages. Host names are crawled data too: a domain with offensive words, reached by a link of the open web,
  shows for as long as its page is among the last 20. The crawler's `recent` list is not reduced when slop or block
  filters purge a page afterwards, so a purged page's host can still show.
- **Built since (run 2026-10-30, lane S3):** the first half of (b). `/status` leaves out recent pages whose page or
  domain a block release holds at the time of the request (so later blocks count too), and the display cuts a host
  at 64 characters. Not built: the display hides nothing a block filter does not name, so hosts never voted on, and
  the offensive-name case, stay open. A slop share alone removes no page (the index only penalises the host in
  ranking and the crawler knows no threshold), so only block releases purge `recent`, and the filter covers those.
- **Question:** is a filtered host list needed on a public monitor beyond that?
- **Options:** (a) none (built): hosts are public DNS names, seeds are chosen by the operator. (b) the crawler drops a
  page from `recent` on a purge, and the display hides hosts a block filter names (needs crawler changes, not built).
  (c) a static operator word list in the web's settings that hides matching hosts. (d) show only hosts of the
  operator's seeds, nothing found by links: safest, least lively.
- **Interacts with:** the display's title mode (design-stand-display P-C).

## PQ33 How much may anonymous visitors store on a node (exposed audit F1)

- **Decided by the maintainer, 2026-10-30: (d)**, coalesced writes (built) plus the caps of (b) (row 62). Raised by lane S3,
  run 2026-10-30.
- **Today:** a visitor needs no account to tag or allowlist; each cookie is a queue. The engine caps 100 tags per
  queue, 10,000 queues, 50,000 overrides and 50,000 allowlisted pages (ids up to 2 KiB), and rewrites and syncs all of
  `local.json` on every change, with the lock that every search also takes. One address at the web's write limit
  reaches 12,000 tags an hour; the Pi's SD card sees tens of GB written an hour and searches stall.
- **Question:** what may a visitor leave on a node, and what is the price of each write?
- **Options:** (a) as built. (b) congress-sized caps: about 2,000 overrides, 500 queues, a node-wide cap on queued
  tags and on the allowlist, oldest visitor entry evicted; the file stays at a few MB; a busy node can lose the
  oldest visitors' unsent tags. (c) coalesce writes (one in flight, later changes ride on the next): removes the
  amplification, loses up to a second of changes in a crash. (d) (b) and (c). (e) visitors' tags only count after
  an account exists (needs the invite flow for every tag): stops the abuse, ends tagging without an invite.
- **Built (option c, run 2026-10-30, lane S3):** writes are coalesced: one writer task, a 1 s window, one write in
  flight, no `fsync` under the search lock, a flush on graceful stop. A crash loses up to the last second of
  tags and allowlist changes.
- **Built (option b, afternoon run 2026-10-30, row 62):** 2,000 overrides, 500 visitor queues, 5,000 queued tags
  over all visitors, 2,000 allowlisted pages (`MYRIAD_MAX_OVERRIDES`, `MYRIAD_MAX_VISITOR_QUEUES`,
  `MYRIAD_MAX_QUEUED_TAGS`, `MYRIAD_MAX_ALLOWLIST`); the oldest visitor entries are evicted, users' entries never.
  At the caps the file is about 1.5 MB with short ids, 28 MB with every id at the 2 KiB bound.
- **Sources say:** nothing specific.
- **Interacts with:** PQ12, PQ16 (the same state is node-wide), PQ25.

## PQ34 Which peers learn a search's filter choice (row 65)

- **Decided** by the maintainer on 2026-10-30:
  - The node's high-trust peers receive a search's favor and disfavor choice (pinned `high`, and community members
    certified at the address the node reaches them by); low-trust peers and strangers do not.
  - A visitor may subscribe to any filter on the trusted network of nodes and to nothing outside it (as built: a filter
    whose host is not high trust is paused, `user_filters::paused`); only trusted users may subscribe outside it (PQ35).
    The visitor's own choice is sent too. That the peer learns something about the visitor is accepted.
  - A peer applies exactly the filters the request names; the request's choice overrides the peer's own favor and
    disfavor selections for that search.
  - A filter the peer does not hold is fetched and cached; fetching is rate limited per node to one new filter about
    every 20 s. A filter over the limit is skipped and reported as not applied because of the rate limit. A more
    targeted limit may follow; this one is enough for the demo.
  - No filter version travels on the wire; differing releases between nodes are accepted (worst case a result shows
    up later).
- **Interacts with:** PQ15 (what strangers learn from federation), row 60 (certified addresses), PQ35.

## PQ35 Who is a trusted user, allowed to subscribe to filters outside the trusted network

- **Decided** by the maintainer on 2026-10-30:
  - Only trusted users may subscribe to filters whose host is outside the node's trusted network; anonymous visitors
    may not.
  - Every user with a login is a trusted user. Trust is the node's ability to act on abuse: an account costs an
    invite (and, later, an e-mail address), and the node can bar it from the feature.
- **Today:** subscribing already needs a login (`web/src/subscribe.rs`, `user_filters::subscribe`), but a filter whose
  host is not a high-trust peer is kept and paused (`user_filters::paused`), so nobody can use an outside filter yet.
  Building the decision means: logged-in users' outside filters are fetched and applied, and the maintainer can bar a
  user from it.
  - At most 5 outside filters per user, a setting.
  - Outside filters are applied on this node only and never sent to peers under row 65 (for now).
- **Interacts with:** PQ34, row 65, D0059 (user subscriptions).

## PQ36 Which pages a block filter's cascade may learn from (row 70)

- **Question:** the cascade (level 2 and up of a block release) is built from the ids the filters service knows are not
  on the filter. Anyone can test a candidate id against the published levels, so the levels show a little of that set:
  an id that hits levels 1 and 2 (and no more) is one the holder knew and did not list, visible for about one in
  1,000 of the known ids, only to someone who already has the id. Which ids may it use, and may it reach into the
  node's index?
- **Options:**
  1. Settled records only (as built): verdicts of any direction and reference sets of every filter, culls the
     maintainer ruled on, and the domain of each page. Excludes pending tallies and reports. The node's index is not
     used, since the filters service cannot list it.
  2. Also pending tallies: more coverage, but an id with votes and no verdict then shows in a public file, and a
     voter can add known ids by voting.
  3. Also the node's index, through a new engine route that pages through the ids of the public index for the filters
     service (internal clients only, as `MYRIAD_INTERNAL_CLIENTS`): covers the pages a subscriber's index mostly
     holds, but it hands the host's whole index to the filters service and publishes a thin sample of it (one in
     1,000 of the unlisted ids that happen to be level-1 hits) in the levels.
- **Recommendation:** option 1 for the congress; revisit option 3 after measuring how often the demo's index pages
  are blocked by chance (the release log line names the known ids and levels; the crawler's `blocked` events show
  the hits).
- **Interacts with:** PQ3, PQ6 (what a release lets a stranger test), row 70.

## PQ37 Does a peer's favored page on a locally slop-penalized host cancel too (row 71)

- **Question:** a favor and the host's slop penalty cancel. The node knows slop shares only of hosts its own crawler
  counted, and the engine sees them only on its own index's results. What of a peer's result for a page the local index
  does not hold, on a host the local node does penalize?
- **Options:**
  1. As built: cancelled only when the local index also returned the page; a peer-only page is lifted like any favored
     result.
  2. The engine asks the index for the share of each peer result's host (new internal route or a share list in the
     engine) and cancels those too, with the note.
  3. Trust the peer's own judgement: it ranked the page by its own shares, so show nothing extra.
- **Recommendation:** option 1 for the congress; revisit after seeing whether favored peer pages on penalized hosts occur.
- **Interacts with:** row 71, the low-trust peer decision recorded in the same row.

## PQ38 How an outside filter's host is named to its subscriber (row 72)

- **Question:** a user may paste a filter URL whose host is an internationalised name, including a look-alike of a known
  host (`аррӏе.com` in Cyrillic for `apple.com`). What does the node take and show?
- **Options:**
  1. As built: the URL is taken, kept and shown with the host in punycode (`xn--80ak6aa92e.com`), so a look-alike
     shows as one; a genuine IDN host is shown unreadably.
  2. Refuse every host with an `xn--` label for outside filters: no look-alikes at all, no IDN filter hosts either.
  3. Show both, the Unicode name and the punycode, with a note when the name mixes scripts.
- **Recommendation:** option 1 for the congress (no filter host there is expected to use an IDN); option 3 if one does.
- **Interacts with:** PQ35, row 66.

## PQ39 What a peer's search learns from the filters report (row 65)

- **Question:** a node answering a search that names filters reports, per filter, whether it applied it. A filter it
  applies at once is one it holds: its own subscriptions (public in `/federation/info`), a filter it fetched earlier for
  another peer's search, or a filter one of its users subscribes to (copied without a fetch). So the report tells the
  asker what the node's other peers' searches named lately and what its users subscribe to, which `/federation/info`
  does not. Who may learn that?
- **Options:**
  1. As built: a signer the node trusts high gets all three applied (and may make it fetch); any other signer gets
     only the node's own subscriptions applied, every other filter `not_held`.
  2. Also the high-trust signer gets a user's filter only once it was fetched for peers (no copy without a fetch): the
     first search naming it reports `fetching` like any filter not held, so a user's subscription does not show; costs
     one fetch per such filter.
  3. Any admitted signer gets everything the node holds (the plan's first reading of "held filters only"): the most
     recall for searches from nodes that pin this one only one way, and the most for a stranger to learn.
- **Recommendation:** option 1 for the congress (high-trust peers already learn the visitor's filters, PQ34); option 2
  if users' own subscriptions should stay unknown to peers.
- **Interacts with:** PQ15 (what strangers learn from federation), PQ34, D0078 (users' own filters).

## PQ40 May a domain be culled while most of its verdicts wait for evidence

- **Question:** with evidence checks on, a page verdict waits until the node's index or a high-trust peer other than
  the voters' issuers holds the page. The cull rule counts only verdicts already taken. On 2026-10-30 a demo stack
  that by accident ran with evidence on and a cull minimum of 3 pages culled `news-a.test`, a newspaper: its few
  noise pages voted slop (the scripted taggers' 5 %) met the rule while thousands of its useful verdicts were still
  refused for lack of evidence (derived from
  `filters/src/rules.rs` and `evidence.rs`, not re-run). The sample fetch before a cull confirms that pages exist, not
  that they are slop. The congress roles run with evidence on and the default cull minimum of 100 pages, which makes
  this less likely there, not impossible.
- **Options:**
  1. As built: culls count taken verdicts only.
  2. No cull of a domain while its pending useful tallies, or its evidence-refused pages, exceed a share of its
     taken verdicts.
  3. The sample fetch before a cull also checks the slop signals of the fetched pages, not only that they exist.
  4. Both 2 and 3.
- **Recommendation:** none yet; it needs a measurement on the testbed with evidence on and the congress's minimum.
- **Interacts with:** D0055 (evidence for verdicts and culls), PQ2, row 37 (filters on the congress nodes).

## PQ41 Whether allow ranges also admit IP-literal hosts

- **Raised by** the night run of 2026-10-30 (N20), carried into `docs/decisions.md` (D0019, D0002).
- **Today:** a public IP-literal host is crawled only when it is in `MYRIAD_IP_ALLOWLIST` (D0002), even
  inside `MYRIAD_ALLOW_CIDRS`; scan ranges are the one exception (D0030). An IP-literal seed inside the allow ranges
  ingests nothing; the crawler warns and `POST /seeds` names the allowlist in its 400.
- **Question:** does an operator who allows a range also consent to crawling its hosts by number?
- **Options:**
  1. As built: allow ranges admit names only; numbers need the allowlist.
  2. An address inside an allow range is admitted by number too, so the allowlist matters only without allow ranges.
  3. A third setting naming ranges whose numbers may be crawled.
- **Recommendation:** option 1 (D0019's recommendation, "rule 4 stays"); option 2 if congress hosts turn out to be
  reachable only by number.
- **Interacts with:** PQ17 (scan as consent), PQ10 (event networks), D0019.

## PQ42 Whether a second visitor can agree with a label another visitor set on a shared node

- **Raised by** the evening run of 2026-10-29 (E32), unanswered.
- **Today:** a tag applies at once as a node-wide local override (D0081). After the first visitor tags a page, every
  visitor sees the label, and the tag menu offers only "This label is wrong", which removes it for everyone. A second
  visitor cannot cast their own "belongs" vote on that page from this node.
- **Question:** on a node shared by several people, may one visitor's tag shape what the next one can vote?
- **Options:**
  1. As built: one label state per node; the next visitor can only contradict.
  2. Show "I agree" next to "This label is wrong" when the label comes from another visitor's override, which sends
     the visitor's own "belongs" vote.
  3. Per-user overrides (PQ16 option b), so a visitor's tag changes only their own view.
- **Recommendation:** option 1 for the congress, said in the stand runbook; option 2 is small if votes at the stand
  matter (PQ25); option 3 after the congress with D0083.
- **Interacts with:** PQ16, PQ25, D0079, D0083.

## PQ43 How much slop makes a host "penalized locally for slop"

- **Raised by** the evening run of 2026-10-30 (row 71), carried into D0044.
- **Today:** any blocked page on a host gives it a slop share above 0, and every result of that host shows "host
  penalized locally for slop"; a favor on such a page cancels against the penalty (row 71). One blocked page of 200
  marks the whole host, and cancels every favor on it.
- **Question:** from which share is a host marked, and does a favor cancel below it?
- **Options:**
  1. As built: any share above 0.
  2. A threshold share (for example 0.1, a setting) below which the host is neither marked nor cancels a favor; the
     penalty itself still applies by its formula.
  3. A minimum count of blocked pages instead of a share.
- **Recommendation:** none yet; measure how many favored pages sit on hosts with a share below 0.1 in the demo.
- **Interacts with:** PQ37, D0043, D0044.

## PQ44 What a classifier's label may claim

- **Raised by** D0117 (2026-12-31).
- **Today:** a node whose operator names a label filter in `MYRIAD_CLASSIFIER_FILTERS` publishes the classifier's
  pages in it without a vote. A subscriber sees the filter's badge and cannot tell such an entry from a voted one.
- **Question:** what does a subscriber learn about how an entry got there, and may automated entries share a filter
  with voted ones?
- **Options:**
  1. As built: any named label filter, origin not shown.
  2. Automated entries only in filters marked as automated in their signed metadata, which the badge shows.
  3. Entries stay on the node; only votes publish.
- **Recommendation:** 2.
- **Interacts with:** D0007, D0014, D0055, D0117.
