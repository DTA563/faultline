# AGENTS.md

Guide for AI coding agents and contributors working in the Faultline repository.

## Project Overview

Faultline (`faultline-proxy` on crates.io, binary `faultline`) is a deterministic fault-injection reverse proxy written in Rust (Edition 2021). It supports HTTP/1.1, HTTPS/TLS (`rustls` + `webpki-roots`), HTTP/2 (`h2c`/gRPC with trailers), WebSocket tunneling, live config hot-reload, an interactive TUI, Prometheus metrics, a JSON Control HTTP API, and `--json` NDJSON output.

## Module Map

- `src/cli.rs`: `clap` CLI definitions (`up`, `check`, ad-hoc flags, `--watch`, `--tui`, `--json`).
- `src/config.rs`: Strict TOML deserialization (`deny_unknown_fields`) and validation.
- `src/rng.rs`: Thread-safe `ChaCha8Rng` wrapper (`uniform`, `normal`, `log_normal`, `p99_spike`, `reseed`).
- `src/matcher.rs`: Compiled method, path glob, header glob, query param, and JSON dot-path matcher.
- `src/faults.rs`: Transport-agnostic fault decision engine. **Must NOT import `hyper` or `tokio::net`.**
- `src/reload.rs`: Lock-free `arc-swap` live rule state, CRUD helpers, `ProxyEvent` bus, and debounced `notify` watcher.
- `src/control.rs`: Live JSON Control HTTP API (`/health`, `/stats`, `/rules`, `/seed`).
- `src/metrics.rs`: Atomic Prometheus counters, JSON snapshot, and `/metrics` server.
- `src/tui.rs`: `ratatui` + `crossterm` interactive dashboard and RAII terminal guard.
- `src/proxy.rs`: `hyper` v1 + `hyper-rustls` dual HTTP/1.1 + HTTP/2 (`h2c`) and WebSocket reverse proxy.
- `src/main.rs`: Entrypoint dispatching normal, `--watch`, `--tui`, and `--json` modes.

## Local Verification Commands

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo check --examples --locked
cargo run --locked -- check examples/faultline.toml --json
cargo deny check # if cargo-deny is installed
```

On Windows with MSVC inside a restricted shell, load `vcvars64.bat` and pass `--offline` after dependencies are fetched.

## Conventions

- Keep `src/faults.rs` decoupled from transport crates (`hyper`, `tokio::net`).
- Make one atomic semantic commit per logical change (`feat(...)`, `fix(...)`, `docs(...)`, `ci(...)`, `chore(...)`, `test(...)`). Stage explicit file paths only.
- In integration tests using `reqwest`, call `.no_proxy()` on `reqwest::Client::builder()` so environment proxy variables never hijack `127.0.0.1`.
- Never use em dashes or en dashes in user-facing documentation, `README.md`, `walkthrough.md`, recipes, or `assets/demo.svg`.
- Update `CHANGELOG.md` alongside version bumps.
