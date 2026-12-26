Set-Location C:\Users\Admin\Desktop\lap-dev\src-vite
$pnpm = 'C:\Program Files\nodejs\corepack.cmd'
$failed = $false
foreach ($t in @('typecheck','typecheck:js','typecheck:vue','test:all','test:component','test:locales')) {
  Write-Output "##### $t #####"
  & $pnpm pnpm run $t 2>&1 | Select-Object -Last 8
  if ($LASTEXITCODE -ne 0) {
    Write-Output ("##### $t FAILED (exit {0}) #####" -f $LASTEXITCODE)
    $failed = $true
  }
}
Write-Output '##### build #####'
& $pnpm pnpm run build 2>&1 | Select-Object -Last 10
if ($LASTEXITCODE -ne 0) {
  Write-Output ("##### build FAILED (exit {0}) #####" -f $LASTEXITCODE)
  $failed = $true
}

# GUI click-through: the shipped dist bundle with mocked Tauri IPC. Needs the
# build above (it refreshes dist) and Edge; a failure here fails the gates.
Write-Output '##### gui-browser-e2e #####'
Set-Location C:\Users\Admin\Desktop\lap-dev
node .verify/run_gui_browser_e2e.mjs 2>&1 | Select-Object -Last 6
if ($LASTEXITCODE -ne 0) {
  Write-Output ("##### gui-browser-e2e FAILED (exit {0}) #####" -f $LASTEXITCODE)
  $failed = $true
}

if ($failed) {
  Write-Output '##### FRONTEND GATES FAILED #####'
  exit 1
}
Write-Output '##### FRONTEND GATES OK #####'
