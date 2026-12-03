[CmdletBinding()]
param([string]$ProofHtml)

$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    cargo test --locked --color never --test phase5_gates -- --nocapture --test-threads=1 |
        Tee-Object -Variable gateOutput
    if ($LASTEXITCODE -ne 0) {
        throw "Phase 5 gates failed (cargo exit code $LASTEXITCODE)."
    }

    if ($ProofHtml) {
        $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ProofHtml)
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)) | Out-Null
        $transcript = [System.Net.WebUtility]::HtmlEncode(($gateOutput -join "`n").Trim())
        @"
<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>True AI Browser | Phase 5 proof</title>
<style>
  body { margin: 0; background: #f0f1ec; color: #172529; font: 17px/1.5 'Segoe UI', sans-serif; }
  main { max-width: 1000px; margin: 0 auto; padding: 40px 32px; }
  .project { margin: 0; color: #2f5b50; font-weight: 700; }
  h1 { margin: 6px 0 22px; font-size: clamp(28px, 5vw, 46px); line-height: 1.1; }
  pre { margin: 0; padding: 22px; background: #17352d; color: #f2f8f4; border-radius: 6px;
        font: 15px/1.55 Consolas, monospace; white-space: pre-wrap; overflow-wrap: anywhere; }
  .command { margin: 0 0 10px; color: #2f5b50; overflow-wrap: anywhere; }
</style>
<main>
  <p class="project">True AI Browser</p>
  <h1>Phase 5 verification</h1>
  <p class="command"><code>cargo test --locked --test phase5_gates -- --nocapture --test-threads=1</code></p>
  <pre>$transcript</pre>
</main>
</html>
"@ | Set-Content -LiteralPath $path -Encoding utf8
        Write-Host "Proof report written to $path"
    }
} finally {
    Pop-Location
}
