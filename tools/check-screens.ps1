# The screen check: draws the main screens with sample disks (both languages, both themes, high
# contrast, 150% and 200% scaling) and compares them with the approved images in
# crates\rpm-app\tests\screens. Changed screens are marked in red in target\screens.
#
#   powershell -ExecutionPolicy Bypass -File tools\check-screens.ps1           compare
#   powershell -ExecutionPolicy Bypass -File tools\check-screens.ps1 -Accept   approve what is drawn now
#
# Exit code 0 when every screen matches (or was approved), 1 when any changed.
param([switch]$Accept)

$root = Split-Path -Parent $PSScriptRoot
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
if ($Accept) { $env:RPM_SCREENS_ACCEPT = '1' } else { Remove-Item Env:RPM_SCREENS_ACCEPT -ErrorAction SilentlyContinue }
Push-Location $root
try {
    $out = & cargo test -p rpm-app --features shots screens_look_as_approved -- --nocapture 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
} finally {
    Pop-Location
    Remove-Item Env:RPM_SCREENS_ACCEPT -ErrorAction SilentlyContinue
}
$out | Where-Object { $_ -match 'approved|differ|no approved|now,|screens changed|no longer drawn|test result' } | ForEach-Object { Write-Host $_ }
if ($code -eq 0) {
    if ($Accept) { Write-Host 'Screens approved.' -ForegroundColor Green } else { Write-Host 'Every screen matches the approved one.' -ForegroundColor Green }
    exit 0
}
Write-Host "Screens changed: look at target\screens (now\ = drawn, *-diff.png = what changed). If the change is intended, run with -Accept." -ForegroundColor Yellow
exit 1
