use std::env;
use std::path::Path;

fn main() {
    for var in [
        "LIBCLANG_PATH",
        "BORING_BSSL_PATH",
        "BORING_BSSL_INCLUDE_PATH",
        "BORING_BSSL_SOURCE_PATH",
        "BORING_BSSL_ASSUME_PATCHED",
        "OPENSSL_NO_ASM",
        "VCINSTALLDIR",
        "VSINSTALLDIR",
        "CC",
        "CXX",
        "CMAKE_POLICY_VERSION_MINIMUM",
        "PATH",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        check_windows_msvc_env();
    }
}

fn check_windows_msvc_env() {
    let has_prebuilt = env::var_os("BORING_BSSL_PATH").is_some();

    // 1. LIBCLANG_PATH check (needed by bindgen in boring-sys unless prebuilt skips or cached)
    let libclang_ok = env::var_os("LIBCLANG_PATH")
        .map(|p| Path::new(&p).join("libclang.dll").is_file())
        .unwrap_or(false)
        || Path::new(r"C:\Program Files\LLVM\bin\libclang.dll").is_file();

    if !libclang_ok {
        println!(
            "cargo:warning=LIBCLANG_PATH is not set to a directory containing libclang.dll. Run `. .\\scripts\\dev_env.ps1` before building boring-sys."
        );
    }

    // 2. MSVC DevShell check
    if env::var_os("VCINSTALLDIR").is_none() && !on_path("cl.exe") {
        println!(
            "cargo:warning=MSVC cl.exe / VCINSTALLDIR not detected (VS 2022 Preview requires -prerelease discovery). Run `. .\\scripts\\dev_env.ps1` before building."
        );
    }

    // 3. NASM check (required by boringssl CMakeLists.txt unless OPENSSL_NO_ASM or prebuilt)
    if !has_prebuilt && env::var_os("OPENSSL_NO_ASM").is_none() && !on_path("nasm.exe") {
        println!(
            "cargo:warning=nasm.exe was not found on PATH (required by BoringSSL x86_64 ASM). Install NASM.NASM and run `. .\\scripts\\dev_env.ps1`."
        );
    }

    // 4. Warn if CC/CXX points to MinGW gcc
    for var in ["CC", "CXX"] {
        if let Ok(val) = env::var(var) {
            let lower = val.to_ascii_lowercase();
            if lower.contains("gcc") || lower.contains("g++") {
                println!(
                    "cargo:warning={var}={val} points to GCC/MinGW while targeting x86_64-pc-windows-msvc; unset {var} or run `. .\\scripts\\dev_env.ps1`."
                );
            }
        }
    }
}

fn on_path(exe: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path_var).any(|dir| dir.join(exe).is_file())
}
