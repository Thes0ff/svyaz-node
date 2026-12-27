# Build the signed arm64-v8a release APK for this node.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-android-release.ps1 -ServerUrl https://svyaz.example
#   powershell -ExecutionPolicy Bypass -File .\scripts\build-android-release.ps1 -ServerUrl https://svyaz.example -Version 0.6.2
#
# The signing keystore and its passwords live only in
# -SecretsDir (read-only). Nothing secret is written to the repo.
param(
    [string]$Version = "",
    [string]$ServerUrl = "",
    [string]$SecretsDir = "G:\Messeger\.secrets",
    [string]$DistDir = "G:\Messeger\dist"
)

$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"
$Root = Split-Path -Parent $PSScriptRoot

$ClientDir = Join-Path $Root "apps\client"
$TauriDir = Join-Path $ClientDir "src-tauri"
$GenDir = Join-Path $TauriDir "gen\android"
$SigningEnv = Join-Path $SecretsDir "android-signing.env"
$ExpectedCertSha256 = 'b8259112e77396effa8de6e200a5bd25512406ac74eff145cc318a537277dd43'

if (-not (Test-Path $SigningEnv)) {
    throw "Android signing env not found: $SigningEnv (run the keystore setup first)"
}
$signingNames = @()
foreach ($line in [System.IO.File]::ReadAllLines($SigningEnv)) {
    if ($line -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$') {
        $signingNames += $Matches[1]
        Set-Item -Path "env:$($Matches[1])" -Value $Matches[2].Trim()
    }
}
function Get-SigningName([string[]]$Names) {
    foreach ($name in $Names) {
        if ($name -in $signingNames -and [Environment]::GetEnvironmentVariable($name)) { return $name }
    }
    throw "Missing signing setting in android-signing.env: $($Names -join ' or ')"
}
if ('SVYAZ_KEYSTORE_PATH' -notin $signingNames -or -not $env:SVYAZ_KEYSTORE_PATH -or -not (Test-Path -LiteralPath $env:SVYAZ_KEYSTORE_PATH -PathType Leaf)) {
    throw "SVYAZ_KEYSTORE_PATH is missing or does not exist"
}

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

if (-not $env:JAVA_HOME -or -not (Test-Path (Join-Path $env:JAVA_HOME "bin\java.exe"))) {
    throw "JAVA_HOME is not set to a JDK (need JDK 17/21)"
}
if (-not $env:ANDROID_HOME -or -not (Test-Path $env:ANDROID_HOME)) {
    throw "ANDROID_HOME not found: $env:ANDROID_HOME"
}
if (-not $env:NDK_HOME -or -not (Test-Path $env:NDK_HOME)) {
    throw "NDK_HOME not found: $env:NDK_HOME"
}

# Production URL is baked in at compile time; the dev override must not leak in.
$env:MESSEGER_SERVER_URL = $ServerUrl
Remove-Item Env:MESSEGER_DEV_SERVER_URL -ErrorAction SilentlyContinue

# NDK clang wrappers (bundled SQLite + the Rust linker).
# AAudio exists only from API 28 and the wrapper's API suffix selects the sysroot
# lib dir, so `aarch64-linux-android24-clang` cannot even see libaaudio.so. The
# whole build is pinned to the app's minSdk instead of the old API 24.
$toolBin = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin"
$ApiLevel = 28
$triple = "aarch64-linux-android"

# Tauri regenerates gen/android/app/build.gradle.kts with its own default when
# the project is re-created; keep minSdk at 28 so Gradle and the linker agree.
$gradleFile = Join-Path $GenDir "app\build.gradle.kts"
if (-not (Test-Path $gradleFile)) { throw "Gradle manifest not found: $gradleFile (run pnpm exec tauri android init)" }
$gradleText = [System.IO.File]::ReadAllText($gradleFile)
$gradlePatched = $gradleText -replace '(?m)^(\s*minSdk\s*=\s*)\d+', ('${1}' + $ApiLevel)
if ($gradlePatched -ne $gradleText) {
    [System.IO.File]::WriteAllText($gradleFile, $gradlePatched, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "  gradle  : minSdk patched to $ApiLevel"
}
if ($gradlePatched -notmatch "(?m)^\s*minSdk\s*=\s*$ApiLevel\b") { throw "could not enforce minSdk = $ApiLevel in $gradleFile" }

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
if (-not (Test-Path $manifestFile)) { throw "Android manifest not found: $manifestFile" }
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
    if ($manifestPatched -eq $manifestText) { throw "MainActivity not found in $manifestFile" }
    [System.IO.File]::WriteAllText($manifestFile, $manifestPatched, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "  manifest: svyaz-node:// deep link added"
}

$sysroot = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\sysroot"
$apiLibDir = Join-Path $sysroot "usr\lib\$triple\$ApiLevel"
if (-not (Test-Path (Join-Path $apiLibDir "libaaudio.so"))) {
    throw "libaaudio.so not found for API ${ApiLevel}: $apiLibDir"
}
$upper = $triple.ToUpper().Replace("-", "_")
$clang = Join-Path $toolBin "$triple$ApiLevel-clang.cmd"
if (-not (Test-Path $clang)) { throw "NDK clang wrapper missing: $clang" }
Set-Item -Path "env:CC_$($triple.Replace('-', '_'))" -Value $clang
Set-Item -Path "env:AR_$($triple.Replace('-', '_'))" -Value (Join-Path $toolBin "llvm-ar.exe")
Set-Item -Path "env:CARGO_TARGET_${upper}_LINKER" -Value $clang
# Explicit API-28 native lib dir so `-laaudio` resolves even if a raw
# `cargo build --target aarch64-linux-android` (with env.ps1's wrapper) leaked in.
$env:RUSTFLAGS = "-L native=$apiLibDir"

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

Write-Host ""
Write-Host "Building signed arm64 release APK" -ForegroundColor Cyan
Write-Host "  version : $Version"
Write-Host "  server  : $env:MESSEGER_SERVER_URL"
Write-Host "  target  : $env:CARGO_TARGET_DIR"
Write-Host "  gradle  : $env:GRADLE_USER_HOME"
Write-Host ""

# Firebase config lives outside the repo; Gradle only enables FCM when it is present.
$GoogleServices = Join-Path $Root ".secrets\google-services.json"
if (Test-Path $GoogleServices) {
    Copy-Item $GoogleServices (Join-Path $GenDir "app\google-services.json") -Force
    Write-Host "  firebase: google-services.json copied"
} else {
    Write-Warning "google-services.json not found in .secrets: this APK will be built WITHOUT FCM push"
}

Push-Location $ClientDir
try {
    if (-not (Test-Path "node_modules")) { pnpm install }
    & pnpm exec tauri android build --apk --ci --target aarch64
    if ($LASTEXITCODE -ne 0) { throw "tauri android build failed (exit $LASTEXITCODE)" }
}
finally {
    Pop-Location
}

$apkRoot = Join-Path $GenDir "app\build\outputs\apk"
if (-not (Test-Path $apkRoot)) { throw "APK output directory not found: $apkRoot" }
$apk = Get-ChildItem $apkRoot -Recurse -Filter "*.apk" -File |
    Where-Object { $_.FullName -notmatch 'androidTest' -and $_.Name -match '-release(-unsigned)?\.apk$' } |
    Sort-Object LastWriteTime -Descending |
    Select-Object -First 1
if (-not $apk) { throw "No release APK produced under $apkRoot" }

$buildTools = Get-ChildItem (Join-Path $env:ANDROID_HOME "build-tools") -Directory |
    Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
if (-not $buildTools) { throw "Android build-tools not found" }
$apksigner = Join-Path $buildTools.FullName "apksigner.bat"
$zipalign = Join-Path $buildTools.FullName "zipalign.exe"
$aapt2 = Join-Path $buildTools.FullName "aapt2.exe"

function New-SignedApk($Source, $WorkDir) {
    $storePass = Get-SigningName @('SVYAZ_KEYSTORE_PASSWORD', 'SVYAZ_STORE_PASSWORD', 'SVYAZ_KEYSTORE_PASS', 'SVYAZ_STORE_PASS', 'ANDROID_KEYSTORE_PASSWORD')
    $keyPass = Get-SigningName @('SVYAZ_KEY_PASSWORD', 'SVYAZ_KEY_PASS', 'ANDROID_KEY_PASSWORD')
    $aliasName = Get-SigningName @('SVYAZ_KEY_ALIAS', 'SVYAZ_KEYSTORE_ALIAS', 'ANDROID_KEY_ALIAS')
    $keyAlias = [Environment]::GetEnvironmentVariable($aliasName)

    & $zipalign -c -P 16 4 $Source | Out-Null
    if ($LASTEXITCODE -ne 0) {
        $aligned = Join-Path $WorkDir 'aligned.apk'
        & $zipalign -P 16 4 $Source $aligned | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'zipalign failed' }
        & $zipalign -c -P 16 4 $aligned | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'APK alignment verification failed' }
        $Source = $aligned
    }

    $signed = Join-Path $WorkDir 'signed.apk'
    & $apksigner sign --ks $env:SVYAZ_KEYSTORE_PATH --ks-key-alias $keyAlias `
        --ks-pass "env:$storePass" --key-pass "env:$keyPass" --out $signed $Source | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "apksigner sign failed (exit $LASTEXITCODE)" }
    return $signed
}

function Test-ApkCertificate([string[]]$Lines, [string]$ExpectedCertSha256) {
    # Recent build-tools report the same signer once per signature scheme.
    $found = $false
    foreach ($line in $Lines) {
        if ($line -match '^\s*Number of signers:\s*(.*)$') {
            if ($Matches[1].Trim() -ne '1') { return $false }
        } elseif ($line -match '^\s*(?:Signer #\d+|V\d+(?:\.\d+)? Signer:) certificate SHA-256 digest:\s*(.*)$') {
            $digest = $Matches[1].Trim()
            if ($digest -notmatch '^[0-9a-f]{64}$' -or $digest -ine $ExpectedCertSha256) { return $false }
            $found = $true
        }
    }
    return $found
}

function Test-ReleaseApk($target) {
Write-Host "Verifying signature..." -ForegroundColor Cyan
$certs = @(& $apksigner verify --verbose --print-certs $target)
if ($LASTEXITCODE -ne 0) { throw "apksigner verify failed (exit $LASTEXITCODE)" }
if (-not (Test-ApkCertificate $certs $ExpectedCertSha256)) {
    throw "Unexpected or missing APK signing certificate. Expected SHA-256: $ExpectedCertSha256. Check -SecretsDir."
}
Write-Host "  signing certificate SHA-256: $ExpectedCertSha256"

Write-Host ""
Write-Host "Verifying package metadata..." -ForegroundColor Cyan
# aapt2 prints UTF-8; PowerShell decodes native output with the console code
# page (866/1251), which turns the Cyrillic label into mojibake.
$prevOutputEncoding = [Console]::OutputEncoding
[Console]::OutputEncoding = [Text.Encoding]::UTF8
try {
    $badging = & $aapt2 dump badging $target
    if ($LASTEXITCODE -ne 0) { throw 'aapt2 dump badging failed' }
} finally {
    [Console]::OutputEncoding = $prevOutputEncoding
}
$badging | Select-String -Pattern '^package:|^application-label:|^sdkVersion:|^targetSdkVersion:|^native-code:'
if (($badging -join "`n") -notmatch 'package: name=''app\.svyaz\.node''') {
    throw "APK package name is not app.svyaz.node"
}
if (-not ($badging -cmatch "^application-label:'(Svyaz|Связь)'$")) {
    throw "APK application label must be Svyaz or Связь"
}
if (($badging -join "`n") -notmatch "sdkVersion:'$ApiLevel'") {
    throw "APK minSdkVersion is not $ApiLevel (AAudio requires Android 9+)"
}
$xmltree = & $aapt2 dump xmltree --file AndroidManifest.xml $target
if ($LASTEXITCODE -ne 0) { throw 'aapt2 dump xmltree failed' }
if (($xmltree -join "`n") -notmatch 'svyaz-node') {
    throw "APK manifest does not declare the svyaz-node:// deep link scheme"
}

Write-Host ""
Write-Host "Verifying embedded server URL..." -ForegroundColor Cyan
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($target)
try {
    $entry = $zip.Entries | Where-Object { $_.FullName -eq "lib/arm64-v8a/libmesseger_client_lib.so" } | Select-Object -First 1
    if (-not $entry) { throw "arm64 Rust library not found inside the APK" }
    $tempSo = Join-Path $env:TEMP ("svyaz-check-" + [guid]::NewGuid().ToString("N") + ".so")
    try {
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $tempSo, $true)
        $bytes = [System.IO.File]::ReadAllBytes($tempSo)
        $text = [System.Text.Encoding]::ASCII.GetString($bytes)
        # AAudio is loaded through its own .so: if `-laaudio` was dropped (wrong
        # sysroot level) the APK installs but the engine fails at runtime.
        $readelf = Join-Path $toolBin "llvm-readelf.exe"
        if (Test-Path $readelf) {
            $needed = (& $readelf -d $tempSo 2>&1) -join "`n"
            if ($LASTEXITCODE -ne 0) { throw "llvm-readelf failed on the arm64 library" }
            if ($needed -notmatch 'libaaudio\.so') {
                throw "libaaudio.so is missing from the arm64 NEEDED list (AAudio would fail at runtime)"
            }
            Write-Host "  libaaudio: linked"
        }
        else {
            Write-Warning "llvm-readelf not found in the NDK: skipping the libaaudio NEEDED check"
        }
    }
    finally {
        Remove-Item $tempSo -Force -ErrorAction SilentlyContinue
    }
} finally {
    $zip.Dispose()
}
if ($text -notmatch [regex]::Escape($ServerUrl)) {
    throw "embedded server URL $ServerUrl not found in the arm64 library"
}
if ($text -match '127\.0\.0\.1:8088') {
    throw "dev server URL 127.0.0.1:8088 found in the release library"
}
Write-Host "  embedded: $ServerUrl"
Write-Host "  no dev URL"
}

$target = Join-Path $DistDir "Svyaz-$Version-arm64.apk"
$workDir = Join-Path $env:TEMP ("svyaz-apk-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $workDir | Out-Null
try {
    $candidate = $apk.FullName
    if ($apk.Name -match '-unsigned\.apk$') {
        $candidate = New-SignedApk $candidate $workDir
    }
    Test-ReleaseApk $candidate
    Copy-Item -LiteralPath $candidate -Destination $target -Force
} finally {
    # Includes the optional v4 signature (.idsig) produced by apksigner.
    Remove-Item -LiteralPath $workDir -Recurse -Force
}

$sha = (Get-FileHash $target -Algorithm SHA256).Hash.ToLowerInvariant()
$size = [math]::Round((Get-Item $target).Length / 1MB, 2)
Write-Host ""
Write-Host "APK_READY=$target" -ForegroundColor Green
Write-Host "APK_SIZE_MB=$size"
Write-Host "APK_SHA256=$sha"
Write-Host ""
Write-Host "Back up the signing keystore and android-signing.env:" -ForegroundColor Yellow
Write-Host "  losing the keystore makes future APK updates impossible." -ForegroundColor Yellow
