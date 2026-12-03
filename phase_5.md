# Phase 5 verification

**Complete.** All four approved gates passed on Windows. Site restriction handling and session reliability are the approved replacements for the original detection-rate and human-behavior consistency checks.

The full suite passed 63 tests, including the four opt-in regression tests from earlier phases.

## CDP absence

**Pass.** The recorded session contained 21 MCP requests and notifications, 20 MCP replies, and two loopback HTTP requests. The audit observed zero CDP messages at those boundaries.

The integration test launches the native MCP subprocess and records its complete stdio exchange. It initializes the connection, navigates to a loopback page, types into a field, performs ten clicks, follows a link, and closes the session. The loopback server records the origin's HTTP requests. The audit verifies the MCP message types and checks the origin requests for protocol upgrades. [Chrome DevTools Protocol reference](https://chromedevtools.github.io/devtools-protocol/)

The test covers the subprocess's MCP pipes and the fixture's HTTP request logs. The normal dependency graph is also checked for Chrome driver, CDP client, and WebSocket transport libraries.

## GPU absence and page fallback

**Pass.** All six canvas context probes reported that the context was unavailable. The fixture continued running and exposed its text fallback.

An HTML canvas reports unavailable contexts by returning `null` from `getContext`. A trusted page can check the result and use its authored text fallback. A normal element such as `body` has no canvas methods. The engine exposes no WebGL or WebGPU rendering interfaces. [HTML canvas reference](https://html.spec.whatwg.org/multipage/canvas.html#dom-canvas-getcontext)

The test checks WebGL, WebGL 2, experimental WebGL, WebGPU, 2D, and bitmap renderer context requests. It verifies that the page script finishes, the text fallback appears in the semantic snapshot, and the canvas still lowers tree confidence. Optional OCR still requires a caller-supplied canvas image.

## Site restriction handling

**Pass.** All six fixtures returned the expected MCP result with zero additional HTTP requests. The fixtures cover HTTP 401, 403, 429 with three `Retry-After` variants, and a CAPTCHA. The test exercises direct navigation, link navigation, and subsequent snapshot, click, type, and batch calls.

When navigation encounters HTTP 401, 403, or 429, MCP returns `restricted` with `http_status` and, when available, normalized `retry_after_seconds`. The browser discards the response body before parsing and invalidates the previous references. HTTP delay values are advisory and the browser schedules no retry. CAPTCHA responses return `human_handoff` with reason `captcha`. Both outcomes block snapshots and actions and expose no page contents or action references. [HTTP Retry-After](https://www.rfc-editor.org/rfc/rfc9110.html#name-retry-after) · [HTTP 429](https://www.rfc-editor.org/rfc/rfc6585.html#section-4)

## Session reliability under failure

**Pass.** All 20 fresh MCP sessions completed the 14-call workflow. All 40 stale-reference attempts were rejected without a DOM change. Each batch stopped after one action when its next target disappeared. The reported diffs matched the snapshot revisions, status text, and removed element.

Each session sent one request to an origin that deliberately withheld a response. The navigation timed out, the existing document and its revision were preserved, and a fresh snapshot issued new references that allowed the workflow to finish.

## Reproduce the four gates

```powershell
. .\scripts\dev_env.ps1
cargo test --locked --test phase5_gates -- --nocapture --test-threads=1
```
