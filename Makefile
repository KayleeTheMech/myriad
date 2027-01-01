# Central entry point: every build, test and container command runs from the repository root.
# `make` lists the everyday targets, `make help-all` every one of them.

COMPOSE ?= docker compose
DOCKER ?= docker
CARGO ?= cargo
SHA256SUM ?= shasum -a 256
.DEFAULT_GOAL := help
# For a recipe line that runs other commands besides the sub-make: make runs every line naming
# $(MAKE) even under `make -n`, but not one that reaches it through a variable, so these stay dry.
SUBMAKE = $(MAKE) --no-print-directory

# Images (D0094). `make build` is the only target that builds; the start targets and the container
# tests refuse to start without an image and warn about one built from another commit. CI builds
# the six test images and pushes them to GHCR (`make publish`), then pulls them again (`make pull`).
BUILD ?=
up_flag = $(if $(BUILD),--build,--no-build)
BUILD_SERVICES := index crawler engine web filters mock-sites shinigami-labels gateway-node
# The images the compose test setup and CI use; shinigami-labels is only for `make live-demo`.
PUBLISH_SERVICES := index crawler engine web filters mock-sites
build_service = $(if $(filter mock-sites,$(1)),mock-sites,$(if $(filter shinigami-labels,$(1)),shinigami-1,$(if $(filter gateway-node,$(1)),gateway-curated-1,$(1)-1)))

# Registry path and tag of a published image; `make pull` retags it to myriad/<service>:dev. The
# prefix follows the repository's name (D0091), and CI derives it from the checkout, so it moves with the
# repository.
IMAGE_PREFIX ?= ghcr.io/kayleethemech/myriad
IMAGE_TAG ?=
# The commit recorded in the image label; CI passes github.sha, a local build uses HEAD.
REVISION ?= $(shell git rev-parse HEAD 2>/dev/null || echo unknown)

# Fails with a message naming the images of $(1) that are missing, before anything is deleted or
# started. `make build` makes them; `make pull IMAGE_TAG=<commit>` fetches CI's.
define require_images
@missing=; for s in $(1); do $(DOCKER) image inspect myriad/$$s:dev >/dev/null 2>&1 || missing="$$missing myriad/$$s:dev"; done; \
	if [ -n "$$missing" ]; then echo "missing image(s):$$missing" >&2; \
		echo "run make build (or make pull IMAGE_TAG=<commit>)" >&2; exit 1; fi
endef

# One line per image of $(1) (names as in BUILD_SERVICES) built from another commit than HEAD, or,
# for an image without the revision label (built before it existed), created before the newest file
# under crates/, plugins/, Cargo.lock or docker/; never fatal. The image's creation time is written to a
# file's modification time (UTC, `touch -t` takes the same form on Linux and macOS) for `find -newer`.
define warn_stale
@head=$$(git rev-parse HEAD 2>/dev/null); \
for s in $(1); do \
	img=myriad/$$s:dev; \
	rev=$$($(DOCKER) image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' $$img 2>/dev/null) || continue; \
	case "$$rev" in '<no value>') rev=;; esac; \
	if [ -n "$$rev" ]; then \
		[ -z "$$head" ] || [ "$$rev" = "$$head" ] || \
			echo "WARNING: $$img was built from commit $$rev, not $$head; make build rebuilds it" >&2; \
		continue; \
	fi; \
	t=$$($(DOCKER) image inspect -f '{{.Created}}' $$img 2>/dev/null) || continue; \
	ref=$$(mktemp); \
	stamp=$$(echo "$$t" | sed -E 's/^([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{2}):([0-9]{2}):([0-9]{2}).*/\1\2\3\4\5.\6/'); \
	newer=; TZ=UTC touch -t "$$stamp" "$$ref" 2>/dev/null \
		&& newer=$$(find crates plugins Cargo.lock docker -type f -not -path '*/target/*' -newer "$$ref" 2>/dev/null | head -1); \
	rm -f "$$ref"; \
	[ -z "$$newer" ] || echo "WARNING: $$img is older than $$newer; make build rebuilds it" >&2; \
done
endef

# The same check as its own target, for recipes that must run it before `reset`.
.PHONY: check-images
check-images:
	$(call require_images,$(or $(IMAGES),index crawler engine web filters mock-sites))

# --- Settings shared by the node targets --------------------------------------------------------

# The container tests know the nodes' host ports (crates/testbed/tests/support); only the Wikipedia
# server's address is configurable.
export MYRIAD_WIKIPEDIA_URL ?= http://localhost:29901
# Query the feature tests send through the node; it must appear in no container log (D0006).
# One alphanumeric token, so the index cannot split it into common words that match real pages.
export MYRIAD_SENTINEL ?= myriadsentinel7f3ac15d2e

comma := ,
empty :=
space := $(empty) $(empty)
seeds = $(subst $(space),$(comma),$(foreach h,$(1),http://$(h):29900/))
# Same hosts as the testbed's DEFAULT_HOSTS.
TESTBED_HOSTS := blog.test news-a.test news-b.test mixed-a.test mixed-b.test slop-a.test slop-b.test

# The three compose nodes (D0011): public seed hosts and Wikipedia language of each.
NODES := 1 2 3
HOSTS_1 := blog.test news-a.test mixed-a.test
HOSTS_2 := blog.test news-b.test mixed-b.test
HOSTS_3 := blog.test slop-a.test slop-b.test
WIKI_LANG_1 := en
WIKI_LANG_2 := de
WIKI_LANG_3 := fr
# WIKIPEDIA=1 adds the wikipedia profile and each node's Wikipedia host to its seeds;
# WIKIPEDIA_SERVER=1 only the profile, which `make demo` crawls later, live (demo-crawl).
WIKIPEDIA ?=
WIKIPEDIA_SERVER ?= $(WIKIPEDIA)
node_seeds = $(call seeds,$(HOSTS_$(1)) $(if $(WIKIPEDIA),$(WIKI_LANG_$(1)).wikipedia.test))
PROFILE = $(if $(WIKIPEDIA_SERVER),--profile wikipedia)
# Seed of the generated test web; `make feature-test MYRIAD_MOCK_SEED=7` runs another web.
export MYRIAD_MOCK_SEED ?= 20261025
# MYRIAD_MAX_PAGES_PER_HOST of every crawler (D0094).
MAX_PAGES ?= 200
export MYRIAD_MAX_PAGES := $(MAX_PAGES)
# MYRIAD_RELEASE_INTERVAL_SECS of filters-1: short for the tests; `make demo` passes DEMO_RELEASE_INTERVAL_SECS.
RELEASE_INTERVAL_SECS ?= 30
export MYRIAD_RELEASE_INTERVAL_SECS := $(RELEASE_INTERVAL_SECS)

# Node keys (D0011): generated once on the host, reused, copied into each engine's volume.
# Public keys are read when a recipe runs, after `keys` has made them.
KEYS_DIR := $(CURDIR)/keys
pubkey = $(shell cat $(KEYS_DIR)/node-$(1).pub 2>/dev/null)
# Pinned peers of compose's table: 1 trusts 2 high and 3 low, 2 trusts 1 and 3 high, 3 trusts both
# low; low entries carry no key, the engine saves it on first answer.
PEERS_1 = http://engine-2:29174 high $(call pubkey,2),http://engine-3:29174 low
PEERS_2 = http://engine-1:29174 high $(call pubkey,1),http://engine-3:29174 high $(call pubkey,3)
PEERS_3 = http://engine-1:29174 low,http://engine-2:29174 low
# The peer-filters phase of feature-test only: engine-3 fetches filters for engine-2's searches.
PEERS_3_TRUSTING_2 = http://engine-1:29174 low,http://engine-2:29174 high $(call pubkey,2)
# Subscriptions of compose's table (D0013): every node blocks with `slop`; node 1 labels with
# the trans filters without a default role, node 2 disfavors and favors with them by default, so
# both defaults run.
FILTERS_URL := http://filters-1:29175/filters
subscription = $(FILTERS_URL)/$(1) $(shell cat $(KEYS_DIR)/filters.pub 2>/dev/null) $(2)
SUBSCRIPTIONS_1 = $(call subscription,slop,block),$(call subscription,useful,favor),$(call \
	subscription,transphobic,label),$(call subscription,trans-friendly,label)
SUBSCRIPTIONS_2 = $(call subscription,slop,block),$(call subscription,useful,favor),$(call \
	subscription,transphobic,disfavor),$(call subscription,trans-friendly,favor)
SUBSCRIPTIONS_3 = $(call subscription,slop,block)
# The container tests send all tagger votes from the host's one address; they
# pace themselves below this rate.
export MYRIAD_TAG_RATE_PER_IP ?= 500,500
NODES_ENV = $(foreach n,$(NODES),MYRIAD_SEEDS_$(n)="$(call node_seeds,$(n))" MYRIAD_PEERS_$(n)="$(PEERS_$(n))" \
	MYRIAD_SUBSCRIPTIONS_$(n)="$(SUBSCRIPTIONS_$(n))") MYRIAD_NODE_KEY_1="$(call pubkey,1)" \
	MYRIAD_ROOT="http://engine-1:29174 $(call pubkey,1)" MYRIAD_REVOCATIONS_URL=http://engine-1:29173/revocations
# Image for the one-off containers that write into the engine volumes; the services' base image.
HELPER_IMAGE ?= debian:bookworm-slim
# Compose project whose volumes install_file writes into; `make live-demo` sets its own.
PROJECT := myriad
# Copies key file $(2) into volume $(1) as $(3), owned by the image's service user (Dockerfile).
# The volume's first mount is this helper's, so the image's /data ownership is never copied up;
# the chown of /data lets the service write its other files (peers.json, the vote store).
define install_file
$(DOCKER) run --rm --user 0 -v $(PROJECT)_$(1):/data -v "$(KEYS_DIR)":/keys:ro $(HELPER_IMAGE) \
	sh -c 'cp /keys/$(2) /data/$(3) && chown 10001 /data /data/$(3) && chmod 600 /data/$(3)'
endef
install_key = $(call install_file,engine-data-$(1),node-$(1).key,node.key)
# The maintainer dashboard's login secret for web-1 (D0086), the same token as filters-1's.
install_dashboard_token = $(call install_file,web-data-1,maintainer.token,maintainer.token)
# Every node's dashboard (D0086): web-2 and web-3 with their own tokens.
install_dashboard_tokens = $(install_dashboard_token) $(foreach n,$(filter-out 1,$(NODES)),&& $(call \
	install_file,web-data-$(n),dashboard-$(n).token,maintainer.token))

# The crawlers crawl once, at startup, and treat an unreachable robots.txt as "disallow all", so
# they start only after these answer: Host header @ URL on the published ports. The engines are
# waited for too, since an engine that exits on bad configuration would otherwise go unnoticed.
READY_HOSTS := blog.test@http://127.0.0.1:29900/robots.txt intranet.test@http://127.0.0.1:29902/robots.txt
WIKI_READY = $(if $(WIKIPEDIA_SERVER),$(foreach l,$(1),$(l).wikipedia.test@http://127.0.0.1:29901/robots.txt))
READY = $(READY_HOSTS) $(foreach p,29171 29181 29191 29173 29183 29193 29175,localhost@http://127.0.0.1:$(p)/health) \
	$(call WIKI_READY,$(foreach n,$(NODES),$(WIKI_LANG_$(n))))

# Waits up to 60 s for each entry of $(1).
define wait_ready
for entry in $(1); do \
	host=$${entry%%@*}; url=$${entry#*@}; i=0; \
	until curl -sf -o /dev/null -H "Host: $$host" "$$url"; do \
		i=$$((i + 1)); [ $$i -lt 60 ] || { echo "$$host not ready at $$url" >&2; exit 1; }; sleep 1; \
	done; \
done
endef

# Single node with the testbed (D0094): node 1's services, seeded as node $(NODE).
NODE ?= 1
PEERS ?=
NODE_COMPOSE = $(COMPOSE) -f docker-compose.yml -f compose/node.yml $(PROFILE)
NODE_SERVICES = index-1 engine-1 web-1 mock-sites intranet $(if $(WIKIPEDIA_SERVER),wikipedia)
# WEB_ON_LAN=1 publishes the web UI on the LAN address too and lets it answer that address and
# WEB_HOSTS (further names, comma-separated) as Host, for visitors' phones (D0097).
WEB_ON_LAN ?=
WEB_HOSTS ?=
NODE_ENV = MYRIAD_SEEDS_1="$(call node_seeds,$(NODE))" MYRIAD_PEERS_1="$(PEERS)" LAN_IP="$(LAN_IP)" \
	WEB_BIND_IP="$(if $(WEB_ON_LAN),$(LAN_IP),127.0.0.1)" \
	MYRIAD_WEB_HOSTS="$(if $(WEB_ON_LAN),$(LAN_IP)$(if $(WEB_HOSTS),$(comma)$(WEB_HOSTS)))"
NODE_READY = $(READY_HOSTS) localhost@http://127.0.0.1:29171/health localhost@http://127.0.0.1:29173/health \
	$(call WIKI_READY,$(WIKI_LANG_$(NODE)))
# Address of the default route's interface, macOS first, then Linux.
ifeq ($(origin LAN_IP),undefined)
LAN_IP := $(shell ipconfig getifaddr "$$(route -n get default 2>/dev/null | awk '/interface:/ {print $$2}')" 2>/dev/null \
	|| ip route get 1.1.1.1 2>/dev/null | awk '{for (i = 1; i < NF; i++) if ($$i == "src") print $$(i + 1)}')
endif

# Every compose file of the testbed nodes, so `reset` and the sentinel check reach all their services.
ALL_COMPOSE = $(COMPOSE) -f docker-compose.yml -f compose/node.yml --profile wikipedia

# --- Help ---------------------------------------------------------------------------------------

.PHONY: help help-all

help: ## The everyday targets
	@echo "myriad: a federated search engine (README.md; newcomers start with ONBOARDING.md)"
	@echo
	@echo "  Develop   check  fmt  deny  config-check  testbed-data"
	@echo "  Run       build  pull  publish  demo  up  up-node  status  logs  down  reset  invites"
	@echo "  Tests     feature-test  wikipedia-test"
	@echo "  Real web  live-demo  congress-node  congress-preflight  soak"
	@echo "  Linux     release  release-arm64  install  uninstall  install-check"
	@echo
	@echo "  make help-all   every target and what it does"

help-all: ## Every target and what it does
	@awk '/^##@ / { printf "\n%s\n", substr($$0, 5) } \
		/^[a-z][a-z-]*:.*## / { split($$0, part, ":.*## "); printf "  %-16s %s\n", part[1], part[2] }' $(MAKEFILE_LIST)

##@ Develop

.PHONY: check fmt deny keys clean prune

check: ## Format check, clippy with warnings as errors, all unit and integration tests (no containers); CI runs it
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings
	$(CARGO) test --workspace

fmt: ## Format all crates
	$(CARGO) fmt --all

deny: ## Licences, advisories and sources of dependencies (needs cargo-deny)
	$(CARGO) deny check

# The key pairs (node-1, node-2, filters) and the maintainer token every setup needs: the testbed's
# `keys` adds the other nodes' keys and dashboard tokens; the strong congress role makes only these,
# node-2 being the Pi's node key, carried over by congress-keys-pi.
# A machine that still has keys/lists.key (and lists-pi.key) from before the rename gets them moved to
# keys/filters.key (filters-pi.key), once and only when the new name is free, so its key stays.
.PHONY: congress-base-keys
congress-base-keys:
	@mkdir -p $(KEYS_DIR)
	@for pair in lists:filters lists-pi:filters-pi; do old=$${pair%%:*}; new=$${pair#*:}; \
		[ -f $(KEYS_DIR)/$$old.key ] && [ ! -e $(KEYS_DIR)/$$new.key ] && [ ! -e $(KEYS_DIR)/$$new.pub ] || continue; \
		echo "keys/$$old.key is now keys/$$new.key (renamed once)"; \
		mv $(KEYS_DIR)/$$old.key $(KEYS_DIR)/$$new.key && { [ ! -e $(KEYS_DIR)/$$old.pub ] || mv $(KEYS_DIR)/$$old.pub $(KEYS_DIR)/$$new.pub; }; \
	done
	@for name in node-1 node-2 filters gateway-curated gateway-open $(EXTRA_KEYS); do \
		[ -f $(KEYS_DIR)/$$name.key ] || [ -s $(KEYS_DIR)/$$name.pub ] || $(CARGO) run -q -p engine -- keygen $(KEYS_DIR)/$$name.key \
			> $(KEYS_DIR)/$$name.pub || exit 1; \
		[ -f $(KEYS_DIR)/$$name.key ] || { echo "$(KEYS_DIR)/$$name.key is missing but $$name.pub exists: not making a new key" \
			"(copy the private key from the machine that made it)" >&2; exit 1; }; \
		[ -s $(KEYS_DIR)/$$name.pub ] || { echo "$(KEYS_DIR)/$$name.pub is missing or empty;" \
			"delete $$name.key to make a new key (whoever pinned the old one needs the new entry)" >&2; exit 1; }; \
	done
	@# Bearer token of filters-1's maintainer API, which peers on `federation` can reach.
	@[ -s $(KEYS_DIR)/maintainer.token ] || { umask 077; head -c 32 /dev/urandom | base64 | tr '+/' '-_' \
		| tr -d '=\n' > $(KEYS_DIR)/maintainer.token; }

keys: EXTRA_KEYS = $(foreach n,$(filter-out 1 2,$(NODES)),node-$(n))
keys: congress-base-keys ## Create the compose nodes' and the filter maintainer's keys in keys/ unless present; keys/lists.key from before the rename is moved to keys/filters.key once
	@# Dashboard logins of nodes 2 and 3; node 1's is maintainer.token.
	@for n in $(filter-out 1,$(NODES)); do [ -s $(KEYS_DIR)/dashboard-$$n.token ] || { umask 077; \
		head -c 32 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=\n' > $(KEYS_DIR)/dashboard-$$n.token; }; done

clean: ## Remove build output (target/)
	$(CARGO) clean

# Untagged images of this project's builds only (D0095): docker/Dockerfile labels both
# stages, so other projects' images in a shared podman VM never match. Images built before the
# label existed carry none and stay.
prune: ## Remove this project's dangling (untagged) images; volumes, tagged images and caches stay
	$(DOCKER) image prune -f --filter label=myriad.project=myriad

.PHONY: build publish pull

build: ## Build the service images (index crawler engine web filters, the test web mock-sites, shinigami-labels, the gateway-node example), or one with SERVICE=<name>; the only target that builds
	@[ -z "$(SERVICE)" ] || case " $(BUILD_SERVICES) " in *" $(SERVICE) "*) ;; \
		*) echo "SERVICE must be one of: $(BUILD_SERVICES)" >&2; exit 1;; esac
	$(COMPOSE) -f docker-compose.yml -f compose/live.yml --profile shinigami build \
		--build-arg REVISION=$(REVISION) $(foreach s,$(or $(SERVICE),$(BUILD_SERVICES)),$(call build_service,$(s)))

publish: ## Build and push the six test images to IMAGE_PREFIX tagged IMAGE_TAG
	@[ -n "$(IMAGE_TAG)" ] || { echo "set IMAGE_TAG to the commit to publish" >&2; exit 1; }
	@for s in $(PUBLISH_SERVICES); do \
		pkg=$$( [ "$$s" = mock-sites ] && echo testbed || echo "$$s" ); \
		echo "publishing $(IMAGE_PREFIX)/$$s:$(IMAGE_TAG)"; \
		$(DOCKER) build -f docker/Dockerfile \
			--build-arg SERVICE=$$s --build-arg PACKAGE=$$pkg --build-arg REVISION=$(REVISION) \
			-t $(IMAGE_PREFIX)/$$s:$(IMAGE_TAG) . && \
		$(DOCKER) push $(IMAGE_PREFIX)/$$s:$(IMAGE_TAG) || exit 1; \
	done

pull: ## Pull the six test images from IMAGE_PREFIX tagged IMAGE_TAG and tag them myriad/<service>:dev for compose
	@[ -n "$(IMAGE_TAG)" ] || { echo "set IMAGE_TAG to the commit to pull" >&2; exit 1; }
	@for s in $(PUBLISH_SERVICES); do \
		echo "pulling $(IMAGE_PREFIX)/$$s:$(IMAGE_TAG)"; \
		$(DOCKER) pull $(IMAGE_PREFIX)/$$s:$(IMAGE_TAG) || exit 1; \
		rev=$$($(DOCKER) image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' \
			$(IMAGE_PREFIX)/$$s:$(IMAGE_TAG) 2>/dev/null); \
		case "$$rev" in '<no value>') rev=;; esac; \
		[ "$$rev" = "$(IMAGE_TAG)" ] || { echo "$$s: image revision '$$rev' is not IMAGE_TAG ($(IMAGE_TAG))" >&2; exit 1; }; \
		$(DOCKER) tag $(IMAGE_PREFIX)/$$s:$(IMAGE_TAG) myriad/$$s:dev || exit 1; \
	done

##@ Run on the test web

.PHONY: up demo demo-crawl up-node up-hosted

up: keys ## Start the three nodes and filters-1 in the background; they crawl the testbed once the test hosts answer
	$(call require_images,index crawler engine web filters mock-sites)
	$(call warn_stale,index crawler engine web filters mock-sites)
	$(NODES_ENV) $(COMPOSE) $(PROFILE) up --no-start $(up_flag)
	$(foreach n,$(NODES),$(call install_key,$(n)) &&) true
	$(call install_file,filters-data,filters.key,filters.key)
	$(call install_file,filters-data,maintainer.token,maintainer.token)
	$(install_dashboard_tokens)
	$(NODES_ENV) $(COMPOSE) $(PROFILE) up -d $(filter-out crawler-%,$(shell $(COMPOSE) $(PROFILE) config --services))
	@$(call wait_ready,$(READY))
	$(NODES_ENV) $(COMPOSE) $(PROFILE) up -d $(foreach n,$(NODES),crawler-$(n))

# The three nodes from empty volumes, with the scripted taggers' votes released and applied
# (crates/testbed/tests/demo.rs, docs/demo.md). Unlike the test targets, the nodes and their
# volumes stay afterwards, also when a check fails, so the state can be looked at. The Wikipedia
# server runs, but no crawler has fetched from it: `make demo-crawl` starts that crawl live (D0017).
WIKI_SAMPLES = $(foreach l,$(WIKI_LANGS),$(MYRIAD_TESTBED_DATA)/wikipedia/$(l)/index.json)
# filters-1 releases every two minutes in the demo (D0079), so a vote shows in the filters at a pace a visitor can follow.
DEMO_RELEASE_INTERVAL_SECS ?= 120
demo: keys ## Three nodes from empty volumes, scripted tags applied, demo sheet; nodes keep running (make down ends it)
	@for f in $(WIKI_SAMPLES); do [ -s "$$f" ] || { echo "$$f missing: make testbed-data first" \
		"(once, about 563 MB), or set MYRIAD_TESTBED_DATA" >&2; exit 1; }; done
	$(call require_images,index crawler engine web filters mock-sites)
	$(MAKE) --no-print-directory reset
	$(MAKE) --no-print-directory up WIKIPEDIA_SERVER=1 RELEASE_INTERVAL_SECS=$(DEMO_RELEASE_INTERVAL_SECS)
	@# Not echoed, so the failure message shows only on a failure.
	@echo "$(CARGO) test -p testbed --test demo -- --ignored --nocapture"
	@$(CARGO) test -p testbed --test demo -- --ignored --nocapture || \
		{ echo "demo checks failed; the nodes still run (make logs, make down)" >&2; exit 1; }
	@echo
	@echo "Web UIs:     node 1 http://localhost:8080/  node 2 http://localhost:8081/  node 3 http://localhost:8082/"
	@echo "filters-1:   http://localhost:29175/filters/slop/manifest (public API; 29176 needs keys/maintainer.token)"
	@echo "Demo sheet:  $(CURDIR)/target/demo-sheet.md (queries checked on this crawl); script: docs/demo.md"
	@echo "Live crawl:  make demo-crawl, during the demo (docs/demo.md, step 4)"
	@echo "End:         make down (keeps the volumes) or make reset"

# The demo's live Wikipedia crawl (D0017; docs/demo.md step 4): each crawler restarts
# seeded with its node's Wikipedia host only, one request per DEMO_INTERVAL_MS, at most
# DEMO_PAGES fetches, debug lines on. 1,000 ms and 500 pages keep it running for about 8 minutes.
DEMO_INTERVAL_MS ?= 1000
DEMO_PAGES ?= 500
DEMO_COMPOSE = $(COMPOSE) -f docker-compose.yml -f compose/demo.yml --profile wikipedia
DEMO_ENV = MYRIAD_DEMO_INTERVAL_MS="$(DEMO_INTERVAL_MS)" MYRIAD_DEMO_PAGES="$(DEMO_PAGES)" RUST_LOG="$(RUST_LOG)"
demo-crawl: ## Start the demo's live Wikipedia crawl on the running demo nodes (DEMO_INTERVAL_MS, DEMO_PAGES)
	@for url in http://127.0.0.1:29171/health http://127.0.0.1:29181/health http://127.0.0.1:29191/health; do \
		curl -sf -o /dev/null "$$url" || { echo "$$url does not answer: make demo first" >&2; exit 1; }; done
	@( $(call wait_ready,$(foreach l,$(WIKI_LANGS),$(l).wikipedia.test@http://127.0.0.1:29901/robots.txt)) )
	$(DEMO_ENV) $(DEMO_COMPOSE) up -d --no-deps --force-recreate $(foreach n,$(NODES),crawler-$(n))
	@echo "Status:  curl -s localhost:29172/status | jq -c .public.hosts   (node 2: 29182, node 3: 29192)"
	@echo "Log:     $(DEMO_COMPOSE) logs -f crawler-1"

up-node: keys ## One node with the testbed (NODE, WIKIPEDIA, MAX_PAGES, PEERS, LAN_IP, WEB_ON_LAN); federation port on the LAN address
	@case "$(NODE)" in 1|2|3) ;; *) echo "NODE must be 1, 2 or 3" >&2; exit 1;; esac
	@[ -n "$(LAN_IP)" ] || { echo "no LAN address detected; set LAN_IP" >&2; exit 1; }
	$(call require_images,index crawler engine web mock-sites)
	$(call warn_stale,index crawler engine web mock-sites)
	$(NODE_ENV) $(NODE_COMPOSE) up --no-start $(up_flag) $(NODE_SERVICES) crawler-1
	$(call install_key,1)
	$(install_dashboard_token)
	$(NODE_ENV) $(NODE_COMPOSE) up -d $(NODE_SERVICES)
	@( $(call wait_ready,$(NODE_READY)) ) || \
		{ $(NODE_COMPOSE) ps -a; $(NODE_COMPOSE) logs --no-color --tail 20 $(NODE_SERVICES); exit 1; }
	$(NODE_ENV) $(NODE_COMPOSE) up -d crawler-1
	@$(MAKE) --no-print-directory status

# Hosting for friends (docs/hosting.md): the single node plus filters-1 behind Caddy, which terminates
# TLS for PUBLIC_NAME and asks for a login on the web UI. Used instead of compose/node.yml, so 29174
# is reached through Caddy only.
PUBLIC_NAME ?=
WEB_USERS := $(KEYS_DIR)/web/users
CADDY_IMAGE ?= docker.io/library/caddy:2.10-alpine
HOSTED_COMPOSE = MYRIAD_PUBLIC_NAME="$(PUBLIC_NAME)" $(COMPOSE) -f docker-compose.yml -f compose/hosting.yml $(PROFILE)
HOSTED_SERVICES = $(NODE_SERVICES) filters-1 caddy
# The hosted node subscribes to its own filters as node 1 does under `make up`.
SUBSCRIPTIONS ?= $(SUBSCRIPTIONS_1)
HOSTED_ENV = $(NODE_ENV) MYRIAD_SUBSCRIPTIONS_1="$(SUBSCRIPTIONS)" MYRIAD_NODE_KEY_1="$(call pubkey,1)"
# The host ports compose/hosting.yml publishes Caddy on; `make status` prints what the operator set.
HOSTING_HTTPS_PORT ?= 443
HOSTING_FEDERATION_PORT ?= 29174
HOSTING_FILTERS_PORT ?= 29175
hosted_subscription = https://$(PUBLIC_NAME):$(HOSTING_FILTERS_PORT)/filters/$(1) $(shell cat $(KEYS_DIR)/filters.pub 2>/dev/null) $(2)
up-hosted: keys ## One node and filters-1 behind Caddy: TLS for PUBLIC_NAME, web UI logins (docs/hosting.md)
	@[ -n "$(PUBLIC_NAME)" ] || { echo "set PUBLIC_NAME to the node's DNS name (docs/hosting.md)" >&2; exit 1; }
	@[ -s "$(WEB_USERS)" ] || { echo "no web UI login yet: make web-user LOGIN=<name>" >&2; exit 1; }
	@case "$(NODE)" in 1|2|3) ;; *) echo "NODE must be 1, 2 or 3" >&2; exit 1;; esac
	$(call require_images,index crawler engine web filters mock-sites)
	$(call warn_stale,index crawler engine web filters mock-sites)
	$(HOSTED_ENV) $(HOSTED_COMPOSE) up --no-start $(up_flag) $(HOSTED_SERVICES) crawler-1
	$(call install_key,1)
	$(call install_file,filters-data,filters.key,filters.key)
	$(call install_file,filters-data,maintainer.token,maintainer.token)
	$(install_dashboard_token)
	$(HOSTED_ENV) $(HOSTED_COMPOSE) up -d $(HOSTED_SERVICES)
	@( $(call wait_ready,$(NODE_READY) localhost@http://127.0.0.1:29176/health) ) || \
		{ $(HOSTED_COMPOSE) ps -a; $(HOSTED_COMPOSE) logs --no-color --tail 20 $(HOSTED_SERVICES); exit 1; }
	$(HOSTED_ENV) $(HOSTED_COMPOSE) up -d crawler-1
	@$(MAKE) --no-print-directory status

##@ Run on the real web

.PHONY: live-demo congress-node

# Node 1 on the real web (D0020, docs/operator.md "First real-web crawl"). compose/live.yml takes out
# the testbed, peers and subscriptions and names its own project, so no testbed target touches its
# volumes. Not in CI and run by no test target: no test reaches the real web.
LIVE_PROJECT := myriad-live
SEEDS ?=
CONTACT ?=
# A real crawl digs into a site at any depth: no depth limit and no page limit per
# host or domain. The frontier's limits (100,000 queued, 1,000,000 seen), MYRIAD_MAX_HOSTS, the
# per-host wait, robots.txt and Crawl-delay still apply.
# MAX_DEPTH is the short form of MYRIAD_MAX_DEPTH, which wins when both are given.
MYRIAD_MAX_DEPTH ?= $(or $(MAX_DEPTH),unlimited)
# Domain hops from the seeds' domains (a link to another registrable domain is one hop, links within
# a domain are none): 0 stays on the seeds' domains, 1 also crawls the domains their pages link to.
# SITE_HOPS= (empty) or unlimited follows links into every domain.
SITE_HOPS ?= 1
MYRIAD_MAX_SITE_HOPS ?= $(SITE_HOPS)
MYRIAD_MAX_HOSTS ?= 200
MYRIAD_MAX_PAGES_PER_HOST ?= unlimited
MYRIAD_MAX_PAGES_PER_DOMAIN ?= unlimited
# Domain ids the crawl stays in, comma-separated (DOMAINS=wikipedia.org); empty follows links into
# every domain.
DOMAINS ?=
# The web footer's links (docs/operator.md "The footer and Index your webpage"); empty hides them.
PROJECT_URL ?=
OPERATOR_CONTACT ?=
# Each page again once its last fetch is a day old (continuous crawl, docs/operator.md); 0 lets the
# crawl finish.
LIVE_REVISIT_S ?= 86400
# Shinigami Eyes labels for the node's Wikipedia articles when `make testbed-data` fetched the
# filters; SHINIGAMI= turns them off.
SHINIGAMI_DIR = $(MYRIAD_TESTBED_DATA)/shinigami
SHINIGAMI ?= $(and $(wildcard $(SHINIGAMI_DIR)/bloomfilter_*_transphobic.dat),$(wildcard \
	$(SHINIGAMI_DIR)/bloomfilter_*_tfriendly.dat),1)
# The other crates at info, so startup lines and panic locations still reach the log.
RUST_LOG ?= info,crawler=debug
LIVE_COMPOSE = $(COMPOSE) -f docker-compose.yml -f compose/live.yml
LIVE_SERVICES = index-1 engine-1 web-1 filters-1 gateway-curated-1 gateway-open-1
# The gateways' public keys (pubkey above reads keys/node-$(n).pub, which does not fit them).
gateway_curated_pubkey = $(shell cat $(KEYS_DIR)/gateway-curated.pub 2>/dev/null)
gateway_open_pubkey = $(shell cat $(KEYS_DIR)/gateway-open.pub 2>/dev/null)
# Node 1's subscriptions of `make up`, to the live project's own filters-1.
LIVE_ENV = MYRIAD_LIVE_SEEDS="$(SEEDS)" MYRIAD_CRAWLER_CONTACT="$(CONTACT)" MYRIAD_MAX_DEPTH="$(MYRIAD_MAX_DEPTH)" \
	MYRIAD_MAX_SITE_HOPS="$(MYRIAD_MAX_SITE_HOPS)" MYRIAD_MAX_HOSTS="$(MYRIAD_MAX_HOSTS)" MYRIAD_MAX_PAGES_PER_HOST="$(MYRIAD_MAX_PAGES_PER_HOST)" \
	MYRIAD_MAX_PAGES_PER_DOMAIN="$(MYRIAD_MAX_PAGES_PER_DOMAIN)" MYRIAD_ALLOW_DOMAINS="$(DOMAINS)" \
	MYRIAD_REVISIT_INTERVAL_S="$(LIVE_REVISIT_S)" MYRIAD_LIVE_SUBSCRIPTIONS="$(SUBSCRIPTIONS_1)" \
	MYRIAD_LIVE_PEERS="http://gateway-curated-1:29180 high $(call gateway_curated_pubkey),http://gateway-open-1:29181 low $(call gateway_open_pubkey)" \
	MYRIAD_LIVE_HOSTED_FILTERS_URL=http://filters-1:29175 MYRIAD_NODE_KEY_1="$(call pubkey,1)" RUST_LOG="$(RUST_LOG)" \
	MYRIAD_PROJECT_URL="$(PROJECT_URL)" MYRIAD_OPERATOR_CONTACT="$(OPERATOR_CONTACT)"
LIVE_READY = localhost@http://127.0.0.1:29171/health localhost@http://127.0.0.1:29173/health \
	localhost@http://127.0.0.1:29176/health localhost@http://127.0.0.1:29180/health \
	localhost@http://127.0.0.1:29181/health

live-demo: PROJECT := $(LIVE_PROJECT)
live-demo: keys ## Node 1 and filters-1 on the real web: SEEDS, CONTACT required; SITE_HOPS (domain hops, default 1), MAX_DEPTH, DOMAINS, SHINIGAMI, PROJECT_URL, OPERATOR_CONTACT (a person's, never a company's; footer links, empty hides them) (docs/operator.md); own project
	@[ -n "$(SEEDS)" ] || { echo "set SEEDS to comma-separated start URLs or host names, e.g. SEEDS=https://example.org/,spiegel.de" >&2; exit 1; }
	@[ -n "$(CONTACT)" ] || { echo "set CONTACT to a personal URL or address for the user agent," \
		"e.g. CONTACT=https://example.org/crawler" >&2; exit 1; }
	$(call require_images,index crawler engine web filters$(if $(SHINIGAMI), shinigami-labels) gateway-node)
	$(call warn_stale,index crawler engine web filters$(if $(SHINIGAMI), shinigami-labels) gateway-node)
	$(LIVE_ENV) $(LIVE_COMPOSE) up --no-start $(up_flag) $(LIVE_SERVICES) crawler-1
	$(call install_key,1)
	$(call install_file,filters-data,filters.key,filters.key)
	$(call install_file,filters-data,maintainer.token,maintainer.token)
	$(call install_file,gateway-curated-data-1,gateway-curated.key,node.key)
	$(call install_file,gateway-open-data-1,gateway-open.key,node.key)
	$(install_dashboard_token)
	$(LIVE_ENV) $(LIVE_COMPOSE) up -d $(LIVE_SERVICES)
	@( $(call wait_ready,$(LIVE_READY)) ) || \
		{ $(LIVE_COMPOSE) ps -a; $(LIVE_COMPOSE) logs --no-color --tail 20 $(LIVE_SERVICES); exit 1; }
	$(LIVE_ENV) $(LIVE_COMPOSE) up -d crawler-1
	@# The crawler exits on an invalid setting such as a bad CONTACT.
	@( $(call wait_ready,localhost@http://127.0.0.1:29172/health) ) || \
		{ $(LIVE_COMPOSE) ps -a; $(LIVE_COMPOSE) logs --no-color --tail 20 crawler-1; exit 1; }
	$(if $(SHINIGAMI),$(call warn_stale,shinigami-labels))
	$(if $(SHINIGAMI),$(LIVE_ENV) $(LIVE_COMPOSE) --profile shinigami up -d $(up_flag) shinigami-1)
	@echo "Web UI:  http://127.0.0.1:8080/ (dashboard login: keys/maintainer.token)   crawl status: http://127.0.0.1:29172/status"
	@echo "Labels:  $(if $(SHINIGAMI),Shinigami Eyes filters from $(SHINIGAMI_DIR) (log: $(LIVE_COMPOSE) logs -f shinigami-1),off (no filters; make testbed-data fetches them))"
	@echo "Gateway nodes: signed federation queries at 127.0.0.1:29180 (curated, key $(KEYS_DIR)/gateway-curated.pub)" \
		"and 127.0.0.1:29181 (open, key $(KEYS_DIR)/gateway-open.pub) (log: $(LIVE_COMPOSE) logs -f gateway-curated-1 gateway-open-1)"
	@echo "Watch:   docker stats --no-stream; $(LIVE_COMPOSE) logs -f crawler-1"
	@echo "End:     make down (keeps the index) or make reset WHAT=live (deletes it)"

# The two congress nodes on two machines (D0097, docs/operator.md "Congress nodes"): node 1 on the
# real web as live-demo runs it, plus compose/congress.yml with the role's settings from
# config/congress/$(ROLE), the web and the federation port on the LAN address, and the site's values
# below. Own project and volumes. Not in CI and run by no test target.
ROLE ?=
ALLOW_CIDRS ?=
ALLOW_HOSTS ?=
PEER ?=
ROOT ?=
# The node's public DNS name: Caddy gets a Let's Encrypt certificate for it, serves ports 80 and 443
# and is the only public way to the web (compose/congress-tls.yml, docker/Caddyfile.congress); the web
# is then published on 127.0.0.1 only. Empty: PLAIN_LAN=1 is required (a rehearsal needs neither) and
# the web is published on every address, plain HTTP; only for a private network.
TLS_NAME ?=
PLAIN_LAN ?=
# HOSTNET=1 runs all five services on the host's network (compose/congress-hostnet.yml), so each sees
# a visitor's or peer's real address instead of the port forwarder's; bridge mode stays the default.
# The services then reach each other on 127.0.0.1, with listeners bound as that file says.
HOSTNET ?=
# Both roles on one machine: each role is a project of its own with host ports 8080+PORT_OFFSET (web)
# and 29171+PORT_OFFSET to 29176+PORT_OFFSET, and the node network 10.99.(31+PORT_OFFSET/100).0/24.
# PORT_OFFSET is 0 or 200 to 900 in steps of 100. Every choice misses the compose nodes' 8080 to 8082
# and 29171 to 29196 and the mock hosts' 29900 to 29902 except 0, which only the compose nodes and
# live-demo also use. 800 puts the web on 8880, where the TLS rehearsal's Caddy falls back
# (CADDY_HTTP_PORT) under rootless podman.
# REHEARSAL=1 runs the rehearsal without the congress network: the crawler crawls the testbed
# (project myriad-rehearsal, started once for both roles), the Pi takes PORT_OFFSET 200 and
# node key 2, and each role peers with the other unless PEER is given. The testbed keeps the
# compose nodes' 10.99.0.0/24: stop `make up` and its relatives before a rehearsal, and the reverse.
REHEARSAL ?=
other_role = $(if $(filter pi,$(1)),strong,pi)
role_offset = $(if $(REHEARSAL),$(if $(filter pi,$(1)),200,0),0)
# The Pi's node key is node-2 on two machines too: with `keys/` copied between them, key 1 on both
# would give both the same node key, and the root's key is the strong node's.
role_key = $(if $(filter pi,$(1)),2,1)
PORT_OFFSET ?= $(call role_offset,$(ROLE))
CONGRESS_KEY ?= $(call role_key,$(ROLE))
CONGRESS_PROJECT ?= myriad-congress$(if $(REHEARSAL),-$(ROLE))
congress_port = $(shell echo $$(($(1) + $(PORT_OFFSET))))
CONGRESS_NET = $(shell echo $$((31 + $(PORT_OFFSET) / 100)))
# Info only: a crawl of days at debug would log every URL.
CONGRESS_LOG ?= info
# A rehearsal fills in the site's values for the testbed.
CONGRESS_SEEDS = $(or $(SEEDS),$(if $(REHEARSAL),$(call node_seeds,1)))
CONGRESS_CONTACT = $(or $(CONTACT),$(if $(REHEARSAL),https://example.org/rehearsal))
CONGRESS_ALLOW = $(or $(ALLOW_CIDRS),$(if $(REHEARSAL),$(if $(HOSTNET),$(LAN_IP)/32,10.99.0.0/24)))
CONGRESS_PEER = $(or $(PEER),$(if $(REHEARSAL),http://$(LAN_IP):$(shell echo $$((29174 + $(call \
	role_offset,$(call other_role,$(ROLE)))))) high $(call pubkey,$(call role_key,$(call other_role,$(ROLE))))))
CONGRESS_COMPOSE = $(COMPOSE) -p $(CONGRESS_PROJECT) -f docker-compose.yml -f compose/live.yml \
	-f compose/congress.yml $(if $(TLS_NAME),-f compose/congress-tls.yml) \
	$(if $(REHEARSAL),-f compose/congress-rehearsal.yml $(if $(and $(TLS_NAME),$(TLS_INTERNAL)),-f compose/congress-tls-internal.yml)) \
	$(if $(HOSTNET),-f compose/congress-hostnet.yml $(if $(REHEARSAL),-f compose/congress-hostnet-rehearsal.yml))
# Where the services of this node reach each other: compose names on the node network, or 127.0.0.1 on
# the host network. The filters public API is on the LAN address there, its maintainer API on 127.0.0.1.
congress_engine_url = $(if $(HOSTNET),http://127.0.0.1:$(call congress_port,29173),http://engine-1:29173)
congress_filters_url = $(if $(FRONTED),$(congress_site):29175,$(if $(HOSTNET),http://$(LAN_IP):$(call congress_port,29175),http://filters-1:29175))
congress_maintainer_url = $(if $(HOSTNET),http://127.0.0.1:$(call congress_port,29176),http://filters-1:29176)
# FRONTED=1 (the systemd install; every exposed port behind Caddy): every service listens on 127.0.0.1,
# and Caddy, the only listener on the network, is the one address they trust for X-Forwarded-For.
# Caddy answers on the public name (TLS_NAME, https) or on the LAN address (PLAIN_LAN=1, plain http); the
# federation port and the filters public port are the same numbers there, as a peer's URL names them.
congress_site = $(if $(TLS_NAME),https://$(TLS_NAME),http://$(LAN_IP))
congress_web_bind = $(if $(or $(FRONTED),$(TLS_NAME)),127.0.0.1,0.0.0.0)
congress_web_trusted = $(if $(or $(FRONTED),$(TLS_NAME)),127.0.0.1)
# Both roles run a filters service: the strong node's is holder 1 of the block filter (D0100), the Pi's
# holder 2 (D0061) with a filters key and maintainer token of its own.
CONGRESS_SERVICES = index-1 engine-1 web-1 filters-1 $(if $(TLS_NAME),caddy)
# The community root is the strong node: its engine signs the holder order (`make congress-order`)
# and its filters service reads the root's revocation list from its own engine. The Pi's engine and filters service
# take the root from the PEER line (the strong node). ROOT overrides it; empty without a key or PEER.
CONGRESS_ROOT = $(or $(ROOT),$(if $(filter strong,$(ROLE)),$(if $(call pubkey,$(CONGRESS_KEY)),$(if $(FRONTED),$(congress_site):29174,http://$(LAN_IP):$(call \
	congress_port,29174)) $(call pubkey,$(CONGRESS_KEY))),$(if $(word 3,$(CONGRESS_PEER)),$(firstword \
	$(CONGRESS_PEER)) $(word 3,$(CONGRESS_PEER)))))
# Seconds a block filter's earlier holder may be silent before the next one acts (engines and both filters
# services). 2 hours: a reboot or an hour's outage of the strong node causes no move and no split
# (votes taken by the Pi stay there), the 7-day release lifetime outlasts the stand, and a longer loss
# is the Pi's to cover. A rehearsal passes a short value; empty keeps compose/congress.yml's.
HOLDER_SILENCE_SECS ?=
CONGRESS_HOLDER_SILENCE = $(or $(HOLDER_SILENCE_SECS),7200)
# The Pi's own filters key and maintainer token (never the strong node's), made by `congress-keys`;
# both roles' files sit in keys/ so one copy of it serves both machines.
filters_key = $(if $(filter pi,$(1)),filters-pi,filters)
filters_token = $(if $(filter pi,$(1)),maintainer-pi.token,maintainer.token)
# Filter subscriptions of both roles: the four filters of the live demo, from the strong node's filters
# service. The Pi reaches it at the PEER's address with the port one above the federation port.
# STRONG_FILTERS_URL overrides that (a name, another port).
PROBATION_DAYS ?=
STRONG_FILTERS_URL ?= $(patsubst %4,%5,$(firstword $(CONGRESS_PEER)))
congress_subscriptions = $(call subscription_to,$(1),slop,block),$(call subscription_to,$(1),useful,favor),$(call \
	subscription_to,$(1),transphobic,label),$(call subscription_to,$(1),trans-friendly,label)
subscription_to = $(1)/filters/$(2) $(shell cat $(KEYS_DIR)/filters.pub 2>/dev/null) $(3)
CONGRESS_SUBSCRIPTIONS = $(if $(filter strong,$(ROLE)),$(call congress_subscriptions,$(congress_filters_url)),$(if \
	$(STRONG_FILTERS_URL),$(call congress_subscriptions,$(STRONG_FILTERS_URL))))
# Under TLS the web answers the public name, not the LAN address.
CONGRESS_WEB_HOSTS = $(if $(TLS_NAME),$(TLS_NAME),$(LAN_IP))$(if $(WEB_HOSTS),$(comma)$(WEB_HOSTS))
# The address the display's QR code points to: the name under TLS, else the LAN address with the
# published web port (the web's own fallback assumes 8080, wrong under a PORT_OFFSET).
CONGRESS_PUBLIC_URL = $(if $(TLS_NAME),https://$(TLS_NAME)/,http://$(LAN_IP)$(if $(FRONTED),,:$(call congress_port,8080))/)
# Settings a setup may change over the role's files; empty keeps the role's file, else
# the crawler's default. The live overlay's live-only values are passed empty too.
BANDWIDTH ?=
REVISIT_S ?=
MAX_DEPTH ?=
MAX_PAGES_PER_HOST ?=
MAX_PAGES_PER_DOMAIN ?=
DENY_CIDRS ?=
CONGRESS_ENV = CONGRESS_ROLE="$(ROLE)" LAN_IP="$(LAN_IP)" MYRIAD_LIVE_SEEDS="$(CONGRESS_SEEDS)" \
	MYRIAD_CRAWLER_CONTACT="$(CONGRESS_CONTACT)" MYRIAD_ALLOW_CIDRS="$(CONGRESS_ALLOW)" \
	MYRIAD_ALLOW_HOSTS="$(ALLOW_HOSTS)" MYRIAD_PEERS="$(CONGRESS_PEER)" TLS_NAME="$(TLS_NAME)" \
	MYRIAD_ROOT="$(CONGRESS_ROOT)" MYRIAD_WEB_HOSTS="$(CONGRESS_WEB_HOSTS)" \
	MYRIAD_PUBLIC_URL="$(CONGRESS_PUBLIC_URL)" HOLDER_SILENCE_SECS="$(CONGRESS_HOLDER_SILENCE)" \
	MYRIAD_MAX_DEPTH="$(MAX_DEPTH)" MYRIAD_MAX_HOSTS= MYRIAD_MAX_PAGES_PER_HOST="$(MAX_PAGES_PER_HOST)" \
	MYRIAD_MAX_PAGES_PER_DOMAIN="$(MAX_PAGES_PER_DOMAIN)" MYRIAD_REVISIT_INTERVAL_S="$(REVISIT_S)" \
	MYRIAD_BANDWIDTH_KBPS="$(BANDWIDTH)" MYRIAD_DENY_CIDRS="$(DENY_CIDRS)" \
	MYRIAD_ALLOW_DOMAINS= MYRIAD_LIVE_SUBSCRIPTIONS="$(CONGRESS_SUBSCRIPTIONS)" \
	MYRIAD_LIVE_HOSTED_FILTERS_URL="$(if $(filter strong,$(ROLE)),$(congress_filters_url))" \
	MYRIAD_NODE_KEY_1="$(call pubkey,$(CONGRESS_KEY))" MYRIAD_TAG_PROBATION_DAYS="$(PROBATION_DAYS)" \
	CONGRESS_PUBLIC_FILTERS_URL="$(if $(filter strong,$(ROLE)),$(if $(FRONTED),$(congress_filters_url),http://$(LAN_IP):$(call congress_port,29175)))" \
	CONGRESS_FILTERS_MAINTAINER_URL="$(if $(filter strong,$(ROLE)),$(congress_maintainer_url))" \
	CONGRESS_REVOCATIONS_URL="$(if $(CONGRESS_ROOT),$(congress_engine_url)/revocations)" \
	CONGRESS_WEB_BIND="$(congress_web_bind)" CONGRESS_WEB_TRUSTED="$(congress_web_trusted)" \
	CONGRESS_FILTERS_PORT="$(call congress_port,29175)" CONGRESS_FILTERS_MAINTAINER_PORT="$(call congress_port,29176)" \
	RUST_LOG="$(CONGRESS_LOG)" MYRIAD_PROJECT_URL="$(PROJECT_URL)" MYRIAD_OPERATOR_CONTACT="$(OPERATOR_CONTACT)" \
	CONGRESS_NET="$(CONGRESS_NET)" CONGRESS_WEB_PORT="$(call congress_port,8080)" \
	CONGRESS_INDEX_PORT="$(call congress_port,29171)" CONGRESS_CRAWLER_PORT="$(call congress_port,29172)" \
	CONGRESS_ENGINE_PORT="$(call congress_port,29173)" CONGRESS_FEDERATION_PORT="$(call congress_port,29174)"
CONGRESS_READY = localhost@http://127.0.0.1:$(call congress_port,29171)/health \
	localhost@http://127.0.0.1:$(call congress_port,29173)/health \
	localhost@http://127.0.0.1:$(call congress_port,29176)/health
# The rehearsal's crawl target, shared by both roles; WIKIPEDIA=1 adds the English Wikipedia host.
REHEARSAL_COMPOSE = $(COMPOSE) -p myriad-rehearsal -f docker-compose.yml $(if $(HOSTNET),-f compose/rehearsal-lan.yml) $(PROFILE)
REHEARSAL_READY = blog.test@http://127.0.0.1:29900/robots.txt $(call WIKI_READY,$(WIKI_LANG_1))
define congress_role
case "$(ROLE)" in strong|pi) ;; *) echo "set ROLE to strong or pi" >&2; exit 1;; esac
endef
define congress_required
$(congress_role); \
case "$(PORT_OFFSET)" in 0|[2-9]00) ;; *) echo "PORT_OFFSET must be 0 or 200 to 900 in steps of 100" >&2; exit 1;; esac; \
[ -n "$(CONGRESS_SEEDS)" ] || { echo "set SEEDS to comma-separated start URLs or host names (the congress wiki, the Fahrplan, ...)" >&2; exit 1; }; \
[ -n "$(CONGRESS_CONTACT)" ] || { echo "set CONTACT to a personal URL or address for the user agent" >&2; exit 1; }; \
[ -n "$(CONGRESS_ALLOW)" ] || { echo "set ALLOW_CIDRS to the year's congress ranges (the NOC's network page)" >&2; exit 1; }; \
[ -n "$(LAN_IP)" ] || { echo "no LAN address detected; set LAN_IP" >&2; exit 1; }; \
[ -z "$(and $(HOSTNET),$(WIKIPEDIA_SERVER))" ] || { echo "HOSTNET=1 does not rehearse the Wikipedia server (its names need port 29901); drop WIKIPEDIA" >&2; exit 1; }; \
[ -n "$(TLS_NAME)$(PLAIN_LAN)$(REHEARSAL)" ] || { echo "set TLS_NAME (HTTPS by Caddy, the web on 127.0.0.1) or PLAIN_LAN=1 (plain HTTP on every address, a private network only)" >&2; exit 1; }; \
for service in crawler engine index web; do [ -f config/congress/$(ROLE)/$$service.toml ] \
	|| { echo "config/congress/$(ROLE)/$$service.toml is missing" >&2; exit 1; }; done
endef

# The Pi's filters key and maintainer token beside the others in keys/ (git-ignored), made once on the
# machine that makes the keys (the strong node's). The exposed Pi gets only its own secrets and the
# others' public keys: `make congress-keys-pi DEST=dir` copies that set. A missing private key whose
# .pub exists is an error, never a new key; to make a new one, delete the key and its .pub (the root's
# order must then name it, `make congress-order`).
CONGRESS_PI_SECRETS = node-2.key filters-pi.key maintainer-pi.token
CONGRESS_PI_PUBLIC = node-1.pub node-2.pub filters.pub filters-pi.pub
.PHONY: congress-keys congress-keys-pi congress-keys-check-pi congress-order
congress-keys: congress-base-keys ## Create the Pi's filters key and maintainer token (keys/filters-pi.key, keys/maintainer-pi.token) unless present; keys/lists-pi.key from before the rename is moved once
	@[ -f $(KEYS_DIR)/filters-pi.key ] || [ -s $(KEYS_DIR)/filters-pi.pub ] || $(CARGO) run -q -p engine -- keygen $(KEYS_DIR)/filters-pi.key \
		> $(KEYS_DIR)/filters-pi.pub || exit 1
	@[ -f $(KEYS_DIR)/filters-pi.key ] || { echo "$(KEYS_DIR)/filters-pi.key is missing but filters-pi.pub exists: not making a new key" \
		"(copy the private key from the machine that made it)" >&2; exit 1; }
	@[ -s $(KEYS_DIR)/filters-pi.pub ] || { echo "$(KEYS_DIR)/filters-pi.pub is missing or empty;" \
		"delete filters-pi.key to make a new key" >&2; exit 1; }
	@[ -s $(KEYS_DIR)/maintainer-pi.token ] || { umask 077; head -c 32 /dev/urandom | base64 | tr '+/' '-_' \
		| tr -d '=\n' > $(KEYS_DIR)/maintainer-pi.token; }

# On the machine that made the keys: the Pi's secrets and the public keys it pins, nothing of the
# strong node's (node-1.key, filters.key, maintainer.token), into DEST to carry to the Pi's keys/.
congress-keys-pi: congress-keys ## Copy exactly the Pi's key files (own secrets, others' public keys) into DEST to carry to the Pi's keys/
	@[ -n "$(DEST)" ] || { echo "set DEST to a folder for the Pi's key files, e.g. make congress-keys-pi DEST=/Volumes/stick/keys" >&2; exit 1; }
	@case "$(abspath $(DEST))" in "$(KEYS_DIR)"|"$(KEYS_DIR)"/*) echo "DEST must not be keys/ itself" >&2; exit 1;; esac
	@umask 077; mkdir -p "$(DEST)" && for f in $(CONGRESS_PI_SECRETS) $(CONGRESS_PI_PUBLIC); do \
		[ -s "$(KEYS_DIR)/$$f" ] || { echo "$(KEYS_DIR)/$$f is missing or empty" >&2; exit 1; }; \
		cp "$(KEYS_DIR)/$$f" "$(DEST)/$$f" || exit 1; done
	@echo "Copied to $(DEST): $(CONGRESS_PI_SECRETS) (secret) and $(CONGRESS_PI_PUBLIC)."
	@echo "On the Pi: put these files into its keys/; never copy the whole keys/."

# What ROLE=pi needs in keys/ on its own machine, and nothing is made: a missing private key is
# reported, never replaced (a new key would not match the public one the others pin).
congress-keys-check-pi:
	@for f in $(CONGRESS_PI_SECRETS) node-2.pub filters-pi.pub filters.pub; do [ -s "$(KEYS_DIR)/$$f" ] || { \
		echo "$(KEYS_DIR)/$$f is missing: the Pi needs $(CONGRESS_PI_SECRETS) and the public keys $(CONGRESS_PI_PUBLIC)." >&2; \
		echo "On the machine that made the keys run make congress-keys-pi DEST=<folder> and copy its files here." >&2; exit 1; }; done
	@for f in node-1.key filters.key maintainer.token; do [ ! -e "$(KEYS_DIR)/$$f" ] || \
		echo "WARNING: $(KEYS_DIR)/$$f is the strong node's secret and is not used here; remove it from this machine." >&2; done

congress-node: PROJECT := $(CONGRESS_PROJECT)
congress-node: $(if $(REHEARSAL),keys congress-keys,$(if $(filter pi,$(ROLE)),congress-keys-check-pi,congress-keys)) ## A congress node (D0097): ROLE=strong|pi, SEEDS, CONTACT, ALLOW_CIDRS required; TLS_NAME (HTTPS by Caddy) or PLAIN_LAN=1 (plain HTTP, private network), ALLOW_HOSTS, PEER, ROOT, PROBATION_DAYS, STRONG_FILTERS_URL (Pi), DENY_CIDRS, BANDWIDTH, REVISIT_S, MAX_*, PROJECT_URL, OPERATOR_CONTACT (a person's, never a company's; footer links), LAN_IP, PORT_OFFSET, REHEARSAL=1, HOSTNET=1 (host network: services see real client addresses)
	@$(congress_required)
	$(call require_images,index crawler engine web filters$(if $(REHEARSAL), mock-sites))
	$(if $(REHEARSAL),$(REHEARSAL_COMPOSE) up -d $(up_flag) mock-sites $(if $(WIKIPEDIA_SERVER),wikipedia))
	@$(if $(REHEARSAL),( $(call wait_ready,$(REHEARSAL_READY)) ))
	$(call warn_stale,index crawler engine web filters$(if $(REHEARSAL), mock-sites))
	$(CONGRESS_ENV) $(CONGRESS_COMPOSE) up --no-start $(up_flag) $(CONGRESS_SERVICES) crawler-1
	$(call install_file,engine-data-1,node-$(CONGRESS_KEY).key,node.key)
	$(call install_file,filters-data,$(call filters_key,$(ROLE)).key,filters.key) && $(call \
		install_file,filters-data,$(call filters_token,$(ROLE)),maintainer.token)
	$(call install_file,web-data-1,$(call filters_token,$(ROLE)),maintainer.token)
	$(CONGRESS_ENV) $(CONGRESS_COMPOSE) up -d $(CONGRESS_SERVICES)
	@( $(call wait_ready,$(CONGRESS_READY)) ) || { $(CONGRESS_ENV) $(CONGRESS_COMPOSE) ps -a; \
		$(CONGRESS_ENV) $(CONGRESS_COMPOSE) logs --no-color --tail 20 $(CONGRESS_SERVICES); exit 1; }
	$(CONGRESS_ENV) $(CONGRESS_COMPOSE) up -d crawler-1
	@# The crawler exits on an invalid setting, such as a deny range that is not a CIDR.
	@( $(call wait_ready,localhost@http://127.0.0.1:$(call congress_port,29172)/health) ) || { \
		$(CONGRESS_ENV) $(CONGRESS_COMPOSE) ps -a; \
		$(CONGRESS_ENV) $(CONGRESS_COMPOSE) logs --no-color --tail 20 crawler-1; exit 1; }
	@echo "Role:       $(ROLE) (config/congress/$(ROLE)), project $(CONGRESS_PROJECT)$(if $(REHEARSAL), (rehearsal on the testbed))"
	@$(if $(HOSTNET),echo "Network:    host (compose/congress-hostnet.yml): visitors' and peers' real addresses; internal ports on 127.0.0.1 only; re-run congress-preflight")
	@echo "Web UI:     $(if $(TLS_NAME),https://$(TLS_NAME)/   display: https://$(TLS_NAME)/display,http://$(LAN_IP):$(call \
		congress_port,8080)/   display: http://$(LAN_IP):$(call congress_port,8080)/display)"
	@$(if $(TLS_NAME),echo "TLS:        Caddy on ports 80 and 443 for $(TLS_NAME); its DNS record must point at this machine and the ports be open")
	@echo "Dashboard:  http://127.0.0.1:$(call congress_port,8080)/maintainer (login: keys/$(call filters_token,$(ROLE)))"
	@echo "Filters:    holder $(if $(filter strong,$(ROLE)),1,2) of the block filter at http://$(LAN_IP):$(call congress_port,29175) (maintainer API \
		127.0.0.1:$(call congress_port,29176)); a verdict needs both nodes (PEER set on both)"
	@$(if $(filter strong,$(ROLE)),,echo "Subscribed: the strong node's filters at $(STRONG_FILTERS_URL)")
	@echo "Filters key: $(shell cat $(KEYS_DIR)/$(call filters_key,$(ROLE)).pub 2>/dev/null)"
	@echo "Community:  root $(or $(CONGRESS_ROOT),none (no key or PEER yet))"
	@$(if $(filter strong,$(ROLE)),echo "Order:      once the Pi runs: make congress-order ROLE=strong$(if $(REHEARSAL), REHEARSAL=1) (docs/operator.md)",echo "Join:       the root's node invite then: docker compose -p $(CONGRESS_PROJECT) exec engine-1 engine join '<code>' (docs/operator.md)")
	@echo "Peer:       $(or $(CONGRESS_PEER),none yet)"
	@echo "PEER for the other congress node:"
	@echo "  http://$(LAN_IP):$(call congress_port,29174) high $(call pubkey,$(CONGRESS_KEY))"
	@echo "Status:     http://127.0.0.1:$(call congress_port,29172)/status   log: $(CONGRESS_COMPOSE) logs -f crawler-1"
	@echo "End:        make down (every project; volumes stay) or make reset WHAT=congress ROLE=$(ROLE)$(if \
		$(REHEARSAL), REHEARSAL=1)"

# The holder order (D0061): the root's engine signs "strong first, Pi second" for the block filter(s)
# in ORDER_FILTERS (only `slop` is a block filter; label filters are never delegated). Run on the strong
# node once both filters services answer. The Pi's filters key comes from keys/filters-pi.pub (the copied
# keys/), its URL from the PEER line (the port one above the federation port), as the strong node's
# own from keys/filters.pub. Run again: another entry with the same order (the newest of the day is in
# force, so nothing changes); with other values it replaces the order. Each filters service must answer and serve the key named for it (GET /filters host_key);
# FORCE=1 skips both checks.
ORDER_FILTERS ?= slop
PI_FILTERS_KEY ?= $(shell cat $(KEYS_DIR)/filters-pi.pub 2>/dev/null)
PI_FILTERS_URL ?= $(patsubst %4,%5,$(firstword $(CONGRESS_PEER)))
STRONG_FILTERS_KEY = $(shell cat $(KEYS_DIR)/filters.pub 2>/dev/null)
STRONG_FILTERS_PUBLIC = http://$(LAN_IP):$(call congress_port,29175)
congress-order: ## On the strong node (the root), once both run: sign the order of holders of the block filter, strong first and Pi second (PI_FILTERS_KEY, PI_FILTERS_URL, ORDER_FILTERS, FORCE=1; rerun is safe)
	@$(congress_role); \
	[ "$(ROLE)" = strong ] || { echo "run it on the strong node (ROLE=strong): its engine is the community root" >&2; exit 1; }; \
	[ -n "$(CONGRESS_ROOT)" ] || { echo "the strong node has no root: run make congress-node first (keys/ must exist)" >&2; exit 1; }; \
	[ -n "$(STRONG_FILTERS_KEY)" ] && [ -n "$(PI_FILTERS_KEY)" ] || { echo "keys/filters.pub and keys/filters-pi.pub are needed" \
		"(make congress-keys; make congress-keys-pi DEST=... for the Pi) or give PI_FILTERS_KEY" >&2; exit 1; }; \
	[ "$(STRONG_FILTERS_KEY)" != "$(PI_FILTERS_KEY)" ] || { echo "the Pi's filters key must differ from the strong node's" >&2; exit 1; }; \
	[ -n "$(PI_FILTERS_URL)" ] || { echo "set PEER (the Pi's line) or PI_FILTERS_URL" >&2; exit 1; }; \
	[ -n "$(FORCE)" ] || for url in $(STRONG_FILTERS_PUBLIC) $(PI_FILTERS_URL); do \
		curl -fsS -o /dev/null --max-time 5 "$$url/health" || { echo "$$url does not answer (is that node up? FORCE=1 signs anyway)" >&2; exit 1; }; \
	done; \
	[ -n "$(FORCE)" ] || for pair in "$(STRONG_FILTERS_PUBLIC) $(STRONG_FILTERS_KEY) the strong node" "$(PI_FILTERS_URL) $(PI_FILTERS_KEY) the Pi"; do \
		set -- $$pair; url=$$1; key=$$2; shift 2; \
		curl -fsS --max-time 5 "$$url/filters" | tr -d ' \n' | grep -qF "\"host_key\":\"$$key\"" || { \
			echo "the filters service of $$* at $$url does not serve the filters key $$key (keys/ from another machine? FORCE=1 signs anyway)" >&2; exit 1; }; \
	done; \
	for filter in $(ORDER_FILTERS); do \
		$(CONGRESS_ENV) $(CONGRESS_COMPOSE) exec -T engine-1 engine delegate "$$filter" \
			$(STRONG_FILTERS_KEY) $(STRONG_FILTERS_PUBLIC) $(PI_FILTERS_KEY) $(PI_FILTERS_URL) || exit 1; \
	done; \
	echo "Check: curl -s http://127.0.0.1:$(call congress_port,29173)/filters/holders (rank 0 = the strong node)"

##@ Look at, stop and reset

.PHONY: status logs down down-all reset

# What `make up-node` and `make up-hosted` print at the end, and what crates/testbed/tests/node.rs
# reads: keep the labels "Web UI:", "Federation URL:", "Public key:" and the two MYRIAD_PEERS lines.
status: ## What runs per project; the single node's URLs, public key and MYRIAD_PEERS lines (with PUBLIC_NAME the hosted node's)
	@running=$$($(DOCKER) ps --format '{{.Label "com.docker.compose.project"}}  {{.Names}}  {{.Status}}' \
		| grep '^myriad' | sort); \
	[ -n "$$running" ] && printf '%s\n\n' "$$running" || printf 'No myriad containers run.\n\n'
ifneq ($(PUBLIC_NAME),)
	@echo "Web UI:         https://$(PUBLIC_NAME)$(if $(filter-out 443,$(HOSTING_HTTPS_PORT)),:$(HOSTING_HTTPS_PORT))/ (logins: $(WEB_USERS))"
	@echo "Federation URL: https://$(PUBLIC_NAME):$(HOSTING_FEDERATION_PORT) (also the invite issuer)"
	@echo "Public key:     $(call pubkey,1)"
	@echo "MYRIAD_PEERS entry for a friend's node:"
	@echo "  https://$(PUBLIC_NAME):$(HOSTING_FEDERATION_PORT) high $(call pubkey,1)"
	@echo "MYRIAD_SUBSCRIPTIONS_1 for a friend's node (uses: block, label, favor, disfavor):"
	@echo "  $(call hosted_subscription,slop,block),$(call hosted_subscription,useful,favor),$(call \
		hosted_subscription,transphobic,label),$(call hosted_subscription,trans-friendly,label)"
else
	@echo "Web UI:         http://127.0.0.1:8080/$(if $(WEB_ON_LAN), and http://$(LAN_IP):8080/ (display: /display))"
	@echo "Federation URL: http://$(LAN_IP):29174"
	@echo "Public key:     $(call pubkey,1)"
	@echo "MYRIAD_PEERS entry for the other machine:"
	@echo "  http://$(LAN_IP):29174 high $(call pubkey,1)"
	@echo "  http://$(LAN_IP):29174 low"
	@echo "Hosts-file line, so result links to the generated hosts open in a browser:"
	@echo "  127.0.0.1 $(TESTBED_HOSTS)"
endif

logs: ## Follow the three nodes' logs
	$(COMPOSE) logs -f

# A long run's measurements, beside a running congress node (docs/operator.md "Soak test"). Reads
# only: docker ps/stats/inspect/logs, GET requests on 127.0.0.1's published ports, df; the one file
# it writes is OUT (and OUT.errors). bash, curl, awk and docker are enough, so it runs on the Pi
# as it is. It stays in the Makefile (no scripts/ folder), so every `$` of the script is doubled.
.PHONY: soak

SOAK_PROJECT ?= $(CONGRESS_PROJECT)
EVERY ?= 10
HOURS ?= 24
QUERIES ?= water history music
OUT ?= target/soak-$(shell hostname -s)-$(shell date +%F).tsv

define soak_script
TAB=$$(printf '\t')
w=$$((8080 + OFFSET)); i=$$((29171 + OFFSET)); c=$$((29172 + OFFSET)); e=$$((29173 + OFFSET))
SERVICES="index-1 crawler-1 engine-1 web-1"; [ -z "$$TLS_NAME" ] || SERVICES="$$SERVICES caddy"
LABEL="label=com.docker.compose.project=$$PROJECT"
[ -z "$$($$DOCKER ps -aq --filter "$$LABEL" --filter label=com.docker.compose.service=filters-1 2>/dev/null)" ] || SERVICES="$$SERVICES filters-1"
cols="time";for s in $$SERVICES; do cols="$$cols mem_$${s%-1}"; done
cols="$$cols h_web h_index h_crawler h_engine fetched ingested pages_per_min finished pages community peers display"
[ -z "$$TLS_NAME" ] || cols="$$cols tls_display"
cols="$$cols search errors restarts not_up disk_free_mb log_mb data_mb"
mkdir -p "$$(dirname "$$OUT")" || exit 1
[ -s "$$OUT" ] || printf '%s\n' "$$cols" | tr ' ' "$$TAB" > "$$OUT"
root=$$($$DOCKER info --format '{{.DockerRootDir}}' 2>/dev/null); [ -d "$$root" ] || root=$$($$DOCKER info --format '{{.Store.GraphRoot}}' 2>/dev/null)
[ -d "$$root" ] || root=$$(dirname "$$OUT")
code() { curl -s -m 10 -o /dev/null -w '%{http_code}' "$$1"; }
mib() { awk '{ v = $$2; u = v; sub(/^[0-9.]+/, "", u); sub(/[A-Za-z]+$$/, "", v)
	if (u == "GiB") v *= 1024; else if (u == "KiB") v /= 1024; else if (u == "B") v /= 1048576
	else if (u == "kB" || u == "KB") v = v * 1000 / 1048576; else if (u == "MB") v = v * 1000000 / 1048576
	else if (u == "GB") v = v * 1e9 / 1048576
	printf "%.1f", v }'; }
# MiB of the files and directories in $1, "-" when none can be read here (a podman machine's disk
# is not on the host).
size_mb() { [ -n "$$1" ] || { printf -- -; return; }; du -sk $$1 2>/dev/null | awk '{ s += $$1 } END { if (NR) printf "%.1f", s / 1024; else printf "-" }'; }
starts() { $$DOCKER ps -aq --filter "$$LABEL" 2>/dev/null | xargs $$DOCKER inspect -f '{{.Name}} {{.State.StartedAt}}' 2>/dev/null | sort; }
sample() {
	local now ids stats row cid v body st http_e
	now=$$(date +%s); row=$$(date '+%Y-%m-%d %H:%M:%S')
	ids=$$($$DOCKER ps --filter "$$LABEL" --format '{{.ID}} {{.Label "com.docker.compose.service"}}' 2>/dev/null)
	stats=$$([ -z "$$ids" ] || $$DOCKER stats --no-stream --format '{{.ID}} {{.MemUsage}}' $$(echo "$$ids" | cut -d' ' -f1) 2>/dev/null)
	for s in $$SERVICES; do
		cid=$$(echo "$$ids" | awk -v s="$$s" '$$2 == s { print substr($$1, 1, 12) }')
		v=$$([ -z "$$cid" ] || echo "$$stats" | awk -v c="$$cid" 'substr($$1, 1, 12) == c' | mib)
		row="$$row$$TAB$${v:--}"
	done
	for p in $$w $$i $$c $$e; do row="$$row$$TAB$$(code http://127.0.0.1:$$p/health)"; done
	st=$$(curl -s -m 10 http://127.0.0.1:$$c/status)
	row="$$row$$TAB$$(echo "$$st" | grep -o '"fetched":[0-9]*' | awk -F: '{ s += $$2 } END { print s ? s : (NR ? 0 : "-") }')"
	row="$$row$$TAB$$(echo "$$st" | grep -o '"ingested":[0-9]*' | awk -F: '{ s += $$2 } END { print s ? s : (NR ? 0 : "-") }')"
	row="$$row$$TAB$$(echo "$$st" | grep -o '"pages_per_minute":[0-9]*' | head -1 | cut -d: -f2)"
	row="$$row$$TAB$$(echo "$$st" | grep -o '"finished":[a-z]*' | head -1 | cut -d: -f2)"
	row="$$row$$TAB$$(curl -s -m 10 http://127.0.0.1:$$e/stats | grep -o '"pages":[0-9]*' | head -1 | cut -d: -f2)"
	body=$$(curl -s -m 10 http://127.0.0.1:$$e/community/status)
	if [ -n "$$body" ]; then
		v="unverified=$$(echo "$$body" | grep -o '"unverified_revocation_answers":[0-9]*' | cut -d: -f2)"
		v="$$v still_polling=$$(echo "$$body" | grep -o '"fingerprint"' | wc -l | tr -d ' ')"
		v="$$v cert_expires=$$(echo "$$body" | grep -o '"certificate_expires":[0-9]*' | cut -d: -f2)"
		body="$$v renewal_failed=$$(echo "$$body" | grep -c '"renewal_failed_last"')"
	fi
	row="$$row$$TAB$${body:--}"
	row="$$row$$TAB$$(curl -s -m 10 http://127.0.0.1:$$e/peers | grep -oE '"trust":"[a-z]+"|"last_outcome":"[a-z_]+"' | awk -F'"' '
		$$2 == "trust" { if (r != "") o = o (o == "" ? "" : ",") r; r = $$4; n++ }
		$$2 == "last_outcome" { r = r ":" $$4 }
		END { if (r != "") o = o (o == "" ? "" : ",") r; print n + 0, (o == "" ? "-" : o) }')"
	row="$$row$$TAB$$(curl -s -m 20 -o /dev/null -w '%{http_code}/%{time_total}' http://127.0.0.1:$$w/display)"
	[ -z "$$TLS_NAME" ] || row="$$row$$TAB$$(curl -s -m 20 --resolve "$$TLS_NAME:443:127.0.0.1" -o /dev/null -w '%{http_code}/%{time_total}' "https://$$TLS_NAME/display")"
	v=""; for q in $$QUERIES; do
		http_e=$$(curl -s -m 20 -G --data-urlencode "q=$$q" http://127.0.0.1:$$e/search | grep -o '"url"' | wc -l | tr -d ' ')
		v="$$v$${v:+,}$$q=$$http_e"
	done
	row="$$row$$TAB$${v:--}"
	errs=0; : > "$$OUT.round"
	for cid in $$($$DOCKER ps -aq --filter "$$LABEL" 2>/dev/null); do
		$$DOCKER logs $${last:+--since $$last} $$cid 2>&1 | grep -E '(^| )(ERROR|WARN)([^A-Za-z]|$$)|panic' >>"$$OUT.round"
	done
	errs=$$(grep -c . "$$OUT.round")
	[ "$$errs" = 0 ] || { echo "== $$row" | cut -c1-22; head -5 "$$OUT.round" | cut -c1-260; } >> "$$OUT.errors"
	rm -f "$$OUT.round"
	row="$$row$$TAB$$errs"
	cur=$$(starts)
	row="$$row$$TAB$$(comm -13 <(printf '%s\n' "$$first") <(printf '%s\n' "$$cur") | grep -c .)"
	up=0; for s in $$SERVICES; do [ -z "$$($$DOCKER ps -q --filter "$$LABEL" --filter label=com.docker.compose.service=$$s 2>/dev/null)" ] || up=$$((up + 1)); done
	row="$$row$$TAB$$(( $$(echo $$SERVICES | wc -w) > up ? $$(echo $$SERVICES | wc -w) - up : 0 ))"
	row="$$row$$TAB$$(df -Pk "$$root" | awk 'NR == 2 { printf "%d", $$4 / 1024 }')"
	# Container log files (docker's LogPath, podman's LogConfig.Path) and the project's volumes.
	v=$$($$DOCKER ps -aq --filter "$$LABEL" 2>/dev/null | xargs $$DOCKER inspect -f '{{.LogPath}}' 2>/dev/null | grep '^/')
	[ -n "$$v" ] || v=$$($$DOCKER ps -aq --filter "$$LABEL" 2>/dev/null | xargs $$DOCKER inspect -f '{{.HostConfig.LogConfig.Path}}' 2>/dev/null | grep '^/')
	row="$$row$$TAB$$(size_mb "$$v")"
	v=$$($$DOCKER volume ls -q --filter "$$LABEL" 2>/dev/null | xargs $$DOCKER volume inspect -f '{{.Mountpoint}}' 2>/dev/null | grep '^/')
	row="$$row$$TAB$$(size_mb "$$v")"
	printf '%s\n' "$$row" >> "$$OUT"
	last=$$now
}
summary() {
	awk -F'\t' '
		NR == 1 { for (k = 1; k <= NF; k++) name[k] = $$k; nf = NF; next }
		{ rows++; if (rows == 1) from = $$1
		  to = $$1
		  for (k = 2; k <= nf; k++) {
			if (name[k] ~ /^mem_/ && $$k != "-" && $$k + 0 > mx[name[k]]) mx[name[k]] = $$k + 0
			if (name[k] ~ /^h_/ && $$k != "200") { bad[name[k]]++; anybad = 1; if ($$k == "000") down[name[k]]++ }
			if (name[k] == "errors") errs += $$k
			if (name[k] == "restarts" && $$k + 0 > rs) rs = $$k + 0
			if (name[k] == "not_up" && $$k + 0 > nu) nu = $$k + 0
			if (name[k] == "disk_free_mb" && (mind == "" || $$k + 0 < mind)) mind = $$k + 0
			if (name[k] == "log_mb" && $$k != "-") lastlog = $$k
			if (name[k] == "data_mb" && $$k != "-") lastdata = $$k
			if (name[k] == "fetched") { if (fet0 == "" && $$k != "-") fet0 = $$k; if ($$k != "-") fet1 = $$k }
			if (name[k] == "search" && $$k ~ /=0(,|$$)/) nosearch++
			if (name[k] == "display" && $$k !~ /^200\//) baddisp++
		  } }
		END {
			if (!rows) { print "no rows"; exit }
			printf "rows %d, %s to %s\n", rows, from, to
			for (k = 2; k <= nf; k++) if (name[k] ~ /^mem_/) printf "max memory %s: %s MiB\n", substr(name[k], 5), (mx[name[k]] == "" ? "-" : mx[name[k]])
			for (k = 2; k <= nf; k++) if (name[k] ~ /^h_/) {
				if (down[name[k]]) printf "health %s: not reachable in %d of %d rows\n", substr(name[k], 3), down[name[k]], rows
				if (bad[name[k]] - down[name[k]]) printf "health %s: non-200 in %d of %d rows\n", substr(name[k], 3), bad[name[k]] - down[name[k]], rows
			}
			if (!anybad) print "health: 200 everywhere"
			printf "crawl fetched %s to %s\n", (fet0 == "" ? "-" : fet0), (fet1 == "" ? "-" : fet1)
			printf "display not 200: %d rows; a search with 0 results: %d rows\n", baddisp, nosearch
			printf "last log files: %s MB; last volumes: %s MB\n", (lastlog == "" ? "-" : lastlog), (lastdata == "" ? "-" : lastdata)
			printf "ERROR/WARN/panic lines: %d; container restarts: %d; most containers down: %d; least free disk: %s MB\n", errs, rs, nu, mind
		}' "$$OUT"
	[ ! -s "$$OUT.errors" ] || echo "first error lines per round: $$OUT.errors"
	echo "rows: $$OUT"
}
if [ -z "$$($$DOCKER ps -q --filter "$$LABEL" 2>/dev/null)" ]; then
	echo "no running container in project $$PROJECT (docker not reachable, or the node is down): not reachable; the rows will show it" >&2
fi
echo "soak: project $$PROJECT, ports $$w and $$i to $$((e + 1)), every $$EVERY min for $$HOURS h (Ctrl-C ends it early), rows in $$OUT"
first=$$(starts); last=""
stop=0; trap 'stop=1' INT TERM
end=$$(awk -v s=$$(date +%s) -v h="$$HOURS" 'BEGIN { printf "%d", s + h * 3600 }')
while :; do
	sample
	[ "$$stop" = 0 ] && [ "$$HOURS" != 0 ] && [ $$(date +%s) -lt $$end ] || break
	left=$$((end - $$(date +%s))); nap=$$((EVERY * 60)); [ $$nap -le $$left ] || nap=$$left
	sleep $$nap & nap_pid=$$!; wait $$nap_pid; kill $$nap_pid 2>/dev/null
	[ "$$stop" = 0 ] || break
done
summary
endef
export soak_script

soak: ## Measure a running congress node: a row every EVERY=10 min for HOURS=24 into OUT (target/soak-HOST-DATE.tsv), then a summary; QUERIES, ROLE/REHEARSAL, PORT_OFFSET, TLS_NAME
	@PROJECT="$(SOAK_PROJECT)" OFFSET="$(PORT_OFFSET)" TLS_NAME="$(TLS_NAME)" EVERY="$(EVERY)" HOURS="$(HOURS)" \
		QUERIES="$(QUERIES)" OUT="$(OUT)" DOCKER="$(DOCKER)" bash -c "$$soak_script"

# Is a congress node ready (day 0 and every morning)? Read only: docker
# ps/inspect/exec (`<service> config`, key checksums), GET requests on 127.0.0.1's published ports,
# local files, and with TLS_NAME one DNS lookup and a TLS handshake with 127.0.0.1:443. One line per
# check, ok / WARN / FAIL; exit 1 on any FAIL. Run it on the node's host, after `make congress-node`.
# bash, curl, awk, sed and docker are enough; getent or dig, openssl, timedatectl and nft are used when present.
.PHONY: congress-preflight

define preflight_script
FAILS=0; WARNS=0
TMD=$$(mktemp); trap 'rm -f "$$TMD"' EXIT
# Run "$2..." for at most $1 s (no `timeout` on macOS): a watchdog kills it and records the command in $TMD,
# which the next ok/WARN/FAIL line reports as "timed out". Stdin is passed on (background jobs get /dev/null).
tmo() {
	local s=$$1 p wd; shift
	exec 4<&0; "$$@" <&4 & p=$$!; exec 4<&-
	( sleep "$$s"; kill "$$p" 2>/dev/null && echo "$$1" >> "$$TMD" ) >/dev/null 2>&1 & wd=$$!
	wait "$$p"; local rc=$$?
	kill "$$wd" 2>/dev/null; wait "$$wd" 2>/dev/null
	return $$rc
}
note() { [ -s "$$TMD" ] && printf ' [timed out: %s]' "$$(sort -u "$$TMD" | tr '\n' ' ' | sed 's/ $$//')"; return 0; }
emit() { n=$$(note); : > "$$TMD"; printf '%s%s%s\n' "$$1" "$$2" "$$n"; }
ok() { emit 'ok    ' "$$*"; }
warn() { emit 'WARN  ' "$$*"; WARNS=$$((WARNS + 1)); }
fail() { emit 'FAIL  ' "$$*"; FAILS=$$((FAILS + 1)); }
skip() { emit 'skip  ' "$$*"; }
w=$$((8080 + OFFSET)); i=$$((29171 + OFFSET)); c=$$((29172 + OFFSET)); e=$$((29173 + OFFSET)); lm=$$((29176 + OFFSET))
# The port a service listens on inside its container: the published one on the host network, else the base port.
cof=0; [ -z "$$HOSTNET" ] || cof=$$OFFSET
LABEL="label=com.docker.compose.project=$$PROJECT"
# Every docker call is bounded (15 s), every curl too (8 s, 3 s to connect; exit 28 is a timeout).
dk() { tmo 15 $$DOCKER "$$@"; }
cid() { dk ps -q --filter "$$LABEL" --filter "label=com.docker.compose.service=$$1" 2>/dev/null | head -1; }
curlt() { curl --connect-timeout 3 -m 8 $$CURLX "$$@"; r=$$?; [ "$$r" != 28 ] || echo curl >> "$$TMD"; return $$r; }
get() { curlt -s "$$1"; }
code() { curlt -s -o /dev/null -w '%{http_code}' "$$1"; }
jnum() { grep -o "\"$$1\":[0-9]*" | head -1 | cut -d: -f2; }
# The effective value of setting $2 of service $1 (`<service> config` prints `key = "value"  # source`).
cfg() {
	if [ -z "$$SYSTEMD" ]; then dk exec "$$(cid "$$1")" "$${1%-1}" config 2>/dev/null | sed -n 's/^'"$$2"' = "\(.*\)"  #.*/\1/p'; return; fi
	# On systemd: the service's own environment (/proc/PID/environ, root only) with the unit's binary.
	local svc=$${1%-1} pid environ
	pid=$$(systemctl show -p MainPID --value "myriad-$$svc" 2>/dev/null)
	{ [ -n "$$pid" ] && [ "$$pid" != 0 ] && mapfile -d '' environ < "/proc/$$pid/environ"; } 2>/dev/null || return 0
	env -i "$${environ[@]}" "$$LIBEXECDIR/$$svc" config 2>/dev/null | sed -n 's/^'"$$2"' = "\(.*\)"  #.*/\1/p'
}
$(internal_clients_bad)
# The role file's number for crawler setting $1.
rolefile() { sed -n 's/^'"$$1"' = \([0-9][0-9]*\).*/\1/p' "config/congress/$$ROLE/crawler.toml" | head -1; }
mode="project $$PROJECT"; [ -z "$$SYSTEMD" ] || mode="systemd units"
echo "congress-preflight: role $$ROLE, $$mode, ports $$w and $$i to $$((e + 3))$${TLS_NAME:+, $$TLS_NAME}"

# Containers: every service of the project exists, runs, and was not restarted.
SERVICES="index-1 crawler-1 engine-1 web-1 filters-1"; [ -z "$$TLS_NAME" ] || SERVICES="$$SERVICES caddy"
if [ -n "$$SYSTEMD" ]; then
	skip "containers: this node runs as systemd services (the units are checked instead)"
	for s in index crawler engine web filters caddy; do
		unit=myriad-$$s; [ "$$s" != caddy ] || unit=caddy
		as=$$(systemctl show -p ActiveState --value "$$unit" 2>/dev/null); nr=$$(systemctl show -p NRestarts --value "$$unit" 2>/dev/null)
		since=$$(systemctl show -p ActiveEnterTimestamp --value "$$unit" 2>/dev/null)
		case "$$as:$$nr" in
			active:0|active:) ok "unit $$unit: active since $$since" ;;
			active:*) warn "unit $$unit: active but restarted $$nr time(s), since $$since" ;;
			*) fail "unit $$unit: $${as:-not installed}" ;;
		esac
		en=$$(systemctl is-enabled "$$unit" 2>/dev/null)
		[ "$$en" = enabled ] || warn "unit $$unit: $${en:-not enabled}, so it does not come back after a reboot"
	done
elif [ -z "$$(dk ps -aq --filter "$$LABEL" 2>/dev/null)" ]; then
	fail "containers: none in project $$PROJECT (docker not reachable, wrong ROLE/REHEARSAL/PORT_OFFSET, or make congress-node not run)"
else
	for s in $$SERVICES; do
		id=$$(dk ps -aq --filter "$$LABEL" --filter "label=com.docker.compose.service=$$s" 2>/dev/null | head -1)
		[ -n "$$id" ] || { fail "container $$s: missing"; continue; }
		st=$$(dk inspect -f '{{.State.Status}} {{.RestartCount}} {{.State.StartedAt}}' "$$id" 2>/dev/null)
		case "$$st" in
			"running 0 "*) ok "container $$s: running since $${st#running 0 }" ;;
			running*) warn "container $$s: running but restarted $$(echo "$$st" | cut -d' ' -f2) time(s), since $$(echo "$$st" | cut -d' ' -f3-)" ;;
			*) fail "container $$s: $${st%% *}" ;;
		esac
	done
fi

# Health: the four services and the filters maintainer API answer 200.
for p in web:$$w index:$$i crawler:$$c engine:$$e filters:$$lm; do
	h=$$(code "http://127.0.0.1:$${p#*:}/health")
	[ "$$h" = 200 ] && ok "health $${p%:*} (port $${p#*:}): 200" || fail "health $${p%:*} (port $${p#*:}): $$h"
done

# Source addresses: hold a connection from this host to a published port and read the peer the container sees
# (/proc/net/tcp). The host's own address means visitors keep theirs; the container's or the network's gateway
# address means a port forwarder rewrote it, so all visitors and peers share one per-address budget.
peer_probe() {
	local svc=$$1 name=$$2 host=$$3 port=$$4 cp=$$5 id own hp hold seen s a h
	id=$$(cid "$$svc"); [ -n "$$id" ] || return 0
	hp=$$(printf ':%04X' "$$cp")
	( exec 5<>"/dev/tcp/$$host/$$port" && sleep 3 ) 2>/dev/null & hold=$$!
	sleep 1
	own=$$(dk inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{.Gateway}} {{end}}' "$$id" 2>/dev/null)
	seen=""
	for h in $$(dk exec "$$id" cat /proc/net/tcp 2>/dev/null | awk -v p="$$hp" '$$2 ~ p "$$" && $$4 == "01" { print substr($$3, 1, 8) }' | sort -u); do
		seen="$$seen $$(printf '%d.%d.%d.%d' "0x$${h:6:2}" "0x$${h:4:2}" "0x$${h:2:2}" "0x$${h:0:2}")"
	done
	{ kill "$$hold"; wait "$$hold"; } 2>/dev/null
	seen=$${seen# }
	case " $$seen " in *" $$host "*) ok "source address, $$name ($$host:$$port): the container sees the real peer address"; return ;; esac
	for a in $$own; do case " $$seen " in *" $$a "*)
		fail "source address, $$name ($$host:$$port): the container sees $$a, its own or its network's address; every visitor and peer shares one per-address budget; run with HOSTNET=1 (docs/operator.md, \"Visitors' real addresses\")"; return ;; esac; done
	if [ -z "$$seen" ]; then warn "source address, $$name ($$host:$$port): no connection seen in the container (cannot check)"
	else warn "source address, $$name ($$host:$$port): the container sees $$seen for a connection from $$host, a mapped host address (pasta does this for the host's own connections); confirm from another device"; fi
}
# Over TLS the web is reached by Caddy on 127.0.0.1:$w, so hold a connection on that path and read the peer the web
# sees. X-Forwarded-For is read only when that peer is in the web's trusted_proxies (exact addresses compared).
tls_probe() {
	local id hp hold h seen="" tp
	id=$$(cid web-1); [ -n "$$id" ] || return 0
	hp=$$(printf ':%04X' $$((8080 + cof)))
	( exec 5<>"/dev/tcp/127.0.0.1/$$w" && sleep 3 ) 2>/dev/null & hold=$$!
	sleep 1
	for h in $$(dk exec "$$id" cat /proc/net/tcp 2>/dev/null | awk -v p="$$hp" '$$2 ~ p "$$" && $$4 == "01" { print substr($$3, 1, 8) }' | sort -u); do
		seen="$$seen $$(printf '%d.%d.%d.%d' "0x$${h:6:2}" "0x$${h:4:2}" "0x$${h:2:2}" "0x$${h:0:2}")"
	done
	{ kill "$$hold"; wait "$$hold"; } 2>/dev/null
	seen=$${seen# }; tp=$$(cfg web-1 trusted_proxies)
	if [ -z "$$seen" ]; then warn "source address, web: no connection seen in the web container behind Caddy (not checked)"
	elif [ -z "$$tp" ]; then fail "source address, web: visitors share one budget (X-Forwarded-For not trusted): trusted_proxies is empty, the web sees $$seen"
	else
		case "$$tp" in *[!0-9.,\ ]*) warn "source address, web: trusted_proxies $$tp has a network or name, only exact addresses are compared (not checked)"; return ;; esac
		for h in $$seen; do case ",$${tp// /}," in *",$$h,"*) ok "source address, web: Caddy's connections arrive from $$h, a trusted proxy, so the address comes from X-Forwarded-For"; return ;; esac; done
		fail "source address, web: visitors share one budget (X-Forwarded-For not trusted): the web sees $$seen behind Caddy, trusted_proxies is $$tp"
	fi
}
# On systemd every exposed port is Caddy's and the services listen on 127.0.0.1 (no forwarder can rewrite an
# address). A listener past Caddy on another address is a FAIL; through Caddy the service must accept a request
# (the client address arrives in X-Forwarded-For); a request straight from this host without one is internal and
# served, and one that names a client but did not pass Caddy must be refused.
sd_listeners() {
	local p a who bad=0
	command -v ss >/dev/null || { warn "listeners: cannot check (no ss)"; return; }
	while read -r p a who; do
		if [ "$$a" = 127.0.0.1 ]; then continue; fi
		if { [ "$$p" = 29174 ] || [ "$$p" = 29175 ]; } && [ "$$a" = "$$LAN_IP" ]; then
			case "$$who" in
				*'"caddy"'*) ;;
				*users:*) fail "listeners: $$a:$$p is held by $$who, not by Caddy"; bad=1 ;;
				*) warn "listeners: cannot see which process holds $$a:$$p (run as root)" ;;
			esac
		else fail "listeners: port $$p listens on $$a, past Caddy (a service listens on 127.0.0.1 only)"; bad=1; fi
	done < <(ss -Hltnp 2>/dev/null | awk '{ n = split($$4, part, ":"); port = part[n]; addr = substr($$4, 1, length($$4) - length(port) - 1)
		if (port == 8080 || (port >= 29171 && port <= 29176)) print port, addr, $$NF }')
	[ "$$bad" = 0 ] && ok "listeners: ports 8080 and 29171 to 29176 listen on 127.0.0.1, 29174 and 29175 also on $$LAN_IP for Caddy only"
	return 0
}
# $1 name, $2 URL through Caddy, $3 the service's own URL, with the same path that is not exempt from the check.
sd_front() {
	local f d
	f=$$(curlt -sk -o /dev/null -w '%{http_code}' $$RESOLVE "$$2"); d=$$(code "$$3")
	v=$$(curlt -s -o /dev/null -w '%{http_code}' -H "X-Forwarded-For: 127.0.0.1" "$$3")
	case "$$f" in
		000) fail "source address, $$1: Caddy does not answer at $$2" ;;
		503) fail "source address, $$1: through Caddy the service refuses the request (503): no real client address reaches it (Caddy not forwarding X-Forwarded-For, or its address not in trusted_proxies, or a rewritten address)" ;;
		*) ok "source address, $$1: through Caddy at $$2 the service takes the request (HTTP $$f), so a real client address arrives" ;;
	esac
	case "$$d" in
		503) fail "source address, $$1: a request from this host without X-Forwarded-For is refused (503): MYRIAD_INTERNAL_CLIENTS lacks 127.0.0.1, so the host's own processes (the kiosk's browser) cannot reach the service" ;;
		000) fail "source address, $$1: the service does not answer on $$3" ;;
		*) ok "source address, $$1: a request straight from this host, without X-Forwarded-For, is internal and served (HTTP $$d)" ;;
	esac
	case "$$v" in
		503) ok "source address, $$1: a request that carries a forwarded address but comes past Caddy is refused (503)" ;;
		000) fail "source address, $$1: the service does not answer on $$3" ;;
		*) fail "source address, $$1: the service serves a request past Caddy that names a client (HTTP $$v): MYRIAD_REQUIRE_PROXY is off, so a deployment error would share one budget" ;;
	esac
}
if [ -n "$$SYSTEMD" ]; then
	skip "source address by the container's /proc/net/tcp: there is no container; checked on the host's sockets and through Caddy instead"
	RESOLVE=""; [ -z "$$TLS_NAME" ] || RESOLVE="--resolve $$TLS_NAME:443:$$LAN_IP --resolve $$TLS_NAME:29174:$$LAN_IP --resolve $$TLS_NAME:29175:$$LAN_IP"
	# The web is reached through Caddy from here on (the certificate is checked in the TLS lines).
	CURLX="-k $$RESOLVE"; WEB="$$SITE"
	if [ -z "$$LAN_IP" ]; then warn "source address: no LAN address known (set LAN_IP), not checked"
	else
		sd_listeners
		sd_front web "$$SITE/" "http://127.0.0.1:8080/"
		sd_front federation "$$SITE:29174/federation/info" "http://127.0.0.1:29174/federation/info"
		sd_front filters "$$SITE:29175/filters" "http://127.0.0.1:29175/filters"
	fi
else
[ -z "$$TLS_NAME" ] || tls_probe
if [ -z "$$LAN_IP" ]; then warn "source address: no LAN address known (set LAN_IP), not checked"
else
	[ -n "$$TLS_NAME" ] || peer_probe web-1 web "$$LAN_IP" $$w $$((8080 + cof))
	peer_probe filters-1 filters "$$LAN_IP" $$((29175 + OFFSET)) $$((29175 + cof))
	peer_probe engine-1 federation "$$LAN_IP" $$((29174 + OFFSET)) $$((29174 + cof))
fi
fi

# Keys: the node key and the filters key installed in the volumes are this role's own, and the Pi's filters key is not the strong node's.
lk="$$KEYS_DIR/$$FILTERS_KEY.key"; nk="$$KEYS_DIR/node-$$KEY.key"
sum() { cksum < "$$1" 2>/dev/null; }
vsum() {
	if [ -z "$$SYSTEMD" ]; then dk exec "$$(cid "$$1")" cat "$$2" 2>/dev/null | cksum; return; fi
	# On systemd the services' data directories are /var/lib/myriad/<service> (root reads them).
	cat "/var/lib/myriad/$${1%-1}/$${2#/data/}" 2>/dev/null | cksum
}
for k in "engine-1 /data/node.key $$nk node key" "filters-1 /data/filters.key $$lk filters key"; do
	set -- $$k; svc=$$1; path=$$2; host=$$3; shift 3; what="$$*"
	v=$$(vsum "$$svc" "$$path")
	if [ "$${v%% *}" = 4294967295 ] || [ -z "$$v" ]; then fail "$$what: not installed in $$svc ($$path)"
	elif [ ! -s "$$host" ]; then warn "$$what: installed, but $$host is not here to compare (keys/ lives elsewhere?)"
	elif [ "$$v" = "$$(sum "$$host")" ]; then ok "$$what: installed, equals $${host#$$KEYS_DIR/}"
	else fail "$$what: installed one differs from $${host#$$KEYS_DIR/}"; fi
done
if [ "$$ROLE" = pi ] && [ -s "$$KEYS_DIR/filters.key" ]; then
	[ "$$(vsum filters-1 /data/filters.key)" != "$$(sum "$$KEYS_DIR/filters.key")" ] && ok "filters key: the Pi's is not the strong node's" \
		|| fail "filters key: the Pi runs the strong node's filters key (keys/filters.key)"
fi
if [ -n "$$SYSTEMD" ]; then
	# The maintainer token of filters and of the dashboard is the role's, and every secret is 0600 and the service user's.
	tk="$$KEYS_DIR/$$TOKEN"
	for t in filters web; do
		v=$$(vsum $$t-1 /data/maintainer.token)
		if [ "$${v%% *}" = 4294967295 ] || [ -z "$$v" ]; then fail "maintainer token: not installed in $$t (/var/lib/myriad/$$t/maintainer.token)"
		elif [ ! -s "$$tk" ]; then warn "maintainer token ($$t): installed, but $$tk is not here to compare"
		elif [ "$$v" = "$$(sum "$$tk")" ]; then ok "maintainer token ($$t): installed, equals $${tk#$$KEYS_DIR/}"
		else fail "maintainer token ($$t): the installed one differs from $${tk#$$KEYS_DIR/}"; fi
	done
	for f in engine/node.key filters/filters.key filters/maintainer.token web/maintainer.token; do
		m=$$(stat -c '%a %U' "/var/lib/myriad/$$f" 2>/dev/null)
		[ -z "$$m" ] || { [ "$$m" = "600 myriad" ] && ok "secret $$f: mode and owner $$m" || fail "secret $$f: mode and owner are '$$m', not '600 myriad'"; }
	done
fi

# Community: the strong node is the root; the Pi holds a node certificate that is not about to lapse.
body=$$(get "http://127.0.0.1:$$e/community/status")
if [ -z "$$body" ]; then fail "community: /community/status gives no answer"
elif [ "$$ROLE" = strong ]; then
	echo "$$body" | grep -q '"is_root":true' && ok "community: this engine is the root" || fail "community: this engine is not the root"
else
	exp=$$(echo "$$body" | jnum certificate_expires)
	if [ -z "$$exp" ]; then fail "community: no node certificate (engine join '<code>' not done or failed)"
	else
		left=$$((exp - $$(date +%s) / 86400))
		[ "$$left" -ge 5 ] && ok "community: joined, certificate valid $$left more days" || warn "community: certificate valid $$left more days"
	fi
fi
if echo "$$body" | grep -q '"renewal_failed_last"'; then warn "community: the last certificate renewal failed"; fi
un=$$(echo "$$body" | jnum unverified_revocation_answers)
[ "$${un:-0}" = 0 ] || warn "community: $$un unverified revocation answers"

# Holder order of the block filter slop: two holders, none silent.
h=$$(get "http://127.0.0.1:$$e/filters/holders" | tr '}' '\n' | grep '"filter":"slop"')
n=$$(echo "$$h" | jnum holders)
if [ "$${n:-0}" = 2 ]; then
	if echo "$$h" | grep -q '"silent_since":null'; then ok "holders: slop has 2 holders, rank $$(echo "$$h" | jnum rank), answering"
	else warn "holders: slop has 2 holders, one is silent ($$(echo "$$h" | grep -o '"silent_since":[0-9]*'))"; fi
elif [ -z "$$h" ]; then fail "holders: no slop entry in /filters/holders (the subscription or the engine is down)"
else fail "holders: slop has $${n:-0} holders, expected 2 (make congress-order on the strong node, then wait a minute)"; fi

# Effective settings against what the setup passed and the role files hold.
for s in engine-1 filters-1; do
	v=$$(cfg $$s holder_silence_secs)
	[ "$$v" = "$$SILENCE" ] && ok "$$s holder_silence_secs: $$v" || fail "$$s holder_silence_secs: $${v:-unset}, expected $$SILENCE"
done
lp=$$(cfg filters-1 tag_probation_days); wp=$$(cfg web-1 tag_probation_days)
if [ -n "$$PROBATION" ] && [ "$$lp" != "$$PROBATION" ]; then fail "probation: filters has $${lp:-unset} days, PROBATION_DAYS says $$PROBATION"
elif [ "$$lp" != "$$wp" ]; then warn "probation: filters has $${lp:-unset} days, the web tells visitors $${wp:-unset}"
else ok "probation: $$lp days (filters and web agree)"; fi
for k in bandwidth_kbps:$$BANDWIDTH revisit_interval_s:$$REVISIT_S public_workers:; do
	key=$${k%:*}; want=$${k#*:}; [ -n "$$want" ] || want=$$(rolefile "$$key"); v=$$(cfg crawler-1 "$$key")
	if [ -z "$$want" ]; then continue
	elif [ "$$v" = "$$want" ]; then ok "crawler $$key: $$v"
	else warn "crawler $$key: effective $${v:-unset}, expected $$want"; fi
done
for k in allow_cidrs seeds crawler_contact; do
	v=$$(cfg crawler-1 $$k); [ -n "$$v" ] && ok "crawler $$k: $$(echo "$$v" | cut -c1-60)" || fail "crawler $$k: empty"
done
v=$$(cfg engine-1 peers); [ -n "$$v" ] && ok "engine peers: set" || fail "engine peers: empty (no PEER, so no verdict)"
if [ -n "$$SYSTEMD" ]; then
	for s in web-1 engine-1 filters-1; do
		v=$$(cfg $$s require_proxy); tp=$$(cfg $$s trusted_proxies)
		[ "$$v" = true ] && ok "$$s require_proxy: true" || fail "$$s require_proxy: $${v:-unset}, a request without a client address would be served"
		[ "$$tp" = 127.0.0.1 ] && ok "$$s trusted_proxies: $$tp (Caddy)" || fail "$$s trusted_proxies: $${tp:-empty}, expected 127.0.0.1 (Caddy)"
		# Exact addresses only; the host's own address and its default gateway are what a forwarder would rewrite visitors to.
		ic=$$(cfg $$s internal_clients); gw=$$(ip route show default 2>/dev/null | awk '{ print $$3; exit }')
		why=$$(bad_internal "$$ic" "$$LAN_IP $$gw" "the host's own address or its gateway")
		if [ -n "$$why" ]; then fail "$$s internal_clients: $$why"
		elif [ "$$ic" = 127.0.0.1 ]; then ok "$$s internal_clients: $$ic (the host's own processes)"
		else fail "$$s internal_clients: $${ic:-unset}, expected 127.0.0.1 (the kiosk's browser and local processes)"; fi
	done
	case "$$(cfg engine-1 peers)" in "$${PEER_SCHEME:-x}"://*) ok "engine peers: reached through the other node's Caddy ($$PEER_SCHEME)" ;; *) fail "engine peers: not $${PEER_SCHEME:-?}://, but every exposed port is behind Caddy" ;; esac
fi
host=$$(echo "$$PUBLIC_URL" | sed 's|^[a-z]*://||; s|[:/].*||')
v=$$(cfg web-1 web_hosts)
case ",$$v," in *",$$host,"*) ok "web web_hosts: $$v" ;; *) fail "web web_hosts: $${v:-unset} does not list $$host" ;; esac

# Disk: free bytes of the index's data directory (engine /stats), else the container store's filesystem here.
thr=$$(cfg index-1 disk_warn_bytes); thr=$${thr:-2000000000}
free=$$(get "http://127.0.0.1:$$e/stats" | jnum index_free_bytes); src="index volume"
if [ -z "$$free" ] && [ -n "$$SYSTEMD" ]; then
	free=$$(tmo 8 df -Pk /var/lib/myriad | awk 'NR == 2 { print $$4 * 1024 }'); src="/var/lib/myriad"
elif [ -z "$$free" ]; then
	root=$$(dk info --format '{{.DockerRootDir}}' 2>/dev/null); [ -d "$$root" ] || root=$$(dk info --format '{{.Store.GraphRoot}}' 2>/dev/null)
	[ -d "$$root" ] && free=$$(tmo 8 df -Pk "$$root" | awk 'NR == 2 { print $$4 * 1024 }') && src="$$root"
fi
if [ -z "$$free" ] && [ -z "$$SYSTEMD" ]; then
	free=$$(dk exec "$$(cid index-1)" df -Pk /data 2>/dev/null | awk 'NR == 2 { print $$4 * 1024 }'); src="/data in the index container"
fi
if [ -z "$$free" ]; then warn "disk: cannot read the free space (engine /stats has no index_free_bytes)"
elif [ "$$free" -lt "$$thr" ]; then fail "disk: $$((free / 1048576)) MiB free ($$src), below the warning threshold $$((thr / 1048576)) MiB"
else ok "disk: $$((free / 1048576)) MiB free ($$src), threshold $$((thr / 1048576)) MiB"; fi

# Clock: nodes more than 60 s apart refuse each other.
if command -v timedatectl >/dev/null 2>&1; then
	v=$$(tmo 8 timedatectl show -p NTPSynchronized --value 2>/dev/null)
	[ "$$v" = yes ] && ok "clock: synchronised (timedatectl)" || warn "clock: timedatectl says NTPSynchronized=$${v:-unknown}"
else warn "clock: cannot check (no timedatectl)"; fi

# TLS: the name resolves to an address of this host and Caddy's certificate is valid for it.
if [ -n "$$TLS_NAME" ]; then
	res=""
	if command -v getent >/dev/null 2>&1; then res=$$(tmo 8 getent ahosts "$$TLS_NAME" 2>/dev/null | awk '{ print $$1 }' | sort -u)
	elif command -v dig >/dev/null 2>&1; then res=$$({ tmo 8 dig +short +time=3 +tries=1 A "$$TLS_NAME"; tmo 8 dig +short +time=3 +tries=1 AAAA "$$TLS_NAME"; } 2>/dev/null | grep -E '^[0-9a-f.:]+$$'); fi
	if ! command -v getent >/dev/null 2>&1 && ! command -v dig >/dev/null 2>&1; then warn "tls: cannot resolve $$TLS_NAME (no getent or dig)"
	elif [ -z "$$res" ]; then fail "tls: $$TLS_NAME does not resolve (Caddy needs the DNS record before it starts)"
	else
		loc=$$( { tmo 5 ip -o addr 2>/dev/null | awk '{ sub("/.*", "", $$4); print $$4 }'; tmo 5 ifconfig 2>/dev/null | awk '/inet6? /{ print $$2 }' | sed 's/%.*//'; } )
		m=0; for a in $$res; do echo "$$loc" | grep -qxF "$$a" && m=1; done
		[ "$$m" = 1 ] && ok "tls: $$TLS_NAME resolves to an address of this host ($$(echo $$res | tr '\n' ' '))" \
			|| warn "tls: $$TLS_NAME resolves to $$(echo $$res | tr '\n' ' '), none an address of this host (fine behind NAT, else wrong record)"
	fi
	if ! command -v openssl >/dev/null 2>&1; then warn "tls: cannot check the certificate (no openssl)"
	else
		pem=$$(echo | tmo 10 openssl s_client -connect "127.0.0.1:$${TLS_PORT:-443}" -servername "$$TLS_NAME" -verify_hostname "$$TLS_NAME" -verify_return_error 2>&1)
		if echo "$$pem" | grep -q 'Verify return code: 0 (ok)'; then
			if echo "$$pem" | sed -n '/BEGIN CERTIFICATE/,/END CERTIFICATE/p' | openssl x509 -noout -checkend 259200 >/dev/null 2>&1
			then ok "tls: certificate verifies for $$TLS_NAME, valid beyond 3 days"
			else warn "tls: certificate for $$TLS_NAME expires within 3 days"; fi
		else fail "tls: no valid certificate for $$TLS_NAME on 127.0.0.1:$${TLS_PORT:-443} ($$(echo "$$pem" | grep -m1 -E 'Verify return code|connect:|error' | cut -c1-100))"; fi
	fi
fi

# Host firewall (config/congress/*-host/nftables.conf).
if command -v nft >/dev/null 2>&1; then
	rs=$$(tmo 8 nft list ruleset 2>&1)
	if echo "$$rs" | grep -q 'table inet filter' && echo "$$rs" | grep -q 29174; then ok "firewall: the myriad nftables rules are loaded"
	elif echo "$$rs" | grep -qi 'permission\|operation not permitted'; then warn "firewall: nft needs root to list the ruleset (sudo make congress-preflight ...)"
	else fail "firewall: ruleset has no 'table inet filter' with port 29174 (install config/congress/*-host/nftables.conf)"; fi
else warn "firewall: cannot check (no nft)"; fi

# Display: answers, and shows the QR code of the public address the setup passed.
WEB=$${WEB:-http://127.0.0.1:$$w}
d=$$(code "$$WEB/display"); dd=$$(code "$$WEB/display/data")
[ "$$d" = 200 ] && [ "$$dd" = 200 ] && ok "display: /display and /display/data answer 200" || fail "display: /display $$d, /display/data $$dd"
qr=$$(get "$$WEB/display" | grep -o 'QR code of [^"<]*' | head -1 | sed 's/^QR code of //')
if [ -z "$$qr" ]; then warn "display: no QR panel (the node has no public URL)"
elif [ "$$qr" = "$$PUBLIC_URL" ]; then ok "display: QR code points to $$qr"
else warn "display: QR code points to $$qr, expected $$PUBLIC_URL (web without MYRIAD_PUBLIC_URL, or an older container)"; fi

echo "congress-preflight: $$FAILS FAIL, $$WARNS WARN"
[ "$$FAILS" = 0 ]
endef
export preflight_script

# A node installed by `make install ROLE=...` is found by its unit (SYSTEMD=0 forces the container checks);
# then every exposed port is Caddy's, as the install renders it.
SYSTEMD ?= $(if $(wildcard $(UNITDIR)/myriad-engine.service.d/role.conf),1)
congress-preflight: FRONTED = $(filter-out 0,$(SYSTEMD))
congress-preflight: ## On a congress node's host, read only: containers or systemd units, health, source addresses, keys, community, holders, settings, disk, clock, TLS, firewall, display; one ok/WARN/FAIL/skip line each, exit 1 on any FAIL (ROLE, TLS_NAME, LAN_IP; SYSTEMD for a `make install ROLE=` node; REHEARSAL, PORT_OFFSET)
	@$(congress_role); \
	SYSTEMD="$(filter-out 0,$(SYSTEMD))" SITE="$(congress_site)" TOKEN="$(call filters_token,$(ROLE))" LIBEXECDIR="$(LIBEXECDIR)" \
		PEER_SCHEME="$(if $(TLS_NAME),https,http)" PLAIN_LAN="$(PLAIN_LAN)" \
	PROJECT="$(CONGRESS_PROJECT)" OFFSET="$(PORT_OFFSET)" ROLE="$(ROLE)" TLS_NAME="$(TLS_NAME)" DOCKER="$(DOCKER)" LAN_IP="$(LAN_IP)" HOSTNET="$(HOSTNET)" \
		KEYS_DIR="$(KEYS_DIR)" KEY="$(CONGRESS_KEY)" FILTERS_KEY="$(call filters_key,$(ROLE))" SILENCE="$(CONGRESS_HOLDER_SILENCE)" \
		PROBATION="$(PROBATION_DAYS)" BANDWIDTH="$(BANDWIDTH)" REVISIT_S="$(REVISIT_S)" PUBLIC_URL="$(CONGRESS_PUBLIC_URL)" \
		bash -c "$$preflight_script"

# Every project whose compose name starts with myriad, found by its containers' label, so one
# command stops the nodes, the single or hosted node, the live demo, both congress roles and the
# rehearsal's testbed. `docker stop` first, so services shut down as gracefully as under compose.
down: ## Stop every myriad project that runs (nodes, live demo, congress roles, rehearsal); volumes stay
	@projects=$$($(DOCKER) ps -a --format '{{.Label "com.docker.compose.project"}}' | grep '^myriad' | sort -u); \
	[ -n "$$projects" ] || { echo "No myriad containers run."; exit 0; }; \
	for project in $$projects; do \
		echo "Stopping $$project"; \
		containers=$$($(DOCKER) ps -aq --filter label=com.docker.compose.project=$$project); \
		$(DOCKER) stop $$containers >/dev/null && $(DOCKER) rm $$containers >/dev/null || exit 1; \
		networks=$$($(DOCKER) network ls -q --filter label=com.docker.compose.project=$$project); \
		[ -z "$$networks" ] || $(DOCKER) network rm $$networks >/dev/null || exit 1; \
	done

# The podman VM is shared: other projects' containers are stopped, not removed, so their own
# compose or `docker start` brings them back as they were. Judged by what still runs afterwards:
# podman's default network answers a stop with an nftables error although the container stops.
down-all: down ## Stop every running container in the container VM: myriad projects as with make down, other projects' containers stopped and kept; volumes and images stay
	@running=$$($(DOCKER) ps -q); \
	[ -n "$$running" ] || { echo "No other containers run."; exit 0; }; \
	$(DOCKER) ps --format 'Stopping {{.Names}} ({{.Label "com.docker.compose.project"}})'; \
	$(DOCKER) stop $$running >/dev/null 2>&1; \
	left=$$($(DOCKER) ps --format '{{.Names}}'); \
	[ -z "$$left" ] || { echo "still running: $$left" >&2; exit 1; }

# Deletes one project's volumes, never all at once: WHAT=live holds a real-web index that took
# days. The testbed nodes' project is shared by up, up-node, up-hosted and demo.
WHAT ?= nodes
reset: ## Stop one project and delete its volumes: WHAT=nodes (default; up, up-node, up-hosted, demo), live, or congress (ROLE, REHEARSAL); keys/ stays
	@case "$(WHAT)" in \
		nodes) $(ALL_COMPOSE) down --remove-orphans --volumes;; \
		live) $(LIVE_COMPOSE) --profile shinigami down --remove-orphans --volumes;; \
		congress) $(if $(REHEARSAL),$(congress_role);) TLS_NAME="$(or $(TLS_NAME),reset)" $(CONGRESS_COMPOSE) $(if $(TLS_NAME),,-f compose/congress-tls.yml) down --remove-orphans --volumes$(if $(REHEARSAL), \
			&& { $(DOCKER) ps --format '{{.Label "com.docker.compose.project"}}' | grep '^myriad-congress-' | grep -vx "$(CONGRESS_PROJECT)" | grep -q . \
			|| $(REHEARSAL_COMPOSE) down --remove-orphans; });; \
		*) echo "WHAT must be nodes, live or congress" >&2; exit 1;; \
	esac

##@ Tests with containers

.PHONY: feature-test evidence-hosted-test wikipedia-test node-test revisit-test config-check

# Sets status=1 if the sentinel is in any container log or in any file of a node's data volume
# (D0006), and also if either search fails, so the check never passes by not running.
define sentinel_check
logs=$$($(ALL_COMPOSE) logs --no-color) || { echo "could not read container logs" >&2; status=1; }; \
if printf '%s' "$$logs" | grep -F "$(MYRIAD_SENTINEL)"; then \
	echo "sentinel query found in container logs" >&2; status=1; \
fi; \
$(DOCKER) run --rm $(foreach n,$(NODES),-v myriad_index-data-$(n):/volumes/index-$(n):ro \
	-v myriad_engine-data-$(n):/volumes/engine-$(n):ro) -v myriad_filters-data:/volumes/filters:ro \
	$(foreach n,$(NODES),-v myriad_web-data-$(n):/volumes/web-$(n):ro) \
	$(HELPER_IMAGE) grep -rlaF "$(MYRIAD_SENTINEL)" /volumes; \
case $$? in \
	0) echo "sentinel query found in a data volume" >&2; status=1;; \
	1) ;; \
	*) echo "could not search the data volumes" >&2; status=1;; \
esac
endef

# The vote-path test (tests/vote_path.rs) needs filters-1 to count votes of certificates issued today,
# which the filters tests need it not to (probation 7 days). It runs after the other tests, with
# only filters-1 recreated (its volume stays) with probation 0, and filters-1 goes back to 7 afterwards.
# A failure of either restart or of the test sets status.
define vote_path_phase
echo "vote-path phase: filters-1 with MYRIAD_TAG_PROBATION_DAYS=0"; \
$(NODES_ENV) MYRIAD_TAG_PROBATION_DAYS=0 $(COMPOSE) $(PROFILE) up -d --force-recreate --no-deps filters-1 && \
	$(call wait_ready,localhost@http://127.0.0.1:29175/health) && \
	$(CARGO) test -p testbed --no-fail-fast --test vote_path -- --ignored --test-threads=1 || status=1; \
$(NODES_ENV) $(COMPOSE) $(PROFILE) up -d --force-recreate --no-deps filters-1 && \
	$(call wait_ready,localhost@http://127.0.0.1:29175/health) || status=1;
endef

# The per-issuer test (tests/per_issuer.rs, D0055) needs filters-1 to count one vote per issuing node
# (production default; compose lifts it to 1000 for the filters tests) and a verdict minimum of 2:
# only nodes 1 and 2 are accepted issuers until node 3 joins, and pyramid and revocation revoke
# nodes 3 and 2, so the phase runs after the earlier tests and before those two. Probation is 0
# because the users' certificates are issued today. Only filters-1 is recreated (volume kept) and
# it goes back to compose's settings afterwards.
define per_issuer_phase
echo "per-issuer phase: filters-1 with MYRIAD_VOTES_PER_ISSUER=1, MYRIAD_VERDICT_MIN_VOTES=2, probation 0"; \
$(NODES_ENV) MYRIAD_TAG_PROBATION_DAYS=0 MYRIAD_VOTES_PER_ISSUER=1 MYRIAD_VERDICT_MIN_VOTES=2 \
	$(COMPOSE) $(PROFILE) up -d --force-recreate --no-deps filters-1 && \
	$(call wait_ready,localhost@http://127.0.0.1:29175/health) && \
	$(CARGO) test -p testbed --no-fail-fast --test per_issuer -- --ignored --test-threads=1 || status=1; \
$(NODES_ENV) $(COMPOSE) $(PROFILE) up -d --force-recreate --no-deps filters-1 && \
	$(call wait_ready,localhost@http://127.0.0.1:29175/health) || status=1;
endef

# The peer-filters test (tests/peer_filters.rs, D0062) needs engine-3 to hold engine-2 high: a node
# fetches the filters a peer's search names only for a high-trust peer, and compose's table holds
# both of engine-3's peers low. Only engine-3 is recreated (volume kept; its fetched filters live
# in memory, so it starts with none) and it goes back to compose's table afterwards.
define peer_filters_phase
echo "peer-filters phase: engine-3 with engine-2 pinned high"; \
$(NODES_ENV) MYRIAD_PEERS_3="$(PEERS_3_TRUSTING_2)" $(COMPOSE) $(PROFILE) up -d --force-recreate --no-deps engine-3 && \
	$(call wait_ready,localhost@http://127.0.0.1:29193/health) && \
	$(CARGO) test -p testbed --no-fail-fast --test peer_filters -- --ignored --test-threads=1 || status=1; \
$(NODES_ENV) $(COMPOSE) $(PROFILE) up -d --force-recreate --no-deps engine-3 && \
	$(call wait_ready,localhost@http://127.0.0.1:29193/health) || status=1;
endef

# Starts the three nodes from empty volumes with make arguments $(1), runs the container tests
# $(2), then, if $(4) is set, the peer-filters and per-issuer phases and the test targets $(4), then the vote-path
# phase if $(3) is set, checks the sentinel, prints the logs on failure and deletes the nodes
# again. Volumes left by earlier runs (another NODE's pages, saved keys, suspensions) would
# otherwise change results.
define container_tests
$(MAKE) --no-print-directory check-images IMAGES="index crawler engine web filters mock-sites" || exit 1; \
$(MAKE) --no-print-directory reset; \
$(MAKE) --no-print-directory up $(1) && { \
	$(CARGO) test -p testbed --no-fail-fast $(2) -- --ignored --test-threads=1; status=$$?; \
	$(if $(4),$(peer_filters_phase) $(per_issuer_phase) \
	$(CARGO) test -p testbed --no-fail-fast $(4) -- --ignored --test-threads=1 || status=1;) \
	$(if $(3),$(vote_path_phase)) \
	(exit $$status); }; \
status=$$?; \
$(sentinel_check); \
if [ $$status -ne 0 ]; then $(ALL_COMPOSE) logs --no-color; fi; \
$(MAKE) --no-print-directory reset; exit $$status
endef

# The succession test waits for a block filter's next holder, so the silence is short here.
feature-test: export HOLDER_SILENCE_SECS := 15
# The harness and the demo's scripted taggers send their tags from one address, past filters-1's
# and the web's per-address cap.
feature-test wikipedia-test evidence-hosted-test demo: export CONNECTIONS_PER_ADDRESS := 512
# These start nodes through `up` and `up-node`, which refuse to start without the images.
feature-test: keys ## Start the three nodes, run the adversarial, crawl, crawl-share, evidence, feature, federation, filters, membership, hosted, partition, pyramid, revocation, succession, tagger and volunteer tests, with the peer-filters test (engine-3 restarted trusting engine-2) and the per-issuer test (filters-1 restarted at one vote per issuer) before pyramid and the vote-path test (filters-1 in probation 0) at the end, delete the nodes (logs on failure)
	@$(call container_tests,,--test crawl --test feature --test federation --test evidence --test filters --test membership --test adversarial --test hosted --test partition --test crawl_share,vote-path,--test pyramid --test revocation --test succession --test tagger --test volunteer)

# The hosted node's evidence checks (tests/evidence_hosted.rs, compose/hosting.yml, D0055 points 2
# and 3) on the three nodes from empty volumes. The hosting overlay needs Caddy and TLS, so filters-1
# is recreated with that overlay's two evidence variables from an inline overlay on stdin, plus a
# cull minimum of 3 pages. Not in `feature-test`: the cull changes the nodes' state.
define evidence_hosted_overlay
printf '%s\n' 'services:' '  filters-1:' '    environment:' \
	'      MYRIAD_EVIDENCE_ENGINE_URL: http://engine-1:29173' \
	'      MYRIAD_EVIDENCE_CRAWLER_URL: http://crawler-1:29172' \
	'      MYRIAD_CULL_MIN_PAGES: "3"'
endef

evidence-hosted-test: keys ## The hosted node's evidence checks: three fresh nodes, filters-1 with the overlay's evidence variables; a verdict needs a held page, a cull the crawler's sample (deletes the nodes)
	$(call require_images,index crawler engine web filters mock-sites)
	@$(SUBMAKE) reset; \
	$(SUBMAKE) up && { \
		$(evidence_hosted_overlay) | $(NODES_ENV) $(COMPOSE) -f docker-compose.yml -f - $(PROFILE) \
			up -d --force-recreate --no-deps filters-1 && \
		( $(call wait_ready,localhost@http://127.0.0.1:29175/health) ) && \
		$(CARGO) test -p testbed --no-fail-fast --test evidence_hosted -- --ignored --test-threads=1; \
		status=$$?; (exit $$status); }; \
	status=$$?; \
	$(sentinel_check); \
	if [ $$status -ne 0 ]; then $(ALL_COMPOSE) logs --no-color; fi; \
	$(SUBMAKE) reset; exit $$status

wikipedia-test: export MYRIAD_CRAWL_WIKIPEDIA := 1
wikipedia-test: keys ## Start the three nodes with their Wikipedia hosts (needs make testbed-data), run crawl, Wikipedia, federation, filters and Shinigami tests
	@$(call container_tests,WIKIPEDIA=1,--test wikipedia --test crawl --test federation --test filters --test shinigami)

# Runs the single-node targets in sequence (D0094), from and back to empty volumes. Each
# step stops the sequence on failure (`set -e`). Not in CI: that needs a .github/ change.
# The test reads `make status` itself, so LAN_IP is passed on for it.
# The crawler resumes its saved crawl (D0036), so node 2's run first stops it and deletes the
# saved state of node 1's crawl, which would carry node 1's hosts and counts over.
NODE_TEST = LAN_IP="$(LAN_IP)" $(CARGO) test -p testbed --test node -- --ignored --exact
node-test: keys config-check ## Check the single-node targets (start, LAN address, NODE and MAX_PAGES, reset; deletes all nodes' data) and config-check
	@[ -n "$(LAN_IP)" ] || { echo "no LAN address detected; set LAN_IP" >&2; exit 1; }
	$(call require_images,index crawler engine web mock-sites)
	$(MAKE) --no-print-directory reset
	( set -e; info=$$(mktemp); \
		$(SUBMAKE) up-node NODE=1 > $$info || { cat $$info; exit 1; }; cat $$info; \
		$(NODE_TEST) start_crawl_finishes_and_lan_answers_signed_only_on_29174; \
		$(NODE_TEST) before_reset_an_ingested_page_is_found; \
		$(NODE_ENV) $(NODE_COMPOSE) stop crawler-1; \
		$(DOCKER) run --rm -v myriad_crawler-data-1:/crawler-data $(HELPER_IMAGE) \
			sh -c 'rm -f /crawler-data/state.db /crawler-data/state.db-journal'; \
		$(SUBMAKE) up-node NODE=2 MAX_PAGES=50; \
		$(NODE_TEST) node_2_with_max_pages_50; \
		$(SUBMAKE) reset; \
		$(SUBMAKE) up-node; \
		$(NODE_TEST) after_reset_the_page_is_gone; \
		$(NODE_COMPOSE) logs --no-color engine-1 | grep -qF "public key $(call pubkey,1)" \
			|| { echo "public key changed or not logged" >&2; exit 1; }; \
	); \
	status=$$?; \
	if [ $$status -ne 0 ]; then $(NODE_COMPOSE) logs --no-color; fi; \
	$(SUBMAKE) reset; exit $$status

# The continuous crawl on real containers (D0028): node 1 and the mock sites from empty
# volumes, revisiting every REVISIT_INTERVAL_S, seeded with blog.test and its two /mutable/ pages,
# which crates/testbed/tests/revisit.rs changes and takes away. Deletes all nodes' data before and
# after, as node-test does; logs on failure. Not in CI.
REVISIT_INTERVAL_S ?= 15
REVISIT_COMPOSE = $(COMPOSE) -f docker-compose.yml -f compose/revisit.yml
REVISIT_SERVICES = index-1 engine-1 web-1 mock-sites intranet
REVISIT_ENV = MYRIAD_REVISIT_INTERVAL_S="$(REVISIT_INTERVAL_S)" \
	MYRIAD_SEEDS_1="http://blog.test:29900/,http://blog.test:29900/mutable/1,http://blog.test:29900/mutable/2"
revisit-test: keys ## Container test of the continuous crawl (2.9): one node revisiting every 15 s, a page changed and one gone; deletes all nodes' data; not in CI
	$(call require_images,index crawler engine web mock-sites)
	$(MAKE) --no-print-directory reset
	( set -e; \
		$(REVISIT_ENV) $(REVISIT_COMPOSE) up --no-start --no-build $(REVISIT_SERVICES) crawler-1; \
		$(call install_key,1); \
		$(REVISIT_ENV) $(REVISIT_COMPOSE) up -d $(REVISIT_SERVICES); \
		( $(call wait_ready,$(NODE_READY)) ); \
		$(REVISIT_ENV) $(REVISIT_COMPOSE) up -d crawler-1; \
		$(CARGO) test -p testbed --test revisit -- --ignored; \
	); \
	status=$$?; \
	if [ $$status -ne 0 ]; then $(REVISIT_COMPOSE) logs --no-color; fi; \
	$(SUBMAKE) reset; exit $$status

# Renders the live demo's, the hosted node's and the congress roles' configurations without starting
# anything or using the network. ROLE checks one role only; the congress setup variables (BANDWIDTH,
# …) and REHEARSAL=1 are passed through. Each role is checked plain and, with an example name, with
# TLS; a given TLS_NAME checks the TLS variant only. Both are checked on the node network and on the
# host network (HOSTNET=1); HOSTNET=1 given checks the host-network variants only.
config-check: ## Check without network the live demo's, the hosted node's and both congress roles' rendered configuration, plain and with TLS, on the node and on the host network (ROLE for one role; setup variables passed on)
	@$(MAKE) --no-print-directory _live-config _hosted-config
	@for role in $(or $(ROLE),strong pi); do \
		$(if $(or $(TLS_NAME),$(HOSTNET)),,$(MAKE) --no-print-directory _congress-config ROLE=$$role PLAIN_LAN=1 HOSTNET= || exit 1;) \
		$(if $(HOSTNET),,$(MAKE) --no-print-directory _congress-config ROLE=$$role HOSTNET= TLS_NAME=$(or $(TLS_NAME),congress.example.org) \
			|| exit 1;) \
		$(if $(TLS_NAME),,$(MAKE) --no-print-directory _congress-config ROLE=$$role PLAIN_LAN=1 HOSTNET=1 || exit 1;) \
		$(MAKE) --no-print-directory _congress-config ROLE=$$role HOSTNET=1 TLS_NAME=$(or $(TLS_NAME),congress.example.org) \
			|| exit 1; done

# The live demo: no testbed, peers or port 29174, no depth or page limits, its own filters-1 and the
# Shinigami Eyes filters mounted read-only. The extension fields (x-*), which hold the testbed
# anchors, are left out since no live service uses them.
# How `docker compose config` prints a limit: the word bare, a number or an empty value quoted.
yaml_limit = $(if $(filter unlimited,$(1)),$(1),"$(1)")
_live-config: SEEDS = https://seed.example/
_live-config: CONTACT = https://contact.example/
_live-config:
	@rendered=$$($(LIVE_ENV) $(LIVE_COMPOSE) config $(LIVE_SERVICES) crawler-1) \
		|| { echo "could not render the live-demo configuration" >&2; exit 1; }; \
	config=$$(printf '%s\n' "$$rendered" | awk '/^[^ ]/ { keep = !/^x-/ } keep'); status=0; \
	for line in "name: $(LIVE_PROJECT)" $(foreach s,$(LIVE_SERVICES) crawler-1,"  $(s):"); do \
		printf '%s\n' "$$config" | grep -qxF -- "$$line" \
			|| { echo "live-demo configuration lacks the line '$$line'" >&2; status=1; }; \
	done; \
	for wanted in "name: $(LIVE_PROJECT)_index-data-1" "name: $(LIVE_PROJECT)_engine-data-1" \
		"name: $(LIVE_PROJECT)_filters-data" "name: $(LIVE_PROJECT)_crawler-data-1" \
		"MYRIAD_DATA_DIR: /data" \
		"name: $(LIVE_PROJECT)_gateway-curated-data-1" \
		"MYRIAD_FEDERATION_BIND: 0.0.0.0:29180" \
		"source: $(CURDIR)/config/gateway-curated.toml" \
		"name: $(LIVE_PROJECT)_gateway-open-data-1" \
		"MYRIAD_FEDERATION_BIND: 0.0.0.0:29181" \
		"source: $(CURDIR)/config/gateway-open.toml" \
		'MYRIAD_PROJECT_URL: ""' 'MYRIAD_OPERATOR_CONTACT: ""' "MYRIAD_CRAWLER_CONTACT: $(CONTACT)" 'MYRIAD_MAX_DEPTH: $(call yaml_limit,$(MYRIAD_MAX_DEPTH))' \
		'MYRIAD_MAX_SITE_HOPS: $(call yaml_limit,$(MYRIAD_MAX_SITE_HOPS))' "MYRIAD_MAX_PAGES_PER_HOST: unlimited" "MYRIAD_MAX_PAGES_PER_DOMAIN: unlimited" \
		'MYRIAD_REVISIT_INTERVAL_S: "$(LIVE_REVISIT_S)"' "MYRIAD_SUBSCRIPTIONS: $(FILTERS_URL)/slop" \
		"MYRIAD_HOSTED_FILTERS_URL: http://filters-1:29175" "source: $(CURDIR)/config/filters-meta.live.json" \
		'MYRIAD_PEER_TIMEOUT_MS: "2500"' 'MYRIAD_FEDERATION_TIMEOUT_MS: "3000"' 'MYRIAD_QUERY_LOW_TRUST: "1"' 'MYRIAD_REFETCH_PER_MIN: "0"'; do \
		printf '%s\n' "$$config" | grep -qF -- "$$wanted" \
			|| { echo "live-demo configuration lacks '$$wanted'" >&2; status=1; }; \
	done; \
	flat=$$(printf '%s\n' "$$config" | tr '\n' ' '); \
	printf '%s\n' "$$flat" | grep -qE -- "http://gateway-curated-1:29180 +high" \
		|| { echo "live-demo configuration lacks the gateway-curated-1 peer" >&2; status=1; }; \
	printf '%s\n' "$$flat" | grep -qE -- "http://gateway-open-1:29181 +low" \
		|| { echo "live-demo configuration lacks the gateway-open-1 peer" >&2; status=1; }; \
	for unwanted in MYRIAD_LOCAL_CIDRS MYRIAD_TESTBED_CIDRS testbed 10.99.0. 10.99.1. intranet 29174 MYRIAD_PRIVATE_SEEDS \
		MYRIAD_HOST_INTERVAL_MS MYRIAD_VOTES_PER_ISSUER MYRIAD_REVOCATIONS_URL config/filters-meta.json; do \
		! printf '%s\n' "$$config" | grep -F -- "$$unwanted" \
			|| { echo "live-demo configuration contains $$unwanted" >&2; status=1; }; \
	done; \
	labels=$$($(LIVE_ENV) $(LIVE_COMPOSE) --profile shinigami config shinigami-1) \
		|| { echo "could not render the live-demo's shinigami-1" >&2; exit 1; }; \
	for wanted in "target: /shinigami" "source: $(SHINIGAMI_DIR)" "target: /filters-data" "read_only: true" \
		"MYRIAD_FILTERS_MAINTAINER_URL: http://filters-1:29176"; do \
		printf '%s\n' "$$labels" | grep -qF -- "$$wanted" \
			|| { echo "live-demo's shinigami-1 lacks '$$wanted'" >&2; status=1; }; \
	done; \
	[ $$status -eq 0 ] && echo "live-demo configuration: no testbed or port 29174; no depth or page limits; engine-1 peers with the gateway-curated-1 (high) and gateway-open-1 (low) gateways;" \
		"subscribed to its own filters-1; Shinigami Eyes filters mounted read-only"; \
	exit $$status

# The hosted node (docs/hosting.md) with a dummy name. `published` lists "service address port" per
# published port: only Caddy may publish on a non-loopback address, and only 80, 443, 29174 and 29175.
_hosted-config: PUBLIC_NAME := hosted.example
_hosted-config:
	@rendered=$$(env -u HOSTING_IP HOSTING_HTTP_PORT=80 HOSTING_HTTPS_PORT=443 HOSTING_FEDERATION_PORT=29174 HOSTING_FILTERS_PORT=29175 \
		$(HOSTED_COMPOSE) config index-1 engine-1 web-1 filters-1 caddy crawler-1) \
		|| { echo "could not render the hosted configuration" >&2; exit 1; }; \
	config=$$(printf '%s\n' "$$rendered" | awk '/^[^ ]/ { keep = !/^x-/ } keep'); status=0; \
	published=$$(printf '%s\n' "$$config" | awk '/^[^ ]/ { service = "" } /^  [a-z0-9-]+:$$/ { service = $$1; sub(":", "", service) } \
		service != "" && $$1 == "host_ip:" { ip = $$2 } service != "" && $$1 == "published:" { gsub("\"", "", $$2); print service, ip, $$2 }'); \
	for wanted in "web-1 127.0.0.1 8080" "filters-1 127.0.0.1 29176" "caddy 0.0.0.0 80" "caddy 0.0.0.0 443" \
		"caddy 0.0.0.0 29174" "caddy 0.0.0.0 29175"; do \
		printf '%s\n' "$$published" | grep -qxF -- "$$wanted" \
			|| { echo "hosted configuration does not publish '$$wanted'" >&2; status=1; }; \
	done; \
	[ "$$(printf '%s\n' "$$published" | grep -c '^caddy ')" = 4 ] \
		|| { echo "hosted configuration: caddy publishes other ports than 80, 443, 29174 and 29175" >&2; status=1; }; \
	! printf '%s\n' "$$published" | grep -v '^caddy ' | grep -v ' 127\.0\.0\.1 ' \
		|| { echo "hosted configuration: a service other than caddy publishes on a non-loopback address" >&2; status=1; }; \
	! printf '%s\n' "$$published" | grep -qxF "filters-1 127.0.0.1 29175" \
		|| { echo "hosted configuration: filters-1 publishes 29175 itself" >&2; status=1; }; \
	[ "$$(printf '%s\n' "$$published" | grep -c '^filters-1 ')" = 1 ] \
		|| { echo "hosted configuration: filters-1 publishes more than the maintainer port 29176" >&2; status=1; }; \
	for wanted in "MYRIAD_PEERS_SHOWN_TO: users" 'MYRIAD_WEB_SECURE_COOKIE: "true"'; do \
		printf '%s\n' "$$config" | awk '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$1 == "web-1:") } keep' | grep -qF -- "$$wanted" \
			|| { echo "hosted configuration: web-1 lacks '$$wanted'" >&2; status=1; }; \
	done; \
	filters=$$(printf '%s\n' "$$config" | awk '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$1 == "filters-1:") } keep'); \
	! printf '%s\n' "$$filters" | grep -F MYRIAD_VOTES_PER_ISSUER \
		|| { echo "hosted configuration: filters-1 lifts D0055's one vote per issuer" >&2; status=1; }; \
	for wanted in "MYRIAD_EVIDENCE_ENGINE_URL: http://engine-1:29173" "MYRIAD_EVIDENCE_CRAWLER_URL: http://crawler-1:29172"; do \
		printf '%s\n' "$$filters" | grep -qxF -- "      $$wanted" \
			|| { echo "hosted configuration: filters-1 lacks '$$wanted'" >&2; status=1; }; \
	done; \
	$(internal_clients_bad) \
	blk() { printf '%s\n' "$$config" | awk -v s="  $$1:" '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$0 == s) } keep'; }; \
	for service in web-1 engine-1 filters-1; do \
		blk $$service | grep -qF 'MYRIAD_REQUIRE_PROXY: "true"' \
			|| { echo "hosted configuration: $$service does not set MYRIAD_REQUIRE_PROXY" >&2; status=1; }; \
		own=$$(blk $$service | awk '$$1 == "ipv4_address:" { print $$2 }' | tr '\n' ' '); \
		gw=$$(blk $$service | sed -n 's/^ *MYRIAD_REFUSED_CLIENTS: //p' | tr -d '"'); \
		list=$$(blk $$service | sed -n 's/^ *MYRIAD_INTERNAL_CLIENTS: //p' | tr -d '"'); \
		why=$$(bad_internal "$$list" "$$own 10.99.21.1 $$gw" "the service's own address or the network's gateway"); \
		[ -z "$$why" ] || { echo "hosted configuration: $$service's MYRIAD_INTERNAL_CLIENTS: $$why" >&2; status=1; }; \
		case "$$service" in filters-1) \
			[ "$$list" = 10.99.21.11 ] && blk engine-1 | grep -qE '^ +ipv4_address: 10\.99\.21\.11$$' \
				|| { echo "hosted configuration: filters-1's MYRIAD_INTERNAL_CLIENTS is not engine-1's fixed address 10.99.21.11" >&2; status=1; };; \
		esac; \
	done; \
	for service in index-1 engine-1 web-1 filters-1 caddy crawler-1; do \
		printf '%s\n' "$$config" | awk -v s="  $$service:" '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$0 == s) } keep' \
			| grep -qxF "    restart: always" \
			|| { echo "hosted configuration: $$service has no restart: always" >&2; status=1; }; \
	done; \
	[ $$status -eq 0 ] && echo "hosted configuration: caddy publishes 80, 443, 29174 and 29175; filters-1's 29176 and every other" \
		"service port on 127.0.0.1; web-1 shows peers to users only and sets the secure cookie; filters-1 counts one vote per issuer" \
		"and checks evidence through engine-1 and crawler-1; every service restarts always; web-1, engine-1 and filters-1 require a proxy," \
		"filters-1 takes only engine-1's fixed address as internal"; \
	exit $$status

# One congress role, with example values for the site's ones not given. With REHEARSAL=1 the
# testbed is the crawl target, so it is checked for instead of against; the peer key is a
# placeholder until `make keys`.
# congress_setting: the expectation of setup setting $(1), `NAME` or `NAME:MAKE_VARIABLE` (MYRIAD_NAME
# from MAKE_VARIABLE, else from NAME): blank unless set, then present.
setting_name = $(firstword $(subst :, ,$(1)))
setting_var = $(lastword $(subst :, ,$(1)))
congress_setting = $(if $($(call setting_var,$(1))),"MYRIAD_$(call setting_name,$(1)): ",'MYRIAD_$(call setting_name,$(1)): ""')
_congress-config: SEEDS := $(or $(SEEDS),$(if $(REHEARSAL),,https://events.example/))
_congress-config: CONTACT := $(or $(CONTACT),$(if $(REHEARSAL),,https://contact.example/))
_congress-config: ALLOW_CIDRS := $(or $(ALLOW_CIDRS),$(if $(REHEARSAL),,151.216.0.0/16))
_congress-config: LAN_IP := $(or $(LAN_IP),192.0.2.10)
# An example peer, so the Pi's subscription to the strong node's filters and the strong filters service's
# issuer are rendered too.
_congress-config: PEER := $(or $(PEER),$(if $(REHEARSAL),,http://192.0.2.20:29174 high examplekey))
_congress-config:
	@$(congress_required)
	@rendered=$$($(CONGRESS_ENV) $(CONGRESS_COMPOSE) config $(CONGRESS_SERVICES) crawler-1) \
		|| { echo "could not render the congress configuration" >&2; exit 1; }; \
	config=$$(printf '%s\n' "$$rendered" | awk '/^[^ ]/ { keep = !/^x-/ } keep'); status=0; \
	for line in "name: $(CONGRESS_PROJECT)" $(foreach s,$(CONGRESS_SERVICES) crawler-1,"  $(s):"); do \
		printf '%s\n' "$$config" | grep -qxF -- "$$line" \
			|| { echo "congress configuration lacks the line '$$line'" >&2; status=1; }; \
	done; \
	for wanted in "name: $(CONGRESS_PROJECT)_index-data-1" "name: $(CONGRESS_PROJECT)_engine-data-1" \
		"name: $(CONGRESS_PROJECT)_crawler-data-1" "MYRIAD_DATA_DIR: /data" \
		"name: $(CONGRESS_PROJECT)_filters-data" \
		'MYRIAD_PROJECT_URL: ""' 'MYRIAD_OPERATOR_CONTACT: ""' \
		"MYRIAD_CRAWLER_CONTACT: $(CONGRESS_CONTACT)" "MYRIAD_ALLOW_CIDRS: $(CONGRESS_ALLOW)" \
		"MYRIAD_SEEDS: $(CONGRESS_SEEDS)" "MYRIAD_WEB_HOSTS: $(CONGRESS_WEB_HOSTS)" \
		"MYRIAD_PUBLIC_URL: $(CONGRESS_PUBLIC_URL)" 'MYRIAD_MAX_HOSTS: ""' \
		$(foreach v,MAX_DEPTH MAX_PAGES_PER_HOST MAX_PAGES_PER_DOMAIN DENY_CIDRS \
			REVISIT_INTERVAL_S:REVISIT_S BANDWIDTH_KBPS:BANDWIDTH,$(call congress_setting,$(v))) \
		$(if $(filter strong,$(ROLE)),"MYRIAD_SUBSCRIPTIONS: $(congress_filters_url)/filters/slop" "MYRIAD_HOSTED_FILTERS_URL: $(congress_filters_url)" \
			"MYRIAD_PUBLIC_FILTERS_URL: http://$(LAN_IP):$(call congress_port,29175)" "MYRIAD_FILTERS_MAINTAINER_URL: $(congress_maintainer_url)", \
			"MYRIAD_SUBSCRIPTIONS: $(STRONG_FILTERS_URL)/filters/slop" 'MYRIAD_HOSTED_FILTERS_URL: ""' 'MYRIAD_PUBLIC_FILTERS_URL: ""' \
			'MYRIAD_FILTERS_MAINTAINER_URL: ""') \
		'MYRIAD_ALLOW_DOMAINS: ""' "RUST_LOG: $(CONGRESS_LOG)" \
		$(if $(HOSTNET),"MYRIAD_TRUSTED_PROXIES: 127.0.0.1",\
			"subnet: 10.99.$(CONGRESS_NET).0/24" "ipv4_address: 10.99.$(CONGRESS_NET).10" \
			"MYRIAD_TRUSTED_PROXIES: 10.99.$(CONGRESS_NET).10") \
		$(if $(CONGRESS_PEER),"MYRIAD_PEERS: $(firstword $(CONGRESS_PEER))") \
		$(if $(REHEARSAL),$(if $(HOSTNET),"MYRIAD_LOCAL_CIDRS: $(LAN_IP)/32" "MYRIAD_ALLOW_CIDRS: $(LAN_IP)/32" "blog.test=$(LAN_IP)", \
			"MYRIAD_LOCAL_CIDRS: 10.99.0.0/24" "name: myriad-rehearsal_testbed")); do \
		printf '%s\n' "$$config" | grep -qF -- "$$wanted" \
			|| { echo "congress configuration lacks '$$wanted'" >&2; status=1; }; \
	done; \
	$(if $(TLS_NAME),for line in $(if $(HOSTNET),"      MYRIAD_TRUSTED_PROXIES: 127.0.0.1",\
			"      MYRIAD_TRUSTED_PROXIES: 10.99.$(CONGRESS_NET).1" "      MYRIAD_TRUSTED_PROXIES: 10.99.$(CONGRESS_NET).10") \
		"      MYRIAD_WEB_SECURE_COOKIE: \"true\"" "      MYRIAD_PUBLIC_URL: https://$(TLS_NAME)/" \
		"    network_mode: host" "      TLS_NAME: $(TLS_NAME)" "  caddy:"; do \
		printf '%s\n' "$$config" | grep -qxF -- "$$line" \
			|| { echo "congress configuration lacks the line '$$line'" >&2; status=1; }; \
	done;) \
	for count in "2 MYRIAD_TAG_PROBATION_DAYS: \"$(or $(PROBATION_DAYS),7)\"" \
		"5 source: $(CURDIR)/config/congress/$(ROLE)" \
		"6 target: /etc/myriad" \
		"$(if $(TLS_NAME),6,5) restart: always" \
		$(if $(HOSTNET),"0 host_ip:" "0 published:" "$(if $(TLS_NAME),6,5) network_mode: host" "0 ipv4_address:", \
		"2 host_ip: $(LAN_IP)" \
		"$(if $(TLS_NAME),5,4) host_ip: 127.0.0.1" '1 published: "$(call congress_port,8080)"' \
		'1 published: "$(call congress_port,29171)"' '1 published: "$(call congress_port,29172)"' \
		'1 published: "$(call congress_port,29173)"' '1 published: "$(call congress_port,29174)"' \
		'1 published: "$(call congress_port,29175)"' '1 published: "$(call congress_port,29176)"'); do \
		n=$$(printf '%s\n' "$$config" | grep -cF -- "$${count#* }"); \
		[ "$$n" = "$${count%% *}" ] || { echo "congress configuration has '$${count#* }' $$n times, not $${count%% *}" >&2; status=1; }; \
	done; \
	file=config/congress/$(ROLE)/filters.toml; \
	for line in 'verdict_min_votes = 2' 'evidence_engine_url = "http://engine-1:29173"' 'evidence_crawler_url = "http://crawler-1:29172"'; do \
		grep -qxF -- "$$line" $$file || { echo "$$file lacks the line '$$line'" >&2; status=1; }; \
	done; \
	for check in 'engine.toml:rate_per_key = "5,30"' 'engine.toml:rate_per_ip = "8,40"' \
		"index.toml:local_search_reserve_percent = 20" $(if $(filter pi,$(ROLE)),"index.toml:index_max_searches = 16") \
		'filters.toml:tag_rate_per_ip = "20,200"' $(if $(filter pi,$(ROLE)),'crawler.toml:crawl_pdf = false'); do \
		file=config/congress/$(ROLE)/$${check%%:*}; \
		grep -qxF -- "$${check#*:}" $$file || { echo "$$file lacks the line '$${check#*:}'" >&2; status=1; }; \
	done; \
	for check in web.toml:search_per_minute web.toml:write_per_minute web.toml:submit_per_hour \
		engine.toml:account_per_minute; do \
		file=config/congress/$(ROLE)/$${check%%:*}; \
		! grep -q "^$${check#*:} *=" $$file \
			|| { echo "$$file raises $${check#*:}: every visitor has its own address, the default applies" >&2; status=1; }; \
	done; \
	for unwanted in MYRIAD_SEARCH_PER_MINUTE MYRIAD_WRITE_PER_MINUTE MYRIAD_ACCOUNT_PER_MINUTE MYRIAD_SUBMIT_PER_HOUR \
		MYRIAD_RATE_PER_KEY MYRIAD_RATE_PER_IP MYRIAD_INDEX_MAX_SEARCHES MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT; do \
		! printf '%s\n' "$$config" | grep -F -- "$$unwanted" \
			|| { echo "congress configuration sets $$unwanted (the role file or the default owns the limit)" >&2; status=1; }; \
	done; \
	filters=$$(printf '%s\n' "$$config" | awk '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$1 == "filters-1:") } keep'); \
	engine=$$(printf '%s\n' "$$config" | awk '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$1 == "engine-1:") } keep'); \
	for wanted in "MYRIAD_PEERS: $(firstword $(CONGRESS_PEER))" "source: $(CURDIR)/config/congress/$(ROLE)/filters.toml" \
		"target: /etc/myriad/filters.toml" "source: $(CURDIR)/config/filters-meta.live.json" \
		$(if $(HOSTNET),"MYRIAD_MAINTAINER_BIND: 127.0.0.1:$(call congress_port,29176)" "MYRIAD_BIND: $(LAN_IP):$(call congress_port,29175)" \
			"MYRIAD_EVIDENCE_ENGINE_URL: $(congress_engine_url)" "MYRIAD_EVIDENCE_CRAWLER_URL: http://127.0.0.1:$(call congress_port,29172)", \
			"MYRIAD_MAINTAINER_BIND: 0.0.0.0:29176" "host_ip: $(LAN_IP)" "host_ip: 127.0.0.1") \
		'MYRIAD_VERDICT_MIN_VOTES: "2"' "restart: always" \
		'MYRIAD_HOLDER_SILENCE_SECS: "$(CONGRESS_HOLDER_SILENCE)"' \
		$(if $(CONGRESS_ROOT),"MYRIAD_ROOT: $(CONGRESS_ROOT)",'MYRIAD_ROOT: ""') \
		$(if $(CONGRESS_ROOT),"MYRIAD_REVOCATIONS_URL: $(congress_engine_url)/revocations",'MYRIAD_REVOCATIONS_URL: ""') \
		"MYRIAD_MAINTAINER_NODE_KEY: $(or $(call pubkey,$(CONGRESS_KEY)),\"\")"; do \
		printf '%s\n' "$$filters" | grep -qF -- "$$wanted" \
			|| { echo "congress configuration: filters-1 lacks '$$wanted'" >&2; status=1; }; \
	done; \
	for wanted in 'MYRIAD_HOLDER_SILENCE_SECS: "$(CONGRESS_HOLDER_SILENCE)"' \
		$(if $(CONGRESS_ROOT),"MYRIAD_ROOT: $(CONGRESS_ROOT)",'MYRIAD_ROOT: ""'); do \
		printf '%s\n' "$$engine" | grep -qF -- "$$wanted" \
			|| { echo "congress configuration: engine-1 lacks '$$wanted'" >&2; status=1; }; \
	done; \
	$(if $(HOSTNET),\
		for svc in index-1 crawler-1 engine-1 filters-1 web-1; do \
			printf '%s\n' "$$config" | awk -v s="$$svc:" '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$1 == s) } keep' \
				| grep -qxF "    network_mode: host" || { echo "congress configuration: $$svc is not on the host network" >&2; status=1; }; \
		done; \
		for check in "index-1:MYRIAD_BIND: 127.0.0.1:$(call congress_port,29171)" "crawler-1:MYRIAD_BIND: 127.0.0.1:$(call congress_port,29172)" \
			"engine-1:MYRIAD_BIND: 127.0.0.1:$(call congress_port,29173)" "engine-1:MYRIAD_FEDERATION_BIND: $(LAN_IP):$(call congress_port,29174)" \
			"index-1:MYRIAD_ENGINE_URL: $(congress_engine_url)" "crawler-1:MYRIAD_ENGINE_URL: $(congress_engine_url)" \
			"crawler-1:MYRIAD_INDEX_URL: http://127.0.0.1:$(call congress_port,29171)" "engine-1:MYRIAD_INDEX_URL: http://127.0.0.1:$(call congress_port,29171)" \
			"engine-1:MYRIAD_CRAWLER_URL: http://127.0.0.1:$(call congress_port,29172)" "web-1:MYRIAD_ENGINE_URL: $(congress_engine_url)" \
			"web-1:MYRIAD_CRAWLER_URL: http://127.0.0.1:$(call congress_port,29172)" \
			"web-1:MYRIAD_BIND: $(if $(TLS_NAME),127.0.0.1,0.0.0.0):$(call congress_port,8080)" \
			$(if $(TLS_NAME),"web-1:MYRIAD_TRUSTED_PROXIES: 127.0.0.1",'web-1:MYRIAD_TRUSTED_PROXIES: ""'); do \
			block=$$(printf '%s\n' "$$config" | awk -v s="$${check%%:*}:" '/^[^ ]/ { keep = 0 } /^  [a-z0-9-]+:$$/ { keep = ($$1 == s) } keep'); \
			printf '%s\n' "$$block" | grep -qxF -- "      $${check#*:}" \
				|| { echo "congress configuration: $${check%%:*} lacks '$${check#*:}'" >&2; status=1; }; \
		done; \
		! printf '%s\n' "$$config" | grep -E '//(index|crawler|engine|filters|web)-1[:/]' \
			|| { echo "congress configuration names a compose service where the host network has none" >&2; status=1; }; \
		n=$$(printf '%s\n' "$$config" | grep -cE '_BIND: (0\.0\.0\.0|"?\[?::)'); \
		[ "$$n" = $(if $(TLS_NAME),0,1) ] || { echo "congress configuration: $$n listeners on every address instead of $(if $(TLS_NAME),0,1) (only the web may be on every address and not with TLS_NAME)" >&2; status=1; }; \
		) \
		for unwanted in MYRIAD_VOTES_PER_ISSUER $(if $(HOSTNET),,MYRIAD_EVIDENCE) MYRIAD_TAG_RATE_PER_IP MYRIAD_TESTBED; do \
		! printf '%s\n' "$$filters" | grep -F -- "$$unwanted" \
			|| { echo "congress configuration: filters-1 sets $$unwanted (the role file owns it)" >&2; status=1; }; \
	done; \
	[ "$(call filters_key,pi)" != "$(call filters_key,strong)" ] && [ "$(call filters_token,pi)" != "$(call filters_token,strong)" ] \
		|| { echo "the Pi's filters key and maintainer token must be files of their own" >&2; status=1; }; \
	if [ -s $(KEYS_DIR)/filters.pub ] && [ -s $(KEYS_DIR)/filters-pi.pub ]; then \
		[ "$$(cat $(KEYS_DIR)/filters.pub)" != "$$(cat $(KEYS_DIR)/filters-pi.pub)" ] \
			|| { echo "keys/filters-pi.pub equals keys/filters.pub: the Pi needs a filters key of its own" >&2; status=1; }; \
	fi; \
	if [ "$(ROLE)" = pi ]; then \
		plan=$$($(MAKE) --no-print-directory -n congress-node ROLE=pi $(if $(REHEARSAL),REHEARSAL=1) 2>&1 | grep -F -- 'cp /keys/') \
			|| { echo "congress-node's plan installs no key files" >&2; status=1; }; \
		for secret in node-1.key filters.key maintainer.token /keys/node-3.key; do \
			printf '%s\n' "$$plan" | grep -F -- "cp /keys/$${secret#/keys/} " \
				&& { echo "congress-node ROLE=pi installs the strong node's $$secret" >&2; status=1; }; \
		done; \
		for wanted in "cp /keys/node-2.key " "cp /keys/filters-pi.key " "cp /keys/maintainer-pi.token /data/maintainer.token"; do \
			[ "$$(printf '%s\n' "$$plan" | grep -cF -- "$$wanted")" -ge 1 ] \
				|| { echo "congress-node ROLE=pi does not install '$$wanted'" >&2; status=1; }; \
		done; \
		[ "$$(printf '%s\n' "$$plan" | grep -cF -- 'maintainer-pi.token /data/maintainer.token')" = 2 ] \
			|| { echo "the Pi's filters service and dashboard must both use maintainer-pi.token" >&2; status=1; }; \
	fi; \
	for unwanted in MYRIAD_TESTBED_CIDRS 10.99.1. 10.99.21. intranet MYRIAD_PRIVATE_SEEDS \
		MYRIAD_HOST_INTERVAL_MS config/congress/$(call other_role,$(ROLE)) \
		$(if $(REHEARSAL),,MYRIAD_LOCAL_CIDRS testbed 10.99.0.) MYRIAD_SCAN \
		$(if $(TLS_NAME),host_ip:\ 0.0.0.0,caddy MYRIAD_WEB_SECURE_COOKIE $(if $(HOSTNET),,network_mode)); do \
		! printf '%s\n' "$$config" | grep -F -- "$$unwanted" \
			|| { echo "congress configuration contains $$unwanted" >&2; status=1; }; \
	done; \
	[ $$status -eq 0 ] && echo "congress configuration ($(ROLE), project $(CONGRESS_PROJECT)):" \
		"$(if $(REHEARSAL),crawls the rehearsal testbed,no testbed), config/congress/$(ROLE) on all four services," \
		"$(if $(TLS_NAME),web $(call congress_port,8080) on 127.0.0.1 only behind Caddy for $(TLS_NAME) (secure cookie; trusted \
proxy $(if $(HOSTNET),127.0.0.1,10.99.$(CONGRESS_NET).1)),web $(call congress_port,8080) on every address; no Caddy)," \
		"federation $(call congress_port,29174) on $(LAN_IP), $(if $(HOSTNET),every service on the host network (internal ports on 127.0.0.1),node network 10.99.$(CONGRESS_NET).0/24), no scan;" \
		"filters-1 (holder $(if $(filter strong,$(ROLE)),1,2)) public on $(LAN_IP):$(call congress_port,29175) and maintainer on 127.0.0.1 only; \
verdict minimum 2 and evidence checks through engine-1 and crawler-1 from the role file; root $(or $(CONGRESS_ROOT),none); \
holder silence $(CONGRESS_HOLDER_SILENCE) s on engine-1 and filters-1; filters key and token $(call filters_key,$(ROLE))/$(call filters_token,$(ROLE))"; \
	exit $$status

##@ Data and tools

.PHONY: testbed-data search-quality semantic-model invites web-user filters-meta

# Wikipedia test hosts (D0104): pinned Kiwix files, unpacked by zimdump in a container,
# since Homebrew has no zim-tools, then sampled by the testbed.
# The dump stays in a named volume: on macOS's case-insensitive file system, titles differing only in
# case would overwrite each other, and zimdump aborts on some names. The sampler therefore runs in a
# container too and writes only its own output to the host.
export MYRIAD_TESTBED_DATA ?= $(CURDIR)/testbed-data
KIWIX_URL ?= https://download.kiwix.org/zim/wikipedia
ZIMDUMP_IMAGE ?= debian:trixie-slim
RUST_IMAGE ?= rust:1-slim-bookworm
WIKI_DUMP_VOLUME ?= myriad-wiki-dump
WIKI_LANGS := de fr en
ZIM_de := wikipedia_de_top_mini_2026-10.zim
ZIM_fr := wikipedia_fr_top_mini_2026-10.zim
ZIM_en := wikipedia_en_top_mini_2026-09.zim
SHA256_de := 4ce9bfd5140d811535c2f0d7bdc84b3dbb6d01d7a6f4f111d8d0f2e8e815bcef
SHA256_fr := a594af26ade685ada0ee8f954ec0c3f15af80afd3e2b5effe982380ffdd6afd6
SHA256_en := 9e75b5f03b4ff61864772d811bd9715c9cdc27a429229abb779aaa3cc3aa8e05
WIKI_ZIMS := $(foreach l,$(WIKI_LANGS),$(MYRIAD_TESTBED_DATA)/zim/$(ZIM_$(l)))
# Shinigami Eyes bloom filters, version 26101200, pinned by commit (D0063). Their data
# has no licence: they and everything derived from them stay in the git-ignored testbed-data/.
SHINIGAMI_URL ?= https://raw.githubusercontent.com/shinigami-eyes/dynamic-filters/c858a5b198ee0cf8f75b2eab0a69c985393ea894/bloomfilters
SHINIGAMI_FILES := bloomfilter_26101200_transphobic.dat bloomfilter_26101200_tfriendly.dat
SHA256_bloomfilter_26101200_transphobic.dat := a09c331bf18a8db647d68fe0562879440ac685dd981d60651f1113f9a7c8da60
SHA256_bloomfilter_26101200_tfriendly.dat := bdc2d35ce959843763f978452e2e22d8234337cab1456ea44123f0403400b4b0
SHINIGAMI_DATS := $(foreach f,$(SHINIGAMI_FILES),$(MYRIAD_TESTBED_DATA)/shinigami/$(f))

testbed-data: $(WIKI_ZIMS) $(SHINIGAMI_DATS) ## Download (about 563 MB once), verify, unpack and sample the Wikipedia test hosts, label them
	$(foreach f,$(SHINIGAMI_FILES),echo "$(SHA256_$(f))  $(MYRIAD_TESTBED_DATA)/shinigami/$(f)" | $(SHA256SUM) -c - &&) true
	$(foreach l,$(WIKI_LANGS),echo "$(SHA256_$(l))  $(MYRIAD_TESTBED_DATA)/zim/$(ZIM_$(l))" | $(SHA256SUM) -c - &&) true
	$(MAKE) --no-print-directory $(foreach l,$(WIKI_LANGS),$(MYRIAD_TESTBED_DATA)/dump/$(l).done \
		$(MYRIAD_TESTBED_DATA)/dump/$(l).main)
	rm -rf $(MYRIAD_TESTBED_DATA)/wikipedia && mkdir -p $(MYRIAD_TESTBED_DATA)/wikipedia
	$(DOCKER) run --rm -v $(WIKI_DUMP_VOLUME):/dump:ro -v "$(MYRIAD_TESTBED_DATA)/wikipedia":/out \
		-v "$(MYRIAD_TESTBED_DATA)/dump":/markers:ro \
		-v "$(CURDIR)":/src:ro -v myriad-cargo-registry:/usr/local/cargo/registry \
		-v myriad-wiki-target:/target -e CARGO_TARGET_DIR=/target -w /src $(RUST_IMAGE) sh -c \
		'cargo build --release --locked -p testbed --bin wiki-sample && \
		$(foreach l,$(WIKI_LANGS),/target/release/wiki-sample $(l) /dump/$(l) /out/$(l) "$$(cat /markers/$(l).main)" &&) true'
	$(CARGO) run -q --release -p testbed --bin shinigami-distill -- $(MYRIAD_TESTBED_DATA)/shinigami \
		$(MYRIAD_TESTBED_DATA)/wikipedia $(MYRIAD_TESTBED_DATA)/reference

# A failed, partial or corrupt download never lands under the final name, so a re-run fetches it
# again. The pinned sum is looked up by file name.
$(MYRIAD_TESTBED_DATA)/zim/%.zim:
	mkdir -p $(@D)
	curl -fL --retry 3 -o $@.part $(KIWIX_URL)/$*.zim
	echo "$(strip $(foreach l,$(WIKI_LANGS),$(if $(filter $*.zim,$(ZIM_$(l))),$(SHA256_$(l)))))  $@.part" | $(SHA256SUM) -c - \
		|| { rm -f $@.part; exit 1; }
	mv $@.part $@

$(MYRIAD_TESTBED_DATA)/shinigami/%.dat:
	mkdir -p $(@D)
	curl -fL --retry 3 -o $@.part $(SHINIGAMI_URL)/$*.dat
	echo "$(SHA256_$*.dat)  $@.part" | $(SHA256SUM) -c - || { rm -f $@.part; exit 1; }
	mv $@.part $@

# The marker lives on the host; after removing the volume, delete testbed-data/dump/ as well.
define zimdump_rule
$(MYRIAD_TESTBED_DATA)/dump/$(1).done: $(MYRIAD_TESTBED_DATA)/zim/$(ZIM_$(1))
	mkdir -p $$(@D)
	$(DOCKER) run --rm -v "$(MYRIAD_TESTBED_DATA)/zim":/zim:ro -v $(WIKI_DUMP_VOLUME):/dump $(ZIMDUMP_IMAGE) sh -c \
		'apt-get update -qq && apt-get install -y -qq --no-install-recommends zim-tools >/dev/null && \
		rm -rf /dump/$(1) && zimdump dump --dir=/dump/$(1) /zim/$(ZIM_$(1)) >/dev/null'
	touch $$@

# Path of the ZIM's main entry, Kiwix's start page, which the sampler skips (D0104).
$(MYRIAD_TESTBED_DATA)/dump/$(1).main: $(MYRIAD_TESTBED_DATA)/zim/$(ZIM_$(1))
	mkdir -p $$(@D)
	$(DOCKER) run --rm -v "$(MYRIAD_TESTBED_DATA)/zim":/zim:ro $(ZIMDUMP_IMAGE) sh -c \
		'apt-get update -qq && apt-get install -y -qq --no-install-recommends zim-tools >/dev/null && \
		zimdump info /zim/$(ZIM_$(1))' | sed -n 's/^main page: //p' > $$@.part
	test -s $$@.part || { rm -f $$@.part; echo "no main page in $(ZIM_$(1))" >&2; exit 1; }
	mv $$@.part $$@
endef
$(foreach l,$(WIKI_LANGS),$(eval $(call zimdump_rule,$(l))))

# Known-item measurement of the index's ranking (docs/design-ranking.md): the sampled Wikipedia
# pages extracted as the crawler ingests them (target/search-corpus), indexed in a temporary
# directory and searched by their titles. No containers; needs make testbed-data.
search-quality: ## Search every sampled Wikipedia title, report rank 1, top 10 and MRR (needs make testbed-data; no containers); SEMANTIC=1 adds the static-embedding comparison
	$(CARGO) test --release -p crawler --bin crawler search_corpus -- --ignored --nocapture
	$(CARGO) test --release -p index --bin index quality -- --ignored --nocapture
ifdef SEMANTIC
	@if [ -s "$(SEMANTIC_MODEL_DIR)/model.safetensors" ]; then \
		$(CARGO) build --release -p index && \
		MYRIAD_SEMANTIC_MODEL="$(abspath $(SEMANTIC_MODEL_DIR))" MYRIAD_INDEX_BIN="$(abspath $(RELEASE_DIR))/index" \
			$(CARGO) test --release -p testbed --test semantic_quality -- --ignored --nocapture; \
	else \
		echo "SEMANTIC=1 skipped: no model at $(SEMANTIC_MODEL_DIR); run make semantic-model"; \
	fi
endif

# The static model of docs/design-semantic-search.md stage 1 (MIT, 512 MB), pinned by SHA-256 and
# kept under testbed-data/, never in the repository or an image.
SEMANTIC_MODEL_DIR ?= testbed-data/models/potion-multilingual-128M
SEMANTIC_MODEL_URL ?= https://huggingface.co/minishlab/potion-multilingual-128M/resolve/main
SEMANTIC_MODEL_SHA256 = 14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397
SEMANTIC_TOKENIZER_SHA256 = 19f1909063da3cfe3bd83a782381f040dccea475f4816de11116444a73e1b6a1
semantic-model: ## Download the static embedding model for make search-quality SEMANTIC=1 into testbed-data/models/ (512 MB)
	mkdir -p $(SEMANTIC_MODEL_DIR)
	curl -fL -o $(SEMANTIC_MODEL_DIR)/model.safetensors.part $(SEMANTIC_MODEL_URL)/model.safetensors
	curl -fL -o $(SEMANTIC_MODEL_DIR)/tokenizer.json $(SEMANTIC_MODEL_URL)/tokenizer.json
	echo "$(SEMANTIC_MODEL_SHA256)  $(SEMANTIC_MODEL_DIR)/model.safetensors.part" | shasum -a 256 -c -
	echo "$(SEMANTIC_TOKENIZER_SHA256)  $(SEMANTIC_MODEL_DIR)/tokenizer.json" | shasum -a 256 -c -
	mv $(SEMANTIC_MODEL_DIR)/model.safetensors.part $(SEMANTIC_MODEL_DIR)/model.safetensors

# Printable invites (D0097, D0103): one slip per line, the node's web address and a code
# typed into the account page. The address is MYRIAD_PUBLIC_URL, else the LAN address of `make up-node`.
COUNT ?= 50
INVITE_NODE ?= 1
# ROLE=strong|pi (+ REHEARSAL=1, TLS_NAME, PORT_OFFSET as for congress-node) targets that congress node's project
# and web address instead; `exec` needs only the project name, so the overlays and their variables are not loaded.
# WHAT=live (project myriad-live) asks the live demo's engine; its web publishes 127.0.0.1:8080 only, so the
# default address is that and a warning says phones cannot use it. SYSTEMD=1 asks the installed engine through
# the `myriad-engine` wrapper, as root; the files are then handed to SUDO_USER.
INVITE_WHAT = $(if $(ROLE),congress,$(WHAT))
INVITE_PROJECT = $(if $(filter live,$(INVITE_WHAT)),$(LIVE_PROJECT),$(if $(filter congress,$(INVITE_WHAT)),$(CONGRESS_PROJECT),myriad))
PUBLIC_URL ?= $(if $(filter live,$(INVITE_WHAT)),$(or $(MYRIAD_PUBLIC_URL),http://$(if $(WEB_ON_LAN),$(LAN_IP),127.0.0.1):8080),$(if $(ROLE),$(if $(TLS_NAME),https://$(TLS_NAME)/,http://$(LAN_IP):$(call congress_port,8080)),$(or $(MYRIAD_PUBLIC_URL),http://$(LAN_IP):8080)))
INVITE_COMPOSE = $(COMPOSE)$(if $(filter live congress,$(INVITE_WHAT)), -p $(INVITE_PROJECT))
invite_engine = $(if $(SYSTEMD),$(BINDIR)/myriad-engine,$(INVITE_COMPOSE) exec -T engine-$(INVITE_NODE) engine)
invite_start = $(if $(filter live,$(INVITE_WHAT)),make live-demo,$(if $(filter congress,$(INVITE_WHAT)),make congress-node,make up-node or make up))
invites: ## Write COUNT invite codes of the running engine-INVITE_NODE to target/invites.txt (one slip per line with PUBLIC_URL) and printable QR cards to target/invites.html; WHAT=live (the live demo), ROLE=strong|pi [REHEARSAL=1] [TLS_NAME] (a congress node) or SYSTEMD=1 (the installed engine, as root)
	@case "$(INVITE_WHAT)" in nodes|live|congress) ;; *) echo "WHAT must be nodes, live or congress" >&2; exit 1;; esac
	@$(if $(SYSTEMD),[ "$$(id -u)" = 0 ] || { echo "make invites SYSTEMD=1 runs the installed myriad-engine as root: sudo make invites SYSTEMD=1" >&2; exit 1; })
	@$(if $(filter live,$(INVITE_WHAT)),$(if $(or $(filter command line,$(origin PUBLIC_URL)),$(WEB_ON_LAN),$(SYSTEMD)),:,echo "WARNING: the live web publishes 127.0.0.1:8080 only: phones cannot reach $(PUBLIC_URL) unless WEB_ON_LAN=1 or a proxy publishes the web; set PUBLIC_URL to that address" >&2))
	@mkdir -p target
	@$(invite_engine) invite --count $(COUNT) > target/invites.codes.tmp || \
		{ rm -f target/invites.codes.tmp; echo "$(if $(SYSTEMD),the installed engine did not answer (make install first; the wrapper is $(BINDIR)/myriad-engine),engine-$(INVITE_NODE) is not running in project $(INVITE_PROJECT) ($(invite_start) first))" >&2; exit 1; }
	@[ -s target/invites.codes.tmp ] || { rm -f target/invites.codes.tmp; echo "the engine gave no invite codes; the earlier target/invites.* stay" >&2; exit 1; }
	@awk -v url="$(PUBLIC_URL)" 'NF { print url "   " $$0 }' target/invites.codes.tmp > target/invites.txt.tmp || \
		{ rm -f target/invites.codes.tmp target/invites.txt.tmp; exit 1; }
	@$(invite_engine) invite-sheet "$(PUBLIC_URL)" < target/invites.codes.tmp > target/invites.html.tmp || \
		{ rm -f target/invites.codes.tmp target/invites.txt.tmp target/invites.html.tmp; echo "the sheet failed (an engine image from before invite-sheet needs a rebuild); the earlier target/invites.* stay" >&2; exit 1; }
	@mv target/invites.txt.tmp target/invites.txt && mv target/invites.html.tmp target/invites.html
	@rm -f target/invites.codes.tmp
	@$(if $(SYSTEMD),if [ -n "$$SUDO_USER" ]; then chown "$$SUDO_USER" target/invites.txt target/invites.html; \
		echo "target/invites.* now belong to $$SUDO_USER"; fi)
	@echo "$$(wc -l < target/invites.txt | tr -d ' ') invites in target/invites.txt and the printable cards in target/invites.html"

# The password is made here and printed once; Caddy stores only its bcrypt hash.
web-user: ## Create a web UI login of a hosted node (LOGIN=name) with a new password, printed once; reloads a running Caddy
	@case "$(LOGIN)" in ''|*[!A-Za-z0-9_-]*) echo "LOGIN must be letters, digits, - or _" >&2; exit 1;; esac
	@! grep -q "^$(LOGIN) " "$(WEB_USERS)" 2>/dev/null || \
		{ echo "login $(LOGIN) exists; delete its line in $(WEB_USERS) first" >&2; exit 1; }
	@mkdir -p "$(dir $(WEB_USERS))"
	@password=$$(head -c 18 /dev/urandom | base64 | tr '+/' '-_'); \
	hash=$$($(DOCKER) run --rm $(CADDY_IMAGE) caddy hash-password --plaintext "$$password") && [ -n "$$hash" ] \
		|| { echo "caddy hash-password failed" >&2; exit 1; }; \
	( umask 077; echo "$(LOGIN) $$hash" >> "$(WEB_USERS)" ); \
	echo "Login $(LOGIN), password $$password (shown once; hand it over privately)"
	@$(DOCKER) exec myriad-caddy-1 caddy reload --config /etc/caddy/Caddyfile 2>/dev/null \
		&& echo "Caddy reloaded" || echo "Caddy is not running; the login applies at the next make up-hosted"

# Applies a filter metadata file, the format MYRIAD_FILTERS_META reads, to a running filters service through
# its maintainer API: titles, descriptions, criteria and tones change without a rebuild
# or a new store, which the file alone only seeds. Filters not in the file stay as they are. Needs curl
# and jq; the token from keys/ goes to curl in a private header file, not on its command line.
FILTERS_META ?= config/filters-meta.json
FILTERS_MAINTAINER ?= http://127.0.0.1:29176
filters-meta: ## Apply FILTERS_META (config/filters-meta.json) to the running filters service at FILTERS_MAINTAINER (needs jq)
	@command -v jq >/dev/null || { echo "make filters-meta needs jq" >&2; exit 1; }
	@jq -e 'type == "array" and all(.[]; .name | type == "string")' "$(FILTERS_META)" >/dev/null \
		|| { echo "$(FILTERS_META) is no array of entries with a name" >&2; exit 1; }
	@headers=$$(umask 077; mktemp) && trap 'rm -f "$$headers"' EXIT && \
	printf 'Authorization: Bearer %s\n' "$$(cat "$(KEYS_DIR)/maintainer.token")" > "$$headers" && \
	jq -c '.[]' "$(FILTERS_META)" | while read -r entry; do \
		name=$$(printf '%s' "$$entry" | jq -r .name); \
		code=$$(printf '%s' "$$entry" | jq -c 'del(.name)' | curl -s -o /dev/null -w '%{http_code}' -X PUT \
			-H @"$$headers" -H 'Content-Type: application/json' --data-binary @- \
			"$(FILTERS_MAINTAINER)/filters/$$name/meta"); \
		case "$$code" in 204) echo "$$name: updated";; \
			*) echo "$$name: HTTP $$code (404: no such filter; 400: a value too long or an unknown tone)" >&2; exit 1;; esac; \
	done

##@ Install on Linux (no containers)

# One node as systemd services (docs/operator.md "Linux install"): the units in systemd/, the
# default configuration in /etc/myriad, data in /var/lib/myriad/<service>, run by the system user
# myriad. `make release` as yourself, then `sudo make install`; DESTDIR=dir stages the files
# without touching the system or running anything.
INSTALL_SERVICES := index crawler engine web filters
PREFIX ?= /usr/local
LIBEXECDIR ?= $(PREFIX)/libexec/myriad
BINDIR ?= $(PREFIX)/bin
UNITDIR ?= /etc/systemd/system
SYSUSERSDIR ?= /etc/sysusers.d
RELEASE_DIR ?= $(if $(CARGO_TARGET_DIR),$(CARGO_TARGET_DIR),target)/release
# The arm64 cross-build for the Pi's systemd install: built in the
# Debian of the Pi OS generation, so the binaries' glibc is no newer than the Pi's.
ARM64_TARGET := aarch64-unknown-linux-gnu
ARM64_IMAGE := debian:bookworm-slim
ARM64_DIR := target/arm64
DESTDIR ?=
PURGE ?=
INSTALL_STAGE := $(CURDIR)/target/install-stage
INSTALL_KEYS := $(CURDIR)/target/install-stage-keys
# Units and the engine wrapper name the binaries' directory through this placeholder.
render = sed 's|@LIBEXECDIR@|$(LIBEXECDIR)|g' $(1) > $(2)

# ROLE=pi|strong makes the install a congress node (docs/operator.md "Congress nodes on systemd"):
# the role's files from config/congress/$(ROLE) as /etc/myriad/<service>.toml, the site's values in
# /etc/myriad/<service>.env (an EnvironmentFile added by a drop-in, role.conf), the role's keys from
# keys/, all five services enabled, and with TLS_NAME a Caddyfile for the distribution's caddy.
# The services share the host's network, so the listeners are those of HOSTNET=1: internal ports on
# 127.0.0.1, federation and filters on LAN_IP, the web on every address or, behind Caddy, 127.0.0.1.
# Each word is NAME=value or NAME=@VAR, the value of VAR in CONGRESS_ENV (what `make congress-node`
# passes to compose), so the two read the site's values from the same variables; an empty value is
# left out. The values that are not the site's come from the units' fixed ports, and the polls are the
# compose services' (docker-compose.yml, compose/congress.yml).
congress_env_index = MYRIAD_FILTER_POLL_SECS=5 RUST_LOG=@RUST_LOG
congress_env_crawler = MYRIAD_FILTER_POLL_SECS=5 MYRIAD_INDEX_URL=http://127.0.0.1:29171 \
	MYRIAD_SEEDS=@MYRIAD_LIVE_SEEDS MYRIAD_CRAWLER_CONTACT=@MYRIAD_CRAWLER_CONTACT \
	MYRIAD_ALLOW_CIDRS=@MYRIAD_ALLOW_CIDRS MYRIAD_ALLOW_HOSTS=@MYRIAD_ALLOW_HOSTS \
	MYRIAD_DENY_CIDRS=@MYRIAD_DENY_CIDRS MYRIAD_BANDWIDTH_KBPS=@MYRIAD_BANDWIDTH_KBPS \
	MYRIAD_MAX_DEPTH=@MYRIAD_MAX_DEPTH MYRIAD_MAX_PAGES_PER_HOST=@MYRIAD_MAX_PAGES_PER_HOST \
	MYRIAD_MAX_PAGES_PER_DOMAIN=@MYRIAD_MAX_PAGES_PER_DOMAIN MYRIAD_REVISIT_INTERVAL_S=@MYRIAD_REVISIT_INTERVAL_S \
	RUST_LOG=@RUST_LOG
congress_env_engine = MYRIAD_REQUIRE_PROXY=true MYRIAD_INTERNAL_CLIENTS=127.0.0.1 MYRIAD_INDEX_URL=http://127.0.0.1:29171 MYRIAD_CRAWLER_URL=http://127.0.0.1:29172 \
	MYRIAD_FEDERATION_BIND=127.0.0.1:29174 MYRIAD_PEERS=@MYRIAD_PEERS MYRIAD_ROOT=@MYRIAD_ROOT \
	MYRIAD_HOLDER_SILENCE_SECS=@HOLDER_SILENCE_SECS MYRIAD_SUBSCRIPTIONS=@MYRIAD_LIVE_SUBSCRIPTIONS \
	MYRIAD_HOSTED_FILTERS_URL=@MYRIAD_LIVE_HOSTED_FILTERS_URL MYRIAD_PUBLIC_FILTERS_URL=@CONGRESS_PUBLIC_FILTERS_URL \
	MYRIAD_SUBSCRIPTION_POLL_SECS=5 MYRIAD_ROOT_POLL_SECS=5 RUST_LOG=@RUST_LOG
congress_env_filters = MYRIAD_REQUIRE_PROXY=true MYRIAD_INTERNAL_CLIENTS=127.0.0.1 MYRIAD_BIND=127.0.0.1:29175 MYRIAD_MAINTAINER_BIND=127.0.0.1:29176 MYRIAD_TRUSTED_PROXIES=127.0.0.1 \
	MYRIAD_EVIDENCE_ENGINE_URL=http://127.0.0.1:29173 MYRIAD_EVIDENCE_CRAWLER_URL=http://127.0.0.1:29172 MYRIAD_INDEX_URL=http://127.0.0.1:29171 \
	MYRIAD_PEERS=@MYRIAD_PEERS MYRIAD_ROOT=@MYRIAD_ROOT MYRIAD_REVOCATIONS_URL=@CONGRESS_REVOCATIONS_URL \
	MYRIAD_HOLDER_SILENCE_SECS=@HOLDER_SILENCE_SECS MYRIAD_MAINTAINER_NODE_KEY=@MYRIAD_NODE_KEY_1 \
	MYRIAD_TAG_PROBATION_DAYS=$(or $(PROBATION_DAYS),7) MYRIAD_RELEASE_INTERVAL_SECS=$(RELEASE_INTERVAL_SECS) \
	MYRIAD_ROOT_POLL_SECS=5 MYRIAD_FILTERS_META=/etc/myriad/filters-meta.json RUST_LOG=@RUST_LOG
congress_env_web = MYRIAD_REQUIRE_PROXY=true MYRIAD_INTERNAL_CLIENTS=127.0.0.1 MYRIAD_BIND=$(congress_web_bind):8080 MYRIAD_ENGINE_URL=http://127.0.0.1:29173 \
	MYRIAD_CRAWLER_URL=http://127.0.0.1:29172 MYRIAD_WEB_HOSTS=@MYRIAD_WEB_HOSTS MYRIAD_PUBLIC_URL=@MYRIAD_PUBLIC_URL \
	MYRIAD_TRUSTED_PROXIES=$(congress_web_trusted) MYRIAD_WEB_SECURE_COOKIE=$(if $(TLS_NAME),true) \
	MYRIAD_TAG_PROBATION_DAYS=$(or $(PROBATION_DAYS),7) MYRIAD_FILTERS_MAINTAINER_URL=@CONGRESS_FILTERS_MAINTAINER_URL \
	MYRIAD_MAINTAINER_TOKEN_FILE=/var/lib/myriad/web/maintainer.token MYRIAD_PROJECT_URL=@MYRIAD_PROJECT_URL \
	MYRIAD_OPERATOR_CONTACT=@MYRIAD_OPERATOR_CONTACT RUST_LOG=@RUST_LOG

# What the congress role needs before anything is written: the site's values, a name Caddy can use,
# the fixed ports, and the keys (the Pi's set is checked as `congress-node` checks it).
define install_role_check
$(congress_required); \
[ -f config/congress/$(ROLE)/filters.toml ] || { echo "config/congress/$(ROLE)/filters.toml is missing" >&2; exit 1; }; \
[ -z "$(REHEARSAL)" ] && [ "$(PORT_OFFSET)" = 0 ] \
	|| { echo "make install ROLE=... has no REHEARSAL and no PORT_OFFSET: the units' ports are fixed" >&2; exit 1; }; \
[ -z "$(TLS_NAME)" ] || printf '%s' "$(TLS_NAME)" | grep -qE '^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$$' \
	|| { echo "TLS_NAME is a DNS name" >&2; exit 1; }; \
for url in "$(firstword $(PEER))" "$(firstword $(ROOT))" "$(STRONG_FILTERS_URL)"; do \
	case "$$url" in "") ;; $(if $(TLS_NAME),https,http)://*) ;; \
	*) echo "$$url: every exposed port is behind Caddy, so the other node's URLs are $(if $(TLS_NAME),https://$(TLS_NAME)-style (https),http://<LAN address> (plain http, PLAIN_LAN=1 on both nodes))" >&2; exit 1;; esac; done; \
$(if $(filter pi,$(ROLE)),$(MAKE) --no-print-directory congress-keys-check-pi, \
for f in node-$(CONGRESS_KEY).key node-$(CONGRESS_KEY).pub filters.key filters.pub maintainer.token; do [ -s "$(KEYS_DIR)/$$f" ] \
	|| { echo "$(KEYS_DIR)/$$f is missing: run make congress-keys as yourself first" >&2; exit 1; }; done)
endef

.PHONY: release release-arm64 install uninstall install-check _install-role _install-check-stage

# Installs what ROLE adds, after the user myriad exists (install runs systemd-sysusers first). Run by
# `install`, never by hand: HOSTNET is set here so the helpers give the host network's URLs.
_install-role: HOSTNET := 1
_install-role: FRONTED := 1
_install-role:
	@set -e; \
	etc="$(DESTDIR)/etc/myriad"; lib="$(DESTDIR)/var/lib/myriad"; unitd="$(DESTDIR)$(UNITDIR)"; \
	own="$(if $(DESTDIR),,-o myriad -g myriad)"; \
	vars=$$(env -i $(CONGRESS_ENV) env); \
	trap 'rm -f "$$etc"/*.env.tmp' EXIT; \
	render() { \
		svc=$$1; shift; \
		{ echo "# Written by make install ROLE=$(ROLE) (myriad-$$svc.service's EnvironmentFile): the site's values, rewritten by every install."; \
		for word; do \
			name=$${word%%=*}; value=$${word#*=}; \
			case "$$value" in @*) value=$$(printf '%s\n' "$$vars" | sed -n "s/^$${value#@}=//p");; esac; \
			case "$$value" in *'"'*|*'\'*) echo "$$name: a quote or backslash cannot go into an environment file" >&2; exit 1;; esac; \
			[ -z "$$value" ] || printf '%s="%s"\n' "$$name" "$$value"; \
		done; } > "$$etc/$$svc.env.tmp"; \
		chmod 0644 "$$etc/$$svc.env.tmp"; mv "$$etc/$$svc.env.tmp" "$$etc/$$svc.env"; \
	}; \
	render index $(congress_env_index); \
	render crawler $(congress_env_crawler); \
	render engine $(congress_env_engine); \
	render filters $(congress_env_filters); \
	render web $(congress_env_web); \
	for s in $(INSTALL_SERVICES); do \
		install -d -m 0755 "$$unitd/myriad-$$s.service.d"; \
		printf '%s\n' "# Written by make install ROLE=$(ROLE). No start limit: an unattended node keeps trying." \
			"[Unit]" "StartLimitIntervalSec=0" "" "[Service]" "EnvironmentFile=/etc/myriad/$$s.env" \
			> "$$unitd/myriad-$$s.service.d/role.conf"; \
		chmod 0644 "$$unitd/myriad-$$s.service.d/role.conf"; \
		install $$own -d -m 0700 "$$lib/$$s"; \
	done; \
	[ ! -e "$$etc/filters-meta.json" ] || cmp -s config/filters-meta.live.json "$$etc/filters-meta.json" \
		|| cp -p "$$etc/filters-meta.json" "$$etc/filters-meta.json.old"; \
	install -m 0644 config/filters-meta.live.json "$$etc/filters-meta.json"; \
	key() { \
		[ -s "$(KEYS_DIR)/$$1" ] || { echo "$(KEYS_DIR)/$$1 is missing" >&2; exit 1; }; \
		if [ ! -e "$$2" ]; then install $$own -m 0600 "$(KEYS_DIR)/$$1" "$$2"; echo "installed $${2#$(DESTDIR)} from keys/$$1"; \
		elif cmp -s "$(KEYS_DIR)/$$1" "$$2"; then echo "kept $${2#$(DESTDIR)} (equals keys/$$1)"; \
		else echo "WARNING: kept $${2#$(DESTDIR)}, which differs from keys/$$1 (a key from an earlier install; delete it to use keys/'s)" >&2; fi; \
	}; \
	key node-$(CONGRESS_KEY).key "$$lib/engine/node.key"; \
	[ -e "$$lib/engine/node.pub" ] || install -m 0644 "$(KEYS_DIR)/node-$(CONGRESS_KEY).pub" "$$lib/engine/node.pub"; \
	key $(call filters_key,$(ROLE)).key "$$lib/filters/filters.key"; \
	key $(call filters_token,$(ROLE)) "$$lib/filters/maintainer.token"; \
	key $(call filters_token,$(ROLE)) "$$lib/web/maintainer.token"; \
	install -m 0644 config/congress/$(ROLE)-host/nftables.conf "$$etc/nftables.conf"; \
	{ echo "# Written by make install ROLE=$(ROLE) from docker/Caddyfile.congress-fronted for $(congress_site)."; \
		sed -e 's|@CONGRESS_WEB_SITE@|$(congress_site)|g' -e 's|@LAN_IP@|$(LAN_IP)|g' docker/Caddyfile.congress-fronted; } > "$$etc/Caddyfile"; \
	chmod 0644 "$$etc/Caddyfile"; \
	[ -n "$(DESTDIR)" ] || { \
		echo; echo "Role $(ROLE): site values in /etc/myriad/*.env, role settings in /etc/myriad/*.toml, keys in /var/lib/myriad."; \
		if command -v caddy >/dev/null && [ -d /etc/caddy ]; then \
			dst=/etc/caddy/Caddyfile; \
			if [ -e $$dst ] && ! grep -q 'from docker/Caddyfile.congress' $$dst && [ ! -e $$dst.pre-myriad ]; then cp -p $$dst $$dst.pre-myriad; fi; \
			install -m 0644 "$$etc/Caddyfile" $$dst; \
			echo "Caddy: $$dst written; the package's file is kept as $$dst.pre-myriad. The admin API is off:"; \
			echo "  systemctl enable caddy; systemctl restart caddy     (reload does not work)"; \
			$(if $(TLS_NAME),echo "  $(TLS_NAME) must resolve to this host and ports 80 and 443 be open (Let's Encrypt)";,echo "  plain HTTP for a private network: the web at $(congress_site)/";) \
		else \
			echo "Caddy is not installed, and every exposed port goes through it. Run: apt install caddy; then:"; \
			echo "  install -m 0644 /etc/myriad/Caddyfile /etc/caddy/Caddyfile && systemctl enable caddy && systemctl restart caddy"; \
		fi; \
		echo "Firewall (not loaded): /etc/myriad/nftables.conf allows inbound 22 80 443 29174 29175 only and flushes the ruleset."; \
		! command -v nft >/dev/null || nft -c -f /etc/myriad/nftables.conf || echo "WARNING: nft refuses /etc/myriad/nftables.conf" >&2; \
		echo "  Load it from a session you can lose: nft -f /etc/myriad/nftables.conf"; \
		echo "  Keep it across reboots: cp /etc/myriad/nftables.conf /etc/nftables.conf; systemctl enable nftables"; \
	}

install: FRONTED := $(if $(ROLE),1)

release: ## Release build of the five services that `make install` copies (run as yourself, not root)
	$(CARGO) build --release --locked $(foreach s,$(INSTALL_SERVICES),-p $(s))

# The arm64 binaries for the Pi's systemd install, cross-built in a pinned Debian bookworm container,
# the generation of Raspberry Pi OS the Pi runs, so the binaries' glibc is no newer than the Pi's
# (D0116). gcc-aarch64 compiles the C the services carry (bundled SQLite, zstd, aws-lc-sys's cmake
# build); the host gcc links the Rust build scripts, and make and perl drive cmake's generator and
# assembly generation. Everything else is Rust. The binaries land beside the tarball, so the Pi
# installs them with RELEASE_DIR=target/arm64 make install (run elsewhere: copy the directory or the
# tarball).
release-arm64: ## Cross-build the five services' arm64 binaries into target/arm64/ and myriad-arm64.tar.gz (what the Pi installs instead of building itself)
	@mkdir -p $(ARM64_DIR)
	$(DOCKER) run --rm -e REVISION=$(REVISION) -e CARGO_TERM_COLOR=always \
		-v "$(CURDIR)":/src:ro -v "$(CURDIR)/$(ARM64_DIR)":/out -w /src $(ARM64_IMAGE) \
		sh -eu -c '\
		apt-get update -qq && apt-get install -y -qq --no-install-recommends \
			ca-certificates cmake curl gcc gcc-aarch64-linux-gnu libc6-dev \
			libc6-dev-arm64-cross make perl xz-utils && \
		curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable && \
		. "$$HOME/.cargo/env" && rustup target add $(ARM64_TARGET) && \
		CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
		CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
		CARGO_TARGET_DIR=/out/target \
		cargo build --release --locked --target $(ARM64_TARGET) $(foreach s,$(INSTALL_SERVICES),-p $(s)) && \
		for s in $(INSTALL_SERVICES); do cp /out/target/$(ARM64_TARGET)/release/$$s /out/ || exit 1; done && \
		tar -C /out -czf /out/myriad-arm64.tar.gz $(INSTALL_SERVICES) && \
		(cd /out && sha256sum myriad-arm64.tar.gz > myriad-arm64.tar.gz.sha256) && \
		echo "arm64 binaries, revision $$REVISION: $(ARM64_DIR)/myriad-arm64.tar.gz"'

install: ## Install one node as systemd services (run as root; DESTDIR=dir stages only); nothing is started; ROLE=pi|strong makes it a congress node: that role's files and keys, the site's values as for congress-node (docs/operator.md)
	$(if $(ROLE),@$(install_role_check))
	@for s in $(INSTALL_SERVICES); do [ -x "$(RELEASE_DIR)/$$s" ] \
		|| { echo "$(RELEASE_DIR)/$$s is missing: run make release first, as yourself" >&2; exit 1; }; done
	@[ -n "$(DESTDIR)" ] || { [ "$$(uname -s)" = Linux ] && command -v systemctl >/dev/null; } \
		|| { echo "make install needs Linux with systemd; stage with DESTDIR=dir elsewhere" >&2; exit 1; }
	@[ -n "$(DESTDIR)" ] || [ "$$(id -u)" = 0 ] \
		|| { echo "make install writes /etc, $(PREFIX) and /var/lib: run it as root (sudo make install)" >&2; exit 1; }
	install -d -m 0755 "$(DESTDIR)$(LIBEXECDIR)" "$(DESTDIR)$(BINDIR)" "$(DESTDIR)$(UNITDIR)" \
		"$(DESTDIR)$(SYSUSERSDIR)" "$(DESTDIR)/etc/myriad" "$(DESTDIR)/var/lib/myriad"
	@for s in $(INSTALL_SERVICES); do \
		install -m 0755 "$(RELEASE_DIR)/$$s" "$(DESTDIR)$(LIBEXECDIR)/$$s" || exit 1; \
		$(call render,systemd/myriad-$$s.service,"$(DESTDIR)$(UNITDIR)/myriad-$$s.service") || exit 1; \
		chmod 0644 "$(DESTDIR)$(UNITDIR)/myriad-$$s.service"; \
		$(if $(ROLE),\
		toml="$(DESTDIR)/etc/myriad/$$s.toml"; src="config/congress/$(ROLE)/$$s.toml"; \
		if [ -e "$$toml" ] && ! cmp -s "$$src" "$$toml"; then \
			cp -p "$$toml" "$$toml.old"; echo "replaced /etc/myriad/$$s.toml by $$src (the earlier file is $$s.toml.old)"; fi; \
		install -m 0644 "$$src" "$$toml" || exit 1;, \
		if [ -e "$(DESTDIR)/etc/myriad/$$s.toml" ]; then \
			echo "kept /etc/myriad/$$s.toml (after an upgrade, compare it with config/$$s.toml)"; \
		else install -m 0644 "config/$$s.toml" "$(DESTDIR)/etc/myriad/$$s.toml" || exit 1; fi;) \
	done
	$(call render,systemd/myriad-engine.in,"$(DESTDIR)$(BINDIR)/myriad-engine")
	chmod 0755 "$(DESTDIR)$(BINDIR)/myriad-engine"
	install -m 0644 systemd/myriad.target "$(DESTDIR)$(UNITDIR)/myriad.target"
	install -m 0644 systemd/sysusers.conf "$(DESTDIR)$(SYSUSERSDIR)/myriad.conf"
	@if [ -z "$(DESTDIR)" ]; then \
		set -e; \
		systemd-sysusers "$(SYSUSERSDIR)/myriad.conf"; \
		for s in $(INSTALL_SERVICES); do install -d -o myriad -g myriad -m 0700 "/var/lib/myriad/$$s"; done; \
	fi
	$(if $(ROLE),@$(MAKE) --no-print-directory _install-role)
	@if [ -z "$(DESTDIR)" ]; then \
		set -e; \
		engine_dir=/var/lib/myriad/engine; \
		if [ ! -e "$$engine_dir/node.key" ]; then \
			runuser -u myriad -- "$(LIBEXECDIR)/engine" keygen "$$engine_dir/node.key" > "$$engine_dir/node.pub.tmp" \
				|| { rm -f "$$engine_dir/node.pub.tmp"; exit 1; }; \
			mv "$$engine_dir/node.pub.tmp" "$$engine_dir/node.pub"; chmod 0644 "$$engine_dir/node.pub"; \
		fi; \
		systemctl daemon-reload; \
		systemctl enable myriad.target $(foreach s,index crawler engine web$(if $(ROLE), filters),myriad-$(s).service); \
		echo; echo "Node public key (peers pin it): $$(cat $$engine_dir/node.pub)"; \
		$(if $(ROLE),\
		echo "Nothing is started. Start the node and check it (as root: the check reads keys and settings):"; \
		echo "  systemctl start myriad.target"; \
		echo "  make congress-preflight ROLE=$(ROLE)$(if $(TLS_NAME), TLS_NAME=$(TLS_NAME)) LAN_IP=$(LAN_IP)"; \
		echo "PEER for the other congress node:"; echo "  $(congress_site):29174 high $$(cat $$engine_dir/node.pub)";, \
		echo "Nothing is started. Set the crawler's seeds in /etc/myriad/crawler.toml, then:"; \
		echo "  systemctl start myriad.target     (optional filters service: systemctl enable --now myriad-filters)";) \
	fi

uninstall: ## Remove the installed binaries, units and wrapper; config and data stay unless PURGE=1 (also /etc/myriad, /var/lib/myriad, user myriad)
	@[ -n "$(DESTDIR)" ] || [ "$$(id -u)" = 0 ] \
		|| { echo "make uninstall changes /etc, $(PREFIX) and /var/lib: run it as root (sudo make uninstall)" >&2; exit 1; }
	@if [ -z "$(DESTDIR)" ] && command -v systemctl >/dev/null; then \
		systemctl disable --now myriad.target $(foreach s,$(INSTALL_SERVICES),myriad-$(s).service) 2>/dev/null || true; \
	fi
	rm -f $(foreach s,$(INSTALL_SERVICES),"$(DESTDIR)$(UNITDIR)/myriad-$(s).service" "$(DESTDIR)$(LIBEXECDIR)/$(s)") \
		"$(DESTDIR)$(UNITDIR)/myriad.target" "$(DESTDIR)$(SYSUSERSDIR)/myriad.conf" "$(DESTDIR)$(BINDIR)/myriad-engine"
	@# An install from before the lists service became the filters service left myriad-lists.service,
	@# its binary and its drop-in directory; they go too (rm -f and rm -rf: absent is fine).
	@if [ -z "$(DESTDIR)" ] && command -v systemctl >/dev/null; then systemctl disable --now myriad-lists.service 2>/dev/null || true; fi
	@if [ -e "$(DESTDIR)$(UNITDIR)/myriad-lists.service" ] || [ -d "$(DESTDIR)$(UNITDIR)/myriad-lists.service.d" ]; then \
		echo "removing myriad-lists.service (and its drop-ins) left by an install from before the rename to filters"; fi
	rm -f "$(DESTDIR)$(UNITDIR)/myriad-lists.service" "$(DESTDIR)$(LIBEXECDIR)/lists"
	rm -rf "$(DESTDIR)$(UNITDIR)/myriad-lists.service.d"
	-rmdir "$(DESTDIR)$(LIBEXECDIR)"
	@# A congress role's drop-ins; a drop-in of the operator's own (systemctl edit) keeps its directory.
	rm -f $(foreach s,$(INSTALL_SERVICES),"$(DESTDIR)$(UNITDIR)/myriad-$(s).service.d/role.conf")
	-rmdir $(foreach s,$(INSTALL_SERVICES),"$(DESTDIR)$(UNITDIR)/myriad-$(s).service.d") 2>/dev/null
	@# The Caddyfile this install wrote goes back to the package's, if it was kept.
	@if [ -z "$(DESTDIR)" ] && grep -qs 'from docker/Caddyfile.congress' /etc/caddy/Caddyfile; then \
		if [ -e /etc/caddy/Caddyfile.pre-myriad ]; then mv /etc/caddy/Caddyfile.pre-myriad /etc/caddy/Caddyfile; \
			echo "restored /etc/caddy/Caddyfile; systemctl restart caddy"; \
		else echo "left /etc/caddy/Caddyfile, which is this install's, with no earlier file to restore: edit or remove it"; fi; \
	fi
	@if [ -z "$(DESTDIR)" ] && command -v systemctl >/dev/null; then systemctl daemon-reload; fi
	@if [ "$(PURGE)" = 1 ]; then \
		rm -rf "$(DESTDIR)/etc/myriad" "$(DESTDIR)/var/lib/myriad"; \
		[ -n "$(DESTDIR)" ] || userdel myriad 2>/dev/null || true; \
		echo "purged /etc/myriad, /var/lib/myriad (indexes, node key) and the myriad user"; \
	else \
		echo "kept /etc/myriad and /var/lib/myriad (indexes, node key) and the myriad user; PURGE=1 removes them"; \
	fi

# With ROLE the role is staged plain and with TLS (a given TLS_NAME or PLAIN_LAN=1 checks that one),
# from throwaway keys of both roles and example site values for what is not given.
install_check_modes = $(if $(TLS_NAME),TLS_NAME=$(TLS_NAME),$(if $(PLAIN_LAN),PLAIN_LAN=1,PLAIN_LAN=1 TLS_NAME=congress.example.org))
install_check_values = SEEDS="$(or $(SEEDS),https://events.example/)" CONTACT="$(or $(CONTACT),https://contact.example/)" \
	ALLOW_CIDRS="$(or $(ALLOW_CIDRS),151.216.0.0/16)" \
	LAN_IP="$(if $(filter command line,$(origin LAN_IP)),$(LAN_IP),192.0.2.10)" KEYS_DIR="$(INSTALL_KEYS)"
# The other node, reached through its Caddy: its name over https with TLS, else its LAN address.
install-check: ## Stage `make install` under target/install-stage and check the staged files; ROLE=pi|strong stages the congress role plain and with TLS, from throwaway keys; no root, no systemd (needs make release)
	@$(if $(ROLE),$(congress_role); for mode in $(install_check_modes); do \
		peer='$(PEER)'; if [ -n "$$peer" ]; then :; elif [ "$${mode%%=*}" = TLS_NAME ]; then peer='https://peer.example.org:29174 high examplekey'; \
			else peer='http://192.0.2.20:29174 high examplekey'; fi; \
		$(MAKE) --no-print-directory _install-check-stage ROLE=$(ROLE) $(install_check_values) PEER="$$peer" $$mode || exit 1; done, \
		$(MAKE) --no-print-directory _install-check-stage)

# What a staged congress role must hold (see install_role_check and _install-role). A failed
# assertion is named and the run fails at the end.
# Shell function for the checks of `MYRIAD_INTERNAL_CLIENTS`: `bad_internal list "bad addresses" "what they are"`
# prints why the list is refused (a range, the unspecified address, or a listed bad address), nothing when fine.
internal_clients_bad = bad_internal() { for a in $$(printf '%s' "$$1" | tr ',' ' '); do case "$$a" in */*) echo "$$a is a range, only exact addresses"; return;; 0.0.0.0|::) echo "$$a is the unspecified address"; return;; esac; for o in $$2; do [ "$$a" != "$$o" ] || { echo "$$a is $$3"; return; }; done; done; };

define install_role_assertions
s="$(INSTALL_STAGE)"; etc="$$s/etc/myriad"; lib="$$s/var/lib/myriad"; unitd="$$s$(UNITDIR)"; bad=0; \
no() { echo "install-check $(ROLE): $$*" >&2; bad=1; }; \
has() { grep -qxF -- "$$2" "$$etc/$$1.env" || no "$$1.env lacks the line '$$2'"; }; \
lacks() { ! grep -q "^$$2=" "$$etc/$$1.env" || no "$$1.env sets $$2"; }; \
bind() { v=$$(sed -n "s/^$$2=\"\(.*\)\"$$/\1/p" "$$etc/$$1.env"); \
	[ -n "$$v" ] || v=$$(sed -n "s/^Environment=$$2=//p" "$$unitd/myriad-$$1.service"); printf '%s' "$$v"; }; \
want() { [ "$$(bind "$$1" "$$2")" = "$$3" ] || no "$$1's $$2 is '$$(bind "$$1" "$$2")', not '$$3'"; }; \
for svc in $(INSTALL_SERVICES); do \
	cmp -s config/congress/$(ROLE)/$$svc.toml "$$etc/$$svc.toml" || no "$$svc.toml is not config/congress/$(ROLE)/$$svc.toml"; \
	[ -s "$$etc/$$svc.env" ] || no "$$svc.env is missing or empty"; \
	grep -qxF "EnvironmentFile=/etc/myriad/$$svc.env" "$$unitd/myriad-$$svc.service.d/role.conf" || no "myriad-$$svc.service has no drop-in for $$svc.env"; \
	grep -q '^Environment=MYRIAD_DATA_DIR=' "$$unitd/myriad-$$svc.service" && ! grep -q '^MYRIAD_DATA_DIR=' "$$etc/$$svc.env" || no "$$svc's data directory is not the unit's"; \
done; \
$(if $(filter pi,$(ROLE)),grep -qxF 'crawl_pdf = false' "$$etc/crawler.toml" || no "the Pi's crawler.toml does not turn PDF crawling off (crawl_pdf = false; D0034)"; \
	! grep -q '^MYRIAD_CRAWL_PDF=' "$$etc/crawler.env" || no "crawler.env sets MYRIAD_CRAWL_PDF; that beats the Pi's crawl_pdf = false"; \
)want index MYRIAD_BIND 127.0.0.1:29171; want crawler MYRIAD_BIND 127.0.0.1:29172; want engine MYRIAD_BIND 127.0.0.1:29173; \
want filters MYRIAD_MAINTAINER_BIND 127.0.0.1:29176; want engine MYRIAD_FEDERATION_BIND 127.0.0.1:29174; \
want filters MYRIAD_BIND 127.0.0.1:29175; want web MYRIAD_BIND 127.0.0.1:8080; \
every=0; for b in "$$(bind index MYRIAD_BIND)" "$$(bind crawler MYRIAD_BIND)" "$$(bind engine MYRIAD_BIND)" "$$(bind engine MYRIAD_FEDERATION_BIND)" \
	"$$(bind filters MYRIAD_BIND)" "$$(bind filters MYRIAD_MAINTAINER_BIND)" "$$(bind web MYRIAD_BIND)"; do \
	case "$$b" in 0.0.0.0:*|:*|\[::*) every=$$((every + 1));; esac; done; \
[ "$$every" = 0 ] || no "$$every service listeners on every address: Caddy is the only listener on the network"; \
has crawler 'MYRIAD_INDEX_URL="http://127.0.0.1:29171"'; has engine 'MYRIAD_INDEX_URL="http://127.0.0.1:29171"'; \
has engine 'MYRIAD_CRAWLER_URL="http://127.0.0.1:29172"'; has web 'MYRIAD_ENGINE_URL="http://127.0.0.1:29173"'; \
has web 'MYRIAD_CRAWLER_URL="http://127.0.0.1:29172"'; has filters 'MYRIAD_EVIDENCE_ENGINE_URL="http://127.0.0.1:29173"'; \
has filters 'MYRIAD_EVIDENCE_CRAWLER_URL="http://127.0.0.1:29172"'; has filters 'MYRIAD_INDEX_URL="http://127.0.0.1:29171"'; \
grep -qxF 'Environment=MYRIAD_ENGINE_URL=http://127.0.0.1:29173' "$$unitd/myriad-index.service" || no "the index unit does not reach the engine on 127.0.0.1"; \
grep -qxF 'Environment=MYRIAD_ENGINE_URL=http://127.0.0.1:29173' "$$unitd/myriad-crawler.service" || no "the crawler unit does not reach the engine on 127.0.0.1"; \
! grep -rEq '(index|crawler|engine|filters|web)-1[:/]' "$$etc"/*.env || no "an environment file names a compose service"; \
grep -qxF 'Environment=MYRIAD_TRUSTED_PROXIES=127.0.0.1' "$$unitd/myriad-engine.service" && lacks engine MYRIAD_TRUSTED_PROXIES \
	|| no "the engine does not trust exactly 127.0.0.1 (the web on this host)"; \
has web 'MYRIAD_TRUSTED_PROXIES="127.0.0.1"'; has filters 'MYRIAD_TRUSTED_PROXIES="127.0.0.1"'; \
$(internal_clients_bad) \
for svc in web engine filters; do has $$svc 'MYRIAD_REQUIRE_PROXY="true"'; has $$svc 'MYRIAD_INTERNAL_CLIENTS="127.0.0.1"'; \
	why=$$(bad_internal "$$(bind $$svc MYRIAD_INTERNAL_CLIENTS)" "$(LAN_IP)" "the host's own LAN address"); \
	[ -z "$$why" ] || no "$$svc's MYRIAD_INTERNAL_CLIENTS: $$why"; done; \
$(if $(TLS_NAME),has web 'MYRIAD_WEB_SECURE_COOKIE="true"'; has web 'MYRIAD_PUBLIC_URL="https://$(TLS_NAME)/"';, \
	lacks web MYRIAD_WEB_SECURE_COOKIE; has web 'MYRIAD_PUBLIC_URL="http://$(LAN_IP)/"';) \
has web 'MYRIAD_WEB_HOSTS="$(CONGRESS_WEB_HOSTS)"'; has web 'MYRIAD_MAINTAINER_TOKEN_FILE="/var/lib/myriad/web/maintainer.token"'; \
has crawler 'MYRIAD_SEEDS="$(CONGRESS_SEEDS)"'; has crawler 'MYRIAD_CRAWLER_CONTACT="$(CONGRESS_CONTACT)"'; \
has crawler 'MYRIAD_ALLOW_CIDRS="$(CONGRESS_ALLOW)"'; has engine 'MYRIAD_PEERS="$(CONGRESS_PEER)"'; has filters 'MYRIAD_PEERS="$(CONGRESS_PEER)"'; \
has engine 'MYRIAD_HOLDER_SILENCE_SECS="$(CONGRESS_HOLDER_SILENCE)"'; has filters 'MYRIAD_HOLDER_SILENCE_SECS="$(CONGRESS_HOLDER_SILENCE)"'; \
has filters 'MYRIAD_MAINTAINER_NODE_KEY="$(call pubkey,$(CONGRESS_KEY))"'; has filters 'MYRIAD_FILTERS_META="/etc/myriad/filters-meta.json"'; \
$(if $(CONGRESS_ROOT),has engine 'MYRIAD_ROOT="$(CONGRESS_ROOT)"'; has filters 'MYRIAD_ROOT="$(CONGRESS_ROOT)"'; \
	has filters 'MYRIAD_REVOCATIONS_URL="http://127.0.0.1:29173/revocations"';) \
has engine 'MYRIAD_SUBSCRIPTIONS="$(CONGRESS_SUBSCRIPTIONS)"'; \
$(if $(filter strong,$(ROLE)),\
	grep -qF 'MYRIAD_SUBSCRIPTIONS="$(congress_site):29175/filters/slop ' "$$etc/engine.env" || no "the engine does not subscribe to its own filters service through Caddy"; \
	has engine 'MYRIAD_HOSTED_FILTERS_URL="$(congress_site):29175"'; has engine 'MYRIAD_PUBLIC_FILTERS_URL="$(congress_site):29175"'; \
	has engine 'MYRIAD_ROOT="$(congress_site):29174 $(call pubkey,$(CONGRESS_KEY))"'; \
	has web 'MYRIAD_FILTERS_MAINTAINER_URL="http://127.0.0.1:29176"';, \
	grep -qF 'MYRIAD_SUBSCRIPTIONS="$(STRONG_FILTERS_URL)/filters/slop ' "$$etc/engine.env" || no "the engine does not subscribe to the strong node's filters service"; \
	lacks engine MYRIAD_HOSTED_FILTERS_URL; lacks engine MYRIAD_PUBLIC_FILTERS_URL; lacks web MYRIAD_FILTERS_MAINTAINER_URL;) \
for v in MYRIAD_SEARCH_PER_MINUTE MYRIAD_WRITE_PER_MINUTE MYRIAD_ACCOUNT_PER_MINUTE MYRIAD_SUBMIT_PER_HOUR MYRIAD_RATE_PER_KEY \
	MYRIAD_RATE_PER_IP MYRIAD_CONNECTIONS_PER_ADDRESS MYRIAD_INDEX_MAX_SEARCHES MYRIAD_LOCAL_SEARCH_RESERVE_PERCENT MYRIAD_VOTES_PER_ISSUER; do \
	! grep -q "^$$v=" "$$etc"/*.env || no "an environment file sets $$v (the role file or the default owns it)"; done; \
! grep -qE '^(search_per_minute|write_per_minute|submit_per_hour|account_per_minute|connections_per_address) *=' "$$etc"/*.toml \
	|| no "a role file raises a visitor limit: every visitor has an address of their own"; \
cmp -s config/filters-meta.live.json "$$etc/filters-meta.json" || no "filters-meta.json is not config/filters-meta.live.json"; \
same() { cmp -s "$(KEYS_DIR)/$$1" "$$lib/$$2" || no "$$2 is not keys/$$1"; }; \
same node-$(CONGRESS_KEY).key engine/node.key; same node-$(CONGRESS_KEY).pub engine/node.pub; \
same $(call filters_key,$(ROLE)).key filters/filters.key; same $(call filters_token,$(ROLE)) filters/maintainer.token; same $(call filters_token,$(ROLE)) web/maintainer.token; \
[ "$$(find "$$lib" -type f \( -name '*.key' -o -name '*.token' \) | wc -l | tr -d ' ')" = 4 ] || no "key and token files other than the role's four are installed"; \
[ -z "$$(find "$$lib" -type f \( -name '*.key' -o -name '*.token' \) ! -perm 0600)" ] || no "a key or token file is not mode 0600"; \
for other in $(if $(filter pi,$(ROLE)),node-1.key filters.key maintainer.token,node-2.key filters-pi.key maintainer-pi.token); do \
	for f in $$(find "$$lib" -type f); do ! cmp -s "$(KEYS_DIR)/$$other" "$$f" || no "$$f is the other role's keys/$$other"; done; done; \
nft="$$etc/nftables.conf"; \
grep -q '^[[:space:]]*tcp dport { 22, 80, 443, 29174, 29175 } accept$$' "$$nft" || no "nftables.conf does not accept exactly 22, 80, 443, 29174 and 29175"; \
! grep -v '^[[:space:]]*#' "$$nft" | grep -E '8080|2917[1-3]|29176' | grep -vE '^[[:space:]]*tcp dport 8080 accept$$' >/dev/null \
	|| no "nftables.conf names an internal port"; \
cf="$$etc/Caddyfile"; \
for site in "$(congress_site) {" "$(congress_site):29174 {" "$(congress_site):29175 {"; do \
	grep -qxF "$$site" "$$cf" || no "the Caddyfile has no site '$$site'"; done; \
[ "$$(grep -c '^[^[:space:]#}].* {$$' "$$cf")" = 3 ] || no "the Caddyfile has other sites than the web, 29174 and 29175"; \
[ "$$(grep -cxF '	bind $(LAN_IP)' "$$cf")" = 2 ] || no "the Caddyfile does not bind 29174 and 29175 to $(LAN_IP)"; \
for up in 8080 29174 29175; do grep -qxF "	reverse_proxy 127.0.0.1:$$up" "$$cf" || grep -qxF "	reverse_proxy 127.0.0.1:$$up {" "$$cf" \
	|| no "the Caddyfile does not proxy to 127.0.0.1:$$up"; done; \
[ "$$(grep -c 'reverse_proxy' "$$cf")" = 3 ] || no "the Caddyfile proxies to more than the web, 29174 and 29175"; \
grep -qE '^[[:space:]]*admin off$$' "$$cf" || no "the Caddyfile leaves the admin API on"; \
! grep -q '@[A-Z_]*@\|{\$$' "$$cf" || no "the Caddyfile has an unreplaced placeholder"; \
! command -v caddy >/dev/null || caddy validate --adapter caddyfile --config "$$cf" >/dev/null 2>&1 || no "caddy validate refuses the Caddyfile"; \
[ $$bad = 0 ] || exit 1; \
echo "install-check ($(ROLE), $(if $(TLS_NAME),TLS_NAME=$(TLS_NAME),PLAIN_LAN)): role files, site values, drop-ins, listeners, URLs, trusted proxies, keys, nftables.conf and Caddyfile as expected"
endef

_install-check-stage: HOSTNET := $(if $(ROLE),1)
_install-check-stage: FRONTED := $(if $(ROLE),1)
_install-check-stage:
	rm -rf "$(INSTALL_STAGE)"
	$(if $(ROLE),@rm -rf "$(INSTALL_KEYS)"; mkdir -p "$(INSTALL_KEYS)"; \
		for f in node-1.key node-2.key filters.key filters-pi.key maintainer.token maintainer-pi.token; do echo "throwaway $$f" > "$(INSTALL_KEYS)/$$f"; done; \
		for f in node-1 node-2 filters filters-pi; do echo "throwaway-$$f-public" > "$(INSTALL_KEYS)/$$f.pub"; done)
	$(MAKE) install DESTDIR="$(INSTALL_STAGE)"
	@! grep -rn --exclude-dir=libexec '@[A-Z]*@' "$(INSTALL_STAGE)" || { echo "an unreplaced placeholder is left" >&2; exit 1; }
	@sh -n "$(INSTALL_STAGE)$(BINDIR)/myriad-engine"
	@for unit in $(INSTALL_SERVICES); do \
		file="$(INSTALL_STAGE)$(UNITDIR)/myriad-$$unit.service"; \
		bin=$$(sed -n 's/^ExecStart=//p' "$$file"); \
		[ "$$bin" = "$(LIBEXECDIR)/$$unit" ] && [ -x "$(INSTALL_STAGE)$$bin" ] \
			|| { echo "$$file: ExecStart $$bin is not the installed binary" >&2; exit 1; }; \
		grep -q "^StateDirectory=myriad/$$unit$$" "$$file" \
			&& grep -q "^Environment=MYRIAD_DATA_DIR=/var/lib/myriad/$$unit$$" "$$file" \
			|| { echo "$$file: StateDirectory and MYRIAD_DATA_DIR disagree" >&2; exit 1; }; \
		[ -f "$(INSTALL_STAGE)/etc/myriad/$$unit.toml" ] || { echo "no default config for $$unit" >&2; exit 1; }; \
	done
	$(if $(ROLE),@$(install_role_assertions))
	@echo "install-check: staged files consistent (systemd-analyze verify is not run)"
	$(MAKE) uninstall DESTDIR="$(INSTALL_STAGE)" PURGE=1
	@[ -z "$$(find "$(INSTALL_STAGE)" -type f)" ] || { echo "uninstall PURGE=1 left files:" >&2; find "$(INSTALL_STAGE)" -type f >&2; exit 1; }
