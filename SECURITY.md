# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.4.x` | Yes |
| `< 0.4.0` | No (upgrade to `0.4.1`+) |

## Zero-Telemetry & Local-Only Guarantee

Faultline is built to sit safely in front of real APIs during local development and CI:

- **Zero telemetry and zero analytics:** Faultline collects no usage data, error reports, or metrics externally.
- **Strict outbound boundary:** Faultline only opens outbound network connections to the exact `--upstream` URL you configure.
- **Loopback-friendly defaults:** All examples bind to `127.0.0.1` for proxy traffic, Prometheus `/metrics`, and the Control HTTP API. Do not expose `--control-listen` on untrusted networks (the Control API has no built-in authentication by design for local/sidecar testing).
- **Bounded body inspection:** Request body buffering for `match_json` is capped at 1 MiB and activates only when an enabled rule whose metadata already matches requires JSON field inspection.
- **Memory-safe TLS & non-root containers:** HTTPS uses pure-Rust `rustls` (`ring` + `webpki-roots`), and the published Docker image runs as `nonroot:nonroot` on `gcr.io/distroless/cc-debian12:nonroot`.

## Verifying Release Artifacts

Every tagged release (`v0.4.1` and later) ships with SHA-256 checksums, a CycloneDX SBOM, and GitHub build provenance attestations.

### 1. Verify Checksums

```bash
sha256sum -c SHA256SUMS.txt
```

### 2. Verify Binary Provenance (GitHub CLI)

```bash
gh attestation verify faultline-v0.4.1-x86_64-unknown-linux-gnu.tar.gz --repo DTA563/faultline
```

### 3. Verify Docker Image Provenance

```bash
gh attestation verify oci://ghcr.io/dta563/faultline:v0.4.1 --repo DTA563/faultline
```

### 4. Inspect the SBOM

Download `faultline-sbom.cdx.json` from the corresponding GitHub Release page to review every dependency included in the build.

## Reporting a Vulnerability

Please **do not** open a public issue for security vulnerabilities. Report them privately via GitHub Security Advisories:

https://github.com/DTA563/faultline/security/advisories/new

Include the Faultline version, operating system, reproduction steps, and any minimal `faultline.toml` config (redacting secrets or tokens). You can expect an initial response within 72 hours.
