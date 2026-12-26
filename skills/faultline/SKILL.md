---
name: faultline
description: Use Faultline, a deterministic fault-injection reverse proxy in Rust, to test HTTP/1.1, HTTPS, HTTP/2 (h2c/gRPC), and WebSocket failure handling locally and in CI with reproducible seeds, --json startup events, and a live Control HTTP API.
---

# Faultline Agent Skill

Use this skill whenever a task involves testing how an app, API client, frontend, or backend handles network failures (slow responses, P99 spikes, HTTP 429/503 errors, truncated/corrupted JSON, bandwidth throttling, or dropped TCP connections) deterministically.

## When to Use (and When Not to Use)

- **Use** for networked apps and services: REST/JSON APIs, Next.js/frontend clients talking to APIs, Playwright/Cypress/pytest suites, HTTP/2 (`h2c`/gRPC) services, and WebSocket clients.
- **Do not use** for 100% offline local-only apps (CLI tools, desktop apps with no HTTP clients or API servers).

## Install

Pick whichever method is available in the environment:

```bash
# Prebuilt binary via cargo-binstall (fastest with Cargo)
cargo binstall faultline-proxy

# Compile from crates.io (package: faultline-proxy, binary: faultline)
cargo install faultline-proxy

# Homebrew (macOS and Linux)
brew tap DTA563/tap && brew install faultline

# Docker (GitHub Container Registry, non-root distroless)
docker pull ghcr.io/dta563/faultline:latest
```

## Agent-First Workflow (`--json` + Port `0`)

Always bind ephemeral port `0` (`127.0.0.1:0`) and pass `--json` so you get the exact assigned ports and resolved seed on line 1 of stdout without parsing colored text:

```bash
faultline \
  --listen 127.0.0.1:0 \
  --upstream http://127.0.0.1:3000 \
  --control-listen 127.0.0.1:0 \
  --metrics-listen 127.0.0.1:0 \
  --seed 42 \
  --json
```

First NDJSON line emitted to stdout:

```json
{"event":"ready","version":"0.4.1","seed":42,"listen":"127.0.0.1:54321","upstream":"http://127.0.0.1:3000/","metrics_url":"http://127.0.0.1:54322/metrics","control_url":"http://127.0.0.1:54323","watching":false,"rule_count":0}
```

Subsequent events on stdout: `request`, `config_reloaded`, `config_reload_failed`, `rules_changed`. Errors on stderr: `{"event":"error","error":"..."}`.

To validate a TOML config file before launching:

```bash
faultline check /tmp/faultline-test.toml --json
```

## Control HTTP API

Steer rules dynamically from tests without restarting Faultline:

| Method & Path | Purpose |
| --- | --- |
| `GET /health` | `{status, version, seed, rule_count}` |
| `GET /stats` | `{seed, rule_count, metrics}` |
| `GET /rules` | Array of indexed rules with match flags and `enabled` |
| `POST /rules/enable-all` | Enable all rules |
| `POST /rules/disable-all` | Disable all rules |
| `POST /rules/{id}/enable` | Enable rule by name or 0-based index |
| `POST /rules/{id}/disable` | Disable rule by name or 0-based index |
| `POST /rules/{id}/toggle` | Toggle rule by name or 0-based index |
| `POST /rules` | Validate and append JSON rule (`201 Created`) |
| `PUT /rules` | Validate and atomically replace all rules (keeps old on `400`) |
| `DELETE /rules/{id}` | Remove rule by name or 0-based index |
| `POST /seed` | Reseed PRNG live with `{"seed": 42}` |

## TOML Rules Reference

```toml
[proxy]
listen = "127.0.0.1:0"
upstream = "https://api.example.com" # http://, https://, h2c/gRPC, ws://, wss://
seed = 42
metrics_listen = "127.0.0.1:0"
control_listen = "127.0.0.1:0"

[[rules]]
name = "vip_p99_spike"
match_method = "POST"
match_path = "/api/checkout/*"
match_headers = { "X-Env" = "staging-*" }
match_query = { "region" = "eu-*" }
match_json = { "user.tier" = "vip" }
probability = 1.0
action = { type = "latency", distribution = "p99_spike", base_ms = 30, spike_ms = 2500, spike_rate = 0.10, jitter_ms = 5 }
```

- **Fault action types:** `latency` (`uniform`, `normal`, `log_normal`, `p99_spike`), `http_error` (`status`, optional `body`, optional `headers`), `truncate_body` (`keep_percent` 0..100), `bandwidth_throttle` (`bytes_per_sec` > 0), `corrupt_bytes` / `corrupt_json` (`mode`: `broken_json` | `invalid_utf8` | `flip_bytes`, `count`), `drop_connection`.
- **Precedence:** First-triggered wins in config order. Non-matching traffic passes through byte-for-byte unchanged.

## Safety Guardrails

- Bind only to `127.0.0.1` loopback during local and agent tests; never expose the Control API on `0.0.0.0` outside an isolated container network.
- Store temporary `faultline.toml` configs outside the target project repo (e.g., `/tmp/` or scratch directory) so `git status` stays clean.
- Always record the `--seed` printed in the `ready` event so any discovered bug is reproducible.
- On Windows PowerShell 5.1, pass JSON payloads to `curl.exe` with `--data-binary "@file.json"` (inline quotes get stripped), and use `--noproxy "*"` for `127.0.0.1`.
- Always stop the Faultline child process cleanly after the test run finishes.
