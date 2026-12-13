# Expose the PC relay (default 127.0.0.1:8088) to a USB-connected Android phone
# or emulator. After this succeeds the app on the device can use
# http://127.0.0.1:8088 as the server address — no Wi-Fi / LAN IP needed.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\scripts\adb-reverse.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\adb-reverse.ps1 -Port 8088
param(
    [int]$Port = 8088
)

$ErrorActionPreference = "Stop"
. "$PSScriptRoot\env.ps1"

$adb = Join-Path $env:ANDROID_HOME "platform-tools\adb.exe"
if (-not (Test-Path $adb)) {
    throw "adb not found at $adb (set ANDROID_HOME or install platform-tools)"
}

Write-Host "adb: $adb" -ForegroundColor DarkGray
& $adb start-server | Out-Null

$devices = & $adb devices
$online = @($devices | Where-Object { $_ -match '\sdevice$' })
if ($online.Count -eq 0) {
    Write-Host "No USB device/emulator is online." -ForegroundColor Yellow
    Write-Host "Enable Developer options -> USB debugging, connect the cable and accept the RSA prompt." -ForegroundColor Yellow
    $devices | ForEach-Object { Write-Host "  $_" }
    exit 1
}

& $adb reverse "tcp:$Port" "tcp:$Port"
if ($LASTEXITCODE -ne 0) {
    throw "adb reverse failed (exit $LASTEXITCODE)"
}

$current = & $adb reverse --list
Write-Host ""
Write-Host "Port forwarding is active:" -ForegroundColor Green
$current | ForEach-Object { Write-Host "  $_" }
Write-Host ""
Write-Host "On the phone open «Связь» and set the server address to:" -ForegroundColor Cyan
Write-Host "  http://127.0.0.1:$Port"
Write-Host "Keep the USB cable connected; re-run this script after replugging the device." -ForegroundColor DarkGray
