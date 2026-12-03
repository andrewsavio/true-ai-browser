# Phase 5 proof of concept

The [runnable demo](../scripts/phase5_poc.ps1) executes the [four Phase 5 integration gates](../tests/phase5_gates.rs) against loopback fixtures. It uses the native MCP subprocess for the protocol audit and the real MCP dispatcher for the restriction and session recovery tests.

## Run the demo

From the repository root, load the [Windows build environment](../CONTRIBUTING.md#windows-setup) and run the demo.

```powershell
. .\scripts\dev_env.ps1
.\scripts\phase5_poc.ps1
```

| Gate | What the demo verifies |
| --- | --- |
| CDP absence | The recorded MCP and origin traffic contains no CDP messages or protocol upgrades. |
| GPU fallback | All six canvas context probes return unavailable, and the semantic snapshot exposes the page's text fallback. |
| Site restrictions | HTTP 401, 403, 429, and CAPTCHA block browser actions across six fixtures. The origin sees zero extra requests. |
| Session reliability | All 20 MCP sessions reject stale refs, stop a partial batch at the missing target, and recover after a real navigation timeout. |

The demo reports a failure if any gate fails.

## Screenshot of a verified run

![Verified Phase 5 output with four tests passed, including CDP absence, GPU fallback, session recovery, and site restrictions.](assets/phase5-proof.png)

Chrome rendered the actual test output from the HTML proof report. The runner writes the report after the gate suite exits successfully.

```powershell
.\scripts\phase5_poc.ps1 -ProofHtml target/phase5-proof.html
Start-Process (Resolve-Path target/phase5-proof.html).Path
```

See the [Phase 5 report](../phase_5.md) for the gate thresholds and MCP restriction behavior.
