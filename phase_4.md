# Phase 4 — MCP tool server

The native stdio server exposes the Rust browser core to MCP clients. It serves one browser session per process, negotiates MCP initialization, lists typed tool schemas, and emits one newline-delimited JSON-RPC reply per request. Logs and startup errors use stderr. The server supports MCP 2025-11-25, 2025-06-18, and 2025-03-26 over [stdio transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports).

**Complete.** All five Phase 4 gates passed on Windows x64. The eight Phase 4 tests passed within the 55-test standard suite. The corpus, Windows OCR, and TLS packet-capture checks also passed separately.

The [runnable MCP proof of concept](poc/phase4poc.md) uses the official client to verify a batch, reference expiry, and human handoff. It includes a screenshot generated from a verified run.

## Connect an MCP client

Build the executable from the repository root on Windows.

```powershell
. .\scripts\dev_env.ps1
cargo build --locked --bin true-ai-browser-mcp
```

Point the MCP client's stdio configuration at the built executable. For example, a client that uses an `mcpServers` map can use the following entry with its own checkout path.

```json
{
  "mcpServers": {
    "true-ai-browser": {
      "command": "C:\\Projects\\true-ai-browser\\target\\debug\\true-ai-browser-mcp.exe",
      "args": ["--trust-loopback-scripts"]
    }
  }
}
```

For a local test page, serve the Phase 2 form fixture from the examples directory using Python 3.

```powershell
python -m http.server 8000 --bind 127.0.0.1 --directory examples
```

Use `browser_navigate` with `http://127.0.0.1:8000/phase2_poc_fixture.html`. Call `browser_snapshot` to obtain the references for typing a name and clicking **Submit**.

## Tools

| Tool | Arguments | Result |
| --- | --- | --- |
| `browser_navigate` | `url` | Loads an allowed HTML page and requests a fresh snapshot. |
| `browser_snapshot` | Optional `remaining_context_tokens` and `page_cursor` | Returns the token-budgeted semantic tree and its current action refs. |
| `browser_click` | `ref` | Dispatches a click or follows an allowed HTML link. |
| `browser_type` | `ref`, `text` | Replaces text in a supported HTML input or textarea and dispatches input and change events. |
| `browser_batch` | One to five `actions` with `action` set to `click` or `type` | Runs document-local actions and returns one net diff. |

Literal loopback addresses are available by default. Operators can add HTTP(S) origins with repeated `--allow-origin URL` arguments. Each load stays on its requested origin through redirects. Page scripts are off by default. The `--trust-loopback-scripts` flag enables trusted scripts on literal loopback addresses, including a bounded same-origin GET `fetch()` subset. Clicks dispatch DOM events and can expand native disclosure controls. A single submit-button click supports same-origin GET forms in the current window. POST, file uploads, full form validation, and a visual interface are outside the current scope.

### Read a large page

When a preview returns `next_cursor: "start"`, call `browser_snapshot` with `{"page_cursor":"start"}`. This starts a document-order scan from the beginning. Pass each returned `next_cursor` as the next call's `page_cursor` until it is null. The snapshot token ceiling applies to each page, and action references are valid only for the latest snapshot. If navigation or mutation invalidates a cursor, restart with `"start"`. Paged replies cover semantic DOM nodes. Canvas OCR remains available through the regular snapshot.

The practical MCP regressions exercise large-page coverage, cursor expiry, tight token budgets, and protected-page handoff.

```powershell
cargo test --locked --test phase6_gates practical_
```

## MCP compliance

**Pass.** The client completed the full cycle over child-process stdin and stdout on Windows.

The test launches the actual stdio executable and uses the [official Rust MCP SDK client](https://github.com/modelcontextprotocol/rust-sdk) to initialize, list tools, navigate, read a snapshot, click, and type. A separate protocol test verifies recovery from malformed and oversized requests.

## Reference validity

**Pass.** The server rejected refs after a new snapshot, a click, and a navigation. It accepted fresh refs and preserved the 200-token snapshot budget in the low-context fixture.

Each snapshot replaces the ref map, including when the DOM revision is unchanged. The map binds refs to the originating document and revision. A mutation clears all outstanding refs, and navigation clears the map before loading. The visible ref strings are action handles. Numeric IDs in snapshot and diff data identify semantic nodes for comparison.

## Batch efficiency

**Pass.** The five-action batch returned one 102-token diff reply. Five separate action replies used 510 tokens total, measured with the project's o200k_base tokenizer.

A batch resolves its refs before the first action and rechecks target validity between actions. Later steps can reuse refs from the starting snapshot inside the batch. A removed target stops the remaining actions and returns a partial net diff. Link navigation uses a separate `browser_click`. A protected state stops the batch and returns a handoff instead of a diff. A diff larger than 64 KiB asks the client to take a fresh snapshot.

## Mandatory handoff

**Pass.** All 10 protected fixtures triggered handoff from navigation, snapshot, click, and type. A separate test verified that a batch also stops when an action introduces a password field.

Password fields, password autocomplete controls, and detected CAPTCHA markers block automated actions across the document. The guard checks the loaded DOM, including attached and declarative shadow roots, before page scripts run and after each script or action. A protected page returns `human_handoff` with a reason and the number of completed actions. Its reply contains no refs or page contents. The user continues the protected step in a human-controlled browser.

## Transport efficiency

**Pass.** The median for 50 conversions was 123.8 ms for binary-to-JSON and 271.0 ms for generic JSON parsing and re-encoding, about 2.19× faster on the test fixture.

The core retains binary Postcard deltas and serializes the typed result directly to JSON at the transport boundary. The transport benchmark compares an already encoded binary diff with the same diff already stored as JSON. The JSON baseline parses into a generic JSON value and serializes it again. The test compares the payloads and measures seven interleaved rounds of 50 conversions. It excludes network and browser execution time.

## Reproduce the tests

```powershell
. .\scripts\dev_env.ps1
cargo test --locked --test phase4_gates -- --nocapture --test-threads=1
cargo test --locked -- --test-threads=1
```
