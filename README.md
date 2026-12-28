# Collective of Myriads

Decentralized search, crawling, filtering and tagging.

Each node crawls its own part of the web into a local index, searches it together with the indices of other nodes, and
applies shared Bloom filters against SEO and AI slop or for labelling sources. There is no central search server.

**Status:** experimental, built for a first test at 40c3. Expect rough edges.

## Quick start

Rust is enough to build and test:

```bash
make check      # format check, lint, unit and integration tests
```

With podman (or Docker) and `docker compose`, start three federated nodes against a generated test web:

```bash
make build
make up
```

Then open <http://localhost:8080> and search for "harbor". `make down` stops them again.

To run a node on a Raspberry Pi without containers, `make release-arm64` cross-builds the binaries and
`make install RELEASE_DIR=target/arm64` (as root, on the Pi) installs them as systemd services.

## Documentation

| File | Content |
|---|---|
| `REQUIREMENTS.md` | What the project is meant to do |
| `ARCHITECTURE.md` | Services, data flows, trust and privacy |
| `ONBOARDING.md` | Setup, tests and how to contribute |
| `docs/operator.md` | Running and configuring nodes |
| `docs/protocol.md` | The protocol between nodes |
| `docs/decisions.md` | Decisions and their reasons |

## How it was built

Most of the code was written by Claude Code agents, directed and reviewed by the maintainer.

## Licence

GPL-3.0-only, see `LICENSE`. Vendored assets (Bulma, Lucide) keep their own licences next to them.
