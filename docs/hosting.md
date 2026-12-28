# Hosting a node for friends

How the developer's node (node 1) is put on the internet so that friends can use its web UI with a login, and so
that friends' own nodes can federate with it, subscribe to its filters and get tagger certificates. `docs/operator.md`
is the guide for the friend's side.

**State:** written on 2026-10-26 from the compose files, the Makefile and the code (`docker/Caddyfile`,
`compose/hosting.yml`, Makefile targets `up-hosted`, `status`, `web-user`). Checked locally behind a real
Caddy with its own CA and a `.internal` name (see the port variables below). Not run with a public DNS name, a real
certificate or a friend's node; steps that need those are marked unverified.

- **Before `make up-hosted`, run `make down`** if `make up` ran: an existing node 1 network keeps its old subnet, and
  Caddy's fixed address 10.99.21.5, the only trusted proxy, would not exist.
- **Locally over plain HTTP** (`http://127.0.0.1:8080`), the web still sets the `Secure` `__Host-` cookie when
  `MYRIAD_WEB_SECURE_COOKIE=true`; Safari does not store it over HTTP, so forms answer 403 there. Use the HTTPS URL.

## What runs where

```
 internet ──► Caddy :443  ── login ──► web-1 :8080 ──► engine-1 :29173 (user API, never published)
          ──► Caddy :29174 ─────────► engine-1 :29174 (federation, signed requests)
          ──► Caddy :29175 ─────────► filters-1 :29175 (releases, tag submission)
          ──► Caddy :80   (ACME challenges, redirect to HTTPS)
```

- **TLS** ends at Caddy, a reverse proxy in its own container, with an automatic certificate for `PUBLIC_NAME` from
  Let's Encrypt or ZeroSSL. Engines of other nodes check it against the system's root certificates (reqwest with
  rustls and the platform verifier; the images carry `ca-certificates`), so a real certificate works with no code
  change.
- **One port per service**, so paths never mix: the web has `GET /tags`, the filters server has `POST /tags`, and an
  engine sends tags to the filter URL's origin plus `/tags`.
- **Logins** (HTTP basic auth, bcrypt hashes) guard the web UI only, except `/display`, `/display/data` and
  `/static/*`: the display is a public kiosk page and shows the node's figures, the newest indexed pages and a peer
  count; peer addresses stay hidden from a visitor without a web session (`MYRIAD_PEERS_SHOWN_TO: users`).
  Everything else, `/search` included, needs a
  login. The federation port needs none: every request is
  signed and admitted by key and rate (D0004, D0011). The filters port needs none: releases are public and signed;
  tags are signed by certified tagger keys or counted as anonymous reports (D0007, D0013).
- **Never published**, by the proxy or any port mapping: the engine's user API 29173 (anyone reaching it could search
  as the node, tag, and redeem invites), the index 29171, the crawler 29172, and filters-1's maintainer API 29176. In
  `docker-compose.yml` they stay on `127.0.0.1`. Do not add `compose/node.yml` on a hosted node: it would
  publish 29174 a second time, without TLS.
- **Instance-wide settings** (plan open decision 6): a Caddy login is not an account of the node (`/account` is a
  separate login for tagger keys, behind the Caddy one). Every Caddy login acts as the node in the web UI: local
  overrides and the allowlist apply for everyone, and any login can submit queued tags to the maintainer and redeem
  invite codes. Give logins only to people you would let do that, or use the operator-only variant below.

## What you need — unverified

- A DNS name for the machine (`A` and, if it has IPv6, `AAAA` record), for example `search.example.org`.
- Ports 80, 443, 29174 and 29175 reachable from the internet (router port forwarding, firewall). 80 and 443 are needed
  for the certificate (HTTP-01 or TLS-ALPN-01 challenge); 29174 and 29175 carry no challenge of their own, the
  certificate for the name serves them too.
- Outside any full-tunnel VPN; clock within 60 s (NTP).
- Rootless podman on Linux: ports below 1024 need `sysctl net.ipv4.ip_unprivileged_port_start=80`. podman on macOS
  forwards them without it (believed, not checked).

## 1. Logins — unverified

```bash
make web-user LOGIN=KayleeTheMech
```

Makes a random password, prints it once, and appends `login bcrypt-hash` to `keys/web/users` (git-ignored, mode
600). The hash comes from `caddy hash-password` in the Caddy image. The password appears once in the arguments of
that container, on your own machine.

## 2. Start — unverified

```bash
make up-hosted PUBLIC_NAME=search.example.org PEERS="<friends' entries, comma-separated>"
```

- Starts node 1 (index, crawler, engine, web; still crawling the test web, `NODE`, `MAX_PAGES` and `WIKIPEDIA` as for
  `up-node`), `filters-1` with its keys from `make keys`, and Caddy. Node 1 subscribes to its own filters as under
  `make up` (`SUBSCRIPTIONS=…` overrides).
- Every service has `restart: always`: a service that exits after a failed background task comes back (after a
  reboot only through `podman-restart.service`); `make config-check` asserts it.
- Prints the lines friends need (`make status PUBLIC_NAME=…` prints them again): the peer entry
  `https://search.example.org:29174 high <key>`, the subscriptions `https://search.example.org:29175/filters/<filter> <filters
  key> <use>`, and the invite issuer `https://search.example.org:29174`. The overlay sets `MYRIAD_PUBLIC_FILTERS_URL` to
  `https://<PUBLIC_NAME>:29175`: peers' `/federation/info` announces it, and the web's `/filters` page shows it as the
  node's own filters' locator and subscribe address instead of the internal `http://filters-1:29175`.
- The overlay turns on `filters-1`'s evidence checks (D0055) with `MYRIAD_EVIDENCE_ENGINE_URL=http://engine-1:29173`
  and `MYRIAD_EVIDENCE_CRAWLER_URL=http://crawler-1:29172`: a page verdict needs the page held by this node's index or a
  high-trust peer other than the voters' issuers, and a domain cull a sample fetch of its pages. The three services share
  the `node-1` network and the user API and crawler accept single-label hosts, so no port is published for it. Verified
  from the configuration only; `make evidence-hosted-test` runs the checks in containers on the testbed nodes with
  filters-1 given these two variables (not behind Caddy). The live demo keeps both off.
- `HOSTING_IP=<address>` publishes Caddy on one address only (default all).
- `HOSTING_HTTP_PORT`, `HOSTING_HTTPS_PORT`, `HOSTING_FEDERATION_PORT`, `HOSTING_FILTERS_PORT` change the host ports
  (defaults 80, 443, 29174, 29175), for a local check where low ports cannot be bound (rootless podman on macOS).
  Checked locally on 2026-10-26 with `PUBLIC_NAME=search.internal` and curl `--resolve`: logins, the visitor cookie,
  signed federation, the filters API and the absence of queries from Caddy's log all behaved as described. Checked again
  on 2026-10-29 (name `node.internal`, ports 8080, 8443, 8004, 8005): login required everywhere but `/display`,
  `/display/data` and the fixed `/static/...` files, no path or encoding variant got around it, peer addresses on
  `/display` and `/peers` only for a web session, `/filters` and `/federation/info` carry
  `https://<PUBLIC_NAME>:<HOSTING_FILTERS_PORT>`. `make status` prints the overridden ports (give the same `HOSTING_*` values to it).
- `make config-check` renders this configuration without starting anything and checks it: Caddy publishes exactly
  80, 443, 29174 and 29175; `filters-1` publishes only 29176 and every other port is on `127.0.0.1`; `web-1` shows peers to
  users only and sets the secure cookie; `filters-1` has `MYRIAD_EVIDENCE_ENGINE_URL` and `MYRIAD_EVIDENCE_CRAWLER_URL`. It does not cover the Caddyfile (a `caddy validate` is the check for that).
- `make down` stops everything, Caddy included; volumes stay. Caddy's certificates live in the volume
  `myriad_caddy-data`; keep it, since Let's Encrypt limits how often a name is issued.

## 3. Check from outside — unverified

From another network (a phone hotspot, a friend):

```bash
curl -sI https://search.example.org/ | head -1                          # 401: login required
curl -s -u KayleeTheMech:<password> -o /dev/null -w '%{http_code}\n' https://search.example.org/   # 200
curl -s -o /dev/null -w '%{http_code}\n' https://search.example.org/display                  # 200: no login
curl -s -o /dev/null -w '%{http_code}\n' -X POST https://search.example.org:29174/federation/search   # 401: unsigned
curl -s https://search.example.org:29175/filters/slop/manifest | head -c 200; echo                      # the signed manifest
curl -s -m 5 http://search.example.org:29173/health || echo "29173 closed, as it must be"
curl -s -m 5 http://search.example.org:29176/health || echo "29176 closed, as it must be"
```

And on the machine: `docker logs myriad-caddy-1` shows the certificate being obtained and no request URLs.

## Adding and removing a friend — unverified

A friend who only uses your web UI needs a login, nothing else:

1. `make web-user LOGIN=<their name>`; send them the printed password over a private channel. A running Caddy
   reloads by itself.
2. To remove a login, delete its line in `keys/web/users`, then
   `docker exec myriad-caddy-1 caddy reload --config /etc/caddy/Caddyfile`.

A login is not an account: nothing is stored per person, and the search history is not kept (D0006).

Peer addresses and trust: `compose/hosting.yml` sets `MYRIAD_PEERS_SHOWN_TO=users`, so the results page, `/peers` and
`/display` show "N peers, M answering" until the visitor logs in to `/account` (a Caddy login alone is not enough) or to
the maintainer dashboard. Pages that show them to a login, and any page of a session, are sent `private, no-store`.
`make up` and the tests keep `everyone`.

A friend who runs their own node follows `docs/operator.md`. Your side: add their peer entry to `PEERS` and run
`make up-hosted` again; make them an invite code with `docker compose exec engine-1 engine invite`.

### Operator-only forms (optional)

To let friends search but keep tagging, the allowlist, tag submission and invite redemption to yourself, add a second
`basic_auth` for POST requests that lists only your login, inside the first site block of `docker/Caddyfile`:

```
	@forms method POST
	basic_auth @forms {
		KayleeTheMech <your bcrypt hash from keys/web/users>
	}
```

The browser sends one set of credentials; a friend's passes the first check and fails the second, so their forms
answer 401. Not tried.

## Cross-site forms and the visitor cookie

Browsers resend basic-auth credentials on requests from other sites, so the web's POST forms carry a CSRF token. The
token is bound to a random per-browser cookie (`myriad-visitor`, `HttpOnly`, `SameSite=Strict`; under
`MYRIAD_WEB_SECURE_COOKIE=true`, which `compose/hosting.yml` sets, `__Host-myriad-visitor` with `Secure`).
A token taken from one browser's page is refused from another. The cookie holds no identity and the web keeps
nothing per cookie. A browser arriving from a link on another site does not send a `Strict` cookie and gets a new
one, so forms in tabs opened before then answer "expired"; a reload fixes them.

## A local test without a public name — unverified

With `PUBLIC_NAME` set to an IP address or a name under `.internal`, `.home.arpa` or `.local`, Caddy issues the
certificate from its own CA instead of Let's Encrypt (the Caddyfile needs no `tls internal` line), and ports 80 and
443 need not be reachable from the internet:

```bash
make up-hosted PUBLIC_NAME=192.168.1.20 HOSTING_IP=192.168.1.20
```

Browsers warn about the certificate. Other nodes' engines refuse it (`error` in the peer list) until they trust
Caddy's root certificate. **Proposal, not implemented:** no engine code is needed, since the platform verifier reads
`SSL_CERT_FILE` and `SSL_CERT_DIR` (rustls-native-certs; when either is set, only those are read, so both are set):

1. On the hosting machine: `docker cp myriad-caddy-1:/data/caddy/pki/authorities/local/root.crt caddy-root.crt`
   and hand the file over.
2. On the other node, an override for `engine-1` that mounts it and sets
   `SSL_CERT_FILE=/etc/myriad/caddy-root.crt` and `SSL_CERT_DIR=/etc/ssl/certs`.

That root then signs any name for that engine, so it is for tests between people who trust each other's machine,
not for hosting.

## Known limits

- **Per-IP limits behind the proxy.** The engine and filters-1 take the client address from `X-Forwarded-For` only when
  the connection comes from an address in `MYRIAD_TRUSTED_PROXIES`. The hosting override gives Caddy the fixed
  address 10.99.21.5 and trusts only that, so each peer keeps its own bucket. Caddy reads request heads and bodies
  within 10 s and buffers bodies before asking the service, so slow clients hold Caddy's connections, not the
  services'. Tested in-process and, on 2026-10-29, behind the real Caddy (`PUBLIC_NAME=node.internal`, web search
  limit 5 a minute): a client at another container address kept its own bucket while the host's was exhausted, and a
  forged `X-Forwarded-For` sent to Caddy changed neither bucket, on the web's search limit and on 29174's per-address
  limit alike. Caddy's own CA and one machine's addresses only; not a public name.
- **Direct requests are refused.** `compose/hosting.yml` sets `MYRIAD_REQUIRE_PROXY=true` on web-1, engine-1 (federation
  port) and filters-1 (public port): a request that does not come from Caddy with a client address in `X-Forwarded-For`
  answers 503 `deployment error`, so `curl http://127.0.0.1:8080/` on the host fails (`/health` and the engine's user
  API 29173 are exempt). The one internal caller, engine-1 (fixed address 10.99.21.11, fetching filters-1's index), is
  listed in filters-1's `MYRIAD_INTERNAL_CLIENTS`. Checked by `make config-check`; not started with this overlay yet.
- **Without the proxy**, on a node started with `make up-node`, podman on macOS forwards every LAN client from one
  address (D0011 "Open"), so all peers share the per-IP limit and the federation listener's 32 connections per
  address. Not measured on Linux.
- **Slow request bodies** are cut by the services (`limit_body`: whole body within 10 s, 413 over the limit) on the
  federation listener (50,176 bytes), filters' public port (20 KiB), the web (64 KiB) and the engine's user API
  (64 KiB). The filters maintainer port, index and crawler keep axum's defaults and only the 10 s head deadline.
- **Search limit.** The web answers a 429 page above `MYRIAD_SEARCH_PER_MINUTE` (120) searches a minute from one
  address; behind Caddy the address is the visitor's only because web-1 trusts Caddy (`MYRIAD_TRUSTED_PROXIES`),
  else all visitors share the proxy's budget. The index answers 503 above `MYRIAD_INDEX_MAX_SEARCHES` (32) searches at
  once, and the results page then shows the peers' answers alone with a notice.
- **A search started from another site** (a link, an embedded image) runs local-only: the browser marks it
  cross-site, and the web asks no peer, so a foreign page cannot make the node federate a query of its choosing.
- **Pinned TLS** (D0015: certificates pinned to the node key, no CA) stays open. The proxy needs a
  DNS name; friends' nodes without one can still peer with a hosted node over HTTPS, but cannot be reached over TLS
  themselves.
- **Logs.** The Caddyfile drops the access and handler-error loggers, which carry request URLs and with them queries
  (D0006). Whether any other Caddy logger prints a URL at the default level is not checked.
- **HTTP/3** is not published (UDP 443); browsers fall back to HTTP/2.
- The hosted node still crawls only the test web; the real-web crawl and the legal review are outside this guide.
