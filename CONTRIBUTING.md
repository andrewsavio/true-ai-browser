# Developer guide

True AI Browser is a small, policy-first browser runtime for agents. Keep contributions easy to review: prefer a focused change, a local fixture, and a reproducible test over broad abstractions. The [README](README.md) is the public product overview; this guide is the engineering map.

## Community testing

Start with the [MCP demo](poc/phase4poc.md) or the [browser comparison](poc/browser-head-to-head.md). For a public website, choose an ordinary read-only task. For tasks that change state, use a local fixture or a system you own. Submit one [browser test report](https://github.com/andrewsavio/true-ai-browser/issues/new?template=browser-test.yml) per reproducible result.

Fork the repository for proposed changes and open a pull request for maintainer review. External-contributor workflows require approval. Maintainers inspect changes to workflow files, dependencies, and network behavior before approving runs. [Private security reporting](SECURITY.md)

## Contribution licensing

Contributions intentionally submitted for inclusion are covered by the [Apache License 2.0](LICENSE) as described in Section 5, unless explicitly stated otherwise. Submit only material you have the right to contribute, and keep any applicable third-party copyright and license notices.

## Windows setup

The verified build target is Windows x64 with the MSVC toolchain. The source uses Rust 2024 edition and declares Rust 1.88 as its minimum. The Phase 1 sign-off ran on Rust 1.100.1.

1. Install Git and Rust stable with Rustup.
2. Install the Visual Studio C++ desktop workload or equivalent Build Tools. Include the x64 MSVC compiler, Windows SDK, and C++ CMake tools.
3. Install LLVM with `libclang.dll` and NASM. BoringSSL uses them during the native build.
4. In PowerShell, load the development environment and build with the checked-in lockfile.

```powershell
. .\scripts\dev_env.ps1
cargo build --locked
cargo test --locked -- --test-threads=1
cargo clippy --locked --lib
```

The environment script reports which tools it found. If LLVM is installed in a custom directory, set `LIBCLANG_PATH` to the folder containing `libclang.dll` before loading the script. A clean build compiles BoringSSL and downloads the pinned V8 release artifact. It may take several minutes. The Windows x64 Cargo configuration selects the static MSVC runtime for both native libraries.

## Code map

| Concern | Entry point |
| --- | --- |
| Public API, request hooks, redirects and response limits | [src/request.rs](src/request.rs) |
| Proxy selection, CONNECT handling and quarantine | [src/proxy.rs](src/proxy.rs) |
| Per-origin limits, exclusive leases and route reuse | [src/pool.rs](src/pool.rs) |
| TLS and HTTP protocol drivers | [src/tls.rs](src/tls.rs), [src/http2.rs](src/http2.rs) |
| Config validation and error types | [src/config.rs](src/config.rs), [src/error.rs](src/error.rs) |
| Deterministic input fixtures | [src/human_behavior.rs](src/human_behavior.rs) |
| Verification and local fixtures | [tests/phase1_gates.rs](tests/phase1_gates.rs), [tests/common](tests/common/) |
| Browser sessions and script loading policy | [src/session.rs](src/session.rs), [src/network_bridge.rs](src/network_bridge.rs) |
| HTML5 tree, stable document-local IDs, and mutation log | [src/dom.rs](src/dom.rs) |
| V8 worker ownership and JavaScript bindings | [src/isolate_pool.rs](src/isolate_pool.rs), [src/js_engine.rs](src/js_engine.rs), [src/dom_bindings.js](src/dom_bindings.js) |
| DOM roles, accessible names, and page-text redaction | [src/classifier.rs](src/classifier.rs) |
| Agent token budgets, binary diffs, and visual fallback | [src/snapshot.rs](src/snapshot.rs), [src/token_counter.rs](src/token_counter.rs), [src/diff_engine.rs](src/diff_engine.rs), [src/ocr_fallback.rs](src/ocr_fallback.rs) |
| MCP stdio protocol, browser tools, and action lifetimes | [src/mcp_server.rs](src/mcp_server.rs), [src/tools.rs](src/tools.rs), [src/ref_manager.rs](src/ref_manager.rs), [src/batch.rs](src/batch.rs) |

## Checking changes

- Run the [proof-of-concept example](poc/phase1poc.md) after editing the public client, hooks, or pooling.
- Run the [Phase 2 form demo](poc/phase2poc.md) after editing sessions, DOM bindings, or JavaScript execution.
- For transport behavior, exercise the normal client API against a loopback server. Keep fixture setup and timing out of the production path.
- For change reviews, include the behavior changed, the test commands run, and any relevant measurement environment.
- The packet capture is opt-in and needs Chrome, Wireshark, and Npcap. See the [Phase 1 report](phase_1.md#reproduce-on-windows). Build output, captures, and local credentials belong outside version control.
- For DOM and JavaScript changes, run `cargo test --locked --test phase2_gates -- --nocapture --test-threads=1`. The opt-in [public HTML corpus](phase_2.md#reproduce-the-gates) exercises parsing with page scripts disabled.
- For perception changes, run the [Phase 3 snapshot demo](poc/phase3poc.md) and `cargo test --locked --test phase3_gates -- --nocapture --test-threads=1`. The [Phase 3 report](phase_3.md#reproduce-the-gates) also provides commands for the corpus and real Windows OCR tests.
- For MCP changes, run the [Phase 4 MCP demo](poc/phase4poc.md) and `cargo test --locked --test phase4_gates -- --nocapture --test-threads=1`. Both use the official Rust MCP client and local fixtures.
