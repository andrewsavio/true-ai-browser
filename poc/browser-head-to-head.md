# True AI Browser, Lightpanda, and Chromium

**After the fixes, all three browsers completed 49 of 49 trials.** True AI Browser was faster than Chromium on six of seven tasks. Lightpanda had the fastest median on every task.

## Results after the fixes

Each browser passed all seven repetitions of every task. Times are medians in milliseconds.

| Task | True AI Browser | Lightpanda | Chromium |
| --- | ---: | ---: | ---: |
| Read 120 catalogue entries and the footer | 102.64 | 13.83 | 65.39 |
| Follow a link and read the course duration | 27.72 | 16.29 | 142.58 |
| Type and save a JavaScript draft | 28.94 | 13.74 | 120.03 |
| Preserve the draft across a fragment link | 39.63 | 17.14 | 168.56 |
| Submit a native GET form | 39.90 | 17.20 | 177.70 |
| Open native `<details>` | 21.25 | 11.42 | 95.18 |
| Read a `fetch()`-driven update | 40.36 | 13.03 | 158.90 |

The three previously failing workflows passed once True AI Browser added same-origin GET form navigation, default summary activation, and bounded same-origin GET fetch for trusted loopback scripts. Regression checks also cover canceled form events, blocked cross-origin form targets, and blocked fetch redirects.

## Baseline before the fixes

Each cell shows successful runs out of seven, followed by the median elapsed time among successful runs.

| Task | True AI Browser | Lightpanda | Chromium |
| --- | ---: | ---: | ---: |
| Read 120 catalogue entries and the footer | 7/7 · 137.74 ms | 7/7 · 9.96 ms | 7/7 · 58.80 ms |
| Follow a link and read the course duration | 7/7 · 21.18 ms | 7/7 · 15.57 ms | 7/7 · 131.15 ms |
| Type and save a JavaScript draft | 7/7 · 30.07 ms | 7/7 · 11.74 ms | 7/7 · 98.64 ms |
| Preserve the draft across a fragment link | 7/7 · 31.63 ms | 7/7 · 11.08 ms | 7/7 · 150.05 ms |
| Submit a native GET form | 0/7 | 7/7 · 13.72 ms | 7/7 · 170.01 ms |
| Open native `<details>` | 0/7 | 7/7 · 8.96 ms | 7/7 · 83.02 ms |
| Read a `fetch()`-driven update | 0/7 | 7/7 · 14.24 ms | 7/7 · 181.94 ms |
| **Total** | **28/49** | **49/49** | **49/49** |

## Bugs reproduced in the baseline

| Gap | Observed outcome | Local regression |
| --- | --- | --- |
| Native form submission | Typing and clicking never reached the confirmation page. | `benchmark_regression_native_get_form` checks the confirmation request carries the entered value. |
| Native disclosure controls | Clicking the summary did not expose the syllabus. | `benchmark_regression_native_details` checks for a document change and the syllabus in the following snapshot. |
| Page-initiated networking | The availability output never appeared. | `benchmark_regression_async_fetch` checks that the trusted loopback script requests the resource and exposes the response in the snapshot. |

These regressions now run in the standard suite.

## Method

Ran True AI Browser and Chromium 156.0.8078.4 natively on Windows. The True AI Browser baseline used commit `76f923a`. Lightpanda 1.0.6 and the shared fixture server ran in Ubuntu on WSL on the same machine for both runs. True AI Browser and Lightpanda were driven through their native stdio MCP servers. Chromium was driven through Playwright. The MCP handshake's version field is separate from the Lightpanda binary release version.

Each browser warmed up once. Each task began with navigation to the same owned loopback fixture, and the runner rotated the browser order between trials. Timing starts before navigation and ends when the expected outcome is verified. The catalogue task uses supported reading paths for each browser, including True AI Browser's paginated snapshots. The runner gives the async availability check 750 ms after the click.

This measures browser plus client overhead for deterministic tasks. Platform, protocol, and extraction differences are included in the elapsed times. It does not measure model reasoning, token use, memory, cold start, or general web compatibility. [Lightpanda MCP setup](https://lightpanda.io/docs/quickstarts/mcp)

## Reproduce

The [public GitHub Actions workflow](https://github.com/andrewsavio/true-ai-browser/actions/workflows/browser-benchmark.yml) runs all three engines on the same Ubuntu runner. Repository collaborators can dispatch it with a trial count, and anyone can inspect the run summary. The run artifact contains raw timings, errors, and the recorded environment. The Linux run uses a release build, so its timings form a separate comparison from the Windows/WSL results above.

Install the Python MCP SDK and Playwright, install Chromium, and build True AI Browser. Start the fixture on a loopback interface reachable from all three processes. For the Windows/WSL setup, start the fixture in Ubuntu and use WSL localhost forwarding.

```powershell
python -m pip install mcp playwright
python -m playwright install chromium
. .\scripts\dev_env.ps1
cargo build --locked --bin true-ai-browser-mcp
wsl -d Ubuntu --exec python3 scripts/browser_benchmark_fixture.py --port 8128
```

From a second terminal, run the benchmark. This example expects the pinned Lightpanda release at `~/.local/bin/lightpanda` inside Ubuntu. Set its path to match your installation. The runner writes per-trial timings and errors to the optional JSON output.

```powershell
python scripts/browser_benchmark.py --true-ai target/debug/true-ai-browser-mcp.exe --lightpanda wsl.exe --lightpanda-arg=-d --lightpanda-arg=Ubuntu --lightpanda-arg=--exec --lightpanda-arg=sh --lightpanda-arg=-c --lightpanda-arg='LIGHTPANDA_DISABLE_TELEMETRY=true ~/.local/bin/lightpanda mcp' --trials 7 --json target/browser-head-to-head.json
cargo test --locked --test phase6_gates benchmark_regression_ -- --test-threads=1
```
