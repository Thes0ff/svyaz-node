# Starts the local relay server (HTTP + WebSocket) on 0.0.0.0:8088.
# The startup log prints the LAN IPv4 URLs for phones and the adb reverse hint.
$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

Show-MessegerEnv
Write-Host ""
Write-Host "Relay log: UPLOADED -> DELIVERED -> DELETED FROM SERVER" -ForegroundColor Cyan
Write-Host ""

cargo run -p messeger-server --bin svyaz-server
