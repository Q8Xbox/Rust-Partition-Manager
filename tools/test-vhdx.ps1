# Real-disk tests: VHDX files attached as disks, changed through the app's own code (create,
# move, a move cut part-way and finished, a table restored after a delete, copy, clone, GPT/MBR
# conversion, a lost partition recovered), with every file checked after each change.
# Windows asks once for administrator permission. The VHDX files live in %TEMP%\rpm-vhdx-test
# and are deleted at the end; the report is written to target\vhdx-report.txt.

# cargo writes its progress to stderr, which Windows PowerShell 5.1 would treat as an error:
# failures are judged by exit codes instead.
$root = Split-Path $PSScriptRoot -Parent
Push-Location $root
try {
    cargo build -p rpm-app 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    $test = cargo test -p rpm-app --no-run --message-format=json 2>$null |
        ForEach-Object { try { $_ | ConvertFrom-Json } catch { } } |
        Where-Object { $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.target.name -eq 'rpm' } |
        Select-Object -Last 1 -ExpandProperty executable
    if (-not $test) { throw 'the test program was not built' }
    $app = Join-Path $root 'target\debug\rpm.exe'
    $report = Join-Path $root 'target\vhdx-report.txt'
    Remove-Item $report -ErrorAction SilentlyContinue
    # the elevated side runs a script file, so no path is split on its spaces
    $runner = Join-Path $env:TEMP "rpm-vhdx-run-$PID.ps1"
    @"
`$env:RPM_EXE = '$($app -replace "'", "''")'
& '$($test -replace "'", "''")' --ignored --exact vhdx_tests::vhdx_end_to_end --nocapture --test-threads=1 2>&1 | ForEach-Object { "`$_" } | Out-File -FilePath '$($report -replace "'", "''")' -Encoding utf8
exit `$LASTEXITCODE
"@ | Set-Content -Path $runner -Encoding UTF8
    try {
        $p = Start-Process powershell -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$runner`"" -ErrorAction Stop
    } catch {
        Remove-Item $runner -ErrorAction SilentlyContinue
        Write-Host 'Administrator permission was refused, so nothing ran.' -ForegroundColor Yellow
        exit 2
    }
    Remove-Item $runner -ErrorAction SilentlyContinue
    $text = if (Test-Path $report) { Get-Content $report -Encoding UTF8 } else { @() }
    $text
    # passed only when the report says the one test ran and passed
    if ($p.ExitCode -ne 0 -or -not ($text -match 'test result: ok\. 1 passed')) {
        Write-Host "FAILED (exit code $($p.ExitCode))" -ForegroundColor Red
        exit 1
    }
    Write-Host 'PASSED' -ForegroundColor Green
}
finally {
    Pop-Location
}
