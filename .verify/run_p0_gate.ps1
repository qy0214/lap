# P0-1 gate: the derived evaluation set must not regress.
#
# The metrics are accuracy numbers, so they may only improve. A missing
# evaluation set is a skip, not a failure: CI has no dataset.
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$Evalset = Join-Path $Repo '.verify\evalset'
$Baseline = Join-Path $Repo 'scripts\p0_baseline.json'
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Threshold = 0.45

if (-not (Test-Path (Join-Path $Evalset 'dataset.bin'))) {
    Write-Output 'P0-1 gate skipped: no evaluation set in .verify\evalset'
    exit 0
}
if (-not (Test-Path $Binary)) {
    Write-Error "release binary missing: $Binary"
    exit 1
}

$Report = Join-Path $Evalset 'report.json'
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --threshold $Threshold --out $Report
if ($LASTEXITCODE -ne 0) { Write-Error 'eval-set score failed'; exit 1 }

$Current = Get-Content $Report -Raw | ConvertFrom-Json
$Base = Get-Content $Baseline -Raw | ConvertFrom-Json
$Failures = @()
foreach ($Property in $Base.metrics.PSObject.Properties) {
    $Name = $Property.Name
    $Expected = [double]$Property.Value
    $Actual = [double]$Current.metrics.$Name
    if ($Actual -lt $Expected) { $Failures += "$Name dropped: $Actual < $Expected" }
}
if ($Base.PSObject.Properties.Name -contains 'intervention_rate_per_1000' -and $null -ne $Base.intervention_rate_per_1000) {
    $Expected = [double]$Base.intervention_rate_per_1000
    $Actual = [double]$Current.intervention.intervention_rate_per_1000
    if ($Actual -gt $Expected) { $Failures += "intervention rate rose: $Actual > $Expected" }
}
if ($Failures.Count -gt 0) {
    foreach ($Failure in $Failures) { Write-Output $Failure }
    Write-Error 'P0-1 gate failed: the evaluation set regressed'
    exit 1
}
Write-Output 'P0-1 gate passed'
exit 0
