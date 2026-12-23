# syntax=docker/dockerfile:1

# Match Debian 12 (bookworm) glibc ABI with the distroless runtime image.
# Faultline uses hyper v1 + rustls (ring); gcc/libc6-dev in rust:slim-bookworm
# are sufficient with no openssl, cmake, or pkg-config required.
FROM rust:slim-bookworm AS builder

WORKDIR /app

# Dependency caching layer (separate from src/ edits).
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo "fn main() {}" > src/main.rs \
    && echo "" > src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src \
        target/release/faultline \
        target/release/libfaultline* \
        target/release/deps/faultline* \
        target/release/deps/libfaultline* \
        target/release/deps/faultline_proxy* \
        target/release/.fingerprint/faultline* \
        target/release/.fingerprint/faultline-proxy*

# Compile the real library and binary against cached dependencies.
COPY src ./src
RUN touch src/lib.rs src/main.rs \
    && cargo build --release --locked

FROM gcr.io/distroless/cc-debian12:nonroot AS runtime

LABEL org.opencontainers.image.source="https://github.com/DTA563/faultline"
LABEL org.opencontainers.image.description="A deterministic fault-injection reverse proxy in Rust for testing API failures locally and in CI."
LABEL org.opencontainers.image.licenses="MIT OR Apache-2.0"

COPY --from=builder /app/target/release/faultline /usr/local/bin/faultline

# Default proxy port (8080), Prometheus /metrics port (9090), and Control API port (9091).
# When using bridge networking, pass --listen 0.0.0.0:8080 (and --metrics-listen / --control-listen).
EXPOSE 8080 9090 9091

USER nonroot:nonroot

ENTRYPOINT ["/usr/local/bin/faultline"]
