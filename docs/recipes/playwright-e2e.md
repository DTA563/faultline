# Recipe: Playwright End-to-End Tests with the Control HTTP API

Use Faultline's `--json` mode and ephemeral port `0` so Playwright tests never collide on fixed ports, toggle faults per test case, and assert exact fault counts.

## Helper (`tests/faultline.ts`)

```ts
import { spawn, ChildProcess } from "node:child_process";
import readline from "node:readline";

export interface FaultlineInstance {
  proxyUrl: string;
  controlUrl: string;
  seed: number;
  proc: ChildProcess;
  stop: () => void;
}

export async function startFaultline(upstream: string, seed = 42): Promise<FaultlineInstance> {
  const proc = spawn("faultline", [
    "--listen", "127.0.0.1:0",
    "--upstream", upstream,
    "--control-listen", "127.0.0.1:0",
    "--seed", String(seed),
    "--json",
  ]);

  const rl = readline.createInterface({ input: proc.stdout! });
  const ready = await new Promise<any>((resolve, reject) => {
    rl.once("line", (line) => resolve(JSON.parse(line)));
    proc.once("error", reject);
  });

  return {
    proxyUrl: `http://${ready.listen}`,
    controlUrl: ready.control_url,
    seed: ready.seed,
    proc,
    stop: () => proc.kill("SIGTERM"),
  };
}
```

## Playwright Spec (`tests/checkout-resilience.spec.ts`)

```ts
import { test, expect } from "@playwright/test";
import { startFaultline } from "./faultline";

test("shows retry banner on HTTP 429 and recovers", async ({ page }) => {
  const fl = await startFaultline("http://127.0.0.1:3000", 42);
  try {
    await fetch(`${fl.controlUrl}/rules`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        name: "rate_limit_checkout",
        match_method: "POST",
        match_path: "/api/checkout",
        probability: 1.0,
        action: { type: "http_error", status: 429, body: '{"error":"rate_limited"}' },
      }),
    });

    // Configure your app under test to hit fl.proxyUrl
    await page.goto(`${fl.proxyUrl}/checkout`);
    await page.getByRole("button", { name: "Pay" }).click();
    await expect(page.getByText(/too many requests/i)).toBeVisible();

    // Disable the rule and confirm recovery
    await fetch(`${fl.controlUrl}/rules/rate_limit_checkout/disable`, { method: "POST" });
    await page.getByRole("button", { name: "Retry" }).click();
    await expect(page.getByText(/confirmed/i)).toBeVisible();

    const stats = await fetch(`${fl.controlUrl}/stats`).then((r) => r.json());
    expect(stats.metrics.fault).toBeGreaterThanOrEqual(1);
  } finally {
    fl.stop();
  }
});
```
