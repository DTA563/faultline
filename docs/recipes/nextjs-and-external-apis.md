# Recipe: Next.js & External HTTPS APIs (Sanity, Stripe, REST)

Test how your frontend or backend handles flaky third-party HTTPS APIs without modifying your application code.

## 1. Start Faultline in Front of the HTTPS Upstream

Faultline handles TLS (`rustls` + `webpki-roots`) and HTTP/2 ALPN negotiation automatically:

```bash
faultline \
  --listen 127.0.0.1:8080 \
  --upstream https://your-project.api.sanity.io \
  --latency 200ms..1500ms \
  --error-rate 0.20 \
  --error-status 429 \
  --seed 42 \
  --metrics-listen 127.0.0.1:9090 \
  --control-listen 127.0.0.1:9091
```

## 2. Point Your App at Faultline via Env Var

Override only the API base URL when running locally (no source edits):

```bash
# Example with Next.js or any Node fetch client
NEXT_PUBLIC_API_URL=http://127.0.0.1:8080 npm run dev
```

Or probe directly with `curl`:

```bash
curl -i "http://127.0.0.1:8080/v2021-10-21/data/query/production?query=1"
```

## 3. Target Specific Endpoints or Payloads

Save `/tmp/external-api.toml`:

```toml
[proxy]
listen = "127.0.0.1:8080"
upstream = "https://api.stripe.com"
seed = 42
control_listen = "127.0.0.1:9091"

[[rules]]
name = "slow_charges"
match_method = "POST"
match_path = "/v1/charges"
probability = 0.5
action = { type = "latency", distribution = "p99_spike", base_ms = 50, spike_ms = 3000, spike_rate = 0.20, jitter_ms = 10 }

[[rules]]
name = "broken_json_response"
match_method = "GET"
match_path = "/v1/customers/*"
probability = 0.25
action = { type = "corrupt_json", mode = "broken_json" }
```

Run with hot-reload and live dashboard:

```bash
faultline up --config /tmp/external-api.toml --watch --tui
```
