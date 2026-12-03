# Phase 2 proof of concept

The [runnable demo](../examples/phase2_poc.rs) opens a browser session and loads a [trusted HTML form](../examples/phase2_poc_fixture.html) from a loopback HTTP server. It finds the input associated with the form label, enters Ada, and clicks the button. V8 runs the fixture’s submit handler and updates the Rust-owned DOM.

## Run the demo

From the repository root, use the compiler setup in the [developer guide](../CONTRIBUTING.md#windows-setup).

```powershell
. .\scripts\dev_env.ps1
cargo run --locked --example phase2_poc
```

The demo verifies that the output changes from `Awaiting submission` to `Thanks, Ada!` and that Rust records the transition to `data-state="complete"`. A failed check returns a nonzero exit status.

## Screenshot of a verified run

![Proof report from the Phase 2 demo. The form output changes from Awaiting submission to Thanks, Ada! and the Rust DOM records four mutations.](assets/phase2-proof.png)

The screenshot shows the HTML proof report written by the successful demo run. It records the values read from the V8 session and the mutation log. Chrome renders the report for the screenshot.

```powershell
cargo run --locked --example phase2_poc -- --proof-html target/phase2-proof.html
Start-Process (Resolve-Path target/phase2-proof.html).Path
```

## Reproduce the Phase 2 gates

```powershell
cargo test --locked --test phase2_gates -- --nocapture --test-threads=1
```

The [Phase 2 report](../phase_2.md) records the parser corpus, memory measurements, isolate checkout timing, and headless execution checks.
