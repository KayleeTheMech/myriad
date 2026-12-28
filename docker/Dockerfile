# syntax=docker/dockerfile:1
# One image per service binary: docker build -f docker/Dockerfile --build-arg SERVICE=engine .
# Build context is the repository root.

# SERVICE is the binary; PACKAGE is its crate when the names differ (mock-sites lives in testbed).

FROM rust:1-slim-bookworm AS builder
# `make prune` removes untagged images by this label only (D0095).
LABEL myriad.project=myriad
ARG SERVICE
ARG PACKAGE=${SERVICE}
RUN test -n "$SERVICE" || (echo "build arg SERVICE is required (index|crawler|engine|web|mock-sites|gateway-node)" >&2; exit 1)
WORKDIR /src
COPY . .
# The target dir is a cache mount, so the binary is copied out in the same step.
RUN --mount=type=cache,id=myriad-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=myriad-target,target=/src/target,sharing=locked \
    cargo build --release --locked -p "$PACKAGE" --bin "$SERVICE" \
    && mkdir -p /out/etc \
    && cp "target/release/$SERVICE" /out/ \
    && if [ -f "config/$SERVICE.toml" ]; then cp "config/$SERVICE.toml" /out/etc/; fi

FROM debian:bookworm-slim
LABEL myriad.project=myriad
ARG SERVICE
# The commit the image was built from; `make build` and `make publish` pass it, and warn_stale
# compares it with HEAD (Makefile).
ARG REVISION=unknown
LABEL org.opencontainers.image.revision=$REVISION
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates \
    && if [ "$SERVICE" = "gateway-node" ]; then DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends python3; fi \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --no-create-home --shell /usr/sbin/nologin myriad\
    && mkdir /data && chown myriad /data
# A named volume first mounted here copies this ownership, so the service can write to it. The
# engine volumes are first mounted by the Makefile's key step, which sets the owner itself.
COPY --from=builder /out/${SERVICE} /usr/local/bin/${SERVICE}
# The service's default configuration file (D0090); variables override it as before. The test
# servers have none.
COPY --from=builder /out/etc/ /etc/myriad/
# Gateway plugins are Python scripts; only the gateway-node image needs them. Keep the copy
# inert for every other service's image.
COPY examples/gateway-plugins/ /tmp/gateway-plugins/
RUN if [ "$SERVICE" = "gateway-node" ]; then mkdir -p /usr/local/lib/myriad/plugins && cp /tmp/gateway-plugins/*.py /usr/local/lib/myriad/plugins/; fi && rm -rf /tmp/gateway-plugins
# ENTRYPOINT cannot expand build args, so a fixed name points at the service binary.
RUN ln -s "/usr/local/bin/${SERVICE}" /usr/local/bin/myriad-service
USER myriad
ENTRYPOINT ["/usr/local/bin/myriad-service"]
