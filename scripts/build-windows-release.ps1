# Build the Windows installer (NSIS) with this node's server URL baked into the
# binary.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-windows-release.ps1 -ServerUrl https://svyaz.example
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-windows-release.ps1 -ServerUrl https://svyaz.example -Version 0.6.2
param(
    [string]$Version = "",
    [string]$ServerUrl = "",
    [string]$DistDir = "G:\Messeger\dist"
)

$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$Root = Split-Path -Parent $PSScriptRoot

$ClientDir = Join-Path $Root "apps\client"
$TauriDir = Join-Path $ClientDir "src-tauri"

if (-not $Version) {
    $conf = Get-Content (Join-Path $TauriDir "tauri.conf.json") -Raw | ConvertFrom-Json
    $Version = $conf.version
}
if (-not $Version) { throw "could not determine app version" }

# The node address is always explicit: a release must never carry someone
# else's domain, and the dev override is removed below anyway.
if (-not $ServerUrl) {
    throw "pass -ServerUrl https://<your-node-domain> (the public origin of this node)"
}

# Tauri's NSIS toolchain is cached under %LOCALAPPDATA%; keep it on G: too.
$env:LOCALAPPDATA = Join-Path $Root ".cache\localappdata"
New-Item -ItemType Directory -Force -Path $env:LOCALAPPDATA | Out-Null

# Production URL is baked in at compile time; the dev override must not leak in.
$env:MESSEGER_SERVER_URL = $ServerUrl
Remove-Item Env:MESSEGER_DEV_SERVER_URL -ErrorAction SilentlyContinue

# Updater signing key lives outside the repository (`~/.svyaz-keys`, never committed).
# tauri build writes `<installer>.exe.sig` next to the NSIS bundle; the key and
# password never appear in logs or in the repository.
$KeysDir = Join-Path $env:USERPROFILE ".svyaz-keys"
$SignKey = Join-Path $KeysDir "updater.key"
$SignPasswordFile = Join-Path $KeysDir "updater.pass"
if (-not (Test-Path $SignKey)) {
    throw "updater signing key not found: $SignKey (generate it outside the repo with: pnpm --dir apps/client tauri signer generate -w `"$SignKey`")"
}
$env:TAURI_SIGNING_PRIVATE_KEY = $SignKey
if (Test-Path $SignPasswordFile) {
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = (Get-Content $SignPasswordFile -Raw).Trim()
} else {
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

# --- embedded node (stage 1C) ---------------------------------------------
# The installer carries `svyaz-server.exe` as a Tauri sidecar so «Запустить на
# этом ПК» works out of the box. Tauri requires the staged file to be named
# with the host target triple; `bundle.externalBin` lives in the dedicated
# `src-tauri/tauri.sidecar.conf.json` overlay passed to `tauri build --config`
# (tauri-cli cannot see TAURI_CONFIG mutated inside build.rs), while the base
# `tauri.conf.json` stays free of `externalBin` so `cargo check`/`pnpm dev`
# never need the binary and never fail on the empty `binaries/` directory.
Write-Host "Building the embedded node (svyaz-server)..." -ForegroundColor Cyan
$sidecarConfig = Join-Path $TauriDir "tauri.sidecar.conf.json"
if (-not (Test-Path $sidecarConfig)) { throw "sidecar overlay config not found: $sidecarConfig" }
cargo +stable build --release -p messeger-server
if ($LASTEXITCODE -ne 0) { throw "svyaz-server build failed (exit $LASTEXITCODE)" }
$triple = (& rustc +stable -vV | Select-String '^host:\s*(.+)$').Matches[0].Groups[1].Value.Trim()
if (-not $triple) { throw "could not determine the host target triple" }
$sidecarDir = Join-Path $TauriDir "binaries"
New-Item -ItemType Directory -Force -Path $sidecarDir | Out-Null
$sidecarSource = Join-Path $env:CARGO_TARGET_DIR "release\svyaz-server.exe"
if (-not (Test-Path $sidecarSource)) { throw "svyaz-server.exe not found: $sidecarSource" }
if ((Get-Item $sidecarSource).Length -le 0) { throw "svyaz-server.exe is empty: $sidecarSource" }
$sidecar = Join-Path $sidecarDir "svyaz-server-$triple.exe"
Copy-Item $sidecarSource $sidecar -Force
if (-not (Test-Path $sidecar)) { throw "staged sidecar not found: $sidecar" }
if ((Get-Item $sidecar).Length -le 0) { throw "staged sidecar is empty: $sidecar" }
Write-Host "  sidecar : $sidecar"

Write-Host ""
Write-Host "Building Windows NSIS installer" -ForegroundColor Cyan
Write-Host "  version : $Version"
Write-Host "  server  : $env:MESSEGER_SERVER_URL"
Write-Host "  target  : $env:CARGO_TARGET_DIR"
Write-Host "  nsis    : $env:LOCALAPPDATA\tauri"
Write-Host "  sign key: $SignKey"
Write-Host ""

Push-Location $ClientDir
try {
    if (-not (Test-Path "node_modules")) { pnpm install }
    & pnpm exec tauri build --config src-tauri/tauri.sidecar.conf.json --bundles nsis --ci
    if ($LASTEXITCODE -ne 0) { throw "tauri build failed (exit $LASTEXITCODE)" }
}
finally {
    Pop-Location
}

$releaseDir = Join-Path $env:CARGO_TARGET_DIR "release"
$bundleDir = Join-Path $releaseDir "bundle\nsis"
if (-not (Test-Path $bundleDir)) { throw "NSIS bundle directory not found: $bundleDir" }
$setup = Get-ChildItem $bundleDir -Filter "*.exe" -File |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1
if (-not $setup) { throw "No NSIS installer produced under $bundleDir" }

# The staged sidecar must still exist after the build and must be referenced by
# the generated NSIS script and packed into the produced installer.
if (-not (Test-Path $sidecar)) { throw "staged sidecar disappeared during build: $sidecar" }
$installerNsi = Join-Path $releaseDir "nsis\x64\installer.nsi"
if (Test-Path $installerNsi) {
    if (-not (Select-String -Path $installerNsi -Pattern 'svyaz-server\.exe' -Quiet)) {
        throw "tauri build did not add svyaz-server.exe to the NSIS script ($installerNsi)"
    }
}
$sevenZip = @(
    "C:\Program Files\7-Zip\7z.exe",
    "C:\Program Files (x86)\7-Zip\7z.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $sevenZip) {
    $cmd = Get-Command 7z -ErrorAction SilentlyContinue
    if ($cmd) { $sevenZip = $cmd.Source }
}
if ($sevenZip) {
    $listing = & $sevenZip l $setup.FullName
    if ($LASTEXITCODE -ne 0) { throw "7z could not inspect installer: $($setup.FullName)" }
    if (-not (($listing -join "`n") -match 'svyaz-server\.exe')) {
        throw "NSIS installer does not contain svyaz-server.exe: $($setup.FullName)"
    }
    Write-Host "  bundled : svyaz-server.exe inside installer"
} else {
    Write-Warning "7z not found; archive-level sidecar check skipped (installer.nsi checked)"
}

$target = Join-Path $DistDir "Svyaz-Setup-$Version.exe"
Copy-Item $setup.FullName $target -Force

# The Tauri updater needs the detached signature next to the installer.
$signature = Join-Path $bundleDir ($setup.Name + ".sig")
if (-not (Test-Path $signature)) {
    throw "updater signature not produced: $signature"
}
$targetSignature = "$target.sig"
Copy-Item $signature $targetSignature -Force

# --- verification ----------------------------------------------------------
Write-Host ""
Write-Host "Verifying embedded server URL..." -ForegroundColor Cyan
$appExe = Get-ChildItem $releaseDir -Filter "*.exe" -File |
    Where-Object { $_.Name -notmatch 'bundle' } |
    Sort-Object Length -Descending |
    Select-Object -First 1
if (-not $appExe) { throw "Built application .exe not found in $releaseDir" }
$bytes = [System.IO.File]::ReadAllBytes($appExe.FullName)
$text = [System.Text.Encoding]::ASCII.GetString($bytes)
if ($text -notmatch [regex]::Escape($ServerUrl)) {
    throw "embedded server URL $ServerUrl not found in $($appExe.Name)"
}
if ($text -match '127\.0\.0\.1:8088') {
    throw "dev server URL 127.0.0.1:8088 found in the release binary"
}
Write-Host "  binary  : $($appExe.Name)"
Write-Host "  embedded: $ServerUrl"
Write-Host "  no dev URL"

$sha = (Get-FileHash $target -Algorithm SHA256).Hash.ToLowerInvariant()
$sigSha = (Get-FileHash $targetSignature -Algorithm SHA256).Hash.ToLowerInvariant()
$size = [math]::Round((Get-Item $target).Length / 1MB, 2)
Write-Host ""
Write-Host "INSTALLER_READY=$target" -ForegroundColor Green
Write-Host "SIGNATURE_READY=$targetSignature" -ForegroundColor Green
Write-Host "INSTALLER_SIZE_MB=$size"
Write-Host "INSTALLER_SHA256=$sha"
Write-Host "SIGNATURE_SHA256=$sigSha"
