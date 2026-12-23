# Faultline

A deterministic fault-injection reverse proxy in Rust for testing API failures locally and in CI.

New to Faultline? Read the [Plain-English Walkthrough](walkthrough.md) for a step-by-step guide with no code required.

## Features (v0.3)

- **Seed-based determinism:** Uses `ChaCha8Rng` seeded from a `u64` so any failing CI run can be replayed identically with `--seed`.
- **HTTP and HTTPS upstreams:** Supports plain `http://` and TLS `https://` upstreams via `rustls` (`ring`) and `webpki-roots`.
- **Byte-for-byte passthrough:** When no rules match (or `probability = 0.0`), status codes, headers, and response bodies stream through untouched.
- **Fault injectors:**
  - `latency`: Inject random delay in `[min_ms, max_ms]`.
  - `http_error`: Short-circuit upstream with a custom HTTP status, body, and headers.
  - `truncate_body`: Slice upstream response bodies to `keep_percent` (rewriting `Content-Length` so clients receive truncated payloads such as broken JSON).
  - `bandwidth_throttle`: Pace response body streaming to `bytes_per_sec`.
  - `corrupt_bytes` (alias `corrupt_json`): Deterministically corrupt payloads with `broken_json`, `invalid_utf8`, or `flip_bytes`.
  - `drop_connection`: Abort the client TCP connection before sending any response bytes.
- **Prometheus metrics:** Optional `/metrics` HTTP endpoint exposing request outcomes, per-rule fault counts, and injected latency totals.
- **Live config hot-reload:** Watch `faultline.toml` with `--watch` (supports atomic editor saves and ~100ms debouncing). Invalid TOML or validation errors leave the previous valid rules active.
- **Interactive TUI:** Run with `--tui` in config or ad-hoc mode to inspect color-coded live requests and toggle rules on the fly.
- **Docker image and CI sidecar:** Multi-stage distroless `Dockerfile`, GitHub Actions CI (`.github/workflows/ci.yml`), and a copy-pasteable deterministic sidecar workflow (`examples/ci-sidecar.yml`).
- **Zero-config CLI or TOML rules:** Run ad-hoc from flags or drive complex rules with `faultline.toml`.
- **Readable live request log:** Color-coded status tags (`[PASS]`, `[JITTER]`, `[FAULT]`, `[TRUNC]`, `[THROTTLE]`, `[CORRUPT]`, `[DROP]`) with automatic TTY detection.

## Install / Build

```bash
cargo build --release
# Optional: install into ~/.cargo/bin
cargo install --path .
```

## Quickstart

### Ad-hoc mode (no config file)

```bash
faultline --listen 127.0.0.1:8080 --upstream https://api.stripe.com \
  --latency 200ms..1500ms --error-rate 0.15 --seed 42 \
  --metrics-listen 127.0.0.1:9090
```

By default `--error-rate` returns `503 Service Unavailable`. Override it with `--error-status 429`.

### Config file mode

```bash
# Run from a config file
faultline up --config examples/faultline.toml

# Replay a specific CI seed and expose Prometheus metrics
faultline up --config examples/faultline.toml --seed 991042 --metrics-listen 127.0.0.1:9090

# Hot-reload rules whenever the config file changes on disk
faultline up --config examples/faultline.toml --watch

# Run with the interactive TUI (combine with --watch for live edits + toggles)
faultline up --config examples/faultline.toml --tui
faultline up --config examples/faultline.toml --watch --tui

# Validate config syntax without starting the proxy
faultline check examples/faultline.toml
```

## Configuration (`faultline.toml`)

```toml
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000" # or https://...
seed = 42 # Optional; random if omitted and printed on startup
metrics_listen = "127.0.0.1:9090" # Optional Prometheus /metrics endpoint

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
name = "slow_download"
match_path = "/api/export/*"
probability = 0.20
action = { type = "bandwidth_throttle", bytes_per_sec = 8192 }

[[rules]]
name = "malformed_json"
match_path = "/api/profile"
probability = 0.10
action = { type = "corrupt_json", mode = "broken_json" } # or "invalid_utf8", "flip_bytes" with count = 4

[[rules]]
name = "tcp_reset"
match_path = "/api/stream"
probability = 0.05
action = { type = "drop_connection" }
```

### Rule Precedence

When multiple rules match a request, Faultline evaluates them **in config order** and executes the **first rule whose RNG roll triggers** (first-triggered wins). Path matching uses `globset` against the request path (excluding query strings).

## Prometheus Metrics

When `metrics_listen` or `--metrics-listen` is configured, `GET /metrics` returns Prometheus exposition metrics:

- `faultline_requests_total{outcome="pass|jitter|fault|trunc|drop|throttle|corrupt"}`
- `faultline_faults_injected_total{rule="...",action="..."}`
- `faultline_injected_latency_ms_sum`
- `faultline_injected_latency_ms_count`

## Interactive TUI

Start Faultline with `--tui` (either `faultline up --config ... --tui` or ad-hoc flags plus `--tui`). Logs to stderr are suppressed while the alternate screen is active, and terminal state is always restored on exit or panic.

| Key | Action |
| --- | --- |
| `Up` / `k`, `Down` / `j` | Select rule |
| `Space` / `Enter` | Toggle selected rule enabled/disabled |
| `a` | Enable all rules |
| `n` | Disable all rules |
| `q` / `Ctrl+C` | Quit cleanly |

## Docker & CI Sidecar

Build the non-root distroless container image (uses `rust:slim-bookworm` to match the `gcr.io/distroless/cc-debian12:nonroot` ABI; no OpenSSL or CMake required):

```bash
docker build -t faultline:local .

# Validate a mounted config inside the container
docker run --rm \
  -v "$(pwd)/examples/faultline.toml:/etc/faultline/faultline.toml:ro" \
  faultline:local check /etc/faultline/faultline.toml
```

The image exposes ports `8080` (proxy) and `9090` (optional Prometheus `/metrics`). When running with bridge networking, pass `--listen 0.0.0.0:8080` (and `--metrics-listen 0.0.0.0:9090` if enabled).

For GitHub Actions integration tests, see [examples/ci-sidecar.yml](examples/ci-sidecar.yml) for a copy-pasteable deterministic sidecar workflow (`--seed 42` by default, `workflow_dispatch` seed replay, and `GET /metrics` readiness checks). Repository CI lives in [.github/workflows/ci.yml](.github/workflows/ci.yml) (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --locked`, `check examples/faultline.toml`, and a Docker build smoke test).

## Architecture

- `src/config.rs`: Strict TOML deserialization (`deny_unknown_fields`) and validation.
- `src/cli.rs`: `clap` CLI parser (`up`, `check`, `--watch`, `--tui`, and ad-hoc flags) with duration range parsing.
- `src/rng.rs`: Thread-safe `Arc<Mutex<ChaCha8Rng>>` wrapper for reproducible sequences.
- `src/matcher.rs`: Pre-compiled method and glob path matcher.
- `src/faults.rs`: Transport-agnostic fault decision engine (zero `hyper`/`tokio::net` imports).
- `src/reload.rs`: `arc-swap` live rule state, rollback-safe file reloading, `ProxyEvent` bus, and debounced `notify` config watcher.
- `src/tui.rs`: `ratatui` + `crossterm` interactive dashboard, pure key handler, and RAII terminal guard.
- `src/metrics.rs`: Atomic Prometheus telemetry registry and lightweight `/metrics` server.
- `src/proxy.rs`: `hyper` v1 + `hyper-rustls` HTTP/HTTPS streaming reverse proxy, `ProxyOptions`, event emission, and live request logger.

## Roadmap

- **v0.1 (done):** HTTP/1.1 reverse proxy, TOML + CLI overrides, `latency`, `http_error`, `truncate_body`, `drop_connection`, deterministic `--seed`, colored request log.
- **v0.2 (done):** HTTPS/TLS upstream support (`rustls` + `webpki-roots`), `bandwidth_throttle`, `corrupt_bytes` / `corrupt_json`, Prometheus `/metrics` endpoint.
- **v0.3 (done):** Interactive TUI for toggling rules live, hot-reload of `faultline.toml` with atomic rollback, Docker image, and CI sidecar workflow.

## License

Dual-licensed under either [MIT](LICENSE) or [Apache-2.0](LICENSE) at your option.
