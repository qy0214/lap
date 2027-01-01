# Repeatable Windows packaging for LAP 0.0.13:
#   1. cargo tauri build --bundles msi,nsis
#      - with TAURI_SIGNING_PRIVATE_KEY set: signed updater artifacts (.sig) are produced
#      - without it: unsigned fallback via --no-sign + temp updater-disabled config
#   2. scripts/make_portable_windows.ps1
#   3. integrity + usability verification of all artifacts
#
# Native tools (cargo/msiexec) emit progress on stderr; PowerShell 5.1 turns
# that into NativeCommandError under ErrorActionPreference=Stop, so keep the
# preference Continue and check $LASTEXITCODE explicitly at every step.
param(
    [string]$Version = '0.0.13',
    [string]$ProductName = 'LAP Performance Experiment'
)

$ErrorActionPreference = 'Continue'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$backup = Join-Path $repo ".verify\package-backup-$stamp"
New-Item -ItemType Directory -Path $backup | Out-Null

# Move (not delete) prior frontend dist so Vite emptyOutDir never trips the
# bulk-delete guard; a fresh dist is produced by beforeBuildCommand.
$feDist = Join-Path $repo 'src-vite\dist'
if (Test-Path $feDist) { Move-Item $feDist (Join-Path $backup 'src-vite-dist') }
New-Item -ItemType Directory -Path $feDist | Out-Null

Write-Output '##### MSI BUILD #####'
. "$repo\.tools\pcargo.ps1"
# This branch ships unsigned builds. Override the updater plugin only on the
# command line (tauri.conf.json stays byte-identical) so Tauri does not demand
# a private signing key for the updater artifact after the MSI is produced.
$msiLog = Join-Path $repo '.verify\package-msi-build.log'
if ($env:TAURI_SIGNING_PRIVATE_KEY) {
    cargo tauri build --bundles msi,nsis *>&1 | Tee-Object -FilePath $msiLog | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "cargo tauri build --bundles msi,nsis failed; see $msiLog" }
} else {
    $noUpdaterCfg = Join-Path $backup 'no-updater.json'
    Set-Content -Path $noUpdaterCfg -Value '{"plugins":{"updater":{"active":false}}}' -Encoding UTF8
    cargo tauri build --bundles msi,nsis --no-sign --config $noUpdaterCfg *>&1 | Tee-Object -FilePath $msiLog | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "cargo tauri build --bundles msi,nsis failed; see $msiLog" }
}
$msi = Join-Path $repo "src-tauri\target\release\bundle\msi\$ProductName`_$Version`_x64_en-US.msi"
if (-not (Test-Path $msi)) { throw "MSI not found at $msi" }
$msiInfo = Get-Item $msi
Write-Output ("MSI: {0} ({1} bytes)" -f $msiInfo.FullName, $msiInfo.Length)
$nsis = Join-Path $repo "src-tauri\target\release\bundle\nsis\$ProductName`_$Version`_x64-setup.exe"
if (-not (Test-Path $nsis)) { throw "NSIS setup not found at $nsis" }
$nsisInfo = Get-Item $nsis
$nsisVersion = $nsisInfo.VersionInfo.ProductVersion
if ($nsisVersion -ne $Version) { throw "NSIS setup ProductVersion=$nsisVersion expected $Version" }
Write-Output ("NSIS: {0} ({1} bytes, {2})" -f $nsisInfo.FullName, $nsisInfo.Length, $nsisVersion)
if ($env:TAURI_SIGNING_PRIVATE_KEY) {
    foreach ($signed in @("$msi.sig", "$nsis.sig")) {
        if (-not (Test-Path $signed)) { throw "Updater signature missing: $signed" }
        Write-Output ("SIGNATURE: {0} ({1} bytes)" -f $signed, (Get-Item $signed).Length)
    }
}

Write-Output '##### MSI VERIFY #####'
$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.OpenDatabase($msiInfo.FullName, 0)
function MsiScalar([string]$sql) {
    $view = $db.OpenView($sql)
    if (-not $view) { throw "MSI OpenView failed: $sql" }
    $null = $view.Execute()
    $rec = $view.Fetch()
    $value = if ($rec) { $rec.StringData(1) } else { '' }
    $null = $view.Close()
    return $value
}
$productVersion = MsiScalar 'SELECT `Value` FROM `Property` WHERE `Property` = ''ProductVersion'''
# WiX v4 (Tauri 2) MSI stores the long-file name in `File`.`FileName`;
# MSI SQL has no COUNT(*) aggregate, so enumerate the rows via the COM view.
$fileNameView = $db.OpenView('SELECT `FileName` FROM `File`')
if (-not $fileNameView) { throw 'MSI File table is unavailable' }
$null = $fileNameView.Execute()
$fileNames = @()
while ($rec = $fileNameView.Fetch()) { $fileNames += $rec.StringData(1) }
$null = $fileNameView.Close()
$fileCount = $fileNames.Count
if ($productVersion -ne $Version) { throw "MSI ProductVersion=$productVersion expected $Version" }
if (-not ($fileNames -contains 'Lap.exe')) { throw 'MSI File table is missing Lap.exe' }
foreach ($required in @('text_model.onnx', 'vision_model.onnx', 'onnxruntime.dll', 'THIRD_PARTY_NOTICES.txt')) {
    if (-not ($fileNames | Where-Object { $_ -like "*$required*" })) {
        throw "MSI File table is missing $required"
    }
}
Write-Output ("MSI ProductVersion={0}, main executable=Lap.exe, File rows={1}" -f $productVersion, $fileCount)
& "$repo\scripts\test_windows_msi_runtime.ps1" -MsiPath $msi
if ($LASTEXITCODE -ne 0) { throw 'MSI VC++ runtime condition check failed' }

Write-Output '##### PORTABLE BUILD #####'
$dist = Join-Path $repo 'dist'
New-Item -ItemType Directory -Path $dist -Force | Out-Null
$stage = Join-Path $dist "$ProductName $Version (portable)"
if (Test-Path $stage) { Move-Item $stage (Join-Path $backup 'portable-stage') }
& "$repo\scripts\make_portable_windows.ps1" -Version $Version -OutDir $dist
if ($LASTEXITCODE -ne 0) { throw 'make_portable_windows.ps1 failed' }
$zip = Join-Path $dist ('{0}-{1}-win-x64-portable.zip' -f ($ProductName -replace ' ', '-'), $Version)
if (-not (Test-Path $zip)) { throw "Portable zip not found at $zip" }
$zipInfo = Get-Item $zip

Write-Output '##### PORTABLE VERIFY #####'
$unpacked = Join-Path $backup 'zip-check'
Expand-Archive -Path $zip -DestinationPath $unpacked
$required = @('Lap.exe', 'models', 'ffmpeg', 'ort', 'licenses\THIRD_PARTY_NOTICES.txt', 'README-PORTABLE.txt')
foreach ($item in $required) {
    if (-not (Test-Path (Join-Path $unpacked $item))) { throw "Portable zip missing $item" }
}
$exe = Join-Path $unpacked 'Lap.exe'
$exeVersion = (Get-Item $exe).VersionInfo.ProductVersion
if ($exeVersion -ne $Version) { throw "Portable Lap.exe ProductVersion=$exeVersion expected $Version" }
$exeSize = (Get-Item $exe).Length
$models = (Get-ChildItem (Join-Path $unpacked 'models') -Recurse -File | Measure-Object).Count
$ffmpeg = (Get-ChildItem (Join-Path $unpacked 'ffmpeg') -Recurse -File | Measure-Object).Count
$ort = (Get-ChildItem (Join-Path $unpacked 'ort') -Recurse -File | Measure-Object).Count
Write-Output ("Portable zip: {0} ({1} bytes), Lap.exe={2} ({3} bytes, {4}), models={5} files, ffmpeg={6} files, ort={7} files" -f `
    $zipInfo.FullName, $zipInfo.Length, $exeVersion, $exeSize, $exe, $models, $ffmpeg, $ort)

Write-Output '##### USABILITY SMOKE (ep-status) #####'
# Windows GUI-subsystem binaries write to the attached console, so PowerShell
# may not capture stdout; the exit code is the authoritative smoke signal.
$null = & $exe ep-status 2>&1
if ($LASTEXITCODE -ne 0) { throw "Lap.exe ep-status exited $LASTEXITCODE" }
Write-Output 'ep-status OK (exit 0)'
Write-Output '##### PACKAGING OK #####'
