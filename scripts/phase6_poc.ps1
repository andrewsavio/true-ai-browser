[CmdletBinding()]
param([switch]$Full)

$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $testArgs = @('--nocapture', '--test-threads=1')
    if ($Full) {
        if (-not $env:TRUE_AI_PHASE6_MODEL) {
            throw 'Start the local model server and set TRUE_AI_PHASE6_MODEL. See phase_6.md.'
        }
        $testArgs += '--include-ignored'
    }
    cargo test --locked --test phase6_gates -- @testArgs
    if ($LASTEXITCODE -ne 0) {
        throw "Phase 6 verification failed (cargo exit code $LASTEXITCODE)."
    }
} finally {
    Pop-Location
}
