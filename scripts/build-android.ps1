# Build a debug (default) or release Android APK with every cache on G:.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1 -Abi arm64
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1 -Release
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1 -Install
#
# Requirements: Android SDK + NDK (27.x), JDK 21 (JAVA_HOME), Rust android targets.
param(
    [ValidateSet("arm64", "x86_64", "both")]
    [string]$Abi = "both",
    [switch]$Release,
    [switch]$Install
)

$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$Root = Split-Path -Parent $PSScriptRoot

$ClientDir = Join-Path $Root "apps\client"
$TauriDir = Join-Path $ClientDir "src-tauri"
$GenDir = Join-Path $TauriDir "gen\android"

Show-MessegerEnv

if (-not $env:JAVA_HOME -or -not (Test-Path (Join-Path $env:JAVA_HOME "bin\java.exe"))) {
    throw "JAVA_HOME is not set to a JDK (need JDK 17/21)"
}
if (-not $env:ANDROID_HOME -or -not (Test-Path $env:ANDROID_HOME)) {
    throw "ANDROID_HOME not found: $env:ANDROID_HOME"
}
if (-not $env:NDK_HOME -or -not (Test-Path $env:NDK_HOME)) {
    throw "NDK_HOME not found: $env:NDK_HOME"
}

# NDK clang wrappers: used by `libsqlite3-sys` (bundled SQLite) and the linker.
# API 28 is the app's minSdk (AAudio); the suffix also selects the sysroot libs.
$toolBin = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin"
$api = 28
# `tauri android init` writes its own default (24): keep Gradle in sync with the
# wrapper so an Android 8 device refuses the APK instead of crashing on AAudio.
$gradleFile = Join-Path $GenDir "app\build.gradle.kts"
if (Test-Path $gradleFile) {
    $gradleText = [System.IO.File]::ReadAllText($gradleFile)
    $gradlePatched = $gradleText -replace '(?m)^(\s*minSdk\s*=\s*)\d+', ('${1}' + $api)
    if ($gradlePatched -ne $gradleText) {
        [System.IO.File]::WriteAllText($gradleFile, $gradlePatched, (New-Object System.Text.UTF8Encoding($false)))
    }
}
foreach ($triple in @("aarch64-linux-android", "x86_64-linux-android")) {
    $upper = $triple.ToUpper().Replace("-", "_")
    $clang = Join-Path $toolBin "$triple$api-clang.cmd"
    if (-not (Test-Path $clang)) {
        throw "NDK clang wrapper missing: $clang"
    }
    Set-Item -Path "env:CC_$($triple.Replace('-', '_'))" -Value $clang
    Set-Item -Path "env:AR_$($triple.Replace('-', '_'))" -Value (Join-Path $toolBin "llvm-ar.exe")
    Set-Item -Path "env:CARGO_TARGET_${upper}_LINKER" -Value $clang
}

if (-not (Test-Path $GenDir)) {
    Write-Host "[1/3] Android project missing, running tauri android init…" -ForegroundColor Cyan
    Push-Location $ClientDir
    try {
        pnpm exec tauri android init
    }
    finally {
        Pop-Location
    }
}
else {
    Write-Host "[1/3] Android project already generated: $GenDir" -ForegroundColor DarkGray
}

& node "$PSScriptRoot\generate-icons.mjs" --android-only
if ($LASTEXITCODE -ne 0) { throw "Android icon generation failed (exit $LASTEXITCODE)" }

& node "$PSScriptRoot\android-network-config.mjs" $GenDir
if ($LASTEXITCODE -ne 0) { throw "Android network configuration failed" }
& node "$PSScriptRoot\android-native.mjs" $GenDir
if ($LASTEXITCODE -ne 0) { throw "Android native configuration failed" }

# Ensure the `svyaz-node://setup` deep link is declared in the generated
# manifest. `tauri android init` does not add custom schemes and `gen/` is
# local, so a regenerated project would otherwise lose the intent filter.
$manifestFile = Join-Path $GenDir "app\src\main\AndroidManifest.xml"
if (Test-Path $manifestFile) {
    $manifestText = [System.IO.File]::ReadAllText($manifestFile)
    if ($manifestText -notmatch 'android:scheme="svyaz-node"') {
        $filter = @'
<intent-filter>
  <action android:name="android.intent.action.VIEW" />
  <category android:name="android.intent.category.DEFAULT" />
  <category android:name="android.intent.category.BROWSABLE" />
  <data android:scheme="svyaz-node" />
</intent-filter>
'@
        $manifestPatched = $manifestText -replace '(?s)(<activity\b[^>]*android:name="\.MainActivity"[^>]*>)', ('$1' + [Environment]::NewLine + $filter)
        if ($manifestPatched -eq $manifestText) {
            Write-Warning "MainActivity not found in $manifestFile; the svyaz-node:// deep link was NOT added"
        } else {
            [System.IO.File]::WriteAllText($manifestFile, $manifestPatched, (New-Object System.Text.UTF8Encoding($false)))
            Write-Host "      manifest: svyaz-node:// deep link added"
        }
    }
}

$targets = switch ($Abi) {
    "arm64" { @("aarch64") }
    "x86_64" { @("x86_64") }
    default { @("aarch64", "x86_64") }
}

$mode = if ($Release) { "release" } else { "debug" }
Write-Host ""
Write-Host "[2/3] Building $mode APK (ABI: $($targets -join ', '))…" -ForegroundColor Cyan
Write-Host "      Gradle cache : $env:GRADLE_USER_HOME"
Write-Host "      cargo target : $env:CARGO_TARGET_DIR"

# Firebase config lives outside the repo; Gradle only enables FCM when it is present.
$GoogleServices = Join-Path $Root ".secrets\google-services.json"
if (Test-Path $GoogleServices) {
    Copy-Item $GoogleServices (Join-Path $GenDir "app\google-services.json") -Force
    Write-Host "      firebase     : google-services.json copied"
} else {
    Write-Warning "google-services.json not found in .secrets: building WITHOUT FCM push"
}

Push-Location $ClientDir
try {
    if (-not (Test-Path "node_modules")) {
        pnpm install
    }
    $tauriArgs = @("exec", "tauri", "android", "build", "--apk", "--ci", "--target") + $targets
    if (-not $Release) {
        $tauriArgs += "--debug"
    }
    & pnpm @tauriArgs
    if ($LASTEXITCODE -ne 0) {
        throw "tauri android build failed (exit $LASTEXITCODE)"
    }
}
finally {
    Pop-Location
}

Write-Host ""
Write-Host "[3/3] Locating APK..." -ForegroundColor Cyan
$apkRoot = Join-Path $GenDir "app\build\outputs\apk"
if (-not (Test-Path $apkRoot)) {
    throw "APK output directory not found: $apkRoot"
}
$apk = Get-ChildItem $apkRoot -Recurse -Filter "*.apk" -File |
    Where-Object { $_.FullName -notmatch 'androidTest' } |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1
if (-not $apk) {
    throw "No APK produced under $apkRoot"
}

$adb = Join-Path $env:ANDROID_HOME "platform-tools\adb.exe"
Write-Host ""
Write-Host "APK: $($apk.FullName)" -ForegroundColor Green
Write-Host "Size: $([math]::Round($apk.Length / 1MB, 2)) MB"
Write-Host ""
Write-Host "Install on a running phone/emulator:" -ForegroundColor Cyan
Write-Host "  `"$adb`" install -r `"$($apk.FullName)`""
Write-Host ""
Write-Host "If the app should reach the PC relay over USB, run in another window:" -ForegroundColor Cyan
Write-Host "  powershell -ExecutionPolicy Bypass -File .\scripts\adb-reverse.ps1"
Write-Host "  then use server address http://127.0.0.1:8088 in the app."

if ($Install) {
    Write-Host ""
    Write-Host "Installing…" -ForegroundColor Cyan
    & $adb install -r $apk.FullName
    if ($LASTEXITCODE -ne 0) {
        throw "adb install failed (exit $LASTEXITCODE)"
    }
}

Write-Host ""
Write-Host "Free space: C: $([math]::Round((Get-PSDrive C).Free / 1MB, 0)) MB | G: $([math]::Round((Get-PSDrive G).Free / 1GB, 2)) GB" -ForegroundColor DarkGray
