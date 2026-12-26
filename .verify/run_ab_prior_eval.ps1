# ⑨ Temporal-prior A/B harness for the offline clustering pipeline.
#
# HARD RULE (user, 2026-12-26): local galleries are FUNCTIONAL TEST MATERIAL
# ONLY. Whatever this script prints is an ephemeral functional check — never
# record it as a benchmark, reference value, or baseline anywhere.
#
# Prerequisites:
#   1. A v3 dataset:  Lap.exe face-dump --dir <gallery> --out <bin> --sample 2000
#                     --seed 1 --identity-map <map.txt> --models .verify/models_acc
#   2. The release binary rebuilt after the v3 format landed.
#
# Run:
#   powershell -File .verify/run_ab_prior_eval.ps1 [-Dataset .verify\dataset_west_s1.bin]
param(
    [string]$Dataset = ''
)
$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
Set-Location $Repo
. "$Repo\.tools\pcargo.ps1"

if (-not $Dataset) {
    if (-not (Test-Path "$Repo\.verify\dataset_west_s1.bin")) {
        throw 'No dataset given and .verify\dataset_west_s1.bin is missing - build one with lap face-dump (v3 format).'
    }
    $Dataset = "$Repo\.verify\dataset_west_s1.bin"
}
Write-Output "A/B dataset: $Dataset (functional check only - numbers are NOT baselines)"
$env:LAP_EVAL_DATASET = $Dataset
# The test reads .verify/dataset_west_s1.bin by default; honor a custom path
# by copying it to the expected name when it differs.
if ((Split-Path $Dataset -Leaf) -ne 'dataset_west_s1.bin') {
    Copy-Item $Dataset "$Repo\.verify\dataset_west_s1.bin" -Force
}
cargo test --lib real_gallery_ab_temporal_prior -- --ignored --nocapture 2>&1 |
    Select-String -Pattern 'dataset:|threshold|prior|test result|error|panicked'
