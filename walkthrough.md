# Faultline Walkthrough (Plain-English Guide)

Welcome to Faultline. This guide explains what Faultline is, why it exists, and how to use every feature in plain English, with no programming required. Every abbreviation or short technical word is spelled out and explained the first time it appears, and there is a complete glossary at the end you can jump to anytime.

---

## 1. What Faultline Is (and Why You Would Use It)

When people build software, they usually test it when everything goes right: the internet is fast, servers answer immediately, and every message arrives complete. In the real world, things break. A payment service freezes for a few seconds, a server gets overloaded and refuses requests, a response gets cut off halfway through, or a network connection suddenly snaps shut.

**Faultline** lets you safely practice handling those real-world failures before your users ever see them.

It works as a **reverse proxy** (a middleman program that stands in front of another server, accepts incoming requests from your app, and forwards them along). Instead of your app talking directly to your **upstream** server (the real destination server or web service that actually handles the request, such as an **API**, Application Programming Interface, which is a structured service that apps use to exchange data), your app talks to Faultline first. Faultline passes the message to the upstream server and sends the answer back to your app, except when you tell it to inject a controlled failure along the way.

Because Faultline runs as one standalone program with no extra background services to install, you can run it on your own computer during development or inside **CI** (Continuous Integration, an automated system that runs your tests every time you save or upload new code).

---

## 2. The Big Idea: Repeatable Chaos with a Seed

Most failure-testing tools are purely random. If a test crashes on Tuesday, you may never be able to reproduce the exact same failure again on Wednesday to confirm you fixed it.

Faultline solves this using **deterministic testing** (testing where the exact same starting setup always produces the exact same sequence of events). Behind the scenes, it uses a **PRNG** (Pseudorandom Number Generator, a math formula that creates a stream of unpredictable-looking numbers from a single starting number). That starting number is called a **seed**.

- When you give Faultline a seed (for example, the number 42), it rolls the dice in the exact same order every single time you run it.
- If an automated test fails in CI (Continuous Integration) and prints out the seed number that was used, you can restart Faultline on your own laptop with that exact same seed and replay the identical sequence of delays, errors, cut-off responses, and dropped connections.
- If you do not choose a seed, Faultline picks a random one when it starts and prints it at the top of the screen so you can copy it and reuse it later.

Faultline also keeps a strict safety promise called **byte-for-byte passthrough** (meaning every single piece of data passes through completely unchanged). Whenever no rules match a request, or a rule has a probability of zero, Faultline leaves the response status, headers (extra labeled information attached to a message, such as its format or date), and body (the main content of the message) untouched.

---

## 3. Getting Faultline Ready to Run

You have several easy ways to get the Faultline program onto your computer:

1. **Install with Homebrew (macOS and Linux):**
   If you use Homebrew (a popular software installer for Apple and Linux computers), add the Faultline tap (an extra software catalog hosted on GitHub) and install Faultline in two short steps.
2. **Install with Cargo or Cargo Binstall (Rust users):**
   Using **Cargo** (Rust's official tool for downloading helper packages, building programs, and running tests), you can install the package named faultline-proxy from **crates.io** (Rust's central public package registry). If you have **Cargo Binstall** (a helper that downloads ready-made programs instead of compiling from scratch), it grabs the prebuilt Faultline program automatically in seconds.
3. **Run with Docker (GitHub Container Registry):**
   You can pull the ready-made container image directly from **GHCR** (GitHub Container Registry, GitHub's built-in storage service for ready-to-run Docker containers).
4. **Download a ready-to-run copy from GitHub Releases:**
   Visit the Releases page of the Faultline repository on GitHub and download the archive built for your computer (Linux, macOS on Apple Silicon or Intel, or Windows). Extract the archive to find the Faultline program, the license, the README guide, and an example rules file. You can also compare your downloaded file against the included **SHA-256** (Secure Hash Algorithm 256-bit, a unique digital fingerprint generated from a file's contents) checksum list to confirm the download was not altered or corrupted.
5. **Build it yourself from the source files:**
   If you have Rust (the programming language Faultline is written in) installed, Cargo can build an optimized release copy right from the project folder. Once built, Faultline is a single small executable file with no extra libraries needed.

---

## 4. Two Ways to Use Faultline

Faultline offers two modes so you can pick between fast experiments and detailed reusable setups.

### Mode A: Quick Test Mode (Ad-Hoc Mode)

When you just want to break things quickly without writing a settings file, you pass options straight into the **CLI** (Command-Line Interface, the text window where you type commands to run programs). In Quick Test Mode, you tell Faultline:

- **Listen address:** The local network address and port number where Faultline waits for your app to connect. This usually uses **localhost** (a nickname for your own computer, written as the **IP**, Internet Protocol, address 127.0.0.1) followed by a port number (a numbered door on your computer, such as 8080, that keeps different programs separated).
- **Upstream address:** The **URL** (Uniform Resource Locator, the full web address) of the real server Faultline should forward requests to. This supports both plain **HTTP** (Hypertext Transfer Protocol, the standard language web browsers and apps use to request and send web data) and encrypted **HTTPS** (Hypertext Transfer Protocol Secure, which protects traffic using **TLS**, Transport Layer Security, a cryptographic shield that keeps messages private and verifies the server's identity).
- **Optional latency (delay) range:** A minimum and maximum pause to add before forwarding a request, written in **ms** (milliseconds, where 1,000 milliseconds equals 1 second) or **s** (seconds). You can give a range (such as 200 to 1,500 milliseconds) or one fixed value.
- **Optional error rate:** A number between 0 and 1 showing how often Faultline should reply with an error instead of calling the real server (for example, 0.15 means 15 percent of requests).
- **Optional error status:** Which HTTP status number to send back when the error rate triggers. If you do not pick one, it defaults to **HTTP 503** (Service Unavailable, the standard message saying a server is temporarily unable to handle the request), or you can change it to another code such as **HTTP 429** (Too Many Requests, meaning you have hit a rate limit).
- **Optional seed:** A whole number that locks in the exact sequence of failures for replay.
- **Optional metrics address:** A separate local address where Faultline shares live counting statistics (explained in Section 9).
- **Optional interactive dashboard switch:** Opens the live visual screen inside your terminal (explained in Section 8).

### Mode B: Saved Rules File Mode (Config File Mode)

For realistic testing, you write your rules once in a **TOML** (Tom's Obvious Minimal Language, a clean, human-readable text format for settings files that looks like labeled sections and simple key-and-value pairs) file, usually named faultline.toml. There is a ready-made sample file inside the project's examples folder.

A rules file contains two parts:

- **The Proxy section:** Stores the listen address, the upstream address, an optional seed, an optional metrics address, and an optional live control address (explained in Section 10).
- **The Rules list:** One or more named rules, each describing:
  - **Name:** A short label you invent (such as "slow_checkout" or "rate_storm") so logs and reports are easy to read.
  - **Optional request method:** Limits the rule to one type of HTTP action, such as **GET** (a request to read or fetch data) or **POST** (a request to send or create new data). If you leave it blank, the rule applies to every method.
  - **Path pattern:** Which part of the web address the rule watches (for example, "/api/orders" matches that exact path, while a star wildcard matches anything beneath it). Query parameters (extra filter words after a question mark in a web address) are ignored during path matching so rules stay predictable.
  - **Optional header matching:** Limits the rule to requests carrying specific HTTP headers (for example, only traffic marked with a staging environment label).
  - **Optional query matching:** Limits the rule to requests with specific query parameters after the question mark in the web address (for example, only requests asking for a specific region).
  - **Optional JSON body matching:** Limits the rule to requests whose **JSON** (JavaScript Object Notation, a common structured data format) content holds a specific value, even deep inside nested sections or lists. Faultline only reads the request body when a matching active rule asks for it, and always passes the exact untouched message onward to the real server.
  - **Probability:** A number from 0.0 (never happens) to 1.0 (always happens). For example, 0.25 means roughly 1 out of every 4 matching requests triggers the rule.
  - **Action:** Which specific type of failure to inject (described in Section 5).

Before you start Faultline, you can run its built-in **check** command on your rules file. It validates the syntax, addresses, probability bounds, and action settings without starting the proxy, telling you clearly if anything is mistyped. You can also override the listen address, upstream address, seed, or metrics address from the command line when launching with a saved file, which makes replaying a specific CI (Continuous Integration) seed effortless without editing the file.

**How Faultline Picks a Rule (First-Triggered Wins):**
If a single incoming request matches more than one rule, Faultline checks the matching rules in the exact order they appear in your file. For each matching rule, it rolls its deterministic dice. The very first rule that triggers is the one that runs for that request, and Faultline stops checking the remaining rules for that request. Put your most specific or highest-priority rules near the top of the file.

---

## 5. Every Failure Type Faultline Can Simulate

Faultline can recreate six distinct kinds of real-world network and server trouble:

| Failure Name | Plain-English Meaning | When It Helps Most |
| :--- | :--- | :--- |
| **Latency (Delay / Jitter)** | Waits for a chosen number of milliseconds before passing the request to the real server, using either an even spread, a bell-curve average, a real-world skewed curve, or rare sudden spikes. | Testing loading spinners, timeouts, and slow third-party services. |
| **HTTP Error (Short-Circuit Error)** | Replies immediately with a fake error status (like HTTP 429 Too Many Requests or HTTP 503 Service Unavailable), custom message text, and custom headers, without ever contacting the real server. | Testing retry logic, rate-limit backoff timers, and friendly error screens. |
| **Truncate Body (Cut-Off Response)** | Forwards the request to the real server, receives the reply, then chops off the end so only a chosen percentage of the original data is delivered. Faultline updates the reported message length so your app actually reads the partial reply instead of stalling. | Testing how your app handles half-finished downloads or cut-off data. |
| **Bandwidth Throttle (Slow Connection)** | Delivers the real server's reply slowly at a capped speed measured in **B/s** (bytes per second, where 1 byte is roughly one letter or character of plain text). | Testing large exports, sluggish mobile networks, and streaming timeouts. |
| **Corrupt Bytes (or Corrupt JSON)** | Intentionally scrambles the reply data in one of three repeatable ways (detailed below) while leaving the status code intact. | Testing defensive data parsing so bad server replies do not crash your app. |
| **Drop Connection** | Immediately closes the **TCP** (Transmission Control Protocol, the underlying internet connection that guarantees messages arrive intact) connection before sending a single word of a reply, and never calls the real server. | Testing sudden network drops, crashed servers, and socket-reset handling. |

**The Three Corruption Modes:**
When you use the Corrupt Bytes rule (also accepted under the shorter alias Corrupt JSON, where **JSON**, JavaScript Object Notation, is the most common text format apps use to exchange structured data), you can choose one of three behaviors:

- **Broken JSON:** Removes the closing bracket or brace (and a few characters before it) so structured data becomes invalid and fails to parse.
- **Invalid UTF-8:** Inserts invalid byte markers in the middle of the reply so it breaks **UTF-8** (Unicode Transformation Format 8-bit, the standard way computers encode text characters across languages).
- **Flip Bytes:** Deterministically flips a chosen number of individual bytes inside the reply using the seed, keeping the total length identical while subtly altering the contents.

**Realistic Delay Shapes (Latency Distributions):**
Instead of picking only from a flat range, Faultline lets you pick four realistic delay shapes:

- **Uniform (Flat Range):** Every pause between the minimum and maximum is equally likely.
- **Normal (Bell Curve):** Most pauses cluster near a typical average, with fewer unusually fast or unusually slow ones.
- **Log-Normal (Skewed Real-World Curve):** Most replies stay quick while a small tail stretches much longer, closely matching real internet and database behavior.
- **P99 Spike (Rare Sudden Stalls):** Nearly every request finishes near a fast baseline, while a chosen tiny percentage (for example, 1 percent, often called the **P99** or 99th percentile tail) hits a dramatic sudden pause.

**Modern Protocols (HTTP/2, gRPC, and WebSockets):**
Beyond regular web traffic, Faultline also handles modern connection styles cleanly:

- **HTTP/2** (Hypertext Transfer Protocol version 2, a faster, newer version of HTTP that sends multiple messages over one connection) and **gRPC** (Google Remote Procedure Call, a high-speed service-to-service communication style built on top of HTTP/2, including its end-of-message status trailers).
- **WebSockets** (a two-way live connection that stays open so an app and server can stream instant chat, ticker, or live update messages back and forth). Faultline checks your rules before opening the live tunnel, so you can cleanly test rejected handshakes, sudden connection drops, or slow startup delays.

---

## 6. Reading the Live Output

When Faultline starts in standard terminal mode, it prints a banner across the top showing:

- The Faultline version number.
- The active **seed** number (always copy this if you want to replay a session later).
- The proxy listen address pointing to the upstream address.
- The Prometheus metrics address (only when metrics are turned on).
- A watch notice if live hot-reload is turned on.

Below the banner, every handled request prints one color-coded line containing the exact local time, the HTTP method (like GET or POST), the request path, a short colored tag, the resulting HTTP status, and extra detail (such as how many milliseconds were added or which rule triggered).

| Tag | Color | What Happened |
| :--- | :--- | :--- |
| **PASS** | Green | No fault triggered; the request passed through unchanged (or **HTTP 502**, Bad Gateway, if the real upstream server could not be reached). |
| **JITTER** | Yellow | Extra delay was injected before forwarding the request. |
| **FAULT** | Red | A fake HTTP error reply was returned immediately without calling the real server. |
| **TRUNC** | Magenta | The upstream reply was cut off at the configured percentage. |
| **THROTTLE** | Cyan | The upstream reply was slowed down to the configured bytes per second limit. |
| **CORRUPT** | Magenta | The upstream reply data was intentionally scrambled using the selected corruption mode. |
| **DROP** | Bright Red | The TCP connection was aborted immediately with no reply sent. |
| **RELOAD** | Cyan | Your rules file was edited and reloaded cleanly without restarting Faultline. |
| **RELOAD ERR** | Red | Your rules file had a mistake after an edit, so Faultline kept the previous working rules running. |

If you redirect Faultline's output to a log file or run it inside an automated system that does not support colors, Faultline automatically drops the color codes so your logs stay clean and readable.

---

## 7. Live Hot-Reload (Watch Mode)

When you launch Faultline from a saved rules file with **watch mode** enabled, it monitors the folder holding your settings file. Whenever you edit and save the file (including editors that save to a temporary file and rename it), Faultline waits roughly one tenth of a second to let rapid save bursts settle, checks the updated file, and swaps the new rules in atomically (meaning in-flight requests either see the complete old rules or the complete new rules, never a half-updated mix).

Three helpful safety behaviors happen automatically:

1. **Mistake protection:** If you accidentally save a typo or an invalid setting (such as a probability above 1.0), Faultline prints a clear reload error notice and keeps running with the last valid rule set so your session never crashes.
2. **Saved toggle memory:** If you temporarily turned off a rule using the interactive dashboard and then saved an unrelated edit to your rules file, Faultline matches rules by name and keeps that rule turned off. Newly added rules start turned on.
3. **Clear notices in both modes:** Whether you are using standard scrolling logs or the interactive dashboard, every successful reload and every failed reload is immediately announced.

---

## 8. Using the Interactive Dashboard (TUI)

You can open Faultline's interactive **TUI** (Terminal User Interface, a full-screen dashboard drawn with text inside your terminal window) in either Saved Rules File Mode or Quick Test Mode. When the dashboard is open, normal background scrolling logs are silenced so they never mess up the screen layout.

The dashboard is divided into four areas:

- **Top summary bar:** Displays the version, active seed, proxy address pointing to the upstream address, optional metrics address, whether watch mode is active, total requests handled, and total faults injected.
- **Left panel (Rules table):** Lists every loaded rule with a checkbox showing whether it is active (`[x]`) or paused (`[ ]`), its name, its method and path pattern, its probability percentage, and a short plain summary of its action. The currently highlighted row moves as you press the navigation keys.
- **Right panel (Live request log):** Displays the most recent 500 requests with the same color-coded tags described in Section 6 (older entries automatically roll off the top so memory usage stays tiny).
- **Bottom footer bar:** Reminds you of every keyboard shortcut and displays live status messages (such as when a rule is toggled or when your rules file finishes reloading).

### Keyboard Shortcuts

| Key | Action |
| :--- | :--- |
| **Up Arrow** or **k** | Move the rule selection highlight upward. |
| **Down Arrow** or **j** | Move the rule selection highlight downward. |
| **Space** or **Enter** | Toggle the highlighted rule between enabled and paused immediately. |
| **a** | Enable all loaded rules at once. |
| **n** | Disable (pause) all loaded rules at once. |
| **q** or **Control + C** | Cleanly exit the dashboard, restore your terminal, and stop Faultline. |

---

## 9. Tracking Numbers with Prometheus Metrics

When you want charts, alerts, or automated pass/fail counts after a test run, you can tell Faultline to open a metrics address. It then serves a standard text page designed for **Prometheus** (a popular open-source monitoring tool that collects and graphs numerical counters from running services).

That page exposes four plain-text counters:

- **Total requests by outcome:** Counts how many requests ended as pass, jitter, fault, trunc, drop, throttle, or corrupt.
- **Total faults injected per rule:** Breaks down how many times each named rule fired and which failure type it applied.
- **Total injected latency in milliseconds:** Adds up all the artificial delay Faultline inserted across the session.
- **Total requests with injected latency:** Counts how many requests received artificial delay (divide the total delay by this count to get the average injected delay).

Your automated test suite can also poll this metrics address briefly after starting Faultline to confirm the proxy is awake and ready to accept traffic before running tests.

---

## 10. Controlling Faultline Live from Automated Tests (Control HTTP API)

When you turn on the optional Control HTTP API address, Faultline opens a separate local door for automated test scripts (or any HTTP tool) to steer Faultline while it is already running, with no restart needed.

Through this control door, your tests can:

- Check health, the current Faultline version, the active seed number, and live counting statistics.
- List every loaded rule along with whether it is currently active or paused.
- Enable, disable, or toggle individual rules (by name or position number) or flip every rule at once.
- Add a brand-new rule, replace the whole rule list safely (if a rule has a mistake, Faultline refuses it and leaves the existing working rules untouched), or remove a rule.
- Reset the seed number live so a test suite can replay an identical failure sequence inside the same running session.

## 11. Running Faultline in Automated Testing (CI and Docker)

Faultline is built to drop straight into automated testing pipelines.

- **Docker** (a tool that packages an application and everything it needs into one lightweight, portable box called a **container**): The project includes a ready-to-use recipe (Dockerfile) that builds a very small, security-hardened container running as a non-administrator user. It exposes port 8080 for proxy traffic and port 9090 for Prometheus metrics.
- **Sidecar pattern:** A **sidecar** is a helper container that runs right beside your main app or test runner during a job. By running Faultline as a sidecar with a fixed seed (such as 42), every run of your test suite faces the exact same realistic failure patterns. If a test breaks, your team grabs the seed from the test report and reproduces the exact bug locally.
- **Example workflow file:** Inside the project's examples folder, you will find a file named ci-sidecar.yml written in **YAML** (YAML Ain't Markup Language, the indented text format GitHub Actions uses to define automated workflows). You can copy it into your own project's workflows folder to start Faultline as a sidecar, wait until its metrics endpoint responds, run your tests against it, and print final fault statistics when the tests finish.

Every change pushed to Faultline's own GitHub repository is automatically checked by a CI (Continuous Integration) workflow that verifies formatting, code warnings, all automated unit and integration tests, the example rules file, and the Docker container build. When a new version tag is pushed, a separate Release workflow automatically builds downloadable archives for Linux, macOS, and Windows along with SHA-256 checksums.

---

## 12. Your First 5-Minute Walkthrough (Step by Step)

Here is a simple way to experience everything Faultline does in about five minutes:

1. **Have a test server ready:** Start any local web server or app on your computer (or launch the built-in Faultline demo API example, which listens on localhost port 3000 and speaks regular HTTP, HTTP/2, and WebSockets).
2. **Validate the example rules file:** Run Faultline's check option against the included example file to see it confirm the addresses, rule count, and seed number.
3. **Start Faultline with Watch mode and the Interactive Dashboard:** Launch Faultline in Saved Rules File Mode pointing at the example file, turning on both watch mode and the interactive dashboard. You will see the full-screen terminal layout appear with the four sample rules on the left and an empty live request log on the right.
4. **Point a test request at Faultline:** Send a few requests to Faultline's listen address (localhost port 8080) instead of your real server's address (localhost port 3000). Watch color-coded entries roll into the right-hand panel while the request and fault counters climb along the top bar.
5. **Pause a rule live:** Use the Down arrow key (or the letter j) to highlight a rule in the left panel, then press Space to uncheck it. Send more requests and notice that rule stops triggering immediately with no restart needed.
6. **Edit the rules file while Faultline is running:** Open the rules file in your text editor, adjust a probability or add a new rule, and save it. Watch the bottom status bar announce the reload and the left panel update automatically, while the rule you paused stays paused.
7. **Test mistake protection:** Intentionally type a broken probability (like 5.0) and save. Faultline shows a reload error banner and keeps your previous working rules alive. Fix the number, save again, and watch it recover cleanly.
8. **Replay the exact session:** Press q to exit cleanly, write down the seed number shown in the top bar, and restart Faultline using that same seed. Send the same requests again and watch the exact same sequence of passes, delays, and faults play out in order.

---

## 13. Plain-English Glossary of Abbreviations and Short Terms

| Term | Full Name / Meaning |
| :--- | :--- |
| **Ad-hoc** | Done on the spot for a quick task without creating a permanent rules file. |
| **API** | Application Programming Interface: a structured service that lets software applications talk to each other and exchange data. |
| **B/s** | Bytes per second: a measure of data transfer speed (one byte is roughly one plain text character). |
| **Cargo** | Rust's official tool for managing helper packages, compiling programs, and running tests. |
| **CI** | Continuous Integration: an automated system (such as GitHub Actions) that builds and tests code whenever changes are pushed. |
| **CLI** | Command-Line Interface: a text-based window where you type commands to run and configure programs. |
| **Container** | A lightweight, self-contained box (created by Docker) that bundles a program so it runs identically on any computer. |
| **Deterministic** | Always producing the exact same result when given the same starting input (here, the same seed). |
| **Docker** | A platform for building and running applications inside portable containers. |
| **GET** | An HTTP request method used to ask a server to read or send back data. |
| **Header** | Extra labeled metadata attached to an HTTP message (such as content format, message length, or retry timing). |
| **HTTP** | Hypertext Transfer Protocol: the standard set of rules apps and browsers use to send requests and receive web replies. |
| **HTTP 200** | The HTTP status code meaning "OK" (the request succeeded). |
| **HTTP 429** | The HTTP status code meaning "Too Many Requests" (a server telling your app to slow down). |
| **HTTP 502** | The HTTP status code meaning "Bad Gateway" (Faultline could not reach the upstream server). |
| **HTTP 503** | The HTTP status code meaning "Service Unavailable" (the default error Faultline sends in Quick Test Mode). |
| **HTTPS** | Hypertext Transfer Protocol Secure: HTTP protected by encryption using TLS. |
| **IP** | Internet Protocol: the numeric addressing system computers use to find each other (for example, 127.0.0.1). |
| **Jitter** | Random variation in response delay, mimicking real-world network slowdowns. |
| **JSON** | JavaScript Object Notation: a common text format for organizing structured data using braces and labeled fields. |
| **localhost** | A nickname that always points back to the computer you are currently using (address 127.0.0.1). |
| **ms** | Milliseconds: one thousandth of a second (1,000 ms equals 1 second). |
| **POST** | An HTTP request method used to send new data or trigger an action on a server. |
| **PRNG** | Pseudorandom Number Generator: a repeatable math formula that produces a stream of random-looking values from a seed. |
| **Prometheus** | A widely used open-source monitoring tool that collects numerical counters from services over HTTP. |
| **Reverse Proxy** | A middleman server that receives requests from your app, forwards them to another server, and returns the reply. |
| **Seed** | The starting whole number fed into Faultline's PRNG so an entire sequence of faults can be replayed identically. |
| **SHA-256** | Secure Hash Algorithm 256-bit: a digital fingerprint used to verify that a downloaded file is complete and unaltered. |
| **Sidecar** | A helper container running alongside your app or test suite inside an automated pipeline. |
| **TCP** | Transmission Control Protocol: the reliable network connection layer underneath HTTP traffic. |
| **TLS** | Transport Layer Security: the encryption system that keeps HTTPS traffic private and verifies server identity. |
| **TOML** | Tom's Obvious Minimal Language: a simple, human-readable text format used for Faultline's settings files. |
| **TUI** | Terminal User Interface: an interactive full-screen dashboard displayed with text inside your terminal window. |
| **Upstream** | The real destination server that Faultline forwards requests to. |
| **URL** | Uniform Resource Locator: a complete web address (such as one starting with http or https). |
| **UTF-8** | Unicode Transformation Format 8-bit: the standard encoding used to represent text characters in modern software. |
| **crates.io** | Rust's official public registry where reusable packages and command-line tools are published. |
| **GHCR** | GitHub Container Registry: GitHub's built-in service for hosting and downloading ready-made Docker container images. |
| **gRPC** | Google Remote Procedure Call: a fast service-to-service communication system built on top of HTTP/2. |
| **HTTP/2** | Hypertext Transfer Protocol version 2: a faster, newer version of HTTP supporting multiple streams and trailers on one connection. |
| **P99** | The 99th percentile: a way to describe the slowest 1 percent of requests in a real system. |
| **WebSocket** | A long-lived, two-way network connection used for live streaming updates between an app and a server. |
| **YAML** | YAML Ain't Markup Language: an indented text format used by GitHub Actions for automated workflow files. |
