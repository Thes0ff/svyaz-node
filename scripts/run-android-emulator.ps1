# Starts the Svyaz node Android emulator, forwards the relay port, installs the
# freshest debug APK and launches the app. Everything (AVD, downloads, logs)
# stays on G: via scripts\env.ps1.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\scripts\run-android-emulator.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\run-android-emulator.ps1 -VirtualScene
#   powershell -ExecutionPolicy Bypass -File .\scripts\run-android-emulator.ps1 -NoInstall
#   powershell -ExecutionPolicy Bypass -File .\scripts\run-android-emulator.ps1 -WipeData
param(
    [string]$AvdName = "messeger_avd",
    [int]$Port = 5554,
    [switch]$VirtualScene,
    [switch]$NoInstall,
    [switch]$NoLaunch,
    [switch]$WipeData
)

$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"

$emulator = Join-Path $env:ANDROID_HOME "emulator\emulator.exe"
$adb = Join-Path $env:ANDROID_HOME "platform-tools\adb.exe"
$serial = "emulator-$Port"

if (-not (Test-Path $emulator)) { throw "emulator.exe not found: $emulator" }
if (-not (Test-Path $adb)) { throw "adb.exe not found: $adb" }
if (-not (Test-Path (Join-Path $env:ANDROID_AVD_HOME "$AvdName.ini"))) {
    throw "AVD '$AvdName' not found in $env:ANDROID_AVD_HOME (create it with avdmanager first)"
}

Show-MessegerEnv
Write-Host ""

# --- 1. pick a host webcam ---------------------------------------------------
function Get-HostWebcams {
    $lines = & $emulator -avd $AvdName -webcam-list 2>&1
    $found = @()
    foreach ($line in $lines) {
        if ($line -match "Camera '([^']+)' is connected .* device '([^']+)'") {
            $found += [pscustomobject]@{ Name = $Matches[1]; Device = $Matches[2] }
        }
    }
    return $found
}

$cams = @(Get-HostWebcams)
Write-Host "Host webcams visible to the emulator:" -ForegroundColor Cyan
if ($cams.Count -eq 0) {
    Write-Host "  (none)" -ForegroundColor DarkGray
}
else {
    $cams | ForEach-Object { Write-Host ("  {0,-10} {1}" -f $_.Name, $_.Device) }
}

$cameraFront = "virtualscene"
$cameraBack = "virtualscene"
if (-not $VirtualScene -and $cams.Count -gt 0) {
    # Prefer a real phone-as-webcam bridge (Iriun / Camo / EpocCam), else the first device.
    $preferred = $cams | Where-Object { $_.Device -match 'iriun|camo|epoc|droidcam|iphone' } | Select-Object -First 1
    if (-not $preferred) { $preferred = $cams[0] }
    $cameraFront = $preferred.Name
    $cameraBack = $preferred.Name
    Write-Host ""
    Write-Host "Using host camera '$($preferred.Name)' ($($preferred.Device)) for front+back." -ForegroundColor Green
}
else {
    Write-Host ""
    Write-Host "WARNING: no host webcam selected - using the synthetic 'virtualscene' camera." -ForegroundColor Yellow
    Write-Host "         The video-note UI will work, but the picture is a 3D room, not a real camera." -ForegroundColor Yellow
}

# --- 2. start the emulator ---------------------------------------------------
$running = (& $adb devices) | Where-Object { $_ -match "^$serial\s+device$" }
if ($running) {
    Write-Host ""
    Write-Host "Emulator $serial is already running, reusing it." -ForegroundColor DarkGray
}
else {
    $emuArgs = @(
        "-avd", $AvdName,
        "-port", "$Port",
        "-no-boot-anim",
        "-no-snapshot",
        "-gpu", "host",
        "-camera-front", $cameraFront,
        "-camera-back", $cameraBack,
        "-netdelay", "none",
        "-netspeed", "full"
    )
    if ($VirtualScene) { $emuArgs += "-camera-front", "virtualscene", "-camera-back", "virtualscene" }
    if ($WipeData) { $emuArgs += "-wipe-data" }

    $manual = "& `"$emulator`" " + (($emuArgs | ForEach-Object { if ($_ -match '\s') { "`"$_`"" } else { $_ } }) -join ' ')
    Write-Host ""
    Write-Host "Starting emulator:" -ForegroundColor Cyan
    Write-Host "  $manual" -ForegroundColor DarkGray
    Start-Process -FilePath $emulator -ArgumentList $emuArgs | Out-Null
}

# --- 3. wait for Android boot ------------------------------------------------
Write-Host ""
Write-Host "Waiting for $serial to come online and finish booting..." -ForegroundColor Cyan
& $adb -s $serial wait-for-device | Out-Null
$deadline = (Get-Date).AddMinutes(8)
$booted = $false
while ((Get-Date) -lt $deadline) {
    $boot = (& $adb -s $serial shell getprop sys.boot_completed 2>$null | Out-String).Trim()
    if ($boot -eq "1") { $booted = $true; break }
    Start-Sleep -Seconds 3
}
if (-not $booted) { throw "emulator did not finish booting within 8 minutes" }

# Unlock the screen so the webview is visible/interactive.
& $adb -s $serial shell input keyevent 82 | Out-Null
& $adb -s $serial shell wm dismiss-keyguard 2>$null | Out-Null

# --- 4. relay port + app -----------------------------------------------------
Write-Host "Forwarding tcp:8088 (adb reverse)..." -ForegroundColor Cyan
& $adb -s $serial reverse tcp:8088 tcp:8088 | Out-Null

if (-not $NoInstall) {
    $apkRoot = Join-Path $PSScriptRoot "..\apps\client\src-tauri\gen\android\app\build\outputs\apk"
    $apk = Get-ChildItem $apkRoot -Recurse -Filter "*.apk" -File -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch 'androidTest' } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $apk) { throw "no APK found under $apkRoot - run scripts\build-android.ps1 first" }
    Write-Host "Installing $($apk.FullName)" -ForegroundColor Cyan
    & $adb -s $serial install -r $apk.FullName | ForEach-Object { Write-Host "  $_" }
    if ($LASTEXITCODE -ne 0) { throw "adb install failed (exit $LASTEXITCODE)" }
}

if (-not $NoLaunch) {
    Write-Host "Launching app.svyaz.node..." -ForegroundColor Cyan
    & $adb -s $serial shell am force-stop app.svyaz.node | Out-Null
    & $adb -s $serial shell am start -n app.svyaz.node/.MainActivity | ForEach-Object { Write-Host "  $_" }
    Start-Sleep -Seconds 3
    $appPid = (& $adb -s $serial shell pidof app.svyaz.node | Out-String).Trim()
    if ($appPid) { Write-Host "App is running, pid=$appPid" -ForegroundColor Green }
    else { Write-Host "WARNING: app process not found - check 'adb -s $serial logcat'" -ForegroundColor Yellow }
}

Write-Host ""
Write-Host "Ready. The dev build talks to http://127.0.0.1:8088 over adb reverse." -ForegroundColor Green
Write-Host "Windows client: scripts\dev-two-clients.ps1 (profiles alice/bob)" -ForegroundColor DarkGray
Write-Host ""
Write-Host "Useful commands:" -ForegroundColor Cyan
Write-Host "  & `"$adb`" -s $serial logcat -v time | Select-String 'chromium|WebView|Permission|Camera|messeger'"
Write-Host "  & `"$adb`" -s $serial reverse --list"
Write-Host "  & `"$adb`" -s $serial shell screencap -p /sdcard/s.png; & `"$adb`" -s $serial pull /sdcard/s.png ."
Write-Host ""
$cameraManual = if ($cameraFront -eq "virtualscene") { "virtualscene" } else { $cameraFront }
Write-Host "Manual launch with camera:" -ForegroundColor Cyan
Write-Host "  & `"$emulator`" -avd $AvdName -camera-front $cameraManual -camera-back $cameraManual"
