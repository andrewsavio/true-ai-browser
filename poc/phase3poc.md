# Phase 3 proof of concept

The [runnable demo](../examples/phase3_poc.rs) loads a [local report page](../examples/phase3_poc_fixture.html) in a V8-backed browser session. It captures the semantic tree, clicks **Publish report**, and verifies the resulting binary delta against the new snapshot.

## Run the demo

Start in the repository root. See the [developer guide](../CONTRIBUTING.md#windows-setup) for Windows build prerequisites.

```powershell
. .\scripts\dev_env.ps1
cargo run --locked --example phase3_poc
```

The demo checks both token limits and confirms the **Publish report** control remains in the smaller payload. It verifies the status changes from **Awaiting review** to **Report ready**, the binary delta reconstructs the new snapshot, and the test instruction is redacted. The visible canvas reduces tree confidence and triggers a request for a caller-provided image. A failed check returns a nonzero exit code.

## Screenshot of a verified run

![Verified Phase 3 report with default and reduced token counts, an updated report status, a binary delta, canvas confidence, and one redacted field.](assets/phase3-proof.png)

Chrome rendered this screenshot from the HTML proof report emitted by the successful Rust demo. The token counts, status labels, delta size, confidence score, and redaction count come from the verified run.

```powershell
cargo run --locked --example phase3_poc -- --proof-html target/phase3-proof.html
Start-Process (Resolve-Path target/phase3-proof.html).Path
```

## Reproduce the Phase 3 gates

```powershell
cargo test --locked --test phase3_gates -- --nocapture --test-threads=1
```

The [Phase 3 report](../phase_3.md#reproduce-the-gates) includes commands for the separate public-site token test and the Windows OCR test.
