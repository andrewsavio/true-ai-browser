# Phase 2 — Core execution engine

Phase 2 adds HTML5 tree construction, mutation tracking, and V8-backed browser sessions over the [Phase 1 transport](phase_1.md). The core path has no layout, paint, compositing, or GPU subsystem.

**Complete.** All five Phase 2 gates passed on Windows x64 on December 3, 2026. The combined regression suite passed 41 standard tests, and the opt-in corpus gate passed separately.

The [runnable proof of concept](poc/phase2poc.md) demonstrates form interaction and includes a screenshot from a verified run.

## Browser session API

A pool starts idle V8 isolates on dedicated worker threads. A session leases one isolate and owns its document and JavaScript context. Navigation replaces that context and starts a fresh document revision history. Closing releases the worker and replenishes the pool. The pool rejects new sessions when it reaches capacity.

```rust
use true_ai_browser::{
    BrowserClient, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig,
};

#[tokio::main]
async fn main() -> true_ai_browser::Result<()> {
    let client = BrowserClient::new(ClientConfig::default(), &[])?;
    let pool = IsolatePool::new(IsolatePoolConfig::default()).await?;
    let mut session = BrowserSession::new(&pool, client).await?;
    let page = session.navigate("http://127.0.0.1:8000/").await?;
    println!("{} ({})", page.document.title, page.url);

    let revision = session.revision().await?;
    session.evaluate("document.title = 'Updated'").await?;
    let mutations = session.mutations_since(revision).await?;
    assert!(!mutations.is_empty());
    session.close().await;
    Ok(())
}
```

Page scripts are disabled by default. Use `with_script_policy(ScriptPolicy::TrustedSameOrigin)` for trusted HTML fixtures with classic inline scripts or same-origin external scripts. Redirects for external scripts must stay on the document origin. A per-evaluation deadline interrupts JavaScript and discards the timed-out isolate and its microtask queue. Navigate again to resume scripting. The API runs V8 in-process and is intended for trusted scripts.

The DOM exposes document, tree, attribute, text, and limited selector operations. JavaScript can register event listeners, dispatch events, and mutate the Rust-owned DOM. The engine runs classic scripts in document order after parsing. Modules, parser-time script execution, timers, page-initiated network APIs, iframes, layout, and CSS rendering are outside this phase. Mutation revisions and node IDs are document-local. A reader that falls outside retained history must reacquire the document state. A caller can read the DOM directly through `query_selector_all` and `node`.

## DOM correctness

**Pass.** 95 of 100 sites produced HTML that passed the tree checks on December 3, 2026. Every captured document passed. The five remaining requests failed at retrieval.

The public-site corpus exercises HTML parsing independently of networking and script execution. The collector attempts 100 fixed sites, stores response bodies under the ignored `target/` directory, and writes a manifest containing the URL, content type, and any retrieval error. The test requires a well-formed tree with reciprocal parent and child links, an HTML root, a head, a body or frameset, and valid template traversal. The gate counts fetch failures against the 95% threshold. Separate local tests cover HTML5 table recovery, template boundaries, SVG namespaces, and charset precedence.

| Site | Retrieval result |
| --- | --- |
| GNU | Timed out |
| Blender | HTTP 403 |
| Project Gutenberg | HTTP 503 |
| NOAA | HTTP 403 |
| Smithsonian | HTTP 403 |

## Idle memory

**Pass.** The whole process held a 44.2 MB working set with 10 idle, loaded sessions. The mean increase above the baseline was 3.15 MB per session against a 50 MB threshold.

The Windows gate reads the whole-process working set after 10 sessions finish navigating and interacting, then reports the increment over a baseline. The fixture server and runtime share the process. The per-session figure is a mean increment and measures this workload.

## Isolate pool speedup

**Pass.** Median checkout was 1.529 ms cold and 0.450 µs prewarmed, about 3,397× faster for the checkout operation.

The benchmark measures median `BrowserSession::new` checkout time across 12 cold and 12 prewarmed isolates after process-level V8 initialization. Checkout timing excludes navigation and context creation.

## No-render verification

**Pass.** The navigate-and-click trace covered navigation, HTML parsing, V8 context creation, and JavaScript evaluation. The script observed no layout, canvas, or WebGL APIs.

The integration test captures application spans across the network-facing session, blocking parser, and isolate worker. It also verifies that rendering APIs are absent from the JavaScript context. The source and normal dependency graph contain no layout, paint, compositing, or GPU implementation. The profile is based on application instrumentation.

## Parallel capacity

**Pass.** All 15 sessions completed navigation and interaction. The test process peaked at 52.1 MB against a 14 GB ceiling.

The Windows gate holds 15 interactive sessions live, then verifies that a sixteenth lease is rejected. Each session independently navigates, processes a JavaScript click, and observes the expected DOM change.

## Reproduce the gates

```powershell
. .\scripts\dev_env.ps1
cargo test --locked -- --test-threads=1
cargo test --locked --test phase2_gates -- --nocapture --test-threads=1
python scripts/collect_phase2_corpus.py
cargo test --locked --test phase2_gates gate_dom_corpus -- --ignored --nocapture
```

The corpus requires Python 3 and network access. The local and memory gates use loopback fixtures. The live corpus results can vary with site availability.
