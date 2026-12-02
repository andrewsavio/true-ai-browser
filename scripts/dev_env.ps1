[CmdletBinding()]
param(
    [switch]$CheckOnly,
    [switch]$NoFail
)

$ErrorActionPreference = 'Stop'

function Prepend-PathUnique {
    param([string]$Dir)
    if ([string]::IsNullOrWhiteSpace($Dir) -or -not (Test-Path $Dir -PathType Container)) { return }
    $norm = $Dir.TrimEnd('\')
    $parts = ($env:PATH -split ';') | Where-Object { $_ -and ($_.TrimEnd('\') -ine $norm) }
    $env:PATH = (@($norm) + $parts) -join ';'
}

# 1. Discover Visual Studio 2022 (including Preview channel via -prerelease)
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$vsInstance = $null
if (Test-Path $vswhere -PathType Leaf) {
    $json = & $vswhere -prerelease -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -format json 2>$null
    if ($json) {
        $parsed = $json | ConvertFrom-Json
        if ($parsed -and $parsed.Count -gt 0) { $vsInstance = $parsed[0] }
    }
}

$vsPath = if ($vsInstance) { $vsInstance.installationPath } else {
    @(
        'C:\Program Files\Microsoft Visual Studio\2022\Preview',
        'C:\Program Files\Microsoft Visual Studio\2022\BuildTools',
        'C:\Program Files\Microsoft Visual Studio\2022\Community',
        'C:\Program Files\Microsoft Visual Studio\2022\Professional',
        'C:\Program Files\Microsoft Visual Studio\2022\Enterprise'
    ) | Where-Object { Test-Path (Join-Path $_ 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll') } | Select-Object -First 1
}

if (-not $CheckOnly) {
    if ($vsPath) {
        $devShellDll = Join-Path $vsPath 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll'
        if ((Test-Path $devShellDll -PathType Leaf) -and ($env:VSCMD_ARG_TGT_ARCH -ne 'x64' -or -not $env:VCINSTALLDIR)) {
            Import-Module $devShellDll -ErrorAction Stop
            if ($vsInstance -and $vsInstance.instanceId) {
                Enter-VsDevShell -VsInstanceId $vsInstance.instanceId -Arch amd64 -HostArch amd64 -SkipAutomaticLocation | Out-Null
            } else {
                Enter-VsDevShell -VsInstallPath $vsPath -Arch amd64 -HostArch amd64 -SkipAutomaticLocation | Out-Null
            }
        }
        # Prioritize VS CMake (3.31.x) & Ninja ahead of Python CMake 4.2.1
        Prepend-PathUnique (Join-Path $vsPath 'Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja')
        Prepend-PathUnique (Join-Path $vsPath 'Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin')
    }

    # Safety fallback if CMake 4.x is ever invoked
    if (-not $env:CMAKE_POLICY_VERSION_MINIMUM) {
        $env:CMAKE_POLICY_VERSION_MINIMUM = '3.5'
    }

    # 2. Cargo / Rustup
    Prepend-PathUnique (Join-Path $env:USERPROFILE '.cargo\bin')

    # 3. LLVM / LIBCLANG_PATH (required by bindgen in boring-sys)
    $llvmBin = @(
        $env:LIBCLANG_PATH,
        'C:\Program Files\LLVM\bin',
        "${env:ProgramFiles(x86)}\LLVM\bin",
        (Join-Path $env:USERPROFILE 'scoop\apps\llvm\current\bin'),
        'C:\ProgramData\chocolatey\lib\llvm\tools\llvm\bin'
    ) | Where-Object { $_ -and (Test-Path (Join-Path $_ 'libclang.dll') -PathType Leaf) } | Select-Object -First 1

    if ($llvmBin) {
        $env:LIBCLANG_PATH = $llvmBin
        Prepend-PathUnique $llvmBin
    }

    # 4. NASM (required by BoringSSL x86_64 ASM)
    if (-not (Get-Command nasm.exe -ErrorAction SilentlyContinue)) {
        $nasmDir = @(
            'C:\Program Files\NASM',
            "${env:ProgramFiles(x86)}\NASM",
            (Join-Path $env:LOCALAPPDATA 'NASM'),
            (Join-Path $env:LOCALAPPDATA 'bin\NASM'),
            (Join-Path $env:USERPROFILE 'scoop\apps\nasm\current')
        ) | Where-Object { $_ -and (Test-Path (Join-Path $_ 'nasm.exe') -PathType Leaf) } | Select-Object -First 1
        if ($nasmDir) { Prepend-PathUnique $nasmDir }
    }
}

# 5. Guard against CC/CXX pointing to MinGW gcc on MSVC target
if ($env:CC -match 'gcc' -or $env:CXX -match 'g\+\+') {
    Write-Warning "CC/CXX appears to reference MinGW ($env:CC / $env:CXX); BoringSSL on x86_64-pc-windows-msvc expects MSVC cl.exe."
}

# 6. Verify mandatory tools
$missing = [System.Collections.Generic.List[string]]::new()
$checks = @(
    @{ Name = 'rustc';   Cmd = 'rustc';  Args = @('--version'); Required = $true },
    @{ Name = 'cargo';   Cmd = 'cargo';  Args = @('--version'); Required = $true },
    @{ Name = 'cl.exe';  Cmd = 'cl.exe'; Args = @();            Required = $true },
    @{ Name = 'nasm';    Cmd = 'nasm';   Args = @('-v');        Required = $true },
    @{ Name = 'cmake';   Cmd = 'cmake';  Args = @('--version'); Required = $true },
    @{ Name = 'ninja';   Cmd = 'ninja';  Args = @('--version'); Required = $false },
    @{ Name = 'git';     Cmd = 'git';    Args = @('--version'); Required = $true },
    @{ Name = 'perl';    Cmd = 'perl';   Args = @('-v');        Required = $false }
)

foreach ($chk in $checks) {
    $found = Get-Command $chk.Cmd -ErrorAction SilentlyContinue
    if ($found) {
        $verLine = if ($chk.Cmd -eq 'cl.exe') {
            ((& cmd /c "cl.exe 2>&1") | Select-Object -First 1)
        } elseif ($chk.Cmd -eq 'perl') {
            ((& perl -e 'print $^V') 2>$null)
        } else {
            ((& $chk.Cmd @($chk.Args) 2>&1) | Select-Object -First 1)
        }
        if ($chk.Cmd -eq 'cmake' -and ($verLine -match 'cmake version (\d+)\.') -and ([int]$Matches[1] -ge 4)) {
            if ($CheckOnly) {
                Write-Host ("[WARN]    {0,-12} {1} ({2}) - CMake 4.x is ahead of VS CMake 3.31.x; run '. .\scripts\dev_env.ps1' without -CheckOnly" -f $chk.Name, $verLine, $found.Source)
            } else {
                Write-Host ("[WARN]    {0,-12} {1} ({2}) - CMake 4.x active ahead of VS CMake 3.31.x" -f $chk.Name, $verLine, $found.Source)
            }
        } else {
            Write-Host ("[OK]      {0,-12} {1} ({2})" -f $chk.Name, $verLine, $found.Source)
        }
    } else {
        $tag = if ($chk.Required) { '[MISSING]' } else { '[WARN]   ' }
        Write-Host ("{0} {1,-12} not found on PATH" -f $tag, $chk.Name)
        if ($chk.Required) { $missing.Add($chk.Name) }
    }
}

$libclangOk = $env:LIBCLANG_PATH -and (Test-Path (Join-Path $env:LIBCLANG_PATH 'libclang.dll') -PathType Leaf)
if ($libclangOk) {
    Write-Host ("[OK]      {0,-12} {1}" -f 'LIBCLANG', (Join-Path $env:LIBCLANG_PATH 'libclang.dll'))
} else {
    Write-Host ("[MISSING] {0,-12} LIBCLANG_PATH unset or libclang.dll missing" -f 'LIBCLANG')
    $missing.Add('LIBCLANG_PATH/libclang.dll')
}

if ($missing.Count -gt 0 -and -not $NoFail) {
    throw "Missing mandatory Windows BoringSSL toolchain prerequisites: $($missing -join ', '). Install via winget (Rustlang.Rustup, LLVM.LLVM, NASM.NASM) and ensure VS 2022 C++ tools are installed."
}
