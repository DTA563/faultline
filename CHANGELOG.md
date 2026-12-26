# Changelog

All notable changes to Faultline are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.1] - 2026-12-26

### Added
- Machine-readable `--json` / NDJSON output mode for `check`, ad-hoc startup, and `up` (`ready`, `request`, `config_reloaded`, `config_reload_failed`, `rules_changed`, and `error` events).
- Agent-readiness pack: cross-agent skill (`skills/faultline/SKILL.md`), `llms.txt`, and `AGENTS.md`.
- Trust and supply-chain pack: `SECURITY.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `deny.toml` with `cargo-deny` CI enforcement, CycloneDX SBOM generation, and GitHub build provenance attestations for release binaries and GHCR images.
- Framework recipes in `docs/recipes/` (Next.js/external HTTPS APIs, Playwright E2E, pytest, GitHub Actions CI).

### Fixed
- Unconditionally strip `Host` and hop-by-hop headers (including `Connection`-nominated headers and non-`trailers` `TE`) before forwarding to upstream so HTTPS upstreams that ALPN-negotiate HTTP/2 (such as Google Front End / Sanity API) no longer return `502 client error (SendRequest)` (`RST_STREAM PROTOCOL_ERROR`).
- Added a dedicated HTTP/1.1-only WebSocket client so `wss://` upgrades do not ALPN-negotiate HTTP/2, capturing `hyper::upgrade::on(&mut req)` before clearing extensions.
- Normalized upstream response versions and hop-by-hop headers for HTTP/2-to-HTTP/1.1 translation.
- Exposed full error chains encoded as valid JSON in `502 Bad Gateway` responses.

## [0.4.0] - 2026-12-23

### Added
- Dual HTTP/1.1 + HTTP/2 (`h2c`/gRPC with trailers preserved through `bandwidth_throttle`) and bidirectional WebSocket (`101 Switching Protocols`) proxying.
- Advanced request matching: `match_headers` (case-insensitive globs), `match_query` (percent-decoded), and `match_json` (dot-path including array indices, capped at 1 MiB).
- Deterministic latency distributions: `normal`, `log_normal`, and `p99_spike` alongside `uniform`, plus `DeterministicRng::reseed`.
- Live JSON Control HTTP API (`--control-listen` / `control_listen`): `/health`, `/stats`, `/rules`, enable/disable/toggle, `POST`/`PUT`/`DELETE /rules`, and `POST /seed`.
- Standalone local demo upstream (`examples/demo_api.rs`), animated `--tui --watch` SVG showcase (`assets/demo.svg`), `faultline-proxy` crates.io metadata, `cargo-binstall` metadata, GHCR publishing, and `DTA563/homebrew-tap` formula.

## [0.3.0] - 2026-12-23

### Added
- Live config hot-reload (`--watch`) with atomic swap, rollback on invalid TOML, and preserved rule toggle states by name.
- Interactive terminal UI (`--tui`) powered by `ratatui` and `crossterm`.
- Multi-stage non-root distroless `Dockerfile`, GitHub Actions CI, cross-platform release workflow, and `examples/ci-sidecar.yml`.
- Plain-English beginner guide (`walkthrough.md`).

## [0.2.0] - 2026-12-23

### Added
- HTTPS/TLS upstream support via `rustls` (`ring`) and `webpki-roots`.
- `bandwidth_throttle` and `corrupt_bytes` / `corrupt_json` (`broken_json`, `invalid_utf8`, `flip_bytes`) injectors.
- Prometheus `/metrics` endpoint (`--metrics-listen` / `metrics_listen`).

## [0.1.0] - 2026-12-23

### Added
- Initial HTTP/1.1 streaming reverse proxy, strict TOML config parser, CLI ad-hoc flags, deterministic `ChaCha8Rng` seeding, colored live request logger, and `latency`, `http_error`, `truncate_body`, and `drop_connection` fault injectors.
