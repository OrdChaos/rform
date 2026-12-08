FROM node:22-slim AS web-builder
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web ./
RUN npm run build

FROM rust:1.99-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY migration ./migration
COPY src ./src
COPY config ./config
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home rform
WORKDIR /app
COPY --from=builder /app/target/release/rform-cli /usr/local/bin/rform-cli
COPY --from=builder /app/config ./config
COPY --from=web-builder /web/dist ./web/dist
USER 10001
ENV PORT=5150 BINDING=0.0.0.0 ADMIN_STATIC_DIR=/app/web/dist
EXPOSE 5150
ENTRYPOINT ["/usr/local/bin/rform-cli"]
CMD ["start", "-e", "production"]
