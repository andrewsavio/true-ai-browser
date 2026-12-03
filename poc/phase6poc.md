# Phase 6 proof of concept

The [runnable demo](../scripts/phase6_poc.ps1) checks MCP task completion, session isolation, and password and CAPTCHA handoff against loopback fixtures.

## Run the demo

From the repository root, load the [Windows build environment](../CONTRIBUTING.md#windows-setup).

```powershell
. .\scripts\dev_env.ps1
.\scripts\phase6_poc.ps1
```

To run all eight tests, including the five required gates and the stretch workload, follow the [benchmark prerequisites](../phase_6.md#reproduce-on-windows) for Chrome, Playwright, and the local tool-calling model. The full run needs network access and takes more than 30 minutes.

```powershell
.\scripts\phase6_poc.ps1 -Full
```

## Screenshot of the verified Windows runs

![Phase 6 verification report showing PASS for sustained load, browser memory, task success, latency, and live agent integration.](assets/phase6-proof.png)

Chrome rendered the screenshot from the recorded [Phase 6 verification results](../phase_6.md). The report combines the verified soak, comparison benchmarks, and local model run.
