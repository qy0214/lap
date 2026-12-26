# Native desktop end-to-end: launch the REAL release exe in an isolated
# profile with the CDP hook (LAP_GUI_E2E), wait for the WebView2 remote
# debugging port, then drive the real UI through CDP.
#
# Usage: powershell -File .verify/run_native_e2e.ps1 [-TimeoutSec 60]
#
# Notes:
# - Never touches %LOCALAPPDATA%\com.julyx10.lap: data/cache live under
#   .verify/native-e2e-profile (LAP_PROFILE_DIR).
# - In some sandboxed environments the WebView2 renderer process cannot boot;
#   the script then reports SKIP so callers can fall back to the browser
#   route (run_gui_browser_e2e.mjs).
param(
    [int]$TimeoutSec = 60
)
$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
$Exe = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
if (-not (Test-Path $Exe)) { throw 'Lap.exe not found - run cargo build --release first.' }

$ProfileDir = Join-Path $Repo '.verify\native-e2e-profile'
if (Test-Path $ProfileDir) { Remove-Item -Recurse -Force $ProfileDir }
New-Item -ItemType Directory -Path $ProfileDir | Out-Null

$env:LAP_GUI_E2E = '1'
$env:LAP_PROFILE_DIR = $ProfileDir
$env:WEBVIEW2_USER_DATA_FOLDER = (Join-Path $ProfileDir 'webview')

$Proc = Start-Process -FilePath $Exe -PassThru
try {
    $Deadline = (Get-Date).AddSeconds($TimeoutSec)
    $Targets = $null
    while ((Get-Date) -lt $Deadline) {
        Start-Sleep -Milliseconds 800
        try {
            $Targets = Invoke-RestMethod -Uri 'http://127.0.0.1:9222/json/list' -TimeoutSec 2
            if ($Targets.Count -gt 0) { break }
        } catch {
            $Targets = $null
        }
    }
    if (-not $Targets -or $Targets.Count -eq 0) {
        Write-Output 'NATIVE-E2E SKIP: the WebView2 CDP port never opened on this machine.'
        exit 2
    }

    Write-Output ("NATIVE-E2E CDP ready: {0} page(s)" -f $Targets.Count)
    # Smoke probe through CDP: the page must expose the app root element.
    $Probe = Join-Path $Repo '.verify\native_e2e_probe.mjs'
    node $Probe 2>&1 | Select-Object -Last 12
    if ($LASTEXITCODE -ne 0) {
        Write-Output 'NATIVE-E2E FAILED: the CDP probe did not pass.'
        exit 1
    }
    Write-Output 'NATIVE-E2E PASSED'
} finally {
    if ($Proc -and -not $Proc.HasExited) { Stop-Process -Id $Proc.Id -Force -ErrorAction SilentlyContinue }
    Get-Process Lap -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $Exe } |
        Stop-Process -Force -ErrorAction SilentlyContinue
    Remove-Item Env:\LAP_GUI_E2E -ErrorAction SilentlyContinue
    Remove-Item Env:\LAP_PROFILE_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:\WEBVIEW2_USER_DATA_FOLDER -ErrorAction SilentlyContinue
}
