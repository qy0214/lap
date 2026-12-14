# Build the portable ("green", no-install) Windows package from a release build.
#
#   powershell -File scripts/make_portable_windows.ps1 [-Version 0.0.1] [-OutDir ./dist]
#
# Layout mirrors what the MSI installs next to Lap.exe, because the app resolves
# its models/ffmpeg through Tauri's resource directory (the exe folder on
# Windows):
#
#   LAP Performance Experiment 0.0.1 (portable)/
#     Lap.exe
#     models/...
#     ffmpeg/...
#     licenses/THIRD_PARTY_NOTICES.txt
#     README-PORTABLE.txt
param(
    [string]$Version = "",
    [string]$ReleaseDir = "",
    [string]$OutDir = "",
    [switch]$SkipZip
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $ReleaseDir) { $ReleaseDir = Join-Path $repoRoot "src-tauri/target/release" }
if (-not $OutDir) { $OutDir = Join-Path $repoRoot "dist" }

if (-not $Version) {
    $conf = Get-Content (Join-Path $repoRoot "src-tauri/tauri.conf.json") -Raw | ConvertFrom-Json
    $Version = $conf.version
}
$productName = "LAP Performance Experiment"

$exe = Join-Path $ReleaseDir "Lap.exe"
if (-not (Test-Path $exe)) {
    throw "Lap.exe not found in $ReleaseDir - run 'cargo build --release' (or tauri build) first."
}

$stageName = "$productName $Version (portable)"
$stage = Join-Path $OutDir $stageName
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage | Out-Null

Copy-Item $exe (Join-Path $stage "Lap.exe")
foreach ($dir in @("models", "ffmpeg", "ort")) {
    $src = Join-Path $repoRoot "src-tauri/resources/$dir"
    if (-not (Test-Path $src)) { throw "Missing resources/$dir - run scripts/download_models.ps1 / download_ffmpeg_sidecar.ps1" }
    Copy-Item $src (Join-Path $stage $dir) -Recurse
}
$licenses = Join-Path $stage "licenses"
New-Item -ItemType Directory -Path $licenses | Out-Null
Copy-Item (Join-Path $repoRoot "THIRD_PARTY_NOTICES.txt") (Join-Path $licenses "THIRD_PARTY_NOTICES.txt")

$readme = @"
$productName $Version - portable build (no installation)

How to run
  1. Unpack this folder anywhere you like (USB stick, D:\, network share).
  2. Run Lap.exe.
  3. Keep models\ and ffmpeg\ next to Lap.exe - they are required.

Requirements
  - Windows 10/11 x64.
  - Microsoft Edge WebView2 Runtime (preinstalled on Windows 11 and on
    up-to-date Windows 10; otherwise install the free Evergreen runtime from
    Microsoft).

Where your data lives
  - Library databases, thumbnails and settings go to
    %LOCALAPPDATA%\com.julyx10.lap (same location as the installed build), so
    the portable and installed versions share the same library.
  - Nothing is written into this folder except when you explicitly export.

Notes
  - This is a performance experiment build of Lap (upstream: julyx10/lap).
    Face indexing uses an adaptive worker pool; acceleration is configurable in
    Settings - People search (Auto / CPU only / GPU).
  - Benchmark:  Lap.exe bench --dir <photo folder> --n 300 --out report.json
  - Windows only. macOS/Linux builds are not provided by this branch.
"@
Set-Content -Path (Join-Path $stage "README-PORTABLE.txt") -Value $readme -Encoding UTF8

$zipPath = Join-Path $OutDir ("{0}-{1}-win-x64-portable.zip" -f ($productName -replace ' ', '-'), $Version)
if (-not $SkipZip) {
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zipPath -CompressionLevel Optimal
    "Portable zip : $zipPath"
}
"Portable dir : $stage"
