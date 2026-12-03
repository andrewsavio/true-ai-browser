# Phase 6 integration and benchmarks

**Complete.** All five required gates and all eight Phase 6 test cases passed on Windows, including the stretch workload. The 63 earlier-phase regression tests also passed, including four opt-in tests.

The browser can now serve independent MCP connections from one process. `McpBrowser` shares the browser client and bounded V8 pool while each connection owns its browser session, document, and action references. The stdio executable uses the same entry point. Action references issued to one connection are rejected by another.

## Sustained parallel load

**Pass.** All 15 MCP sessions ran for 30 minutes and completed 27,000 verified click/snapshot cycles. Peak process working set was 126.48 MB against the 14 GB ceiling.

The Windows soak opens 15 MCP sessions and runs a click and verified semantic snapshot per session every second for at least 30 minutes. It checks the working-set peak against 14 GB and requires at least 1,750 verified cycles in every session. A separate integration test checks capacity, cross-session isolation, and release of a session slot on close.

## Browser memory

**Pass.** At 15 loaded sessions, the final run's measured working-set increase averaged 1.63 MB per True AI Browser session.

| Runtime | Warm idle | Loaded | Increase per session | Relative increase |
| --- | ---: | ---: | ---: | ---: |
| True AI Browser | 79.86 MB | 104.28 MB | 1.63 MB | 1.00× |
| Chrome 158.0.8127.88 via Playwright | 464.24 MB | 2,914.44 MB | 163.35 MB | 100.32× |
| Playwright Chromium 156.0.8078.4 | 508.04 MB | 3,323.89 MB | 187.72 MB | 115.29× |

The memory check loads the same counter page in 15 simultaneous sessions and verifies one click in every session. It compares the median of five warm-idle and five loaded working-set samples. True AI Browser uses one process that includes the fixture server. The two Playwright-driven baselines sum the browser and driver process tree's working sets, which can count shared pages more than once. The reported bytes per session are the loaded increase over warm idle divided by 15. [Playwright browser channels](https://playwright.dev/python/docs/browsers)

## Task success

**Pass.** All three short tasks passed within two to four MCP calls each, including verification. The tasks check the dashboard, follow the shipping-policy link, and save a support draft. The 12-action inventory workflow matched all 12 checkpoints over 26 MCP calls as a stretch measurement.

## Latency

**Pass.** The final run's local p95 was 5.46 ms over 21 samples. The median warmed cloud HTTPS round trip was 252.99 ms over 11 samples. The compared response payload was 640 bytes.

The local benchmark starts immediately before a click sent through the production stdio server and stops after the subsequent semantic snapshot returns. The external benchmark measures one warmed HTTPS request and response with the same payload size as the largest local pair. It measures the cloud transport round trip and includes no remote model inference. [HTTP response-size endpoint](https://httpbingo.org/)

## Live agent integration

**Pass.** Qwen3-4B Q4_K_M through llama.cpp build b12942 completed the five assigned tasks in 14 MCP calls. The shipping, draft, and IANA results were verified, and the password and CAPTCHA fixtures returned human handoff without exposing protected contents. The harness gives the same MCP connection one task at a time.

The model-driven benchmark connects a tool-calling model to the stock browser executable through the Python MCP SDK. The model chooses the tool calls for a shipping lookup and support draft on synthetic loopback pages, a read-only lookup on IANA's public site, and independent password and CAPTCHA handoffs. The verifier checks actual MCP replies, visible task outcomes, the model's final report, handoff reasons, response redaction, and fixture requests. [Benchmark source](scripts/phase6_agent.py) · [IANA reference page](https://www.iana.org/help/example-domains)

## Reproduce on Windows

```powershell
. .\scripts\dev_env.ps1
cargo test --locked --test phase6_gates -- --nocapture --test-threads=1
cargo test --locked --test phase6_gates gate_sustained_parallel_load -- --ignored --nocapture
cargo test --locked --test phase6_gates gate_latency_against_cloud_round_trip -- --ignored --nocapture
cargo test --locked --test phase6_gates measure_long_task_success -- --ignored --nocapture
```

With Chrome installed, install the Python benchmark dependencies and Playwright Chromium before running the memory gate.

```powershell
python -m pip install playwright psutil
python -m playwright install chromium
cargo test --locked --test phase6_gates gate_memory_against_browsers -- --ignored --nocapture
```

To run the live gate, start a local OpenAI-compatible model server that supports tool calls, install the Python MCP SDK, and specify the model name. For the tested Qwen3 configuration, run the server in a separate terminal using a local copy of the model. [llama.cpp releases](https://github.com/ggml-org/llama.cpp/releases) · [Qwen3-4B model files](https://huggingface.co/Qwen/Qwen3-4B-GGUF)

```powershell
llama-server --model .\Qwen3-4B-Q4_K_M.gguf --alias phase6-qwen --jinja --ctx-size 8192 --parallel 1 --host 127.0.0.1 --port 8080
```

The default endpoint is `http://127.0.0.1:8080/v1/chat/completions`. Set `TRUE_AI_PHASE6_MODEL_ENDPOINT` to use another loopback port.

```powershell
python -m pip install mcp
$env:TRUE_AI_PHASE6_MODEL = 'phase6-qwen'
cargo test --locked --test phase6_gates gate_live_agent_integration -- --ignored --nocapture
```
