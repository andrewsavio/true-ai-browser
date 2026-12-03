# Phase 4 proof of concept

The [runnable demo](../examples/phase4_poc.rs) launches the actual browser MCP server as a subprocess and connects to it over stdio using the official Rust MCP client. It serves a [counter fixture](../examples/phase4_poc_fixture.html) and a separate protected-input fixture on local, operating-system-assigned ports.

## Run the demo

Start in the repository root. See the [developer guide](../CONTRIBUTING.md#windows-setup) for Windows build prerequisites.

```powershell
. .\scripts\dev_env.ps1
cargo build --locked --bin true-ai-browser-mcp
cargo run --locked --example phase4_poc
```

The demo discovers five tools and takes a semantic snapshot. It uses the returned ref for five clicks in one batch, checks that the counter advances from **0** to **5** with one net diff, and confirms that the old ref expires. It then navigates to a password fixture and verifies that the server requests human handoff and returns no protected page data. A failed check returns a nonzero exit code.

## Screenshot of a verified run

![Verified MCP demo with five tools discovered, five actions completed, one net diff, the counter changing from zero to five, an expired ref rejected, and a password handoff.](assets/phase4-proof.png)

Chrome rendered this screenshot from the HTML proof report written by the successful Rust demo. The displayed results come from the MCP tool replies.

```powershell
cargo run --locked --example phase4_poc -- --proof-html target/phase4-proof.html
Start-Process (Resolve-Path target/phase4-proof.html).Path
```

## Reproduce the Phase 4 gates

```powershell
cargo test --locked --test phase4_gates -- --nocapture --test-threads=1
```

The [Phase 4 report](../phase_4.md) covers client configuration, action references, handoff, and the transport benchmark.
