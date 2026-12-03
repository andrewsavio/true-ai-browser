# Phase 3 — Perception and semantic snapshots

Phase 3 projects the Phase 2 DOM into a semantic tree and provides a bounded JSON snapshot for an agent. The same document state can also be compared as a typed binary delta. The HTML role and naming rules follow a headless subset of the [HTML Accessibility API Mappings](https://www.w3.org/TR/html-aam-1.0/) and the [Accessible Name and Description Computation](https://www.w3.org/TR/accname-1.2/).

**Complete.** All five gates passed on Windows x64 on December 3, 2026. The full suite passed 47 standard tests, and both opt-in Phase 3 tests passed separately.

The [runnable proof of concept](poc/phase3poc.md) verifies token budgets, a live DOM update, and a binary diff round trip. It includes a screenshot from a verified run.

## Use the snapshot API

```rust
let current = session.semantic_snapshot().await?;
let agent_payload = current.encode(agent_remaining_context_tokens)?;
println!("{}", agent_payload.json);

let delta = true_ai_browser::diff_engine::BinaryDiff::between(&previous, &current)?;
let transport_payload = delta.to_json()?;
```

The snapshot includes source-marked page text, semantic controls and landmarks, accessible names, selected control states, a 0–100 coverage score, and reasons for reduced coverage. The role projection accounts for supported HTML labels, ARIA names and roles, and explicit visibility attributes. It uses DOM evidence and inline visibility hints. CSS cascade, rendering, and opaque subtree contents are outside this model. The numeric node IDs are document-local and are intended for the diff engine.

## Token ceiling

**Pass.** Across 50 public sites, the largest snapshot was 1,396 tokens against a 1,500-token limit. At 600 tokens of remaining context, the largest payload was 186 tokens against a 200-token budget. The adaptive policy shrank 49 snapshots.

Snapshots use the o200k_base tokenizer to measure the compact JSON that reaches the caller. The budget is the smaller of 1,500 tokens or one third of reported remaining agent context. Controls, headings, and handoff signals retain priority as context shrinks. A budget that cannot fit required metadata returns an error.

## Binary diff

**Pass.** The scripted suite measured 100% precision and recall across 40 labeled node changes, including changes from text edits, state changes, inserts, removals, and moves.

The diff compares complete semantic trees before pruning for tokens. It records added, removed, or changed nodes, affected sibling orders, and metadata changes. Navigation produces a reset. The core encodes deltas as Postcard bytes and emits JSON at the transport boundary. The scripted test also applies each binary delta and compares the reconstructed tree to the new capture.

## Confidence flags

**Pass.** All 10 hand-labeled cases matched the expected flags and scores. A browser-session test also verified the score change after JavaScript attached a closed shadow root.

Canvas, shadow roots, embedded frames, and detected challenges reduce the coverage score. Declarative shadow markup and shadow roots attached by JavaScript are recognized. The flags reflect evidence of incomplete visibility. The score is a deterministic heuristic and has no probability interpretation.

## OCR routing

**Pass.** OCR had zero false triggers across 44 negative fixtures. All four challenge fixtures routed to human handoff. The Windows backend correctly read `CANVAS REPORT` from the test PNG.

A visible canvas can request image fallback. A trusted caller supplies a PNG crop tied to that snapshot and canvas node. On Windows the built-in backend uses Windows Media OCR, with an installed OCR language, through a dedicated WinRT worker. The Phase 2 engine remains headless. Detected CAPTCHA challenges return a human-handoff signal, and the canvas OCR backend receives no image from those pages. OCR text passes through the same sanitization and token budgeting as DOM text. [Windows OCR reference](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr.ocrengine)

## Prompt injection resistance

**Pass.** The tested instruction and protocol canaries were absent from both snapshot JSON and binary-diff JSON. The fixture also verified that input values and script text stayed out of the payload.

The engine normalizes page text, removes invisible controls, and replaces recognized instruction patterns or protocol delimiters with a fixed redaction marker. It applies this to emitted titles, labels, visible text, and OCR. Snapshots and serialized diffs identify their page data as untrusted. The deterministic tests cover the coded patterns, including split inline text, character-width variants, and hidden or credential fields. Consumers must continue to treat all page-derived strings as untrusted input.

## Reproduce the gates

```powershell
. .\scripts\dev_env.ps1
cargo test --locked -- --test-threads=1
cargo test --locked --test phase3_gates -- --nocapture --test-threads=1
cargo test --locked --test phase3_gates windows_canvas_backend_reads_real_png -- --ignored --nocapture
python scripts/collect_phase2_corpus.py
cargo test --locked --test phase3_gates gate_token_ceiling_50_sites -- --ignored --nocapture
```

The 50-site token test uses the first 50 successful captures in the fixed [Phase 2 corpus manifest order](tests/data/phase2-sites.txt). The capture tool writes HTML payloads under the ignored target directory. The local tests use deterministic HTML, labeled routing fixtures, and a synthetic canvas PNG.
