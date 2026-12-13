# Builds the React frontend + one debug client binary with the UI embedded
# (Tauri `custom-protocol`), then opens two independent client windows.
# No Vite dev server is required: the windows load the embedded `dist/` assets.
# Every window gets its own SQLite DB and media cache under .local-profiles\<profile>.
$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$ClientDir = Join-Path $Root "apps\client"
$TauriDir = Join-Path $ClientDir "src-tauri"
$DistDir = Join-Path $ClientDir "dist"

Show-MessegerEnv

# --- 1. frontend -----------------------------------------------------------
Write-Host ""
Write-Host "[1/4] Frontend build (pnpm build -> apps\client\dist)…" -ForegroundColor Cyan
Push-Location $ClientDir
try {
    if (-not (Test-Path "node_modules")) {
        pnpm install
    }
    pnpm build
}
finally {
    Pop-Location
}

$indexHtml = Join-Path $DistDir "index.html"
if (-not (Test-Path $indexHtml)) {
    throw "frontend build did not produce $indexHtml"
}
$distStamp = (Get-Item $indexHtml).LastWriteTimeUtc

# --- 2. config sanity ------------------------------------------------------
Write-Host ""
Write-Host "[2/4] Verifying tauri.conf.json frontendDist…" -ForegroundColor Cyan
$confPath = Join-Path $TauriDir "tauri.conf.json"
$conf = Get-Content $confPath -Raw | ConvertFrom-Json
$frontendDist = $conf.build.frontendDist
if (-not $frontendDist) {
    throw "build.frontendDist is missing in $confPath"
}
$resolvedDist = [System.IO.Path]::GetFullPath((Join-Path $TauriDir $frontendDist))
if ($resolvedDist -ne [System.IO.Path]::GetFullPath($DistDir)) {
    throw "frontendDist '$frontendDist' resolves to '$resolvedDist', expected '$DistDir'"
}
Write-Host "frontendDist: $frontendDist -> $resolvedDist" -ForegroundColor DarkGray

# --- 3. client build -------------------------------------------------------
Write-Host ""
Write-Host "[3/4] Rust client build (debug, embedded UI via custom-protocol)…" -ForegroundColor Cyan
# `--features custom-protocol` is also the crate default; passing it explicitly
# makes the intent obvious and keeps this script independent of default features.
cargo build -p messeger-client --features custom-protocol

$exe = Join-Path $env:CARGO_TARGET_DIR "debug\messeger-client.exe"
if (-not (Test-Path $exe)) {
    throw "client binary not found: $exe"
}
if ((Get-Item $exe).LastWriteTimeUtc -lt $distStamp) {
    throw "client binary is older than the frontend build; embedded UI would be stale ($exe)"
}
Write-Host "client binary: $exe" -ForegroundColor DarkGray

# --- 4. launch -------------------------------------------------------------
Write-Host ""
Write-Host "[4/4] Launching two clients (alice, bob)…" -ForegroundColor Cyan
try {
    Invoke-RestMethod -Uri "$env:MESSENGER_SERVER_URL/api/health" -TimeoutSec 3 | Out-Null
    Write-Host "relay server: $env:MESSENGER_SERVER_URL (healthy)" -ForegroundColor DarkGray
}
catch {
    Write-Host "relay server is NOT responding at $env:MESSENGER_SERVER_URL" -ForegroundColor Yellow
    Write-Host "start it first with:  powershell -ExecutionPolicy Bypass -File .\scripts\dev-server.ps1" -ForegroundColor Yellow
}

Start-Process -FilePath $exe -ArgumentList @("--profile", "alice") -WorkingDirectory $Root
Start-Sleep -Milliseconds 800
Start-Process -FilePath $exe -ArgumentList @("--profile", "bob") -WorkingDirectory $Root

Write-Host ""
Write-Host "Done. Log in as 'alice' in window 1 and 'bob' in window 2." -ForegroundColor Green
Write-Host "Then in one window enter the other nickname in the chat list and press '+'."
