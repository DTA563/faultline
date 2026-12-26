# Faultline

[![CI](https://github.com/DTA563/faultline/actions/workflows/ci.yml/badge.svg)](https://github.com/DTA563/faultline/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/DTA563/faultline)](https://github.com/DTA563/faultline/releases)
[![crates.io](https://img.shields.io/crates/v/faultline-proxy)](https://crates.io/crates/faultline-proxy)
[![GHCR](https://img.shields.io/badge/ghcr.io-dta563%2Ffaultline-blue)](https://github.com/DTA563/faultline/pkgs/container/faultline)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-green)](LICENSE)

A deterministic fault-injection reverse proxy in Rust for testing API failures locally and in CI.

![Faultline v0.4.1 Interactive TUI Demo](assets/demo.svg)

New to Faultline? Read the [Plain-English Walkthrough](walkthrough.md) for a step-by-step guide with no code required.

## Why Faultline?

| Capability | Faultline | Toxiproxy | WireMock | Charles / mitmproxy |
| --- | --- | --- | --- | --- |
| Single standalone binary (no daemon) | Yes | Server + CLI | JVM | Python / GUI |
| Seed-reproducible CI failures (`--seed`) | Yes | No | No | No |
| HTTP/2 (`h2c`/gRPC trailers) + WebSocket | Yes | TCP only | HTTP only | Partial |
| Header / query / JSON body matching | Yes | No | Yes | Manual |
| Realistic `normal` / `log_normal` / `p99_spike` delays | Yes | Flat jitter | Limited | Limited |
| Built-in interactive TUI + `--watch` hot-reload | Yes | No | No | GUI |
| `--json` NDJSON mode for CI & AI agents | Yes | No | No | No |
| Live Control HTTP API + Prometheus `/metrics` | Yes | Control API | Admin API | No |

## Features (v0.4)

- **Seed-based determinism:** Uses `ChaCha8Rng` seeded from a `u64` so any failing CI run can be replayed identically with `--seed`.
- **Multi-protocol proxy:** Supports HTTP/1.1, HTTPS/TLS (`rustls` + `webpki-roots`), cleartext HTTP/2 (`h2c` / gRPC with trailers preserved), and bidirectional WebSocket (`101 Switching Protocols`) tunneling.
- **Byte-for-byte passthrough:** When no rules match (or `probability = 0.0`), status codes, headers, trailers, and response bodies stream through untouched.
- **Rich request matching:** Match rules by HTTP method, path glob, case-insensitive request headers (`match_headers`), percent-decoded query parameters (`match_query`), and nested JSON body fields including array indices (`match_json`, capped at 1 MiB).
- **Fault injectors:**
  - `latency`: Deterministic delay using `uniform` (`min_ms`/`max_ms`), `normal` (`mean_ms`/`std_dev_ms`), `log_normal` (`median_ms`/`sigma`), or `p99_spike` (`base_ms`/`spike_ms`/`spike_rate`/`jitter_ms`).
  - `http_error`: Short-circuit upstream with a custom HTTP status, body, and headers.
  - `truncate_body`: Slice upstream response bodies to `keep_percent` (rewriting `Content-Length` so clients receive truncated payloads such as broken JSON).
  - `bandwidth_throttle`: Pace response body streaming to `bytes_per_sec` while preserving HTTP/2 trailers.
  - `corrupt_bytes` (alias `corrupt_json`): Deterministically corrupt payloads with `broken_json`, `invalid_utf8`, or `flip_bytes`.
  - `drop_connection`: Abort the client TCP connection before sending any response bytes.
- **Live Control HTTP API:** Optional `--control-listen` / `control_listen` JSON API to inspect rules/stats, toggle/add/replace/delete rules dynamically from tests, and reseed the PRNG live.
- **Machine-readable `--json` mode:** Emit NDJSON events (`ready`, `request`, `config_reloaded`, `config_reload_failed`, `rules_changed`, `error`) so CI scripts and AI coding agents can bind port `0` and parse exact assigned ports reliably.
- **Prometheus metrics:** Optional `/metrics` HTTP endpoint exposing request outcomes, per-rule fault counts, and injected latency totals.
- **Live config hot-reload:** Watch `faultline.toml` with `--watch` (atomic editor saves and ~100ms debouncing). Invalid TOML or validation errors leave the previous valid rules active while preserving toggle state by rule name.
- **Interactive TUI:** Run with `--tui` in config or ad-hoc mode to inspect color-coded live requests and toggle rules on the fly.
- **Docker image and CI sidecar:** Non-root distroless image published to `ghcr.io/dta563/faultline`, GitHub Actions CI, and a copy-pasteable deterministic sidecar workflow (`examples/ci-sidecar.yml`).

## Install

### Homebrew (macOS and Linux)

```bash
brew tap DTA563/tap
brew install faultline
```

### Cargo (crates.io)

```bash
cargo install faultline-proxy
```

The package name is `faultline-proxy` and the installed binary is `faultline`.

### Cargo Binstall (prebuilt binary)

```bash
cargo binstall faultline-proxy
```

### Docker (GitHub Container Registry)

```bash
docker pull ghcr.io/dta563/faultline:latest
```

### GitHub Releases or Build from Source

Download prebuilt archives and `SHA256SUMS.txt` for Linux x64, macOS arm64/x64, and Windows x64 from the [Releases page](https://github.com/DTA563/faultline/releases), or build locally:

```bash
cargo build --release
cargo install --path .
```

## Quickstart

### Try it against the built-in demo API

Faultline ships with a standalone demo upstream (`examples/demo_api.rs`) supporting HTTP/1.1, HTTP/2 (`h2c`), and WebSocket echo on `/ws`:

```bash
# Terminal 1: start the demo API on 127.0.0.1:3000
cargo run --example demo_api

# Terminal 2: start Faultline in front of it with watch mode, TUI, metrics, and Control API
faultline up --config examples/faultline.toml --watch --tui \
  --metrics-listen 127.0.0.1:9090 --control-listen 127.0.0.1:9091
```

### Ad-hoc mode (no config file)

```bash
faultline --listen 127.0.0.1:8080 --upstream https://api.stripe.com \
  --latency 200ms..1500ms --error-rate 0.15 --seed 42 \
  --metrics-listen 127.0.0.1:9090 --control-listen 127.0.0.1:9091
```

By default `--error-rate` returns `503 Service Unavailable`. Override it with `--error-status 429`.

### Config file mode

```bash
# Run from a config file
faultline up --config examples/faultline.toml

# Replay a specific CI seed
faultline up --config examples/faultline.toml --seed 991042

# Hot-reload rules whenever the config file changes on disk
faultline up --config examples/faultline.toml --watch

# Run with the interactive TUI (combine with --watch for live edits + toggles)
faultline up --config examples/faultline.toml --watch --tui

# Validate config syntax without starting the proxy
faultline check examples/faultline.toml
```

## Configuration (`faultline.toml`)

```toml
[proxy]
listen = "127.0.0.1:8080"
upstream = "http://127.0.0.1:3000" # Supports http://, https://, h2c/gRPC, and WebSocket
seed = 42 # Optional; random if omitted and printed on startup
metrics_listen = "127.0.0.1:9090" # Optional Prometheus /metrics endpoint
control_listen = "127.0.0.1:9091" # Optional live JSON Control HTTP API

[[rules]]
name = "slow_checkout"
match_method = "POST"
match_path = "/api/checkout/*"
match_headers = { "X-Env" = "staging-*" }
match_query = { "region" = "eu-*" }
match_json = { "user.tier" = "vip" }
probability = 1.0
action = { type = "latency", distribution = "p99_spike", base_ms = 35, spike_ms = 2500, spike_rate = 0.05, jitter_ms = 5 }

[[rules]]
name = "normal_orders"
match_path = "/api/orders"
probability = 0.50
action = { type = "latency", distribution = "normal", mean_ms = 180, std_dev_ms = 40, min_ms = 50, max_ms = 400 }

[[rules]]
name = "lognorm_export"
match_path = "/api/export/*"
probability = 0.50
action = { type = "latency", distribution = "log_normal", median_ms = 120, sigma = 0.6, min_ms = 20, max_ms = 3000 }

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

When multiple rules match a request, Faultline evaluates them **in config order** and executes the **first rule whose RNG roll triggers** (first-triggered wins). Body buffering for `match_json` only activates when an enabled rule whose method, path, header, and query matchers all pass requires JSON inspection; all other requests stream untouched.

## AI Agent Integration

Faultline is built for AI coding agents (Antigravity, Claude Code, Codex, Cursor, Gemini CLI) as well as humans:

- **Install the Agent Skill:** `npx skills add DTA563/faultline` (source in [skills/faultline/SKILL.md](skills/faultline/SKILL.md)).
- **Compact reference:** Point any assistant at [llms.txt](llms.txt) for exact CLI flags, TOML schema, and Control HTTP API endpoints.
- **Zero-scrape startup (`--json`):** Run with `--listen 127.0.0.1:0 --control-listen 127.0.0.1:0 --seed 42 --json` and read the first stdout line (`{"event":"ready",...}`) for the exact assigned ports and seed.

## Framework Recipes

Copy-pasteable guides in `docs/recipes/`:

- [Next.js & External HTTPS APIs (Sanity, Stripe, REST)](docs/recipes/nextjs-and-external-apis.md)
- [Playwright E2E Tests with the Control HTTP API](docs/recipes/playwright-e2e.md)
- [pytest Fixture (Python)](docs/recipes/pytest-and-python.md)
- [GitHub Actions Deterministic CI Sidecar](docs/recipes/github-actions-ci.md)

## Security & Supply-Chain Verification

Faultline collects **zero telemetry**, sends **zero analytics**, and opens outbound connections **only to the `--upstream` you configure**. Release builds are verified with `cargo-deny`, CycloneDX SBOMs, SHA-256 checksums, and GitHub build provenance attestations:

```bash
sha256sum -c SHA256SUMS.txt
gh attestation verify faultline-v0.4.1-x86_64-unknown-linux-gnu.tar.gz --repo DTA563/faultline
gh attestation verify oci://ghcr.io/dta563/faultline:v0.4.1 --repo DTA563/faultline
```

See [SECURITY.md](SECURITY.md) for full details and vulnerability reporting, [CHANGELOG.md](CHANGELOG.md) for release notes, and [CONTRIBUTING.md](CONTRIBUTING.md) to contribute.

## Live Control HTTP API

When `control_listen` or `--control-listen` is configured, Faultline exposes a JSON control server for integration tests and automation:

| Method & Path | Description |
| --- | --- |
| `GET /health` | Returns `status`, `version`, active `seed`, and `rule_count`. |
| `GET /stats` | Returns active `seed`, `rule_count`, and full JSON metric counters. |
| `GET /rules` | Lists loaded rules with index, match flags, action summary, and enabled status. |
| `POST /rules/enable-all` | Enables all loaded rules. |
| `POST /rules/disable-all` | Disables all loaded rules. |
| `POST /rules/{id}/enable` | Enables one rule by name or 0-based index. |
| `POST /rules/{id}/disable` | Disables one rule by name or 0-based index. |
| `POST /rules/{id}/toggle` | Toggles one rule by name or 0-based index. |
| `POST /rules` | Validates and appends a new JSON rule (`201 Created`). |
| `PUT /rules` | Validates and atomically replaces the entire rule set (preserves old rules on `400`). |
| `DELETE /rules/{id}` | Removes one rule by name or 0-based index. |
| `POST /seed` | Reseeds the deterministic PRNG live (`{"seed": 42}`). |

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

Pull the published distroless image from GitHub Container Registry or build locally:

```bash
docker pull ghcr.io/dta563/faultline:latest

# Or build locally
docker build -t faultline:local .

# Validate a mounted config inside the container
docker run --rm \
  -v "$(pwd)/examples/faultline.toml:/etc/faultline/faultline.toml:ro" \
  faultline:local check /etc/faultline/faultline.toml
```

The image exposes ports `8080` (proxy), `9090` (Prometheus `/metrics`), and `9091` (Control HTTP API). When running with bridge networking, pass `--listen 0.0.0.0:8080` (and `--metrics-listen 0.0.0.0:9090` / `--control-listen 0.0.0.0:9091` if enabled).

For GitHub Actions integration tests, see [examples/ci-sidecar.yml](examples/ci-sidecar.yml) for a copy-pasteable deterministic sidecar workflow.

## Architecture

- `src/config.rs`: Strict TOML deserialization (`deny_unknown_fields`), latency distributions, matchers, and validation.
- `src/cli.rs`: `clap` CLI parser (`up`, `check`, `--watch`, `--tui`, `--control-listen`, and ad-hoc flags).
- `src/rng.rs`: Thread-safe `ChaCha8Rng` wrapper with uniform, normal, log-normal, p99 spike samplers, and live `reseed`.
- `src/matcher.rs`: Pre-compiled method, path glob, header glob, query param, and JSON dot-path matcher.
- `src/faults.rs`: Transport-agnostic fault decision engine (zero `hyper`/`tokio::net` imports).
- `src/reload.rs`: `arc-swap` live rule state, rollback-safe file reloading, CRUD helpers, `ProxyEvent` bus, and debounced `notify` watcher.
- `src/control.rs`: Lightweight JSON Control HTTP API server for live toggling, rule updates, stats, and reseeding.
- `src/tui.rs`: `ratatui` + `crossterm` interactive dashboard, pure key handler, and RAII terminal guard.
- `src/metrics.rs`: Atomic Prometheus telemetry registry, JSON snapshot, and `/metrics` server.
- `src/proxy.rs`: `hyper` v1 + `hyper-rustls` dual HTTP/1.1 + HTTP/2 (`h2c`/gRPC) and WebSocket streaming reverse proxy.

## Roadmap

- **v0.1 (done):** HTTP/1.1 reverse proxy, TOML + CLI overrides, `latency`, `http_error`, `truncate_body`, `drop_connection`, deterministic `--seed`, colored request log.
- **v0.2 (done):** HTTPS/TLS upstream support (`rustls` + `webpki-roots`), `bandwidth_throttle`, `corrupt_bytes` / `corrupt_json`, Prometheus `/metrics` endpoint.
- **v0.3 (done):** Interactive TUI for toggling rules live, hot-reload of `faultline.toml` with atomic rollback, Docker image, and CI sidecar workflow.
- **v0.4 (done):** HTTP/2 (`h2c`/gRPC trailers) and WebSocket proxying, header/query/JSON body matching, normal/log-normal/p99 spike latency distributions, live Control HTTP API, GHCR image, Homebrew tap, `cargo-binstall` metadata, and crates.io packaging (`faultline-proxy`).

## License

Dual-licensed under either [MIT](LICENSE) or [Apache-2.0](LICENSE) at your option.
