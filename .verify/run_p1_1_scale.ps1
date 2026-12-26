# P1-1 large-library engineering sampling (throughput + peak working set).
# Engineering measurements ONLY: no accuracy / recognition-rate conclusions.
$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
$Binary = Join-Path $Repo 'src-tauri\target\release\Lap.exe'
$Lib = $env:LAP_LIB_ROOT
if (-not $Lib -or -not (Test-Path $Lib)) {
  Write-Output 'P1-1 scale sampling skipped: set LAP_LIB_ROOT to a library COPY for engineering measurements'
  exit 0
}
$Out = Join-Path $Repo '.verify\p1_1_scale'
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Dataset = Join-Path $Out 'sample_s42.bin'
$Log = Join-Path $Out 'sample_s42.log'
$Start = Get-Date
$Proc = Start-Process -FilePath $Binary -ArgumentList @('face-dump','--dir',$Lib,'--out',$Dataset,'--full','--sample','2000','--seed','42') -PassThru -NoNewWindow -RedirectStandardOutput $Log -RedirectStandardError "$Log.err"
$Peak = 0L
while (-not $Proc.HasExited) {
  $Proc.Refresh()
  if ($Proc.WorkingSet64 -gt $Peak) { $Peak = $Proc.WorkingSet64 }
  Start-Sleep -Milliseconds 200
}
$Elapsed = ((Get-Date) - $Start).TotalSeconds
$Report = [ordered]@{
  sample = 2000
  seed = 42
  elapsed_seconds = [math]::Round($Elapsed, 2)
  peak_working_set_mib = [math]::Round($Peak / 1MB, 1)
  exit_code = $Proc.ExitCode
  kind = 'engineering capability only (no accuracy conclusion)'
}
$Report | ConvertTo-Json | Set-Content -Path (Join-Path $Out 'report.json') -Encoding utf8
$Report | ConvertTo-Json
if ($Proc.ExitCode -ne 0) { exit 1 }
