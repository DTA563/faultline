# Recipe: GitHub Actions Deterministic CI Sidecar

Run Faultline as a lightweight non-root distroless sidecar using `ghcr.io/dta563/faultline:latest`. Every failure logs the exact `--seed` so you can replay it identically on your laptop.

```yaml
name: Chaos Integration Tests

on:
  pull_request:
  workflow_dispatch:
    inputs:
      seed:
        description: "Deterministic Faultline seed to replay"
        required: false
        default: "42"
        type: string

jobs:
  integration:
    runs-on: ubuntu-latest
    env:
      FAULTLINE_SEED: ${{ inputs.seed || '42' }}
    steps:
      - uses: actions/checkout@v4

      - name: Start upstream service
        run: |
          # Replace with your app server startup command
          python3 -m http.server 3000 --bind 127.0.0.1 </dev/null >/tmp/up.log 2>&1 &

      - name: Start Faultline sidecar
        run: |
          docker run -d --name faultline --network host \
            ghcr.io/dta563/faultline:latest \
            --listen 127.0.0.1:8080 \
            --upstream http://127.0.0.1:3000 \
            --latency 50ms..250ms \
            --error-rate 0.15 \
            --error-status 503 \
            --metrics-listen 127.0.0.1:9090 \
            --control-listen 127.0.0.1:9091 \
            --seed "$FAULTLINE_SEED"

          for i in $(seq 1 30); do
            if curl --fail --silent http://127.0.0.1:9091/health >/dev/null; then
              exit 0
            fi
            sleep 0.2
          done
          docker logs faultline
          exit 1

      - name: Run test suite against Faultline
        env:
          API_BASE_URL: http://127.0.0.1:8080
        run: |
          # Replace with npm test, pytest, cargo test, etc.
          curl --silent --output /dev/null --write-out "HTTP %{http_code}\n" "$API_BASE_URL/"

      - name: Print fault stats
        if: always()
        run: |
          curl --silent http://127.0.0.1:9091/stats || true
          echo ""
          echo "Replay locally with: --seed $FAULTLINE_SEED"
          docker rm -f faultline >/dev/null 2>&1 || true
```

See also [examples/ci-sidecar.yml](../../examples/ci-sidecar.yml) for a full copy-pasteable workflow file.
