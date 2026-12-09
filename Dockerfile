# Base images are referenced by tag for readable diffs. In production, pin every
# base image by @sha256 digest and let Renovate/Dependabot bump the digest, e.g.
#   ARG NODE_IMAGE=node:22-slim@sha256:<digest>
# The ARG defaults below can be overridden with `docker build --build-arg`.
ARG NODE_IMAGE=node:22-slim
ARG RUST_IMAGE=rust:1.99-bookworm
ARG RUNTIME_IMAGE=debian:bookworm-slim

FROM ${NODE_IMAGE} AS web-builder
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web ./
RUN npm run build

FROM ${RUST_IMAGE} AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY migration ./migration
COPY src ./src
COPY config ./config
RUN cargo build --release --locked

FROM ${RUNTIME_IMAGE}
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home rform \
    && mkdir -p /app/config
WORKDIR /app
COPY --from=builder /app/target/release/rform-cli /usr/local/bin/rform-cli
# Ship only the production config. config/test.yaml enables dangerously_recreate
# and must never be part of a runtime image.
COPY --from=builder /app/config/production.yaml /app/config/production.yaml
COPY --from=web-builder /web/dist ./web/dist
USER 10001
# HOME/TMPDIR point at the writable tmpfs so the container works with a
# read-only root filesystem.
ENV PORT=5150 \
    BINDING=0.0.0.0 \
    ADMIN_STATIC_DIR=/app/web/dist \
    HOME=/tmp \
    TMPDIR=/tmp
EXPOSE 5150
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=5 \
    CMD curl -fsS http://127.0.0.1:5150/_health || exit 1
ENTRYPOINT ["/usr/local/bin/rform-cli"]
CMD ["start", "-e", "production"]
