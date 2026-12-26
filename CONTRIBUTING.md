# Contributing to Faultline

Thanks for helping improve Faultline.

## Prerequisites

- Rust stable toolchain (`rustfmt`, `clippy`)
- Optional: `cargo-deny` (`cargo install cargo-deny`) to run supply-chain checks locally
- Optional: Docker to verify the distroless image build

## Local Verification

Before opening a pull request, run:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo check --examples --locked
cargo run --locked -- check examples/faultline.toml --json
cargo deny check # optional locally, enforced in CI
```

## Architecture Guardrails

- Keep `src/faults.rs` strictly decoupled from `hyper` and `tokio::net` so fault logic stays fast to unit-test in isolation.
- In integration tests, call `.no_proxy()` on `reqwest::Client::builder()` so environment proxy settings do not interfere with `127.0.0.1`.
- Preserve byte-for-byte passthrough when no rules match or `probability = 0.0`.
- Keep changes focused: one atomic semantic commit per logical change (`feat(...)`, `fix(...)`, `docs(...)`, `ci(...)`, `test(...)`, `chore(...)`).

## Documentation Style

- Avoid em dashes and en dashes in user-facing docs.
- Keep `walkthrough.md` plain-English with zero code blocks and every abbreviation spelled out.
