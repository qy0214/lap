# P0-1 smoke test: the whole chain on a synthetic fixture.
# It never touches a real photo library.
$ErrorActionPreference = 'Stop'

$Repo = Split-Path -Parent $PSScriptRoot
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Work = Join-Path $Repo '.verify\p0_smoke'
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Path $Work | Out-Null

python (Join-Path $PSScriptRoot 'p0_smoke_fixture.py') $Work
$Db = Join-Path $Work 'eval.db'
$Evalset = Join-Path $Work 'evalset'

# 1. export derives the set and reports the intervention.
& $Binary eval-set export --db $Db --out $Evalset | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'export failed' }
foreach ($File in @('dataset.bin', 'labels.tsv', 'manifest.tsv', 'snapshot.json', 'labels.meta.json', 'interventions.json')) {
    if (-not (Test-Path (Join-Path $Evalset $File))) { throw "export did not write $File" }
}
$Meta = Get-Content (Join-Path $Evalset 'labels.meta.json') -Raw | ConvertFrom-Json
if ($Meta.source -ne 'partial') { throw "an unreviewed cluster must make the source partial, got $($Meta.source)" }

# 2. score refuses a partial label file.
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --threshold 0.45 --out (Join-Path $Work 'report.json') | Out-Null
if ($LASTEXITCODE -eq 0) { throw 'score must refuse a partial label file' }

# 3. after confirming the remaining clusters the score works and is stable.
python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('UPDATE persons SET reviewed_at = 1'); c.commit(); c.close()" $Db
& $Binary eval-set export --db $Db --out $Evalset | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'second export failed' }
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --threshold 0.45 --out (Join-Path $Work 'report1.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'score failed' }
& $Binary eval-set score --dataset (Join-Path $Evalset 'dataset.bin') --labels (Join-Path $Evalset 'labels.tsv') --meta (Join-Path $Evalset 'labels.meta.json') --threshold 0.45 --out (Join-Path $Work 'report2.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'second score failed' }
if ((Get-FileHash (Join-Path $Work 'report1.json')).Hash -ne (Get-FileHash (Join-Path $Work 'report2.json')).Hash) {
    throw 'the two reports differ'
}
$Report = Get-Content (Join-Path $Work 'report1.json') -Raw | ConvertFrom-Json
if ($Report.intervention.over_merge_events -lt 1) { throw 'the split must show up as an over-merge event' }
if ($Report.metrics.bcubed_f1 -eq $null) { throw 'the accuracy block is missing' }

# 4. the double-annotation agreement command on identical labels has kappa 1.
& $Binary eval-set agree --a (Join-Path $Evalset 'labels.tsv') --b (Join-Path $Evalset 'labels.tsv') --out (Join-Path $Work 'agree.json') | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'agree failed' }
$Agree = Get-Content (Join-Path $Work 'agree.json') -Raw | ConvertFrom-Json
if ($Agree.kappa -ne 1) { throw "identical labels must have kappa 1, got $($Agree.kappa)" }

Write-Output 'P0-1 smoke passed'
