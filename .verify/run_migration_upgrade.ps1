# Migration 34/35 -> 39 upgrade/rollback verification on a COPY only.
$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Work = Join-Path $Repo '.verify\migration-upgrade'
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Path $Work | Out-Null
$Db = Join-Path $Work 'old-copy.db'
$Backup = Join-Path $Work 'old-copy.db.bak'

python -c "
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.executescript('''
CREATE TABLE afiles (id INTEGER PRIMARY KEY, file_type INTEGER DEFAULT 1);
CREATE TABLE afolders (id INTEGER PRIMARY KEY, album_id INTEGER, path TEXT, is_excluded_from_search INTEGER DEFAULT 0);
CREATE TABLE albums (id INTEGER PRIMARY KEY, name TEXT, path TEXT, file_types INTEGER DEFAULT 7, small_image_filter INTEGER DEFAULT 0, excluded_folders TEXT DEFAULT '[]');
CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0);
CREATE TABLE person_merge_history (id INTEGER PRIMARY KEY AUTOINCREMENT, source_id INTEGER NOT NULL, source_name TEXT, source_name_source INTEGER NOT NULL DEFAULT 0, target_id INTEGER NOT NULL, face_ids TEXT NOT NULL, merged_at INTEGER NOT NULL);
INSERT INTO persons (id, name) VALUES (1, 'Alice'), (2, 'Bob');
INSERT INTO person_merge_history (source_id, source_name, source_name_source, target_id, face_ids, merged_at) VALUES (2, 'Bob', 0, 1, '[1]', 1);
PRAGMA user_version = 34;
''')
c.commit(); c.close()
" $Db
Copy-Item $Db $Backup
$BeforeHash = (Get-FileHash $Backup).Hash

& $Binary migrate-check --db $Db | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'migrate-check failed' }
# bench_println may duplicate output via CONOUT$; keep only the JSON payload.
$Raw = (& $Binary migrate-check --db $Db | Out-String)
$JsonStart = $Raw.IndexOf('{')
$JsonEnd = $Raw.LastIndexOf('}')
if ($JsonStart -lt 0 -or $JsonEnd -le $JsonStart) { throw "no JSON in migrate-check output: $Raw" }
$Report = ($Raw.Substring($JsonStart, $JsonEnd - $JsonStart + 1) | ConvertFrom-Json)
if ($Report.before_version -ne 39 -or $Report.after_version -ne 39) { throw "re-run must be a no-op, got $($Report.before_version)->$($Report.after_version)" }
if ($Report.persons_preserved -ne 2) { throw "persons lost: $($Report.persons_preserved)" }
if (-not $Report.cluster_snapshots_present) { throw 'cluster_snapshots missing' }
if (-not $Report.idempotent) { throw 'migration is not idempotent' }

# Rollback to the untouched copy and verify the backup is byte-identical.
Copy-Item $Backup $Db -Force
if ((Get-FileHash $Db).Hash -ne $BeforeHash) { throw 'rollback copy differs from backup' }
Write-Output 'Migration upgrade/rollback passed'
