# Build the human annotation work pack from a COPY of a catalog.
# Usage: powershell -File .verify/run_p0_annotation_pack.ps1 -Db <copy.db> -Out .verify/evalset
param(
  [Parameter(Mandatory=$true)][string]$Db,
  [string]$Out = '.verify\evalset'
)
$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
if (-not (Test-Path $Db)) { throw "catalog copy not found: $Db" }

& $Binary eval-set export --db $Db --out $Out | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'eval-set export failed' }

# List the unreviewed clusters left for a human to inspect/confirm in the app.
python -c "
import sqlite3, sys, pathlib
conn = sqlite3.connect(sys.argv[1])
rows = conn.execute('SELECT id, name, reviewed_at FROM persons ORDER BY id').fetchall()
unreviewed = [r for r in rows if r[2] is None]
out = pathlib.Path(sys.argv[2])
out.mkdir(parents=True, exist_ok=True)
lines = [
  '# P0-1 human annotation work pack',
  '',
  'Open a COPY of this catalog in the debug profile, look at each unreviewed cluster,',
  'merge/split as needed, and click the empty checkbox on each reviewed cluster.',
  'Then re-run eval-set export and eval-set score; score only accepts source=human.',
  '',
  'Unreviewed clusters: ' + str(len(unreviewed)),
  '',
  '| person_id | name | reviewed_at |',
  '|---|---|---|',
]
for pid, name, reviewed in unreviewed:
    lines.append('| %s | %s | NULL |' % (pid, (name or '').replace('|', '\\\\|')))
(out / 'PENDING.md').write_text('\n'.join(lines) + '\n', encoding='utf-8')
print('unreviewed clusters:', len(unreviewed))
" $Db $Out

Write-Output "Work pack written to $Out (PENDING.md + labels.tsv + manifest.tsv)"
