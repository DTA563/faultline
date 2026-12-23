# Faultline

A deterministic fault-injection reverse proxy in Rust for testing API failures locally and in CI.

## Features (v0.1)

- **Seed-based determinism:** Uses `ChaCha8Rng` seeded from a `u64` so any failing CI run can be replayed identically with `--seed`.
- **Byte-for-byte passthrough:** When no rules match (or `probability = 0.0`), status codes, headers, and response bodies stream through untouched.
- **Fault injectors:**
  - `latency`: Inject random delay in `[min_ms, max_ms]`.
  - `http_error`: Short-circuit upstream with a custom HTTP status, body, and headers.
  - `truncate_body`: Slice upstream response bodies to `keep_percent` (rewriting `Content-Length` so clients receive truncated payloads such as broken JSON).
  - `drop_connection`: Abort the client TCP connection before sending any response bytes.
- **Zero-config CLI or TOML rules:** Run ad-hoc from flags or drive complex rules with `faultline.toml`.
- **Readable live request log:** Color-coded status tags (`[PASS]`, `[JITTER]`, `[FAULT]`, `[TRUNC]`, `[DROP]`) with automatic TTY detection.

## Install / Build

```bash
cargo build --release
# Optional: install into ~/.cargo/bin
cargo install --path .
```

## Quickstart

### Ad-hoc mode (no config file)

```bash
faultline --listen 127.0.0.1:8080 --upstream http://127.0.0.1:3000 \
  --latency 200ms..1500ms --error-rate 0.15 --seed 42
```

By default `--error-rate` returns `503 Service Unavailable`. Override it with `--error-status 429`.

### Config file mode

```bash
# Run from a config file
faultline up --config examples/faultline.toml

# Replay a specific CI seed
faultline up --config examples/faultline.toml --seed 991042

# Validate config syntax without starting the proxy
faultline check examples/faultline.toml
```

## Configuration (`faultline.toml`)

```toml
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000"
seed = 42 # Optional; random if omitted and printed on startup

[[rules]]
name = "slow_checkout"
match_method = "POST"
match_path = "/api/checkout/*"
probability = 0.25
action = { type = "latency", min_ms = 500, max_ms = 2500 }

[[rules]]
name = "rate_storm"
match_path = "/api/*"
probability = 0.10
action = { type = "http_error", status = 429, body = '{"error":"rate_limited"}', headers = { "Retry-After" = "2" } }

[[rules]]
name = "corrupt_json"
match_method = "GET"
match_path = "/api/orders"
probability = 0.05
action = { type = "truncate_body", keep_percent = 40 }

[[rules]]
name = "tcp_reset"
match_path = "/api/stream"
probability = 0.05
action = { type = "drop_connection" }
```

### Rule Precedence

When multiple rules match a request, Faultline evaluates them **in config order** and executes the **first rule whose RNG roll triggers** (first-triggered wins). Path matching uses `globset` against the request path (excluding query strings).

## Architecture

- `src/config.rs`: Strict TOML deserialization (`deny_unknown_fields`) and validation.
- `src/cli.rs`: `clap` CLI parser (`up`, `check`, and ad-hoc flags) with duration range parsing.
- `src/rng.rs`: Thread-safe `Arc<Mutex<ChaCha8Rng>>` wrapper for reproducible sequences.
- `src/matcher.rs`: Pre-compiled method and glob path matcher.
- `src/faults.rs`: Transport-agnostic fault decision engine (zero `hyper`/`tokio::net` imports).
- `src/proxy.rs`: `hyper` v1 HTTP/1.1 streaming reverse proxy and live request logger.

## Roadmap

- **v0.1 (done):** HTTP/1.1 reverse proxy, TOML + CLI overrides, `latency`, `http_error`, `truncate_body`, `drop_connection`, deterministic `--seed`, colored request log.
- **v0.2 (next):** HTTPS/TLS upstream support (`rustls` + `webpki-roots`), `bandwidth_throttle`, `corrupt_bytes` / JSON corruption, Prometheus `/metrics` endpoint.
- **v0.3 (planned):** Interactive TUI for toggling rules live, hot-reload of `faultline.toml`, Docker image and CI sidecar workflow.

## License

Dual-licensed under either [MIT](LICENSE) or [Apache-2.0](LICENSE) at your option.
