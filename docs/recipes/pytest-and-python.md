# Recipe: pytest Fixture (Python)

Spawn Faultline on ephemeral port `0` inside a `pytest` fixture, reseed deterministically between tests with `POST /seed`, and assert fault telemetry via `GET /stats`.

```python
import json
import subprocess
import pytest
import httpx

@pytest.fixture()
def faultline():
    proc = subprocess.Popen(
        [
            "faultline",
            "--listen", "127.0.0.1:0",
            "--upstream", "http://127.0.0.1:3000",
            "--control-listen", "127.0.0.1:0",
            "--seed", "42",
            "--json",
        ],
        stdout=subprocess.PIPE,
        text=True,
    )
    ready = json.loads(proc.stdout.readline())
    try:
        yield {
            "proxy_url": f"http://{ready['listen']}",
            "control_url": ready["control_url"],
            "seed": ready["seed"],
        }
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def test_client_handles_truncated_json(faultline):
    ctrl = faultline["control_url"]
    proxy = faultline["proxy_url"]

    httpx.put(
        f"{ctrl}/rules",
        json=[
            {
                "name": "trunc_orders",
                "match_method": "GET",
                "match_path": "/api/orders",
                "probability": 1.0,
                "action": {"type": "truncate_body", "keep_percent": 40},
            }
        ],
    ).raise_for_status()

    httpx.post(f"{ctrl}/seed", json={"seed": 42}).raise_for_status()

    resp = httpx.get(f"{proxy}/api/orders")
    assert resp.status_code == 200
    with pytest.raises(json.JSONDecodeError):
        resp.json()

    stats = httpx.get(f"{ctrl}/stats").json()
    assert stats["metrics"]["trunc"] == 1
```
