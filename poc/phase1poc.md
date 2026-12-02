# Phase 1 proof of concept

The [runnable example](../examples/phase1_poc.rs) checks the public transport API against a local HTTP/1.1 server. It uses an operating-system-assigned loopback port and requires no external endpoint or account.

## Run the demo

Start in the repository root. See the [Windows setup guide](../CONTRIBUTING.md#windows-setup) for compiler dependencies.

```powershell
. .\scripts\dev_env.ps1
cargo run --locked --example phase1_poc
```

Expected output

```text
GET /first -> 200 OK
GET /second -> 200 OK
Verified: two requests, one TCP connection, request hook observed.
```

The server accepts just one connection and verifies that the library sends `x-phase1-poc: enabled` with each request. The client validates both response bodies. A failed check returns a nonzero exit code.

## Reproduce the Phase 1 gates

```powershell
cargo test --locked --test phase1_gates -- --nocapture --test-threads=1
```

This adds the HTTPS/HTTP2 benchmark, certificate rejection, proxy failover, redirect credential handling, response decoding limits, input fixtures, timeout recovery, and the 50-connection memory check. On Windows the suite reports the process working set under load. Run the optional TLS packet audit separately using the [capture instructions](../phase_1.md#reproduce-on-windows).

## What to inspect

Read the [public request path](../src/request.rs) for hooks and response limits, then follow the [connection lease](../src/pool.rs) to see when a connection returns to the pool. The [timeout regression](../tests/phase1_gates.rs) proves that a stalled response releases the only slot and the next request still succeeds.
