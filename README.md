# True AI Browser

A Rust project building a headless browser engine for AI agents. **Phases 1 through 6 are complete.** The core combines certificate-verified HTTP transport, V8-backed browser sessions, token-budgeted semantic snapshots, and an MCP tool server.

## Run the proof of concept

On Windows x64 with the [development prerequisites](CONTRIBUTING.md#windows-setup), run this from the repository root.

```powershell
. .\scripts\dev_env.ps1
cargo run --locked --example phase1_poc
```

The demo starts a loopback HTTP server, sends two requests through the public client API, verifies the request hook, and confirms both requests used one TCP connection. See the [Phase 1 proof of concept](poc/phase1poc.md) for expected output and commands for the TLS and proxy tests.

## Run a browser session

The [Phase 2 proof of concept](poc/phase2poc.md) includes a runnable form demo and a screenshot of its verified results. The [Phase 2 report](phase_2.md) covers the session API, benchmarks, and test commands.

~~~powershell
cargo run --locked --example phase2_poc
~~~

## Inspect semantic snapshots

The [Phase 3 proof of concept](poc/phase3poc.md) includes a runnable snapshot demo and a screenshot of the verified results. The [Phase 3 report](phase_3.md) covers the snapshot API, confidence flags, canvas OCR, and the five gates.

~~~powershell
cargo run --locked --example phase3_poc
~~~

## Connect an MCP client

The [Phase 4 proof of concept](poc/phase4poc.md) includes a runnable MCP demo and a screenshot of the verified run. The [Phase 4 report](phase_4.md) documents stdio configuration, ref expiry, and the five gates.

~~~powershell
cargo build --locked --bin true-ai-browser-mcp
cargo run --locked --example phase4_poc
~~~

## Headless compatibility

The [Phase 5 proof of concept](poc/phase5poc.md) includes a runnable demo and a screenshot of all four gates passing. The [Phase 5 verification report](phase_5.md) covers the CDP audit, canvas fallback, site restrictions, and MCP session recovery.

## Parallel MCP sessions and benchmarks

The [Phase 6 proof of concept](poc/phase6poc.md) includes a runnable demo and a screenshot of the five verified gates. The [Phase 6 report](phase_6.md) covers shared session hosting, load and memory measurements, task verification, and live agent integration.

## What Phase 1 proved

| Check | Local Windows result |
| --- | --- |
| HTTP/2 throughput | 1,000 sequential HTTPS requests in 2.577 seconds over one TLS connection |
| Proxy failover | 500 requests completed. One rejected tunnel recovered through failover |
| Memory at concurrency | 22.2 MB peak process working set with 50 simultaneous HTTPS connections |
| TLS audit | Packet capture documented differences in both JA3 and JA4 from installed Chrome |
| Input fixtures | Deterministic pointer, keyboard, scroll, and touch sequences passed |

These measurements come from local debug-build fixtures. The memory figure includes both the client and test server. The [Phase 1 report](phase_1.md) records thresholds, methodology, and reproduction commands.

## Design

- **Protocol drivers.** Hyper handles HTTP framing and BoringSSL handles verified TLS. The application owns routing, connection leases, hooks, and redirect policy.
- **Connection lifecycle.** A pool key includes the origin and proxy route. A connection becomes reusable after the response body finishes. A mid-response timeout closes the connection and releases the pool slot.
- **Request policy.** Proxy failover occurs during tunnel setup. Transport failures after sending are returned directly to the caller. Cross-origin redirects strip explicit credentials by default and response collection and decompression enforce byte limits.

See the [code map and contribution guide](CONTRIBUTING.md) to jump into the implementation.
