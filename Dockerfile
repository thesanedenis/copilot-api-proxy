# syntax=docker/dockerfile:1

FROM rust:1-trixie AS builder

WORKDIR /src

# Cache dependency layer before copying full source tree
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && echo '' > src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY src ./src
COPY tests ./tests
RUN touch src/main.rs src/lib.rs \
    && cargo test --locked \
    && cargo build --release --locked \
    && strip target/release/copilot-api-proxy

FROM debian:trixie-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 nonroot \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin nonroot \
    && mkdir -p /app \
    && chown 65532:65532 /app

COPY --from=builder /src/target/release/copilot-api-proxy /usr/local/bin/copilot-api-proxy

ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
WORKDIR /app
USER 65532:65532

EXPOSE 9876
ENTRYPOINT ["/usr/local/bin/copilot-api-proxy"]
CMD ["server", "--host", "0.0.0.0", "--port", "9876"]
