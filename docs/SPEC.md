# Faultline — Deterministic Chaos Reverse Proxy

> **Tagline:** A zero-config, deterministic fault-injection reverse proxy for local development and CI. Break your own APIs before production does.

---

## 1. Project Overview

### 1.1 The Problem
Developers almost exclusively test the "happy path" locally. When an upstream dependency hangs for 15 seconds, returns truncated JSON, drops a TCP connection mid-stream, or fires a burst of HTTP `429`s, applications fail silently or cascade into outages. Existing chaos tools (like Toxiproxy or Chaos Mesh) either require heavy daemon orchestration, complex APIs, or lack deterministic, seed-based reproducibility for CI pipelines.

### 1.2 The Solution
**Faultline** is a single-binary Rust reverse proxy that sits between your local app and any upstream HTTP/TCP service. Driven by a clean `faultline.toml` file (or CLI flags), it injects repeatable, seed-controlled network and HTTP misery—latency jitter, dropped frames, corrupted payloads, rate-limit storms, and partial responses.

### 1.3 Target Audience & Open-Source Angle
* **Audience:** Backend engineers, distributed systems devs, QA automation engineers.
* **Why it gets starred:** Zero dependencies, sub-millisecond overhead when passive, drop-in TOML config, and deterministic `--seed` replay so a failing CI run can be reproduced identically on a laptop.

---

## 2. User Experience & Interface

### 2.1 CLI Usage
```bash
# Quick ad-hoc chaos without a config file
faultline --listen 127.0.0.1:8080 --upstream https://api.stripe.com \
  --latency 200ms..1500ms --error-rate 0.15 --seed 42

# Run from a project config file
faultline up --config faultline.toml

# Replay a specific failure seed from CI
faultline up --config faultline.toml --seed 991042

# Validate config syntax before running
faultline check faultline.toml
```

### 2.2 Terminal Output (Live TUI / Structured Log)
```text
⚡ Faultline v0.1.0 | Seed: 42 | Proxy: 127.0.0.1:8080 -> http://127.0.0.1:3000
───────────────────────────────────────────────────────────────────────────────
14:02:11.004  POST /v1/charges      [PASS]    200 OK      (14ms)
14:02:12.419  GET  /v1/balance      [JITTER]  200 OK      (+842ms injected)
14:02:13.102  POST /v1/webhooks     [FAULT]   429 Too Many Requests (rule: rate_storm)
14:02:14.887  GET  /v1/orders       [TRUNC]   200 OK      (cut at 48% of body)
```

### 2.3 Configuration (`faultline.toml`)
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

---

## 3. System Architecture & Technical Design

### 3.1 Tech Stack
* **Language:** Rust (Edition 2021+)
* **Async Runtime:** `tokio`
* **HTTP/Proxy Engine:** `hyper` (v1) + `hyper-util` + `http-body-util`
* **CLI & Config:** `clap` (derive), `serde`, `toml`
* **Deterministic RNG:** `rand` + `rand_chacha` (`ChaCha8Rng` seeded from u64)
* **Logging/UI:** `tracing`, `owo-colors`

### 3.2 Request Pipeline
```text
[Client] ──► [Listener (Tokio)] ──► [Rule Matcher] ──► [Deterministic RNG Gate]
                                                               │
                 ┌─────────────────────────────────────────────┴────────────────────────────┐
                 ▼ (No Fault)                                                               ▼ (Fault Triggered)
        [Forward to Upstream]                                                      [Execute Fault Action]
                 │                                                                   ├─ Sleep (Latency/Jitter)
                 ▼                                                                   ├─ Short-circuit HTTP Error
        [Stream Response] ◄── [Optional Post-Response Fault (Truncate/Corrupt)] ◄────┘
                 │                                                                   └─ Drop Socket (TCP RST)
                 ▼
             [Client]
```

### 3.3 Core Modules
* `src/config.rs`: Deserializes `faultline.toml`, validates regex/glob paths, checks probability bounds ($0.0 \le p \le 1.0$).
* `src/rng.rs`: Thread-safe deterministic PRNG wrapper (`Arc<Mutex<ChaCha8Rng>>`) so concurrent requests draw from a reproducible sequence.
* `src/matcher.rs`: Matches incoming `Method` and `Uri` against ordered rules.
* `src/faults.rs`: Enum of fault injectors (`Latency`, `HttpError`, `TruncateBody`, `CorruptBytes`, `DropConnection`, `BandwidthThrottle`).
* `src/proxy.rs`: Core `hyper` service bridging client and upstream with streaming body interception.

---

## 4. Repository Structure
```text
faultline/
├── Cargo.toml
├── README.md
├── LICENSE (MIT/Apache-2.0)
├── examples/
│   └── faultline.toml
├── src/
│   ├── main.rs
│   ├── cli.rs
│   ├── config.rs
│   ├── matcher.rs
│   ├── rng.rs
│   ├── faults.rs
│   └── proxy.rs
└── tests/
    └── integration_proxy.rs
```

---

## 5. Phased Roadmap

* **Phase 1 (MVP - v0.1):** HTTP/1.1 reverse proxy, TOML config + CLI overrides, `latency`, `http_error`, `drop_connection`, `truncate_body`, deterministic `--seed`, colored request log.
* **Phase 2 (v0.2):** HTTPS/TLS upstream support (`rustls`), bandwidth throttling (bytes/sec), JSON-specific corruption (invalid UTF-8, missing closing brace), Prometheus metrics endpoint.
* **Phase 3 (v0.3):** Live hot-reload of `faultline.toml`, interactive TUI toggle to enable/disable rules on the fly, Docker image for CI sidecars.

---

## 6. Testing & Verification
* **Integration Test Suite:** Spin up a local mock upstream server inside `tests/integration_proxy.rs`, route `reqwest` calls through Faultline with a fixed seed, and assert exact fault sequences (e.g., Request 1 passes, Request 2 returns 429, Request 3 truncates at 40%).
* **Non-Negotiable Invariant:** When no rules match (or `probability = 0.0`), headers, status codes, and bodies must pass through byte-for-byte identical.

---

## 7. Antigravity Execution Notes
* Keep `faults.rs` strictly decoupled from `hyper` transport internals so fault logic is unit-testable in isolation.
* Commit sequence: `chore(init)` → `feat(config)` → `feat(proxy)` → `feat(faults)` → `test(integration)` → `docs(readme)`.