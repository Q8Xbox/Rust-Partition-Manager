//! Real disks, made for the test: VHDX files attached as disks, changed through the same code
//! the app runs when it applies a plan, with every file checked byte by byte after each change
//! (create, move, a move cut part-way and finished, a table restored after a delete, copy,
//! clone, disk and partition images saved and restored, GPT/MBR conversion, a lost partition,
//! a misaligned partition aligned, a logical partition moved inside its extended partition,
//! a whole disk erased, a disk cloned onto smaller and larger disks, a BitLocker volume moved,
//! grown and copied, images of changes, an image opened for its files, images on a network
//! share, the notification task).
//! Needs administrator rights, so it is left out of a plain `cargo test`;
//! tools/test-vhdx.ps1 builds it and runs it elevated (one permission prompt).

use crate::apply::{self, Outcome};
use rpm_core::model::{Disk, Fs, Kind, MIB, Partition, Style};
use rpm_core::ops::{Op, Target};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const GIB: u64 = 1024 * MIB;

fn ps(script: &str) -> String {
    rpm_win::storage::run(script).unwrap_or_else(|e| panic!("PowerShell: {e}\n{script}"))
}

fn say(text: &str) {
    println!("[{}] {text}", rpm_win::log::now());
}

/// A VHDX file attached as a disk; detached and deleted when dropped.
struct Vhd {
    path: PathBuf,
    disk: u32,
}

impl Vhd {
    fn new(dir: &Path, name: &str, size: u64) -> Vhd {
        let path = dir.join(format!("{name}.vhdx"));
        let p = path.display().to_string().replace('\'', "''");
        let out = ps(&format!(
            "$p = '{p}'\n\
             if (Test-Path $p) {{ Dismount-DiskImage -ImagePath $p -ErrorAction SilentlyContinue | Out-Null; Remove-Item $p -Force }}\n\
             $f = [IO.Path]::GetTempFileName()\n\
             Set-Content $f \"create vdisk file=`\"$p`\" maximum={} type=expandable`r`nattach vdisk`r`n\" -Encoding ASCII\n\
             $o = diskpart /s $f; Remove-Item $f\n\
             if ($LASTEXITCODE -ne 0) {{ throw ($o -join ' ') }}\n\
             $n = (Get-DiskImage -ImagePath $p | Get-Disk).Number\n\
             \"RESULT=$n\"",
            size / MIB
        ));
        let disk = out.lines().rev().find_map(|l| l.strip_prefix("RESULT=")).and_then(|n| n.trim().parse().ok()).expect("the new disk's number");
        say(&format!("{name}.vhdx attached as disk {disk} ({} GiB)", size / GIB));
        Vhd { path, disk }
    }
}

impl Drop for Vhd {
    fn drop(&mut self) {
        let p = self.path.display().to_string().replace('\'', "''");
        let _ = rpm_win::storage::run(&format!("Dismount-DiskImage -ImagePath '{p}' | Out-Null; Remove-Item '{p}' -Force"));
    }
}

/// The test's own data folder (tables, logs, journals), shaped like the real one.
fn data() -> PathBuf {
    std::env::temp_dir().join("rpm-vhdx-test").join(crate::DATA_FOLDER)
}

fn disk(n: u32) -> Disk {
    rpm_win::disks::read().0.into_iter().find(|d| d.number == n).unwrap_or_else(|| panic!("disk {n} is gone"))
}

fn target(p: &Partition, disk: u32) -> Target {
    Target { disk, offset: p.offset, size: p.size }
}

/// The disk's only data partition (EFI, MSR and the like are left out).
fn data_part(n: u32) -> Partition {
    let d = disk(n);
    let mut v: Vec<Partition> = d.partitions.iter().filter(|p| matches!(p.kind, Kind::Basic | Kind::Other)).cloned().collect();
    assert_eq!(v.len(), 1, "disk {n} should hold one data partition: {:?}", d.partitions);
    v.remove(0)
}

/// Where a new partition goes in the disk's first unallocated space, as the window offers it.
fn first_free(n: u32) -> u64 {
    let d = disk(n);
    let (o, size) = rpm_core::layout::slots(&d)
        .into_iter()
        .find_map(|s| match s {
            rpm_core::layout::Slot::Free { offset, size } if size >= 2 * GIB => Some((offset, size)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("disk {n} has no unallocated space: {:?}", d.partitions));
    rpm_core::ops::create_defaults(&d, o, size).0
}

/// Apply a plan the way the window does, and insist that all of it ran.
fn run(plan: &[Op]) -> Outcome {
    let started = Instant::now();
    let o = apply::run_plan(plan, &mut |_| {}, &data());
    assert!(o.failed.is_none(), "{plan:?} failed: {:?} (log: {})", o.failed, o.log);
    assert!(!o.log.is_empty() && data().join("logs").join(&o.log).is_file(), "every apply leaves a log");
    say(&format!("applied {} operation(s) in {:.1} s", plan.len(), started.elapsed().as_secs_f64()));
    o
}

/// Letters nothing uses, from the end of the alphabet.
fn free_letters() -> Vec<char> {
    let (disks, elsewhere) = rpm_win::disks::read();
    let used: Vec<char> = disks.iter().flat_map(|d| d.partitions.iter().filter_map(|p| p.letter())).chain(elsewhere).collect();
    ('M'..='Y').rev().filter(|l| !used.contains(l) && !Path::new(&format!("{l}:\\")).exists()).collect()
}

/// The letter Windows gave disk `n`'s partition holding the test files, once it has mounted it.
fn mounted(n: u32) -> char {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(l) = disk(n).partitions.iter().filter(|p| p.kind == Kind::Basic).filter_map(|p| p.letter()).find(|l| Path::new(&format!("{l}:\\rpm-test")).is_dir()) {
            return l;
        }
        assert!(Instant::now() < until, "disk {n}'s data partition did not come back with its files: {:?}", disk(n).partitions);
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Wait until Windows has mounted the letter diskpart gave disk `n`'s partition.
fn mounted_on(n: u32, letter: char) -> char {
    let until = Instant::now() + Duration::from_secs(20);
    while !Path::new(&format!("{letter}:\\")).exists() {
        assert!(Instant::now() < until, "{letter}: on disk {n} did not appear");
        std::thread::sleep(Duration::from_millis(300));
    }
    letter
}

/// Run diskpart commands on disk `n`: the test's way to make layouts the app itself would not.
fn diskpart(n: u32, commands: &str) {
    let script = format!("select disk {n}\r\n{commands}\r\n");
    let s = script.replace('\'', "''");
    ps(&format!(
        "$f = [IO.Path]::GetTempFileName()\n\
         Set-Content $f '{s}' -Encoding ASCII\n\
         $o = diskpart /s $f; Remove-Item $f\n\
         if ($LASTEXITCODE -ne 0) {{ throw ($o -join ' ') }}"
    ));
}

/// The log an apply wrote.
fn log_text(o: &Outcome) -> String {
    std::fs::read_to_string(data().join("logs").join(&o.log)).unwrap_or_default()
}

/// `len` bytes of disk `n` from `offset`, read straight from the disk.
fn raw_bytes(n: u32, offset: u64, len: usize) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(format!("\\\\.\\PhysicalDrive{n}")).expect("open the disk");
    f.seek(SeekFrom::Start(offset)).unwrap();
    let mut b = vec![0u8; len];
    f.read_exact(&mut b).unwrap();
    b
}

/// Shift `len` bytes of disk `n` from `from` to `from + by`, last piece first, as the test's own
/// raw copy (the disk must be offline, so no volume holds those bytes).
fn shift(n: u32, from: u64, len: u64, by: u64) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(format!("\\\\.\\PhysicalDrive{n}")).expect("open the disk for writing");
    let mut b = vec![0u8; MIB as usize];
    for k in (0..len / MIB).rev() {
        f.seek(SeekFrom::Start(from + k * MIB)).unwrap();
        f.read_exact(&mut b).unwrap();
        f.seek(SeekFrom::Start(from + by + k * MIB)).unwrap();
        f.write_all(&b).unwrap();
    }
    f.flush().unwrap();
}

/// Disk `n`'s partition whose volume has this label.
fn labeled(n: u32, label: &str) -> Partition {
    disk(n).partitions.into_iter().find(|q| q.volume.as_ref().is_some_and(|v| v.label == label)).unwrap_or_else(|| panic!("no {label} volume on disk {n}: {:?}", disk(n).partitions))
}

/// The letter of disk `n`'s volume with this label, given one if Windows gave it none.
fn lettered(n: u32, label: &str) -> char {
    let until = Instant::now() + Duration::from_secs(20);
    let p = loop {
        let p = labeled(n, label);
        if p.letter().is_some() || Instant::now() > until {
            break p;
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    let l = match p.letter() {
        Some(l) => l,
        None => {
            let l = free_letters()[0];
            run(&[Op::SetLetter { at: target(&p, n), letter: Some(l) }]);
            l
        }
    };
    mounted_on(n, l)
}

/// The planner accepts the plan, as the window would ask before applying it.
fn planned(plan: &[Op]) {
    let (disks, elsewhere) = rpm_win::disks::read();
    rpm_core::ops::simulate(&disks, &elsewhere, plan).unwrap_or_else(|(i, e)| panic!("the planner refuses {:?}: {e:?}", plan[i]));
}

/// A file's length, time and checksum: to see it was not written.
fn stamp(path: &Path) -> (u64, std::time::SystemTime, [u8; 32]) {
    let m = std::fs::metadata(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (m.len(), m.modified().unwrap(), rpm_win::update::sha256(&std::fs::read(path).unwrap()))
}

// ------------------------------------------------------------------ files

/// The bytes every test file holds, made again to check them.
fn byte(file: u64, pos: u64) -> u8 {
    ((pos.wrapping_mul(2_654_435_761) >> 9) as u8) ^ (file.wrapping_mul(31) as u8) ^ ((pos / 4096) as u8)
}

fn content(file: u64, len: u64) -> Vec<u8> {
    (0..len).map(|p| byte(file, p)).collect()
}

/// (name, size): a few large files, many small ones, an empty one.
fn files() -> Vec<(String, u64)> {
    let mut v = vec![
        ("big-1.bin".to_string(), 120 * MIB + 4097),
        ("big-2.bin".to_string(), 64 * MIB),
        ("mid.bin".to_string(), 37 * MIB + 11),
        ("small.bin".to_string(), 3000),
        ("empty.bin".to_string(), 0),
    ];
    for i in 0..300 {
        v.push((format!("many\\f{i:03}.bin"), 4096 + i * 37));
    }
    v
}

/// Write the files, with a deleted file between them so the used space has gaps.
fn fill(letter: char) {
    let root = PathBuf::from(format!("{letter}:\\rpm-test"));
    std::fs::create_dir_all(root.join("many")).unwrap();
    for (i, (name, len)) in files().iter().enumerate() {
        std::fs::write(root.join(name), content(i as u64, *len)).unwrap();
        if i == 1 {
            std::fs::write(root.join("gap.bin"), vec![0x5A; 50 * MIB as usize]).unwrap();
        }
    }
    std::fs::remove_file(root.join("gap.bin")).unwrap();
    say(&format!("wrote {} files on {letter}:", files().len()));
}

fn check(letter: char, what: &str) {
    let root = PathBuf::from(format!("{letter}:\\rpm-test"));
    for (i, (name, len)) in files().iter().enumerate() {
        let got = std::fs::read(root.join(name)).unwrap_or_else(|e| panic!("{what}: {letter}:\\rpm-test\\{name}: {e}"));
        assert!(got.len() as u64 == *len && got == content(i as u64, *len), "{what}: {name} is not what was written");
    }
    say(&format!("{what}: all {} files on {letter}: are intact", files().len()));
}

// ------------------------------------------------------------------ the test

#[test]
#[ignore = "needs administrator rights and makes VHDX disks: run tools/test-vhdx.ps1"]
fn vhdx_end_to_end() {
    assert!(rpm_win::system::is_elevated(), "run elevated (tools/test-vhdx.ps1)");
    let _ = std::fs::remove_dir_all(data());
    std::fs::create_dir_all(data().join("results")).unwrap();
    let dir = std::env::temp_dir().join("rpm-vhdx-test");
    let a = Vhd::new(&dir, "a", 4 * GIB);
    let b = Vhd::new(&dir, "b", 4 * GIB);
    let letters = free_letters();
    assert!(letters.len() >= 3, "three free drive letters are needed");
    let (la, lb) = (letters[0], letters[1]);

    // 1. a new GPT table and an NTFS partition, filled with files
    run(&[Op::Initialize { disk: a.disk }]);
    let start = first_free(a.disk);
    run(&[Op::Create { disk: a.disk, offset: start, size: 1536 * MIB, fs: Fs::Ntfs, label: "RPMTEST".into(), letter: Some(la) }]);
    fill(la);
    check(la, "created");

    // 2. moves over itself, towards the end and back towards the start
    let p = data_part(a.disk);
    let o = run(&[Op::Move { at: target(&p, a.disk), new_offset: p.offset + 512 * MIB }]);
    assert_eq!(o.tables.len(), 1, "the table was saved before the move");
    assert!(rpm_win::raw::unfinished_moves(&data().join("journal")).is_empty(), "a finished move leaves no journal");
    check(mounted(a.disk), "moved 512 MiB towards the end");
    let p = data_part(a.disk);
    run(&[Op::Move { at: target(&p, a.disk), new_offset: p.offset - 256 * MIB }]);
    check(mounted(a.disk), "moved 256 MiB back");

    // 3. a move cut part-way (the helper is killed, as a power cut would stop it), then finished
    let p = data_part(a.disk);
    let to = p.offset + 64 * MIB;
    let plan = vec![Op::Move { at: target(&p, a.disk), new_offset: to }];
    let result = data().join("results").join(format!("result-{}-cut.json", std::process::id()));
    // the app itself (tools/test-vhdx.ps1 says where), else the one beside the test in target\debug
    let exe = std::env::var_os("RPM_EXE").map(PathBuf::from).unwrap_or_else(|| {
        let me = std::env::current_exe().unwrap();
        me.ancestors().map(|a| a.join("rpm.exe")).find(|p| p.is_file()).expect("rpm.exe: cargo build -p rpm-app")
    });
    let encoded = rpm_win::storage::base64(&serde_json::to_vec(&plan).unwrap());
    let mut child = std::process::Command::new(&exe).args(["--apply", &encoded, &result.display().to_string()]).env("RPM_TEST_SLOW_MS", "40").spawn().expect("rpm.exe (cargo build -p rpm-app)");
    let progress = apply::progress_path(&result);
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(s) = apply::read_progress(&progress)
            && s.total > 0
            && s.done * 3 > s.total
        {
            break;
        }
        assert!(child.try_wait().unwrap().is_none(), "the helper ended before it could be cut");
        assert!(Instant::now() < until, "the move did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    let _ = child.wait();
    let moves = rpm_win::raw::unfinished_moves(&data().join("journal"));
    assert_eq!(moves.len(), 1, "the cut move left its journal");
    let j = &moves[0];
    say(&format!("cut part-way: {} of {} bytes on the disk", j.done, j.total()));
    assert!(j.done < j.total());
    let hidden = disk(a.disk).partitions.into_iter().find(|q| q.offset == p.offset).expect("still listed where it was");
    assert!(hidden.kind == Kind::Other && hidden.letter().is_none(), "Windows leaves the half-moved partition alone: {hidden:?}");
    run(&[Op::ResumeMove { disk: a.disk, from: j.from, to: j.to, size: j.length }]);
    assert!(rpm_win::raw::unfinished_moves(&data().join("journal")).is_empty());
    check(mounted(a.disk), "finished after the cut");

    // 4. a deleted partition comes back from the table saved before the delete
    let p = data_part(a.disk);
    let had = p.letter().expect("the data partition has a letter");
    let o = run(&[Op::Delete { at: target(&p, a.disk) }]);
    assert!(disk(a.disk).partitions.iter().all(|q| q.kind != Kind::Basic), "deleted");
    let saved = crate::tables::load_in(&data(), &o.tables[0]).expect("the table saved before the delete");
    assert_eq!(saved.table.partitions, disk(a.disk).partitions.len() + 1);
    assert!(saved.table.letters.contains(&(p.offset, had)), "the saved table keeps the letter: {:?}", saved.table.letters);
    run(&[crate::tables::restore_op(&saved)]);
    assert_eq!(mounted(a.disk), had, "the partition has its letter back");
    check(had, "table restored after a delete, with its letter");

    // 5. a copy onto another disk
    let p = data_part(a.disk);
    run(&[Op::Initialize { disk: b.disk }]);
    let start_b = first_free(b.disk);
    let o = run(&[Op::Copy { at: target(&p, a.disk), disk: b.disk, offset: start_b, letter: Some(lb) }]);
    assert!(log_text(&o).contains("the copy matches"), "a copy is read back and compared: {}", o.log);
    check(mounted(b.disk), "copied onto the second disk");
    check(mounted(a.disk), "the original after the copy");

    // 6. a whole-disk clone over it
    run(&[Op::CloneDisk { src: a.disk, dst: b.disk, fit: None }]);
    let q = data_part(b.disk);
    if q.letter().is_none() {
        run(&[Op::SetLetter { at: target(&q, b.disk), letter: Some(lb) }]);
    }
    check(mounted(b.disk), "cloned onto the second disk");

    // 6b. images: the whole disk and one partition saved to VHDX files, each put back on b
    let image = dir.join("a-disk.vhdx");
    let part_image = dir.join("a-part.vhdx");
    for f in [&image, &part_image] {
        let _ = std::fs::remove_file(f);
    }
    run(&[Op::SaveImage { disk: a.disk, part: None, path: image.display().to_string(), parent: None }]);
    let size = rpm_win::system::image_size(&image).expect("the image's size");
    assert_eq!(size, disk(a.disk).size);
    run(&[Op::RestoreImage { path: image.display().to_string(), disk: b.disk, size }]);
    check(mounted(b.disk), "a disk image restored onto the second disk");
    let p = data_part(a.disk);
    run(&[Op::SaveImage { disk: a.disk, part: Some(target(&p, a.disk)), path: part_image.display().to_string(), parent: None }]);
    let size = rpm_win::system::image_size(&part_image).expect("the partition image's size");
    run(&[Op::RestoreImage { path: part_image.display().to_string(), disk: b.disk, size }]);
    check(mounted(b.disk), "a partition image restored onto the second disk");
    say(&format!(
        "image files: disk {} MB, partition {} MB (files hold about 222 MB)",
        std::fs::metadata(&image).map_or(0, |m| m.len()) / MIB,
        std::fs::metadata(&part_image).map_or(0, |m| m.len()) / MIB
    ));
    for f in [&image, &part_image] {
        let _ = std::fs::remove_file(f);
    }

    // 7. GPT to MBR and back, keeping the partition
    run(&[Op::ConvertStyle { disk: a.disk, style: Style::Mbr }]);
    assert_eq!(disk(a.disk).style, Style::Mbr);
    check(mounted(a.disk), "converted to MBR");
    run(&[Op::ConvertStyle { disk: a.disk, style: Style::Gpt }]);
    assert_eq!(disk(a.disk).style, Style::Gpt);
    check(mounted(a.disk), "converted back to GPT");

    // 8. a lost partition is found and brought back
    let q = data_part(b.disk);
    run(&[Op::Delete { at: target(&q, b.disk) }]);
    let report = rpm_win::recover::scan(b.disk, false, &mut |_| true);
    assert!(report.error.is_none(), "{:?}", report.error);
    let found = report.found.iter().find(|f| f.offset == q.offset).unwrap_or_else(|| panic!("the deleted partition was not found: {:?}", report.found));
    assert_eq!((found.size, found.fs), (q.size, Fs::Ntfs));
    run(&[Op::Recover { disk: b.disk, offset: found.offset, size: found.size, fs: found.fs, letter: Some(lb) }]);
    check(mounted(b.disk), "recovered after a delete");

    // 9. a partition that does not start on a 4 KiB boundary is moved onto one. Windows makes
    // and formats only aligned partitions on a virtual disk, so the test makes one, takes the
    // disk offline, copies the partition a sector further on and writes the table to match
    // (on a disk with 4 KiB sectors no partition can be misaligned at all).
    let c = Vhd::new(&dir, "c", 1536 * MIB);
    let lc = letters[2];
    diskpart(c.disk, &format!("clean\r\nconvert gpt\r\ncreate partition primary size=512 offset=65536\r\nformat fs=ntfs quick label=ALIGN\r\nassign letter={lc}"));
    let saved = rpm_win::raw::save_table(c.disk).expect("the table");
    if saved.sector >= 4096 {
        say("4 KiB sectors: every partition is aligned, so the alignment step is skipped");
    } else {
        fill(mounted_on(c.disk, lc));
        let p = data_part(c.disk);
        assert_eq!(p.offset, 64 * MIB);
        ps(&format!("Set-Disk -Number {} -IsOffline $true", c.disk));
        shift(c.disk, p.offset, p.size, saved.sector);
        ps(&format!("Set-Disk -Number {} -IsOffline $false", c.disk));
        let mut l = rpm_core::table::Layout::parse(&rpm_core::update::base64_decode(&saved.layout).unwrap()).expect("a table");
        let e = l.entries.iter_mut().find(|e| e.offset == p.offset).expect("the partition diskpart made");
        e.offset += saved.sector;
        let off = e.offset;
        let size = disk(c.disk).size;
        run(&[Op::RestoreTable { disk: c.disk, size, layout: rpm_win::storage::base64(&l.bytes()), letters: vec![(off, lc)] }]);
        check(mounted(c.disk), "shifted by a sector");
        let p = data_part(c.disk);
        assert!(p.offset == off && p.misaligned(), "the partition starts at {} bytes", p.offset);
        let (disks, elsewhere) = rpm_win::disks::read();
        let op = rpm_core::ops::align_move(&disks, &elsewhere, c.disk, p.offset).expect("a misaligned partition can be aligned");
        run(&[op]);
        let q = data_part(c.disk);
        assert!(!q.misaligned() && q.size == p.size, "aligned: {q:?}");
        check(mounted(c.disk), "moved from a misaligned start onto a 1 MiB boundary");
    }
    drop(c);

    // 10. logical partitions: the chain Windows wrote is read back unchanged, and a logical
    // partition moves inside its extended partition while the one after it stays put
    diskpart(
        b.disk,
        &format!(
            "clean\r\nconvert mbr\r\ncreate partition extended\r\ncreate partition logical size=1024\r\nformat fs=ntfs quick label=FIRST\r\nassign letter={lb}\r\n\
             create partition logical size=512 offset=2621440\r\nformat fs=ntfs quick label=SECOND\r\nassign letter={lc}"
        ),
    );
    let saved = rpm_win::raw::save_table(b.disk).expect("the table");
    let windows = rpm_core::table::Layout::parse(&rpm_core::update::base64_decode(&saved.layout).unwrap()).expect("a table");
    let mut ours = windows.clone();
    ours.chain(saved.sector).expect("the chain");
    assert_eq!(ours, windows, "the chain rebuilt from Windows' own table differs from it");
    let logical = |label: &str| disk(b.disk).partitions.into_iter().find(|q| q.logical && q.volume.as_ref().is_some_and(|v| v.label == label)).unwrap_or_else(|| panic!("the logical partition {label}: {:?}", disk(b.disk).partitions));
    fill(lb);
    std::fs::write(format!("{lc}:\\second.txt"), "still here").unwrap();
    let second = logical("SECOND");
    let p = logical("FIRST");
    run(&[Op::Move { at: target(&p, b.disk), new_offset: p.offset + 256 * MIB }]);
    check(mounted(b.disk), "a logical partition moved 256 MiB on");
    assert_eq!(logical("FIRST").offset, p.offset + 256 * MIB);
    let p = logical("FIRST");
    run(&[Op::Move { at: target(&p, b.disk), new_offset: p.offset - 128 * MIB }]);
    check(mounted(b.disk), "and moved 128 MiB back");
    let after = logical("SECOND");
    assert_eq!((after.offset, after.size), (second.offset, second.size), "the next logical partition stayed where it was");
    let l = after.letter().expect("the second logical partition keeps a letter");
    assert_eq!(std::fs::read_to_string(format!("{l}:\\second.txt")).unwrap(), "still here");
    say("the next logical partition is untouched");

    // 11. the whole disk erased (a virtual disk has no firmware erase, so zeros are written)
    let was = logical("FIRST");
    let size = disk(b.disk).size;
    let o = run(&[Op::EraseDisk { disk: b.disk, size, firmware: true }]);
    say(&format!("erased: {:?}", o.notes));
    let d = disk(b.disk);
    assert!(d.style == Style::Raw && d.partitions.is_empty(), "nothing is left: {d:?}");
    if o.notes.iter().any(|n| n.contains("zeros")) {
        for at in [0, was.offset, was.offset + 200 * MIB, size - MIB] {
            assert!(raw_bytes(b.disk, at, MIB as usize).iter().all(|&x| x == 0), "byte {at} on was not zeroed");
        }
        say("erased: every sampled place reads zeros");
    } else {
        assert!(o.notes.iter().any(|n| n.contains("firmware")), "the erase says how it was done: {:?}", o.notes);
    }

    // 12. a disk cloned onto a smaller disk and onto larger ones: its largest partition is
    // resized to fit, the partition after it moves with it, and the source ends as it was
    lettered(a.disk, "RPMTEST");
    let before = labeled(a.disk, "RPMTEST");
    let after_at = before.end();
    let l_after = free_letters()[0];
    run(&[Op::Create { disk: a.disk, offset: after_at, size: 256 * MIB, fs: Fs::Ntfs, label: "AFTER".into(), letter: Some(l_after) }]);
    std::fs::write(format!("{}:\\after.txt", mounted_on(a.disk, l_after)), "after").unwrap();
    let after_ok = |n: u32, what: &str| {
        let l = lettered(n, "AFTER");
        assert_eq!(std::fs::read_to_string(format!("{l}:\\after.txt")).unwrap(), "after", "{what}");
    };
    // (the planner keeps at least 1 GiB free on a partition it shrinks: 2 GiB is the smallest disk that takes it)
    let d = Vhd::new(&dir, "d", 2 * GIB);
    let fit = rpm_core::ops::clone_fit(&disk(a.disk), &disk(d.disk), false).expect("a smaller disk needs the partition made smaller");
    assert!(fit.offset == before.offset && fit.size < before.size, "{fit:?}");
    let plan = [Op::CloneDisk { src: a.disk, dst: d.disk, fit: Some(fit) }];
    planned(&plan);
    let o = run(&plan);
    say(&format!("cloned onto a smaller disk: {} MiB instead of {} ({:?})", fit.size / MIB, before.size / MIB, o.notes));
    let q = labeled(d.disk, "RPMTEST");
    assert_eq!((q.offset, q.size), (fit.offset, fit.size));
    assert_eq!(labeled(d.disk, "AFTER").offset, after_at - (before.size - fit.size), "the partition after it moved with it");
    check(lettered(d.disk, "RPMTEST"), "cloned onto a smaller disk");
    after_ok(d.disk, "the partition after it, on the smaller disk");
    assert_eq!(labeled(a.disk, "RPMTEST").size, before.size, "the source grew back to its size");
    check(lettered(a.disk, "RPMTEST"), "the source after a clone onto a smaller disk");
    drop(d);
    let e = Vhd::new(&dir, "e", 6 * GIB);
    let fit = rpm_core::ops::clone_fit(&disk(a.disk), &disk(e.disk), true).expect("a larger disk can have the partition made larger");
    assert!(fit.size > before.size);
    let plan = [Op::CloneDisk { src: a.disk, dst: e.disk, fit: Some(fit) }];
    planned(&plan);
    run(&plan);
    let q = labeled(e.disk, "RPMTEST");
    assert_eq!((q.offset, q.size), (fit.offset, fit.size));
    assert_eq!(labeled(e.disk, "AFTER").offset, after_at + (fit.size - before.size));
    check(lettered(e.disk, "RPMTEST"), "cloned onto a larger disk, the partition grown");
    after_ok(e.disk, "the partition after it, on the larger disk");
    // as the disk Windows runs from is cloned: the copy keeps the source's identity
    unsafe { std::env::set_var("RPM_TEST_KEEP_IDENTITY", "1") };
    let o = run(&[Op::CloneDisk { src: a.disk, dst: e.disk, fit: Some(fit) }]);
    unsafe { std::env::remove_var("RPM_TEST_KEEP_IDENTITY") };
    let table = |n: u32| {
        let t = rpm_win::raw::save_table(n).expect("the table");
        rpm_core::table::Layout::parse(&rpm_core::update::base64_decode(&t.layout).unwrap()).expect("a table")
    };
    let (ta, te) = (table(a.disk), table(e.disk));
    assert_eq!(ta.disk_id, te.disk_id, "the larger copy has its source's disk id");
    let grown = te.entries.iter().find(|x| x.offset == fit.offset).expect("the grown partition");
    assert_eq!(grown.length, fit.size);
    assert_eq!(grown.gpt_id, ta.entries.iter().find(|x| x.offset == fit.offset).unwrap().gpt_id, "and the partition's id");
    say(&format!("cloned onto a larger disk keeping the identity ({:?})", o.notes));
    drop(e);
    check(lettered(a.disk, "RPMTEST"), "the source after the clones");

    // 13. BitLocker: a data volume encrypted with a password moves and grows with its
    // protection suspended meanwhile and back on after; a copy stays encrypted and opens with
    // the same password
    let f = Vhd::new(&dir, "f", 2 * GIB);
    let lf = free_letters()[0];
    diskpart(f.disk, &format!("clean\r\nconvert gpt\r\ncreate partition primary size=1024\r\nformat fs=ntfs quick label=LOCKED\r\nassign letter={lf}"));
    fill(mounted_on(f.disk, lf));
    let password = format!("Rpm-test-{}-Pw!", std::process::id());
    let enabled = rpm_win::storage::run(&format!(
        "$s = ConvertTo-SecureString '{password}' -AsPlainText -Force\n\
         Enable-BitLocker -MountPoint '{lf}:' -PasswordProtector -Password $s -UsedSpaceOnly -ErrorAction Stop | Out-Null\n\
         for ($i = 0; $i -lt 600; $i++) {{ $v = Get-BitLockerVolume -MountPoint '{lf}:'; if ($v.VolumeStatus -eq 'FullyEncrypted') {{ break }}; Start-Sleep -Milliseconds 500 }}\n\
         if ($v.VolumeStatus -ne 'FullyEncrypted') {{ throw \"still $($v.VolumeStatus)\" }}\n\
         \"RESULT=ok\""
    ));
    match enabled {
        Err(e) => say(&format!("BitLocker could not be turned on here ({e}): the BitLocker steps are skipped")),
        Ok(_) => {
            let protected = |l: char| ps(&format!("\"RESULT=$((Get-BitLockerVolume -MountPoint '{l}:').ProtectionStatus)\"")).contains("RESULT=On");
            assert!(protected(lf), "protection is on");
            let p = labeled(f.disk, "LOCKED");
            assert!(p.volume.as_ref().is_some_and(|v| v.encrypted), "the app sees it encrypted: {p:?}");
            let plan = [Op::Move { at: target(&p, f.disk), new_offset: p.offset + 256 * MIB }];
            planned(&plan);
            let o = run(&plan);
            // ("bitlocker-suspended" would say protection could not be turned back on)
            assert!(!o.notes.iter().any(|n| n.contains("bitlocker-suspended")), "protection stayed suspended: {:?}", o.notes);
            assert!(log_text(&o).contains("offline while the encrypted volume moves"), "the disk was set aside for the move");
            let l = lettered(f.disk, "LOCKED");
            check(l, "a BitLocker volume moved");
            assert!(protected(l), "protection is back on after the move");
            let p = labeled(f.disk, "LOCKED");
            let plan = [Op::Resize { at: target(&p, f.disk), new_size: p.size + 256 * MIB }];
            planned(&plan);
            run(&plan);
            assert_eq!(labeled(f.disk, "LOCKED").size, p.size + 256 * MIB);
            let l = lettered(f.disk, "LOCKED");
            check(l, "a BitLocker volume grown");
            assert!(protected(l), "protection is back on after the resize");
            // a copy is the encrypted bytes, and opens with the volume's own password
            run(&[Op::Initialize { disk: b.disk }]);
            let lcopy = free_letters()[0];
            let p = labeled(f.disk, "LOCKED");
            let plan = [Op::Copy { at: target(&p, f.disk), disk: b.disk, offset: first_free(b.disk), letter: Some(lcopy) }];
            planned(&plan);
            run(&plan);
            // locked, it shows no files: wait for its letter in the disk's list
            let until = Instant::now() + Duration::from_secs(20);
            while !disk(b.disk).partitions.iter().any(|q| q.letter() == Some(lcopy)) {
                assert!(Instant::now() < until, "the copy did not get {lcopy}:");
                std::thread::sleep(Duration::from_millis(300));
            }
            assert!(std::fs::read_dir(format!("{lcopy}:\\")).is_err(), "the copy is locked until its password is given");
            ps(&format!("$s = ConvertTo-SecureString '{password}' -AsPlainText -Force\nUnlock-BitLocker -MountPoint '{lcopy}:' -Password $s | Out-Null"));
            check(lcopy, "a copy of a BitLocker volume, opened with its password");
        }
    }
    drop(f);

    // 14. images of changes: a full partition image, then one of only what changed, put back
    // on another disk with everything in both; a whole-disk image (the same identity as its
    // connected disk) opened for its files by the helper, and left as it was
    let inc = dir.join("inc");
    let _ = std::fs::remove_dir_all(&inc);
    std::fs::create_dir_all(&inc).unwrap();
    let la = lettered(a.disk, "RPMTEST");
    let p = labeled(a.disk, "RPMTEST");
    let full = inc.join("p 2026-12-01 0300.vhdx").display().to_string();
    let changes = inc.join("p 2026-12-02 0300 changes.vhdx").display().to_string();
    run(&[Op::SaveImage { disk: a.disk, part: Some(target(&p, a.disk)), path: full.clone(), parent: None }]);
    std::fs::write(format!("{la}:\\rpm-test\\changed.bin"), content(999, 9 * MIB)).unwrap();
    let plan = [Op::SaveImage { disk: a.disk, part: Some(target(&p, a.disk)), path: changes.clone(), parent: Some(full.clone()) }];
    planned(&plan);
    run(&plan);
    let (full_len, changes_len) = (std::fs::metadata(&full).unwrap().len(), std::fs::metadata(&changes).unwrap().len());
    say(&format!("image files: full {} MB, changes {} MB", full_len / MIB, changes_len / MIB));
    assert!(changes_len * 2 < full_len, "an image of changes holds only the changes");
    let size = rpm_win::system::image_size(Path::new(&changes)).unwrap();
    run(&[Op::RestoreImage { path: changes.clone(), disk: b.disk, size }]);
    let l = lettered(b.disk, "RPMTEST");
    check(l, "an image of changes restored");
    assert_eq!(std::fs::read(format!("{l}:\\rpm-test\\changed.bin")).unwrap(), content(999, 9 * MIB), "with what changed");
    let whole = inc.join("whole.vhdx");
    run(&[Op::SaveImage { disk: a.disk, part: None, path: whole.display().to_string(), parent: None }]);
    let was = stamp(&whole);
    let state = inc.join("open-state.json");
    let exe = std::env::var_os("RPM_EXE").map(PathBuf::from).unwrap_or_else(|| {
        let me = std::env::current_exe().unwrap();
        me.ancestors().map(|a| a.join("rpm.exe")).find(|p| p.is_file()).expect("rpm.exe: cargo build -p rpm-app")
    });
    let mut helper = std::process::Command::new(&exe)
        .args(["--mount", &whole.display().to_string(), &state.display().to_string(), &std::process::id().to_string()])
        .spawn()
        .expect("the image helper");
    let until = Instant::now() + Duration::from_secs(90);
    let st = loop {
        if let Some(st) = crate::mount::read(&state) {
            break st;
        }
        assert!(helper.try_wait().unwrap().is_none(), "the helper ended without saying anything");
        assert!(Instant::now() < until, "the image did not open");
        std::thread::sleep(Duration::from_millis(300));
    };
    assert!(st.error.is_empty(), "the image did not open: {}", st.error);
    say(&format!("the whole-disk image is open at {:?}", st.letters));
    let l = st.letters.chars().find(|l| Path::new(&format!("{l}:\\rpm-test")).is_dir()).unwrap_or_else(|| panic!("no letter of {:?} holds the files", st.letters));
    check(l, "files read from an opened image");
    assert!(st.letters.chars().any(|l| std::fs::read_to_string(format!("{l}:\\after.txt")).is_ok_and(|t| t == "after")), "both partitions are open");
    std::fs::remove_file(&state).unwrap();
    let until = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(s) = helper.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < until, "the helper did not close the image");
        std::thread::sleep(Duration::from_millis(300));
    };
    assert!(status.success(), "the helper ended with {status}");
    assert!(!std::env::temp_dir().join(format!("RustPartitionManager open {}.vhdx", std::process::id())).exists(), "the temporary image is deleted");
    assert_eq!(stamp(&whole), was, "the image itself was not written");
    say("the opened image is closed, and the backup is as it was");
    let _ = std::fs::remove_dir_all(&inc);

    // 15. a network folder: this PC's own share reached as \\localhost\..., an image saved
    // there, then one of changes over it, then put back
    let share_dir = dir.join("share");
    let _ = std::fs::remove_dir_all(&share_dir);
    std::fs::create_dir_all(&share_dir).unwrap();
    let share = format!("rpm-test-{}", std::process::id());
    ps(&format!(
        "New-SmbShare -Name '{share}' -Path '{}' -FullAccess ([Security.Principal.WindowsIdentity]::GetCurrent().Name) | Out-Null",
        share_dir.display().to_string().replace('\'', "''")
    ));
    struct Unshare(String);
    impl Drop for Unshare {
        fn drop(&mut self) {
            let _ = rpm_win::storage::run(&format!("Remove-SmbShare -Name '{}' -Force", self.0));
        }
    }
    let _unshare = Unshare(share.clone());
    let unc = format!(r"\\localhost\{share}");
    let full = format!(r"{unc}\n 2026-12-01 0300.vhdx");
    let changes = format!(r"{unc}\n 2026-12-02 0300 changes.vhdx");
    let p = labeled(a.disk, "RPMTEST");
    let plan = [Op::SaveImage { disk: a.disk, part: Some(target(&p, a.disk)), path: full.clone(), parent: None }];
    planned(&plan);
    run(&plan);
    std::fs::write(format!("{la}:\\rpm-test\\changed-2.bin"), content(998, 3 * MIB)).unwrap();
    let plan = [Op::SaveImage { disk: a.disk, part: Some(target(&p, a.disk)), path: changes.clone(), parent: Some(full.clone()) }];
    planned(&plan);
    run(&plan);
    let size = rpm_win::system::image_size(Path::new(&changes)).unwrap();
    let plan = [Op::RestoreImage { path: changes.clone(), disk: b.disk, size }];
    planned(&plan);
    run(&plan);
    let l = lettered(b.disk, "RPMTEST");
    check(l, "an image of changes on a network share, restored");
    assert_eq!(std::fs::read(format!("{l}:\\rpm-test\\changed-2.bin")).unwrap(), content(998, 3 * MIB));
    // a user name Windows does not know is refused, with Windows' own reason
    let refused = rpm_win::net::connect(&format!(r"\\127.0.0.1\{share}"), "rpm-no-such-user", "wrong");
    assert!(refused.as_ref().is_err_and(|e| !e.is_empty()), "an unknown user connected");
    say(&format!("a wrong user name is refused: {}", refused.err().unwrap_or_default()));
    drop(_unshare);
    let _ = std::fs::remove_dir_all(&share_dir);

    // 16. the notification task registers as every signed-in user, without administrator rights
    let folder = r"\Rust Partition Manager Test\";
    let script = crate::backup::notify_task_script(Path::new(r"C:\Program Files\RustPartitionManager\rpm.exe")).replace(crate::backup::TASK_FOLDER, folder);
    ps(&script);
    let got = ps(&format!(
        "$t = Get-ScheduledTask -TaskPath '{folder}' -TaskName 'notify'\n\
         \"RESULT=$($t.Principal.GroupId)|$($t.Principal.RunLevel)|$($t.Triggers[0].CimClass.CimClassName)\"\n\
         Unregister-ScheduledTask -TaskPath '{folder}' -TaskName 'notify' -Confirm:$false"
    ));
    let line = got.lines().find_map(|l| l.strip_prefix("RESULT=")).unwrap_or_default().to_string();
    say(&format!("the notification task: {line}"));
    assert!(line.contains("|Limited|MSFT_TaskLogonTrigger") && !line.starts_with('|'), "{line}");

    drop((a, b));
    say("all real-disk checks passed");
}
