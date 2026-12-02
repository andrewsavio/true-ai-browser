# Developer guide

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

The environment script reports which tools it found. If LLVM is installed in a custom directory, set `LIBCLANG_PATH` to the folder containing `libclang.dll` before loading the script. A clean build compiles BoringSSL and may take several minutes.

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

## Checking changes

- Run the [proof-of-concept example](poc/phase1poc.md) after editing the public client, hooks, or pooling.
- For transport behavior, exercise the normal client API against a loopback server. Keep fixture setup and timing out of the production path.
- For change reviews, include the behavior changed, the test commands run, and any relevant measurement environment.
- The packet capture is opt-in and needs Chrome, Wireshark, and Npcap. See the [Phase 1 report](phase_1.md#reproduce-on-windows). Build output, captures, and local credentials belong outside version control.
