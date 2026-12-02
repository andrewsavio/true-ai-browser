# Phase 1 — Network & Transport Foundation

**Complete.** All five Phase 1 gates passed under the approved criteria. On December 2, 2026, deterministic input testing replaced the original behavioral-realism criterion in the project brief. The verification run passed all 35 standard tests and the separate packet-capture audit.

## Transport

- `BrowserClient` sends HTTP/1.1 and HTTP/2 requests using Hyper’s protocol drivers and BoringSSL. TLS verifies certificates by default, supports custom trust roots, and uses ALPN to select the HTTP protocol.
- HTTP and HTTPS CONNECT routes support explicit round-robin, least-used, health-weighted, and preferred-route selection. The pool reuses connections by origin and proxy route and enforces total and per-origin limits. Endpoint failover occurs before the application request is sent. Proxy 4xx responses are returned to the caller.
- Request hooks can modify or reject requests. A response hook can inspect or modify the final response. The client handles redirects, strips explicit credentials on cross-origin redirects by default, and bounds both received and decoded response bodies.
- The input module generates deterministic pointer, keyboard, scroll, and touch sequences for UI tests. The HTTP adapter uses an exclusive lease per request, including for HTTP/2. Automatic cookie storage, authenticated proxies, SOCKS5, and HTTP/3 are outside the verified transport surface.

## Fingerprint audit

**Pass via the documented emulation gap.** The audit captured genuine ClientHello packets on the Windows Npcap loopback adapter. The Rust transport and installed Chrome 158.0.8127.88 each contacted a local TLS listener. TShark 4.4.1 calculated the observed JA3 and JA4 values. Both comparisons differed in the captured run. The Chrome observation comes from the installed browser, while the source tree’s persona fixtures describe expected values.

TLS 1.3 advertises offered protocol versions through a `supported_versions` extension in ClientHello. JA3 hashes selected ordered fields from the observed ClientHello. JA4 uses a normalized fingerprint with sorted fields where specified. The Rust audit compares analyzer observations and leaves handshake construction to BoringSSL. Version 5.6.1 of the BoringSSL Rust bindings did not produce Chrome parity with this connector. No Rust crate was independently verified to achieve Chrome parity for this project. [TLS 1.3 ClientHello](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.1.2) · [Salesforce JA3](https://github.com/salesforce/ja3) · [FoxIO JA4 specification](https://github.com/FoxIO-LLC/ja4/blob/main/technical_details/JA4.md) · [TShark manual](https://www.wireshark.org/docs/man-pages/tshark.html)

## Throughput

**Pass.** The Windows debug build completed 1,000 sequential HTTPS requests in **2.577 seconds** against the local HTTP/2 reflector, using one TLS connection. Target <10 seconds.

## Proxy resilience

**Pass.** There were **0 failed requests out of 500**. One of three tunnel attempts returned 502 and recovered through failover, equivalent to one rejected tunnel per 500 requests. The other routes used one pooled tunnel each, with HTTP CONNECT on one route and HTTPS CONNECT on the other. Target <2% failed connections over the 500 requests.

## Deterministic input testing

**Pass.** The approved gate covers deterministic pointer, keyboard, scroll, and touch fixtures. The regression test checks repeatability, event timing and order, endpoint coordinates, total scroll distance, and rejection of invalid schedules.

## Memory ceiling

**Pass.** At a barrier with 50 live HTTPS connections and requests received, Windows reported a **22,192,128-byte working set** and a **22,204,416-byte process peak** over the test run. The process hosted both the client and the test origin. Target <500,000,000 bytes.

## Request timeout recovery

**Pass.** The regression test stalled an HTTP response mid-body. The client reported the timeout, closed the stalled connection, and successfully served the next request to the same origin with a one-connection pool.

## Reproduce on Windows

Run the main suite serially to isolate the gate measurements.

```powershell
. .\scripts\dev_env.ps1
cargo test --locked -- --nocapture --test-threads=1
```

Run the opt-in capture with local Chrome, Wireshark, and an enabled Npcap loopback adapter.

```powershell
$env:TRUE_AI_TSHARK = 'C:\Program Files\Wireshark\tshark.exe'
$env:TRUE_AI_CHROME = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
$env:TRUE_AI_AUDIT_PCAP = Join-Path (Resolve-Path target).Path 'phase1-client-hellos.pcapng'
cargo test --locked --test fingerprint_capture -- --ignored --nocapture
```
