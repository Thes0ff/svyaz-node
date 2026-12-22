# Shared environment for every script in this repo.
# Drive C: has almost no free space: all caches/artifacts live in .cache/ on G:.

$Root = Split-Path -Parent $PSScriptRoot

$env:CARGO_HOME          = Join-Path $Root ".cache\cargo-home"
$env:CARGO_TARGET_DIR    = Join-Path $Root ".cache\cargo-target"
# Toolchains + rust-std for Android live on G: (C: is tiny). A junction keeps the
# default `%USERPROFILE%\.rustup` working for shells that do not source this file.
$env:RUSTUP_HOME         = Join-Path $Root ".cache\rustup"
$env:TEMP                = Join-Path $Root ".cache\tmp"
$env:TMP                 = $env:TEMP
$env:PNPM_HOME           = Join-Path $Root ".cache\pnpm"
$env:npm_config_cache    = Join-Path $Root ".cache\npm"
$env:pnpm_config_store_dir = Join-Path $Root ".cache\pnpm-store"

$env:MESSENGER_PROFILES_DIR = Join-Path $Root ".local-profiles"
$env:MESSENGER_DATA_DIR     = Join-Path $Root "svyaz-data"
$env:MESSENGER_SERVER_URL   = "http://127.0.0.1:8088"
# Dev/test client builds override the production URL baked into release builds.
$env:MESSEGER_DEV_SERVER_URL = "http://127.0.0.1:8088"

# --- Android toolchain -------------------------------------------------------
# Gradle / Android user data / AVDs must never land on C:.
$env:GRADLE_USER_HOME   = Join-Path $Root ".cache\gradle"
$env:ANDROID_USER_HOME  = Join-Path $Root ".cache\android-user"
# AVDs (multi-GB disk images) must live on G: as well; the emulator reads this.
$env:ANDROID_AVD_HOME   = Join-Path $Root ".cache\avd"
# AGP 9 rejects ANDROID_PREFS_ROOT together with ANDROID_USER_HOME: keep only the
# modern variable (ANDROID_USER_HOME *is* the .android folder).
Remove-Item Env:ANDROID_PREFS_ROOT -ErrorAction SilentlyContinue

# The SDK is only read; if it is not next to LOCALAPPDATA we fall back to G:.
if (-not $env:ANDROID_HOME) {
    $candidate = Join-Path $env:LOCALAPPDATA "Android\Sdk"
    if (Test-Path $candidate) {
        $env:ANDROID_HOME = $candidate
    } else {
        $env:ANDROID_HOME = Join-Path $Root ".cache\android-sdk"
    }
}
$env:ANDROID_SDK_ROOT = $env:ANDROID_HOME

# Newest installed NDK is fine for Tauri v2 (>= 27).
if (-not $env:NDK_HOME -and (Test-Path (Join-Path $env:ANDROID_HOME "ndk"))) {
    $env:NDK_HOME = (Get-ChildItem (Join-Path $env:ANDROID_HOME "ndk") -Directory |
        Sort-Object Name -Descending | Select-Object -First 1).FullName
}
$env:ANDROID_NDK_HOME = $env:NDK_HOME

# Plain `cargo check/build --target aarch64-linux-android` (without cargo-tauri's
# own setup) needs the NDK clang wrapper via CC_<target> and the linkers below.
# The API level is the app's minSdk (28): the wrapper's suffix also picks the
# sysroot lib dir, and AAudio (libaaudio.so) exists only from API 28.
if ($env:NDK_HOME) {
    $ndkBin = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin"
    $ndkClang = Join-Path $ndkBin "aarch64-linux-android28-clang.cmd"
    if (-not (Test-Path $ndkClang)) {
        $ndkClang = Join-Path $ndkBin "aarch64-linux-android24-clang.cmd"
    }
    if (Test-Path $ndkClang) {
        $env:CC_aarch64_linux_android = $ndkClang
        $env:AR_aarch64_linux_android = Join-Path $ndkBin "llvm-ar.exe"
        $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $ndkClang
        $env:PATH = "$ndkBin;$env:PATH"
    }
}

foreach ($dir in @($env:CARGO_HOME, $env:CARGO_TARGET_DIR, $env:RUSTUP_HOME, $env:TEMP, $env:PNPM_HOME, $env:MESSENGER_PROFILES_DIR, $env:GRADLE_USER_HOME, $env:ANDROID_USER_HOME, $env:ANDROID_AVD_HOME)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
}

$env:PATH = "$env:CARGO_HOME\bin;$env:PNPM_HOME;$env:ANDROID_HOME\platform-tools;$env:PATH"

# Keep CI's JDK 21+ intact. Inspect release metadata without running candidates.
if ($env:OS -eq 'Windows_NT') {
    & {
        function Get-JdkMajor([string]$dir) {
            if (!$dir -or !(Test-Path -LiteralPath "$dir\bin\javac.exe") -or
                !(Test-Path -LiteralPath "$dir\bin\java.exe")) { return 0 }
            $release = Get-Content -LiteralPath "$dir\release" -Raw -ErrorAction SilentlyContinue
            if ($release -match '(?m)^JAVA_VERSION="(\d+)') { return [int]$Matches[1] }
            return 0
        }

        if ((Get-JdkMajor $env:JAVA_HOME) -lt 21) {
            $roots = @('Eclipse Adoptium', 'Java', 'Microsoft', 'Zulu', 'Amazon Corretto') |
                ForEach-Object { Join-Path $env:ProgramFiles $_ }
            $roots += "$env:USERPROFILE\.jdks"
            $candidates = @(Get-ChildItem -LiteralPath $roots -Directory -ErrorAction SilentlyContinue |
                Sort-Object Name -Descending | ForEach-Object FullName)
            $candidates += "$env:ProgramFiles\Android\Android Studio\jbr"
            $jdk = $candidates | Where-Object { (Get-JdkMajor $_) -eq 21 } | Select-Object -First 1
            if (!$jdk) {
                Write-Warning 'JDK 21 not found. Install JDK 21 or set JAVA_HOME before running Gradle.'
                return
            }
            $env:JAVA_HOME = $jdk
        }
        $env:PATH = "$env:JAVA_HOME\bin;$env:PATH"
    }
}

function Show-MessegerEnv {
    Write-Host "repo        : $Root"
    Write-Host "CARGO_HOME  : $env:CARGO_HOME"
    Write-Host "target dir  : $env:CARGO_TARGET_DIR"
    Write-Host "rustup home : $env:RUSTUP_HOME"
    Write-Host "TEMP        : $env:TEMP"
    Write-Host "profiles    : $env:MESSENGER_PROFILES_DIR"
    Write-Host "server data : $env:MESSENGER_DATA_DIR"
    Write-Host "ANDROID_HOME: $env:ANDROID_HOME"
    Write-Host "NDK_HOME    : $env:NDK_HOME"
    Write-Host "gradle home : $env:GRADLE_USER_HOME"
    Write-Host "android user: $env:ANDROID_USER_HOME"
    Write-Host "avd home    : $env:ANDROID_AVD_HOME"
}
