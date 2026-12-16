[CmdletBinding()]
param(
    [ValidateSet("x64", "x86_64", "arm64", "aarch64")]
    [string]$Arch
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RootDir = Split-Path -Parent $ScriptDir
$TargetDir = Join-Path $RootDir "src-tauri\resources\ffmpeg"
if (-not (Test-Path $TargetDir)) {
    New-Item -ItemType Directory -Path $TargetDir -Force | Out-Null
}

if (-not $Arch) {
    $procArch = $env:PROCESSOR_ARCHITECTURE
    if ($procArch -eq "ARM64") {
        $Arch = "arm64"
    }
    else {
        $Arch = "x64"
    }
    Write-Host "No -Arch specified; auto-detected $Arch (PROCESSOR_ARCHITECTURE=$procArch)."
}

switch ($Arch) {
    { $_ -in "x64", "x86_64" } {
        $TripleSuffix = "x86_64-pc-windows-msvc"
    }
    { $_ -in "arm64", "aarch64" } {
        $TripleSuffix = "aarch64-pc-windows-msvc"
    }
    default {
        throw "Unsupported architecture: $Arch"
    }
}

$ReleaseBase = "https://github.com/julyx10/lap-binaries/releases/download/ffmpeg-8.1"

$Downloads = @(
    "ffmpeg-$TripleSuffix.exe",
    "ffprobe-$TripleSuffix.exe"
)

# Pinned SHA-256 for the published ffmpeg-8.1 sidecars. Add arm64 hashes here
# once those artifacts are published; the script refuses to install an
# unverified binary instead of silently trusting a download.
$Hashes = @{
    "ffmpeg-x86_64-pc-windows-msvc.exe"  = "1a65d5b0b10d8d9a81d2824a3538046a40ed3607c906b335a166add87613f705"
    "ffprobe-x86_64-pc-windows-msvc.exe" = "54b944d6095c4588d7548424d7acd5118390a9d4f01b1c92f841547fc9a7429c"
}

function Assert-SidecarHash {
    param([string]$Path, [string]$ExpectedSha256)
    $ActualSha256 = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualSha256 -ne $ExpectedSha256.ToLowerInvariant()) {
        throw "SHA-256 mismatch: $Path; remove the rejected file before downloading again."
    }
}

Write-Host "Downloading FFmpeg sidecar files ($Arch) into $TargetDir..."
foreach ($Filename in $Downloads) {
    $Url = "$ReleaseBase/$Filename"
    $Dest = Join-Path $TargetDir $Filename

    if (-not $Hashes.ContainsKey($Filename)) {
        throw "No pinned SHA-256 for $Filename; refusing to install an unverified sidecar. Add its hash to download_ffmpeg_sidecar.ps1."
    }
    $Expected = $Hashes[$Filename]

    if (Test-Path -LiteralPath $Dest) {
        Assert-SidecarHash -Path $Dest -ExpectedSha256 $Expected
        Write-Host "# $Filename already exists, verified, skipping."
        continue
    }

    Write-Host "# Downloading $Filename..."
    $TempFile = "$Dest.part.$([guid]::NewGuid().ToString('N'))"
    try {
        Invoke-WebRequest -Uri $Url -OutFile $TempFile -UseBasicParsing
        Assert-SidecarHash -Path $TempFile -ExpectedSha256 $Expected
        Move-Item -LiteralPath $TempFile -Destination $Dest -ErrorAction Stop
    }
    catch {
        Remove-Item -LiteralPath $TempFile -ErrorAction SilentlyContinue
        Write-Error "Failed to download or verify $Url. If this is an arm64 build and the binary has not been published yet, upload ffmpeg-aarch64-pc-windows-msvc.exe and ffprobe-aarch64-pc-windows-msvc.exe to the julyx10/lap-binaries release tag 'ffmpeg-8.1' and pin their SHA-256 hashes in download_ffmpeg_sidecar.ps1, or temporarily use the x64 binaries via Windows 11 ARM64 emulation."
        throw
    }
    Write-Host "# $Filename downloaded and verified."
}

Write-Host "All FFmpeg sidecar files downloaded into $TargetDir."
