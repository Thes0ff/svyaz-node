# Full verification: formatting-agnostic build + all tests.
$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

Show-MessegerEnv
Write-Host ""
Write-Host "cargo test --workspace" -ForegroundColor Cyan
cargo test --workspace -- --nocapture
