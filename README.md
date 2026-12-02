# True AI Browser

A Rust project building a headless browser engine for AI agents. **Phase 1 is complete.** The current deliverable is an outbound transport library with certificate-verified TLS, HTTP/1.1 and HTTP/2, explicit CONNECT proxies, connection pooling, and request interception.

## Run the proof of concept

On Windows x64 with the [development prerequisites](CONTRIBUTING.md#windows-setup), run this from the repository root.

```powershell
. .\scripts\dev_env.ps1
cargo run --locked --example phase1_poc
```

The demo starts a loopback HTTP server, sends two requests through the public client API, verifies the request hook, and confirms both requests used one TCP connection. See the [Phase 1 proof of concept](poc/phase1poc.md) for expected output and commands for the TLS and proxy tests.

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

## Roadmap

The next milestone is a browser session that loads a page, builds a DOM, and runs JavaScript. Semantic snapshots and an MCP interface for external AI agents follow. Phase 1 is a library and local demo. DOM execution, AI tools, and a browser interface are future milestones.
