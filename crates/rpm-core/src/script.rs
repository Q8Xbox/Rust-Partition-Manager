//! Each operation as a PowerShell script for Windows' Storage module (the same engine Disk
//! Management uses). The scripts take no input but what is written into them here: numbers,
//! a drive letter from D–Z, a file-system name from a fixed list, and labels quoted as
//! single-quoted literals (no expansion inside; a quote is doubled). Every script finds its
//! partition by disk and offset and checks its size first, so a plan made against an older
//! view of the disk stops instead of touching the wrong partition.

use crate::model::{ALIGN, Fs, Style, align_down};
use crate::ops::{Op, Target};

/// A PowerShell single-quoted literal.
pub fn quote(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    format!("'{}'", clean.replace('\'', "''").replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "''"))
}

/// Shared start of every script: stop on the first error, report it on stderr in UTF-8.
pub const PRELUDE: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function Find-Part([int]$Disk, [uint64]$Offset, [uint64]$Size) {
    $p = Get-Partition -DiskNumber $Disk | Where-Object { $_.Offset -eq $Offset }
    if (-not $p) { throw "No partition starts at offset $Offset on disk $Disk." }
    $diff = [math]::Abs([double]$p.Size - [double]$Size)
    if ($diff -gt TOLERANCE) { throw "The partition at offset $Offset on disk $Disk is not the expected size." }
    return $p
}
"#;

fn find(at: &Target) -> String {
    format!("$p = Find-Part -Disk {} -Offset {} -Size {}\n", at.disk, at.offset, at.size)
}

fn letter_arg(l: Option<char>) -> Option<char> {
    l.filter(|c| crate::ops::LETTERS.contains(c))
}

/// The complete script for one operation.
pub fn script(op: &Op) -> String {
    let mut s = PRELUDE.replace("TOLERANCE", &ALIGN.to_string());
    s.push_str("try {\n");
    match op {
        Op::Initialize { disk } => {
            s.push_str(&format!(
                "$d = Get-Disk -Number {disk}\nif ($d.PartitionStyle -ne 'RAW') {{ throw 'Disk {disk} already has a partition table.' }}\n\
                 if ($d.IsOffline) {{ Set-Disk -Number {disk} -IsOffline $false }}\n\
                 if ($d.IsReadOnly) {{ Set-Disk -Number {disk} -IsReadOnly $false }}\n\
                 Initialize-Disk -Number {disk} -PartitionStyle GPT\n"
            ));
        }
        Op::ConvertStyle { disk, style } => {
            let style = if *style == Style::Mbr { "MBR" } else { "GPT" };
            s.push_str(&format!(
                "$d = Get-Disk -Number {disk}\nif ($d.PartitionStyle -eq 'RAW') {{ throw 'Disk {disk} has no partition table.' }}\n\
                 $parts = @(Get-Partition -DiskNumber {disk} -ErrorAction SilentlyContinue)\n\
                 foreach ($q in $parts) {{ if ($q.Type -ne 'Reserved') {{ throw 'Disk {disk} still holds partitions.' }} }}\n\
                 foreach ($q in $parts) {{ Remove-Partition -DiskNumber {disk} -PartitionNumber $q.PartitionNumber -Confirm:$false }}\n\
                 Set-Disk -Number {disk} -PartitionStyle {style}\n"
            ));
        }
        Op::Create { disk, offset, size, fs, label, letter } => {
            let letter = match letter_arg(*letter) {
                Some(l) => format!(" -DriveLetter {l}"),
                None => String::new(),
            };
            s.push_str(&format!(
                "$p = New-Partition -DiskNumber {disk} -Offset {offset} -Size {size}{letter}\n\
                 $p | Format-Volume -FileSystem {} -NewFileSystemLabel {} -Confirm:$false -Force | Out-Null\n",
                fs.ps_name(),
                quote(label)
            ));
        }
        Op::Delete { at } => {
            s.push_str(&find(at));
            s.push_str("Remove-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -Confirm:$false\n");
        }
        Op::Format { at, fs, label, full } => {
            s.push_str(&find(at));
            let full = if *full { " -Full" } else { "" };
            s.push_str(&format!("$p | Format-Volume -FileSystem {} -NewFileSystemLabel {}{full} -Confirm:$false -Force | Out-Null\n", fs.ps_name(), quote(label)));
        }
        Op::Resize { at, new_size } => {
            s.push_str(&find(at));
            // BitLocker: Windows resizes an encrypted volume in place; its protection is
            // suspended meanwhile and put back however the resize ends
            s.push_str(BITLOCKER_FIND);
            s.push_str(&format!(
                "$was = $bl -and ((Invoke-CimMethod -InputObject $bl -MethodName GetProtectionStatus).ProtectionStatus -eq 1)\n\
                 if ($was) {{ $r = Invoke-CimMethod -InputObject $bl -MethodName DisableKeyProtectors; if ($r.ReturnValue -ne 0) {{ throw \"BitLocker protection could not be suspended (code $($r.ReturnValue)).\" }} }}\n\
                 try {{ Resize-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -Size {new_size} }}\n\
                 finally {{ if ($was) {{ Invoke-CimMethod -InputObject $bl -MethodName EnableKeyProtectors | Out-Null }} }}\n"
            ));
        }
        Op::SetLetter { at, letter } => {
            s.push_str(&find(at));
            match letter_arg(*letter) {
                Some(l) => s.push_str(&format!("Set-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -NewDriveLetter {l}\n")),
                None => s.push_str(
                    "if ($p.DriveLetter) { Remove-PartitionAccessPath -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -AccessPath \"$($p.DriveLetter):\\\" }\n",
                ),
            }
        }
        Op::SetLabel { at, label } => {
            s.push_str(&find(at));
            s.push_str(&format!("$p | Get-Volume | Set-Volume -NewFileSystemLabel {}\n", quote(label)));
        }
        Op::ConvertNtfs { at } => {
            s.push_str(&find(at));
            // convert.exe asks for the current label before it starts: clear it, convert, put it back.
            s.push_str(
                r#"if (-not $p.DriveLetter) { throw 'The partition needs a drive letter to be converted.' }
$l = "$($p.DriveLetter)"
$label = ($p | Get-Volume).FileSystemLabel
if ($label) { Set-Volume -DriveLetter $l -NewFileSystemLabel '' }
try {
    $out = 'N' | & "$env:SystemRoot\System32\convert.exe" "$($l):" /FS:NTFS /X 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { throw ("convert.exe: " + ($out.Trim() -split "`n" | Select-Object -Last 1)) }
} finally {
    if ($label) { Set-Volume -DriveLetter $l -NewFileSystemLabel $label }
}
"#,
            );
        }
        Op::Check { at } => {
            s.push_str(&find(at));
            // NTFS: an online scan first; errors are then fixed in place (a moment offline), or at the
            // next restart for the volume Windows runs from. FAT32 and exFAT only check offline.
            s.push_str(
                r#"$v = $p | Get-Volume
if (-not $v -or -not $v.FileSystem) { throw 'This partition has no file system to check.' }
if ($v.FileSystem -eq 'NTFS') {
    $r = "$($v | Repair-Volume -Scan)"
    if ($r -eq 'NoErrorsFound') { Write-Output 'RESULT=clean' }
    elseif ($p.DriveLetter -and "$($p.DriveLetter):" -eq $env:SystemDrive) {
        & "$env:SystemRoot\System32\fsutil.exe" dirty set "$($p.DriveLetter):" | Out-Null
        Write-Output 'RESULT=scheduled'
    } else {
        $f = "$($v | Repair-Volume -SpotFix)"
        if ($f -eq 'NoErrorsFound') { Write-Output 'RESULT=fixed' } else { Write-Output "RESULT=fixed:$f" }
    }
} else {
    $f = "$($v | Repair-Volume -OfflineScanAndFix)"
    if ($f -eq 'NoErrorsFound') { Write-Output 'RESULT=clean' } else { Write-Output "RESULT=fixed:$f" }
}
"#,
            );
        }
        Op::WipeFree { at } => {
            s.push_str(&find(at));
            s.push_str(
                r#"if (-not $p.DriveLetter) { throw 'The partition needs a drive letter.' }
& "$env:SystemRoot\System32\cipher.exe" "/w:$($p.DriveLetter):\" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "cipher.exe ended with code $LASTEXITCODE." }
"#,
            );
        }
        Op::SetHidden { at, hidden: true, .. } => {
            s.push_str(&find(at));
            s.push_str(
                r#"foreach ($ap in @($p.AccessPaths)) {
    if ($ap -match '^[A-Za-z]:\\$') { Remove-PartitionAccessPath -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -AccessPath $ap }
}
Set-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -IsHidden $true
"#,
            );
        }
        Op::SetHidden { at, hidden: false, letter } => {
            s.push_str(&find(at));
            s.push_str("Set-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -IsHidden $false\n");
            if let Some(l) = letter_arg(*letter) {
                s.push_str(&format!("Set-Partition -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber -NewDriveLetter {l}\n"));
            }
        }
        Op::Merge { keep, gone, folder } => {
            // Copy first; delete only when every file arrived (robocopy: 8 and up means failures).
            let new_size = align_down(gone.offset + gone.size - keep.offset);
            s.push_str(&format!(
                r#"$k = Find-Part -Disk {kd} -Offset {ko} -Size {ks}
$g = Find-Part -Disk {gd} -Offset {go} -Size {gs}
if (-not $k.DriveLetter) {{ throw 'The partition kept needs a drive letter.' }}
$gv = $g | Get-Volume -ErrorAction SilentlyContinue
if ($gv -and $gv.FileSystem) {{
    if (-not $g.DriveLetter) {{ throw 'The partition merged needs a drive letter.' }}
    $dest = Join-Path "$($k.DriveLetter):\" {folder}
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    & "$env:SystemRoot\System32\robocopy.exe" "$($g.DriveLetter):\" $dest /E /COPY:DAT /DCOPY:DAT /R:1 /W:1 /XJ /XD 'System Volume Information' '$RECYCLE.BIN' /NFL /NDL /NP /NJH /NJS | Out-Null
    if ($LASTEXITCODE -ge 8) {{ throw "Some files could not be copied (robocopy code $LASTEXITCODE). Nothing was deleted." }}
}}
Remove-Partition -DiskNumber $g.DiskNumber -PartitionNumber $g.PartitionNumber -Confirm:$false
Update-Disk -Number {kd}
$k = Find-Part -Disk {kd} -Offset {ko} -Size {ks}
$max = (Get-PartitionSupportedSize -DiskNumber $k.DiskNumber -PartitionNumber $k.PartitionNumber).SizeMax
Resize-Partition -DiskNumber $k.DiskNumber -PartitionNumber $k.PartitionNumber -Size ([math]::Min([uint64]{new_size}, [uint64]$max))
"#,
                kd = keep.disk,
                ko = keep.offset,
                ks = keep.size,
                gd = gone.disk,
                go = gone.offset,
                gs = gone.size,
                folder = quote(folder.trim()),
            ));
        }
        Op::RepairBoot => {
            s.push_str(
                r#"$out = & "$env:SystemRoot\System32\bcdboot.exe" "$env:SystemRoot" 2>&1 | Out-String
if ($LASTEXITCODE -ne 0) { throw ("bcdboot: " + ($out.Trim() -split "`n" | Select-Object -Last 1)) }
Write-Output 'RESULT=boot'
"#,
            );
        }
        // carried out by the raw-disk engine (rpm-win::raw), not by a script
        Op::Move { .. }
        | Op::Copy { .. }
        | Op::CloneDisk { .. }
        | Op::Recover { .. }
        | Op::RestoreTable { .. }
        | Op::ResumeMove { .. }
        | Op::SaveImage { .. }
        | Op::RestoreImage { .. }
        | Op::EraseDisk { .. } => {
            s.push_str("throw 'This operation runs in the disk engine, not in PowerShell.'\n");
        }
    }
    s.push_str("} catch {\n    [Console]::Error.WriteLine($_.Exception.Message)\n    exit 1\n}\n");
    s
}

fn wrap(body: &str) -> String {
    let mut s = PRELUDE.replace("TOLERANCE", &ALIGN.to_string());
    s.push_str("try {\n");
    s.push_str(body);
    s.push_str("} catch {\n    [Console]::Error.WriteLine($_.Exception.Message)\n    exit 1\n}\n");
    s
}

/// MBR to GPT for the disk Windows runs from, by Windows' own tool. It checks the disk first and
/// changes nothing if it can't convert. The PC must then start in UEFI mode.
pub fn mbr2gpt(disk: u32) -> String {
    wrap(&format!(
        r#"$exe = "$env:SystemRoot\System32\mbr2gpt.exe"
if (-not (Test-Path $exe)) {{ throw 'mbr2gpt.exe is not part of this Windows.' }}
foreach ($step in '/validate', '/convert') {{
    $out = & $exe $step /disk:{disk} /allowFullOS 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {{ throw ("mbr2gpt: " + ($out.Trim() -split "`n" | Where-Object {{ $_.Trim() }} | Select-Object -Last 1)) }}
}}
Write-Output 'RESULT=firmware'
"#
    ))
}

/// A volume shadow copy (a frozen view of a volume in use), for copying it while Windows runs.
/// Prints `RESULT=<id>|<device>`.
pub fn shadow_create(volume_path: &str) -> String {
    wrap(&format!(
        r#"$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{ Volume = {}; Context = 'ClientAccessible' }}
if ($r.ReturnValue -ne 0) {{ throw "Windows could not take a snapshot of the volume (code $($r.ReturnValue))." }}
$s = Get-CimInstance Win32_ShadowCopy -Filter "ID='$($r.ShadowID)'"
Write-Output "RESULT=$($r.ShadowID)|$($s.DeviceObject)"
"#,
        quote(volume_path)
    ))
}

/// Delete a shadow copy made by `shadow_create`. Only a GUID ever reaches the script.
pub fn shadow_delete(id: &str) -> Option<String> {
    let ok = id.len() <= 40 && id.chars().all(|c| c.is_ascii_hexdigit() || "{}-".contains(c));
    ok.then(|| wrap(&format!("Get-CimInstance Win32_ShadowCopy -Filter \"ID='{id}'\" | Remove-CimInstance\n")))
}

/// After the disk engine wrote a table entry: let the Storage module see it, and give the
/// partition at `offset` this letter (when it has none or another).
pub fn settle(disk: u32, offset: u64, letter: Option<char>) -> String {
    let mut body = format!("Update-Disk -Number {disk}\n");
    if let Some(l) = letter_arg(letter) {
        body.push_str(&format!(
            r#"$p = Get-Partition -DiskNumber {disk} | Where-Object {{ $_.Offset -eq {offset} }}
if (-not $p) {{ throw 'The new partition did not appear.' }}
if ("$($p.DriveLetter)" -ne '{l}') {{
    foreach ($ap in @($p.AccessPaths)) {{ if ($ap -match '^[A-Za-z]:\\$') {{ Remove-PartitionAccessPath -DiskNumber {disk} -PartitionNumber $p.PartitionNumber -AccessPath $ap }} }}
    Set-Partition -DiskNumber {disk} -PartitionNumber $p.PartitionNumber -NewDriveLetter {l}
}}
"#
        ));
    }
    wrap(&body)
}

/// Give the partitions of `disk` back the drive letters they had (by offset), after a table was
/// put back. A letter now used elsewhere is left alone, and so is a partition that has none to
/// take; each letter not given back is printed as `KEPT <letter>`.
pub fn give_letters(disk: u32, letters: &[(u64, char)]) -> String {
    let mut body = format!("Update-Disk -Number {disk}\n$used = @(Get-PSDrive -PSProvider FileSystem | ForEach-Object {{ $_.Name.ToUpper() }})\n");
    for &(offset, l) in letters {
        let Some(l) = letter_arg(Some(l)) else { continue };
        body.push_str(&format!(
            r#"$p = Get-Partition -DiskNumber {disk} | Where-Object {{ $_.Offset -eq {offset} }}
if ($p -and "$($p.DriveLetter)" -ne '{l}') {{
    if ($used -contains '{l}') {{ Write-Output 'KEPT {l}' }} else {{
        try {{
            foreach ($ap in @($p.AccessPaths)) {{ if ($ap -match '^[A-Za-z]:\\$') {{ Remove-PartitionAccessPath -DiskNumber {disk} -PartitionNumber $p.PartitionNumber -AccessPath $ap }} }}
            Set-Partition -DiskNumber {disk} -PartitionNumber $p.PartitionNumber -NewDriveLetter {l}
            $used += '{l}'
        }} catch {{ Write-Output 'KEPT {l}' }}
    }}
}}
"#
        ));
    }
    wrap(&body)
}

/// Windows' recovery environment is registered by where its partition is: unregister it before
/// that partition moves (Windows keeps a copy on C:), and register it again after.
pub fn winre(enable: bool) -> String {
    let arg = if enable { "/enable" } else { "/disable" };
    wrap(&format!(
        r#"$out = & "$env:SystemRoot\System32\reagentc.exe" {arg} 2>&1 | Out-String
if ($LASTEXITCODE -ne 0) {{ throw ("reagentc: " + ($out.Trim() -split "`n" | Select-Object -Last 1)) }}
"#
    ))
}

/// After `$p` is found: `$bl`, its BitLocker volume (Win32_EncryptableVolume), or $null when it
/// has none or this Windows has no BitLocker.
const BITLOCKER_FIND: &str = "$bl = $null\n\
$id = @($p.AccessPaths) | Where-Object { $_ -like '\\\\?\\Volume*' } | Select-Object -First 1\n\
if ($id) { try { $bl = Get-CimInstance -Namespace 'root\\cimv2\\Security\\MicrosoftVolumeEncryption' -ClassName Win32_EncryptableVolume -ErrorAction Stop | Where-Object { $_.DeviceID -eq $id } | Select-Object -First 1 } catch { } }\n";

/// Suspend (`protect` false) or resume the BitLocker protection of the partition at `offset`.
/// Suspended, the volume opens without its password or recovery key wherever it is, so it comes
/// back unlocked after a move. Prints RESULT=suspended when it suspended protection that was on
/// (only then is it resumed afterwards), RESULT=none otherwise.
pub fn bitlocker(disk: u32, offset: u64, protect: bool) -> String {
    let mut body = format!(
        "Update-Disk -Number {disk}\n$p = Get-Partition -DiskNumber {disk} | Where-Object {{ $_.Offset -eq {offset} }}\nif (-not $p) {{ throw 'No partition starts at offset {offset} on disk {disk}.' }}\n"
    );
    body.push_str(BITLOCKER_FIND);
    if protect {
        body.push_str(
            "if (-not $bl) { throw 'Windows does not show the volume as BitLocker-encrypted.' }\n\
             $r = Invoke-CimMethod -InputObject $bl -MethodName EnableKeyProtectors\n\
             if ($r.ReturnValue -ne 0) { throw \"BitLocker protection could not be resumed (code $($r.ReturnValue)).\" }\n\
             Write-Output 'RESULT=resumed'\n",
        );
    } else {
        body.push_str(
            "if ($bl -and ((Invoke-CimMethod -InputObject $bl -MethodName GetProtectionStatus).ProtectionStatus -eq 1)) {\n\
             $r = Invoke-CimMethod -InputObject $bl -MethodName DisableKeyProtectors\n\
             if ($r.ReturnValue -ne 0) { throw \"BitLocker protection could not be suspended (code $($r.ReturnValue)).\" }\n\
             Write-Output 'RESULT=suspended'\n\
             } else { Write-Output 'RESULT=none' }\n",
        );
    }
    wrap(&body)
}

/// Whether Windows' recovery environment is on (RESULT=1) or off (RESULT=0), from its own
/// settings file, which reads the same in every language.
pub fn winre_state() -> String {
    wrap(
        r#"$f = "$env:SystemRoot\System32\Recovery\ReAgent.xml"
$on = $false
if (Test-Path -LiteralPath $f) { $on = ([xml](Get-Content -LiteralPath $f -Raw)).WindowsRE.InstallState.state -eq '1' }
Write-Output ("RESULT=" + [int]$on)
"#,
    )
}

/// The task a clone of the Windows disk carries: at its first start it turns Windows' recovery
/// environment on again (it was off while the copy was made, since its partition moved), then
/// removes itself. It is registered on the original just before the copy and removed from it
/// right after, so only the copy keeps it.
pub fn after_clone_task(register: bool) -> String {
    let name = "'after-clone'";
    let folder = r"'\Rust Partition Manager\'";
    if register {
        wrap(&format!(
            r#"$cmd = "& `"$env:SystemRoot\System32\reagentc.exe`" /enable; Unregister-ScheduledTask -TaskPath {folder} -TaskName {name} -Confirm:`$false"
$a = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument "-NoProfile -WindowStyle Hidden -Command $cmd"
$t = New-ScheduledTaskTrigger -AtStartup
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 30)
$pr = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
Register-ScheduledTask -TaskPath {folder} -TaskName {name} -Action $a -Trigger $t -Settings $s -Principal $pr -Force | Out-Null
"#
        ))
    } else {
        wrap(&format!("Unregister-ScheduledTask -TaskPath {folder} -TaskName {name} -Confirm:$false -ErrorAction SilentlyContinue\n"))
    }
}

/// Ask Windows how far a partition can shrink and grow (read-only).
pub fn supported_size(at: &Target) -> String {
    let mut s = PRELUDE.replace("TOLERANCE", &ALIGN.to_string());
    s.push_str(&format!(
        "try {{\n{}$r = Get-PartitionSupportedSize -DiskNumber $p.DiskNumber -PartitionNumber $p.PartitionNumber\n\
         Write-Output (\"{{0}} {{1}}\" -f $r.SizeMin, $r.SizeMax)\n}} catch {{\n    [Console]::Error.WriteLine($_.Exception.Message)\n    exit 1\n}}\n",
        find(at)
    ));
    s
}

/// Health and wear of every physical disk, as JSON (reliability counters need administrator rights;
/// without them those fields are empty).
pub const HEALTH: &str = r#"$ErrorActionPreference = 'SilentlyContinue'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$out = @(Get-PhysicalDisk | ForEach-Object {
    $r = $null
    try { $r = $_ | Get-StorageReliabilityCounter -ErrorAction Stop } catch {}
    [pscustomobject]@{
        DeviceId = "$($_.DeviceId)"
        FriendlyName = "$($_.FriendlyName)"
        MediaType = "$($_.MediaType)"
        BusType = "$($_.BusType)"
        Health = "$($_.HealthStatus)"
        Operational = "$($_.OperationalStatus)"
        Size = [uint64]$_.Size
        Firmware = "$($_.FirmwareVersion)"
        Temperature = $r.Temperature
        TemperatureMax = $r.TemperatureMax
        Wear = $r.Wear
        PowerOnHours = $r.PowerOnHours
        ReadErrors = $r.ReadErrorsTotal
        WriteErrors = $r.WriteErrorsTotal
        StartStop = $r.StartStopCycleCount
    }
})
ConvertTo-Json -InputObject $out -Depth 3 -Compress
"#;

/// File systems offered for a partition of this size, NTFS first.
pub fn offered_fs(size: u64) -> Vec<Fs> {
    [Fs::Ntfs, Fs::ExFat, Fs::Fat32].into_iter().filter(|f| size <= f.max_size()).collect()
}

// ------------------------------------------------------------------ image files

/// diskpart, fed a script file; its own words become the error when it fails.
fn diskpart(lines: &str) -> String {
    format!(
        r#"$f = [IO.Path]::GetTempFileName()
Set-Content -LiteralPath $f -Value "{lines}" -Encoding ASCII
$o = & "$env:SystemRoot\System32\diskpart.exe" /s $f 2>&1 | Out-String
Remove-Item -LiteralPath $f
if ($LASTEXITCODE -ne 0) {{ throw ('diskpart: ' + (($o.Trim() -split "`n" | Select-Object -Last 2) -join ' ').Trim()) }}
"#
    )
}

/// The disk number Windows gave an attached image, as RESULT=<n>.
const IMAGE_NUMBER: &str = "$n = (Get-DiskImage -ImagePath $img | Get-Disk).Number\nif ($null -eq $n) { throw 'The image was attached, but Windows shows no disk for it.' }\nWrite-Output \"RESULT=$n\"\n";

/// A new VHDX image file of `size` bytes that grows as it is written, attached as a disk.
/// `path` was checked by the planner (a full path ending in .vhdx, no quotes).
pub fn image_create(path: &str, size: u64) -> String {
    let mib = size.div_ceil(crate::model::MIB).max(3);
    let mut body = format!("$img = {}\nif (Test-Path -LiteralPath $img) {{ throw 'The image file already exists.' }}\n", quote(path));
    body.push_str(&diskpart(&format!("create vdisk file=`\"$img`\" maximum={mib} type=expandable`r`nattach vdisk`r`n")));
    body.push_str(IMAGE_NUMBER);
    wrap(&body)
}

/// A new image holding only what differs from `parent` (a differencing VHDX: reading it reads
/// through to the parent), attached as a disk. Both paths were checked by the planner.
pub fn image_create_child(path: &str, parent: &str) -> String {
    let mut body = format!(
        "$img = {}\n$parent = {}\nif (Test-Path -LiteralPath $img) {{ throw 'The image file already exists.' }}\nif (-not (Test-Path -LiteralPath $parent)) {{ throw 'The earlier image is not there.' }}\n",
        quote(path),
        quote(parent)
    );
    body.push_str(&diskpart("create vdisk file=`\"$img`\" parent=`\"$parent`\"`r`nattach vdisk`r`n"));
    body.push_str(IMAGE_NUMBER);
    wrap(&body)
}

/// Attach an image file as a disk Windows will not write to.
pub fn image_attach(path: &str) -> String {
    let mut body = format!("$img = {}\nif (-not (Test-Path -LiteralPath $img)) {{ throw 'The image file is not there.' }}\n", quote(path));
    body.push_str(&diskpart("select vdisk file=`\"$img`\"`r`nattach vdisk readonly`r`n"));
    body.push_str(IMAGE_NUMBER);
    wrap(&body)
}

/// Open an image to read its files: a new image of changes over it (`child`, a temporary file)
/// is attached, so whatever Windows writes when it mounts the volumes, and a new identity when
/// the image's disk is connected too, go there and never into the backup. Its volumes get drive
/// letters; prints them (RESULT=EF), or RESULT= when none has a file system Windows reads.
pub fn image_open(child: &str, image: &str) -> String {
    let mut body = format!(
        "$img = {}\n$parent = {}\nif (-not (Test-Path -LiteralPath $parent)) {{ throw 'The image file is not there.' }}\nif (Test-Path -LiteralPath $img) {{ Remove-Item -LiteralPath $img -Force }}\n",
        quote(child),
        quote(image)
    );
    body.push_str(&diskpart("create vdisk file=`\"$img`\" parent=`\"$parent`\"`r`nattach vdisk`r`n"));
    body.push_str(
        r#"$d = Get-DiskImage -ImagePath $img | Get-Disk
if ($null -eq $d) { throw 'The image was attached, but Windows shows no disk for it.' }
# the same identity as a disk that is connected: Windows set it aside, and gives it a new one here
if ($d.IsOffline) { Set-Disk -Number $d.Number -IsOffline $false }
if ($d.IsReadOnly) { Set-Disk -Number $d.Number -IsReadOnly $false }
$skip = '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}', '{e3c9e316-0b5c-4db8-817d-f92df00215ae}', '{de94bba4-06d1-4d40-a16a-bfd50179d6ac}'
$letters = ''
foreach ($p in Get-Partition -DiskNumber $d.Number) {
    if ($p.IsSystem -or $p.IsHidden -or $skip -contains $p.GptType -or $p.Type -eq 'Extended') { continue }
    $v = $p | Get-Volume -ErrorAction SilentlyContinue
    if ($null -eq $v -or -not $v.FileSystem) { continue }
    if (-not $p.DriveLetter) {
        try { $p | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction Stop } catch { }
        $p = Get-Partition -DiskNumber $d.Number -PartitionNumber $p.PartitionNumber
    }
    if ($p.DriveLetter) { $letters += $p.DriveLetter }
}
Write-Output "RESULT=$letters"
"#,
    );
    wrap(&body)
}

/// Attach an ISO file read-only and print its drive letter (RESULT=E).
pub fn iso_mount(path: &str) -> String {
    wrap(&format!(
        "$img = {}\nif (-not (Test-Path -LiteralPath $img)) {{ throw 'The ISO file is not there.' }}\n\
         $v = Mount-DiskImage -ImagePath $img -StorageType ISO -Access ReadOnly -PassThru | Get-Volume\n\
         for ($i = 0; $i -lt 10 -and -not $v.DriveLetter; $i++) {{ Start-Sleep -Milliseconds 500; $v = Get-DiskImage -ImagePath $img | Get-Volume }}\n\
         if (-not $v.DriveLetter) {{ throw 'Windows gave the ISO no drive letter.' }}\n\
         \"RESULT=$($v.DriveLetter)\"\n",
        quote(path)
    ))
}

pub fn iso_dismount(path: &str) -> String {
    wrap(&format!("Dismount-DiskImage -ImagePath {} | Out-Null\n", quote(path)))
}

/// Make a disk boot Windows' installer: everything on it goes, then one active FAT32 partition
/// of `size` bytes on an MBR table (it starts on both BIOS and UEFI PCs). Prints its letter.
pub fn usb_prepare(disk: u32, size: u64, label: &str) -> String {
    let size = align_down(size);
    wrap(&format!(
        "$n = {disk}\n\
         try {{ Clear-Disk -Number $n -RemoveData -RemoveOEM -Confirm:$false }} catch {{ }}\n\
         if ((Get-Disk -Number $n).PartitionStyle -ne 'RAW') {{ throw 'The disk could not be cleared.' }}\n\
         Initialize-Disk -Number $n -PartitionStyle MBR\n\
         $p = New-Partition -DiskNumber $n -Size {size} -IsActive -AssignDriveLetter\n\
         Format-Volume -Partition $p -FileSystem FAT32 -NewFileSystemLabel {} -Confirm:$false | Out-Null\n\
         $p = Get-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber\n\
         if (-not $p.DriveLetter) {{ throw 'Windows gave the new partition no drive letter.' }}\n\
         \"RESULT=$($p.DriveLetter)\"\n",
        quote(label)
    ))
}

/// Set a disk aside: Windows removes its volumes, and nothing guards their sectors any more.
pub fn take_offline(disk: u32) -> String {
    wrap(&format!("Set-Disk -Number {disk} -IsOffline $true\nif (-not (Get-Disk -Number {disk}).IsOffline) {{ throw 'Windows kept the disk online.' }}\n"))
}

/// Bring a disk Windows set aside (offline or read-only) back.
pub fn bring_online(disk: u32) -> String {
    wrap(&format!(
        "$d = Get-Disk -Number {disk}\nif ($d.IsOffline) {{ Set-Disk -Number {disk} -IsOffline $false }}\nif ($d.IsReadOnly) {{ Set-Disk -Number {disk} -IsReadOnly $false }}\nUpdate-Disk -Number {disk}\n"
    ))
}

/// Detach an image file, and with `delete` remove it (an image left unfinished).
pub fn image_detach(path: &str, delete: bool) -> String {
    let mut body = format!("$img = {}\n", quote(path));
    body.push_str(&diskpart("select vdisk file=`\"$img`\"`r`ndetach vdisk`r`n"));
    if delete {
        body.push_str("Remove-Item -LiteralPath $img -Force\n");
    }
    wrap(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GIB, MIB};

    #[test]
    fn usb_scripts_quote_what_they_are_given() {
        let s = usb_prepare(3, 32 * crate::model::GIB + 5, "CCCOMA_X64'");
        assert!(s.contains("-Size 34359738368") && s.contains("'CCCOMA_X64'''") && s.contains("-IsActive"));
        assert!(iso_mount(r"D:\it's.iso").contains(r"'D:\it''s.iso'"));
    }

    #[test]
    fn labels_cannot_escape_their_quotes() {
        assert_eq!(quote("Data"), "'Data'");
        assert_eq!(quote("Fahd's"), "'Fahd''s'");
        assert_eq!(quote("a\u{2019}b"), "'a''b'");
        assert_eq!(quote("x\n$(Remove-Item C:\\)"), "'x$(Remove-Item C:\\)'");
        assert_eq!(quote("بيانات"), "'بيانات'");
    }

    #[test]
    fn scripts_name_partitions_by_offset() {
        let at = Target { disk: 2, offset: 16 * MIB, size: 10 * GIB };
        let s = script(&Op::Delete { at });
        assert!(s.contains("Find-Part -Disk 2 -Offset 16777216 -Size 10737418240"));
        assert!(s.contains("Remove-Partition"));
        assert!(s.contains(&format!("-gt {}", MIB)));
        let s = script(&Op::Create { disk: 1, offset: MIB, size: GIB, fs: Fs::ExFat, label: "USB".into(), letter: Some('U') });
        assert!(s.contains("New-Partition -DiskNumber 1 -Offset 1048576 -Size 1073741824 -DriveLetter U"));
        assert!(s.contains("-FileSystem exFAT -NewFileSystemLabel 'USB'"));
        // a letter outside D–Z is never written into a script
        let s = script(&Op::Create { disk: 1, offset: MIB, size: GIB, fs: Fs::Ntfs, label: String::new(), letter: Some(';') });
        assert!(!s.contains("-DriveLetter"));
        let s = script(&Op::SetLetter { at, letter: None });
        assert!(s.contains("Remove-PartitionAccessPath"));
    }

    #[test]
    fn new_tools_have_their_scripts() {
        let at = Target { disk: 3, offset: MIB, size: GIB };
        assert!(script(&Op::Format { at, fs: Fs::Ntfs, label: String::new(), full: true }).contains("-Full"));
        assert!(!script(&Op::Format { at, fs: Fs::Ntfs, label: String::new(), full: false }).contains("-Full"));
        assert!(script(&Op::ConvertNtfs { at }).contains("convert.exe"));
        assert!(script(&Op::Check { at }).contains("Repair-Volume -Scan"));
        assert!(script(&Op::WipeFree { at }).contains("cipher.exe"));
        assert!(script(&Op::SetHidden { at, hidden: true, letter: None }).contains("-IsHidden $true"));
        let show = script(&Op::SetHidden { at, hidden: false, letter: Some('K') });
        assert!(show.contains("-IsHidden $false") && show.contains("-NewDriveLetter K"));
        let s = script(&Op::ConvertStyle { disk: 4, style: Style::Mbr });
        assert!(s.contains("Set-Disk -Number 4 -PartitionStyle MBR"));
    }

    #[test]
    fn phase_three_scripts() {
        let keep = Target { disk: 1, offset: MIB, size: 10 * GIB };
        let gone = Target { disk: 1, offset: MIB + 10 * GIB, size: 5 * GIB };
        let s = script(&Op::Merge { keep, gone, folder: "E's files".into() });
        assert!(s.contains("robocopy.exe") && s.contains("'E''s files'"));
        // copy, then delete, then grow: in that order
        let (c, d, r) = (s.find("robocopy").unwrap(), s.find("Remove-Partition").unwrap(), s.find("Resize-Partition").unwrap());
        assert!(c < d && d < r);
        assert!(s.contains(&format!("[uint64]{}", 15 * GIB)));
        assert!(script(&Op::RepairBoot).contains("bcdboot.exe"));
        assert!(mbr2gpt(0).contains("/validate") && mbr2gpt(0).contains("/disk:0"));
        assert!(shadow_create(r"\\?\Volume{abc}\").contains("Win32_ShadowCopy"));
        assert!(shadow_delete("{0A1B-2c}").is_some());
        assert!(shadow_delete("x' | Remove-Item C:\\").is_none());
        let s = settle(2, MIB, Some('K'));
        assert!(s.contains("Update-Disk -Number 2") && s.contains("-NewDriveLetter K"));
        assert!(!settle(2, MIB, Some('1')).contains("NewDriveLetter"));
        assert!(winre(false).contains("/disable"));
        assert!(script(&Op::CloneDisk { src: 0, dst: 1, fit: None }).contains("throw"));
    }

    #[test]
    fn fat32_is_offered_only_when_it_fits() {
        assert_eq!(offered_fs(8 * GIB), vec![Fs::Ntfs, Fs::ExFat, Fs::Fat32]);
        assert_eq!(offered_fs(64 * GIB), vec![Fs::Ntfs, Fs::ExFat]);
    }

    #[test]
    fn letters_go_back_only_if_free() {
        let s = give_letters(3, &[(1 << 20, 'Y'), (2 << 20, '1')]);
        assert!(s.contains("$_.Offset -eq 1048576") && s.contains("-NewDriveLetter Y"));
        assert!(s.contains("$used -contains 'Y'") && s.contains("KEPT Y"));
        // not a drive letter: skipped
        assert!(!s.contains("-eq 2097152"));
    }

    #[test]
    fn image_scripts_quote_the_path() {
        let s = image_create(r"E:\It's mine\disk 1.vhdx", 3 * crate::model::MIB + 1);
        assert!(s.contains(r"$img = 'E:\It''s mine\disk 1.vhdx'"));
        assert!(s.contains("maximum=4 type=expandable"));
        assert!(s.contains("RESULT=$n"));
        assert!(image_attach(r"E:\a.vhdx").contains("attach vdisk readonly"));
        let o = image_open(r"C:\Temp\open.vhdx", r"\\nas\b\Disk 1 2026-12-20 0300.vhdx");
        assert!(o.contains(r"$parent = '\\nas\b\Disk 1 2026-12-20 0300.vhdx'") && o.contains("parent=") && o.contains("IsOffline $false"));
        assert!(image_detach(r"E:\a.vhdx", true).contains("Remove-Item -LiteralPath $img"));
        assert!(!image_detach(r"E:\a.vhdx", false).contains("Remove-Item -LiteralPath $img -Force"));
    }
}
