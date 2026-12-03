# True AI Browser

<p align="center">
  <img src="assets/true-ai-browser-mark.svg" width="104" alt="True AI Browser mark">
</p>

<p align="center"><strong>A policy-first browser runtime for AI agents.</strong><br>Semantic pages, deterministic actions, and MCP over stdio — without a visual renderer.</p>

<p align="center">
  <a href="https://github.com/andrewsavio/true-ai-browser/actions/workflows/browser-benchmark.yml"><img src="https://github.com/andrewsavio/true-ai-browser/actions/workflows/browser-benchmark.yml/badge.svg" alt="Browser benchmark"></a>
  <a href="phase_6.md"><img src="https://img.shields.io/badge/tests-72%20passing-16a34a" alt="72 tests passing"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-2563eb.svg" alt="Apache 2.0 license"></a>
  <a href="https://github.com/andrewsavio/true-ai-browser"><img src="https://img.shields.io/github/stars/andrewsavio/true-ai-browser?style=flat" alt="GitHub stars"></a>
</p>

**A headless Rust browser engine for AI agents.** It loads web pages, runs trusted JavaScript in V8, and exposes navigation, snapshots, clicks, and form entry through MCP.

[See a verified demo](poc/phase4poc.md) · [Connect an agent](#connect-an-agent) · [Explore the architecture](#architecture) · [Read the benchmarks](phase_6.md)

> **Positioning:** True AI Browser is an agent runtime, not a consumer browser. It optimizes for inspectable state, bounded permissions, reproducible actions, and a small local footprint.

| **15 concurrent sessions** | **27,000 verified interactions** | **5.46 ms local p95** |
| :---: | :---: | :---: |
| Sustained for 30 minutes | Click and snapshot cycles in the soak | Click through the returned snapshot |

These are measured Windows fixture results. The soak peaked at **126.48 MB** of process working set. [Benchmark methods and results](phase_6.md)

![Verified True AI Browser MCP demo showing a five-action batch, a counter update, expired references, and password handoff](poc/assets/phase4-proof.png)

## What it does

- **Reads pages within an agent's context budget.** Semantic snapshots expose headings, text, and actionable controls. Pagination lets an agent continue when the preview is truncated.
- **Acts on the current page.** Agents use snapshot references to click and type. Batches return a single net diff, and stale references are rejected.
- **Respects site restrictions.** Password and CAPTCHA pages return human handoff. HTTP 401, 403, and 429 stop automation and return a restriction result.

## Why this project

| Capability | True AI Browser | Chromium automation | Lightpanda |
| --- | --- | --- | --- |
| Agent-native semantic snapshots | Built in, paginated, reference-safe | Usually assembled by a client layer | Built in |
| Action safety | Stale-reference rejection, restrictions, human handoff | Depends on framework and policy | Depends on integration |
| Agent transport | Native MCP stdio server | Via an adapter or remote service | CDP, MCP, and agent integrations |
| Rendering model | No visual page renderer | Full browser renderer | No visual page renderer |
| Evidence in this repository | 72 tests, six phase reports, public benchmark workflow | Baseline in our head-to-head fixture | Baseline in our head-to-head fixture |

The table describes architecture and repository evidence, not a universal speed claim. See the [reproducible head-to-head report](poc/browser-head-to-head.md) and the [public benchmark workflow](https://github.com/andrewsavio/true-ai-browser/actions/workflows/browser-benchmark.yml).

## Product map

```mermaid
flowchart TB
    Agent[AI agent] -->|MCP stdio| Runtime[True AI Browser]
    Runtime --> Snapshot[Semantic snapshot]
    Runtime --> Actions[Click · type · batch]
    Runtime --> Policy[Origin policy · handoff]
    Runtime --> Web[HTTPS web pages]
    Snapshot --> Agent
```

## Connect an agent

On Windows x64, install the [build prerequisites](CONTRIBUTING.md#windows-setup), then run from the repository root.

```powershell
. .\scripts\dev_env.ps1
cargo build --locked --bin true-ai-browser-mcp
cargo run --locked --example phase4_poc
```

Register `true-ai-browser-mcp` as a local **stdio MCP server** in your agent. Pass `--allow-origin https://example.org` to allow a public HTTPS origin. Local loopback fixtures work with the default policy. [Client configuration, tool schemas, and snapshot pagination](phase_4.md)

## Architecture

```mermaid
flowchart LR
    A["AI agent"] <-->|"MCP over stdio"| B["Navigation, actions and handoff"]
    B --> C["HTML5 DOM + V8 session"]
    C --> D["HTTP transport<br/>Hyper + BoringSSL"]
    C --> E["Semantic snapshots and diffs"]
    E --> B
```

The engine operates on the DOM and semantic tree. It has no visual page renderer, and automatic page scripts are limited to trusted loopback fixtures. [Developer guide and code map](CONTRIBUTING.md#code-map)

## Demos and engineering evidence

All six phases have runnable proofs of concept and test reports.

The [four-site MCP field test](poc/real-site-mcp.md) records live results, browser fixes, and remaining interaction limits.
The [Lightpanda and Chromium comparison](poc/browser-head-to-head.md) shows task completion, latency, and reproducible compatibility gaps.
Want to help verify another workflow? See [community testing](CONTRIBUTING.md#community-testing).

| Phase | What to explore | Demo | Results |
| --- | --- | --- | --- |
| 1 | Verified TLS, HTTP pooling, proxy recovery | [Run](poc/phase1poc.md) | [Report](phase_1.md) |
| 2 | HTML parsing, V8 sessions, DOM mutations | [Run](poc/phase2poc.md) | [Report](phase_2.md) |
| 3 | Semantic snapshots, binary diffs, canvas OCR | [Run](poc/phase3poc.md) | [Report](phase_3.md) |
| 4 | MCP tools, action references, protected-page handoff | [Run](poc/phase4poc.md) | [Report](phase_4.md) |
| 5 | Site restrictions, timeout recovery, GPU fallback | [Run](poc/phase5poc.md) | [Report](phase_5.md) |
| 6 | Parallel sessions, memory, latency, and live agent verification | [Run](poc/phase6poc.md) | [Report](phase_6.md) |

```powershell
cargo test --locked -- --test-threads=1
```

The standard suite includes the practical pagination regressions. The Phase 6 report lists prerequisites for the opt-in soak, memory comparison, cloud latency comparison, and live-agent test.

## Design direction

The working product name remains **True AI Browser** for compatibility with the repository and MCP binary. A stronger public-facing name to consider is **Aperture** — it suggests a controlled window into the web, is short in commands, and fits the eye/agent visual language. Before renaming, check trademark, domain, package, and GitHub availability. The bundled mark is intentionally a neutral proposal, not a registered logo.

## Presentation references

The README structure and presentation patterns were reviewed against the public READMEs of [Lightpanda Browser](https://github.com/lightpanda-io/browser), [Browserless](https://github.com/browserless/browserless), and [Browser Use](https://github.com/browser-use/browser-use). Those projects are acknowledged as presentation references only; True AI Browser's implementation, test evidence, wording, and logo are maintained independently under this repository's Apache 2.0 license.

## License

True AI Browser is licensed under the [Apache License 2.0](LICENSE). Third-party dependencies remain subject to their respective licenses.
