//! A USB drive that installs Windows, from a Windows ISO file. Everything on the drive goes; it
//! gets one FAT32 partition, active, on an MBR table, so it starts on both UEFI and older BIOS
//! PCs. FAT32 holds no file over 4 GB: a larger install.wim is split by DISM into .swm parts,
//! which Windows Setup reads as one. The window starts this same exe elevated:
//!   rpm.exe --usb <disk> <disk size> <iso file> <report file>
//! and follows the report file, as with the surface test.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rpm_core::model::{Disk, GIB, MIB};
use serde::{Deserialize, Serialize};

/// The largest file FAT32 holds.
const FAT32_MAX: u64 = 4 * GIB - 1;
/// FAT32 partitions Windows formats are at most this large.
const FAT32_PART: u64 = 32 * GIB;
/// The size of each part of a split install.wim, in MB.
const SPLIT_MB: u64 = 3800;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub disk: u32,
    /// 0 getting ready, 1 copying files, 2 splitting install.wim, 3 writing the boot code.
    pub phase: u8,
    pub done: u64,
    pub total: u64,
    pub finished: bool,
    pub error: Option<String>,
    /// When finished: "uefi-only" when the BIOS boot code could not be written.
    #[serde(default)]
    pub note: String,
}

pub struct Job {
    pub path: PathBuf,
}

fn write_report(path: &Path, r: &Report) {
    let Ok(b) = serde_json::to_vec(r) else { return };
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, b).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

pub fn read(path: &Path) -> Option<Report> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

pub fn tidy(job: &Job) {
    let _ = std::fs::remove_file(&job.path);
}

/// The disks a USB installer may go on: USB or removable, never one Windows starts from.
pub fn targets(disks: &[Disk]) -> Vec<&Disk> {
    let any = cfg!(debug_assertions) && std::env::var_os("RPM_TEST_USB_ANY").is_some();
    disks
        .iter()
        .filter(|d| any || d.bus == rpm_core::model::Bus::Usb || d.removable)
        .filter(|d| rpm_core::ops::erasable(disks, d.number).is_ok() && d.size >= 4 * GIB)
        .collect()
}

/// The partition made on a disk of this size.
pub fn part_size(disk_size: u64) -> u64 {
    rpm_core::model::align_down(disk_size.saturating_sub(MIB)).min(FAT32_PART)
}

/// The files of a folder tree, with their sizes, relative to `root`.
fn files(root: &Path) -> std::io::Result<Vec<(PathBuf, u64)>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let meta = e.metadata()?;
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                out.push((e.path().strip_prefix(root).unwrap_or(&e.path()).to_path_buf(), meta.len()));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// A Windows installer ISO has its setup images under sources\.
fn is_windows_media(root: &Path) -> bool {
    root.join("sources").join("boot.wim").is_file() && (root.join("sources").join("install.wim").is_file() || root.join("sources").join("install.esd").is_file())
}

/// Files over FAT32's limit: only install.wim may be (it is split); anything else stops it.
fn split_at() -> u64 {
    #[cfg(debug_assertions)]
    if let Some(v) = std::env::var("RPM_TEST_SPLIT_AT").ok().and_then(|v| v.parse().ok()) {
        return v;
    }
    FAT32_MAX
}

fn copy_file(from: &Path, to: &Path, on: &mut dyn FnMut(u64)) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut r = std::fs::File::open(from)?;
    let mut w = std::fs::File::create(to)?;
    let mut buf = vec![0u8; 8 * MIB as usize];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])?;
        on(n as u64);
    }
    w.sync_all()
}

/// Run a program, its output to the log; an error with that output if it fails.
fn program(exe: &Path, args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    rpm_win::log::line(&format!("running {} {}", exe.display(), args.join(" ")));
    let out = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).output().map_err(|e| format!("{}: {e}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    rpm_win::log::output("output", &text);
    if out.status.success() {
        Ok(())
    } else {
        let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        Err(format!("{} failed: {last}", exe.file_name().and_then(|n| n.to_str()).unwrap_or("a program")))
    }
}

fn system32(name: &str) -> PathBuf {
    let windir = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    windir.join("System32").join(name)
}

fn letter_of(out: &str) -> Result<char, String> {
    out.lines().rev().find_map(|l| l.trim().strip_prefix("RESULT=")).and_then(|v| v.trim().chars().next()).filter(char::is_ascii_alphabetic).ok_or_else(|| "Windows did not say which drive letter it gave".into())
}

/// Everything, writing reports to `path` as it goes.
fn run(disk: u32, size: u64, iso: &Path, path: &Path) -> Report {
    let mut r = Report { disk, ..Default::default() };
    write_report(path, &r);
    let iso_text = iso.display().to_string();
    let mounted = rpm_win::storage::run(&rpm_core::script::iso_mount(&iso_text)).and_then(|o| letter_of(&o));
    let result = mounted.and_then(|l| {
        let made = make(disk, size, iso, &PathBuf::from(format!("{l}:\\")), &mut r, path);
        let _ = rpm_win::storage::run(&rpm_core::script::iso_dismount(&iso_text));
        made
    });
    match result {
        Ok(note) => {
            r.finished = true;
            r.note = note;
        }
        Err(e) => {
            rpm_win::log::line(&format!("the USB drive was not finished: {e}"));
            r.error = Some(e);
        }
    }
    write_report(path, &r);
    r
}

fn make(disk: u32, size: u64, iso: &Path, src: &Path, r: &mut Report, path: &Path) -> Result<String, String> {
    let (disks, _) = rpm_win::disks::read();
    let d = targets(&disks).into_iter().find(|d| d.number == disk).ok_or("this disk can't take a USB installer (it must be a USB drive, and not one Windows starts from)")?;
    if d.size != size {
        return Err("the USB drive is not the one chosen (its size changed)".into());
    }
    // the ISO must not be on the drive about to be erased
    let iso_drive = iso.to_str().and_then(|s| s.chars().next()).map(|c| c.to_ascii_uppercase());
    if d.partitions.iter().any(|p| p.letter().is_some() && p.letter() == iso_drive) {
        return Err("the ISO file is on the USB drive that would be erased: put it somewhere else first".into());
    }
    if !is_windows_media(src) {
        return Err("this ISO is not a Windows installer (it has no sources\\boot.wim and install.wim)".into());
    }
    let list = files(src).map_err(|e| format!("reading the ISO: {e}"))?;
    let wim = PathBuf::from("sources").join("install.wim");
    if let Some((f, _)) = list.iter().find(|(f, n)| *n > FAT32_MAX && *f != wim) {
        return Err(format!("{} is over 4 GB, which FAT32 can't hold", f.display()));
    }
    let split = list.iter().find(|(f, n)| *f == wim && *n > split_at()).map(|x| x.1);
    let total: u64 = list.iter().map(|x| x.1).sum();
    let room = part_size(d.size);
    if total + 64 * MIB > room {
        return Err(format!("the ISO's files ({} MB) don't fit on the drive ({} MB)", total / MIB, room / MIB));
    }
    let label: String = rpm_win::storage::run(&format!("(Get-Volume -DriveLetter {}).FileSystemLabel", &src.to_string_lossy()[..1]))
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(11)
        .collect();
    let label = if label.is_empty() { "WINSETUP".to_string() } else { label };
    rpm_win::log::line(&format!("making disk {disk} a Windows installer from {} ({} files, {total} bytes)", iso.display(), list.len()));
    let out = rpm_win::storage::run(&rpm_core::script::usb_prepare(disk, room, &label))?;
    let dst = PathBuf::from(format!("{}:\\", letter_of(&out)?));
    r.phase = 1;
    r.total = total - split.unwrap_or(0);
    write_report(path, r);
    let mut last = std::time::Instant::now();
    for (f, n) in &list {
        if split.is_some() && *f == wim {
            continue;
        }
        let mut on = |k: u64| {
            r.done += k;
            if last.elapsed().as_millis() >= 300 {
                last = std::time::Instant::now();
                write_report(path, r);
            }
        };
        copy_file(&src.join(f), &dst.join(f), &mut on).map_err(|e| format!("copying {}: {e}", f.display()))?;
        let _ = n;
    }
    if split.is_some() {
        r.phase = 2;
        write_report(path, r);
        let part = if cfg!(debug_assertions) && split_at() < FAT32_MAX { 1 } else { SPLIT_MB };
        let image = format!("/ImageFile:{}", src.join(&wim).display());
        let swm = format!("/SWMFile:{}", dst.join("sources").join("install.swm").display());
        program(&system32("dism.exe"), &["/English", "/Split-Image", &image, &swm, &format!("/FileSize:{part}")])?;
    }
    r.phase = 3;
    write_report(path, r);
    // the BIOS boot code; UEFI PCs start from \efi\boot without it
    let bootsect = src.join("boot").join("bootsect.exe");
    let drive = format!("{}:", &dst.to_string_lossy()[..1]);
    let note = if bootsect.is_file() && program(&bootsect, &["/nt60", &drive, "/mbr", "/force"]).is_ok() { String::new() } else { "uefi-only".to_string() };
    Ok(note)
}

/// Start making a USB installer. Returns at once; follow it with `read`.
pub fn start(disk: u32, size: u64, iso: &Path) -> Result<Job, String> {
    let dir = crate::apply::results_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = dir.join(format!("usb-{}-{stamp}.json", std::process::id()));
    write_report(&path, &Report { disk, ..Default::default() });
    let (job_path, iso) = (path.clone(), iso.to_path_buf());
    if rpm_win::system::is_elevated() {
        std::thread::spawn(move || run(disk, size, &iso, &job_path));
    } else {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let args = format!("--usb {disk} {size} \"{}\" \"{}\"", iso.display(), job_path.display());
            let failed = match rpm_win::system::run_elevated(&exe, &args) {
                Ok(_) => None,
                Err(rpm_win::system::ElevateError::Refused) => Some(l!("رُفض إذن المسؤول، فلم يتغير شيء.", "Administrator permission was refused, so nothing changed.").to_string()),
                Err(rpm_win::system::ElevateError::Failed(m)) => Some(m),
            };
            let last = read(&job_path);
            if failed.is_some() || !last.as_ref().is_some_and(|r| r.finished || r.error.is_some()) {
                let mut r = last.unwrap_or(Report { disk, ..Default::default() });
                r.error = Some(failed.unwrap_or_else(|| l!("انتهى العمل دون تقرير أخير.", "It ended without a final report.").into()));
                write_report(&job_path, &r);
            }
        });
    }
    Ok(Job { path })
}

/// The helper's side (`--usb <disk> <size> <iso> <report>`). 0 done, 2 failed, 4 bad input,
/// 5 not elevated.
pub fn helper(args: &[String]) -> ExitCode {
    let (Some(disk), Some(size), Some(iso), Some(path)) = (args.first().and_then(|d| d.parse::<u32>().ok()), args.get(1).and_then(|s| s.parse::<u64>().ok()), args.get(2), args.get(3)) else {
        return ExitCode::from(4);
    };
    let (iso, path) = (PathBuf::from(iso), PathBuf::from(path));
    let iso_ok = iso.is_absolute() && iso.extension().is_some_and(|e| e.eq_ignore_ascii_case("iso")) && iso.is_file();
    if disk > 255 || !iso_ok || !crate::apply::helper_path_ok(&path, "usb-") {
        return ExitCode::from(4);
    }
    if !rpm_win::system::is_elevated() {
        return ExitCode::from(5);
    }
    let data = path.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_else(crate::data_dir);
    let log = data.join("logs").join(format!("usb-{}.log", rpm_win::log::file_stamp()));
    let _ = std::fs::create_dir_all(data.join("logs"));
    let _ = rpm_win::log::open(&log);
    let r = run(disk, size, &iso, &path);
    rpm_win::log::close();
    ExitCode::from(if r.error.is_some() { 2 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_partition_is_at_most_32_gb() {
        assert_eq!(part_size(8 * GIB), 8 * GIB - MIB);
        assert_eq!(part_size(128 * GIB), 32 * GIB);
    }

    #[test]
    fn the_helper_refuses_other_files() {
        let base = std::env::temp_dir().join(crate::DATA_FOLDER).join("results");
        assert_eq!(helper(&["1".into(), "1".into(), r"C:\Windows\win.ini".into(), base.join("usb-1-2.json").display().to_string()]), ExitCode::from(4));
        assert_eq!(helper(&["1".into(), "1".into(), r"C:\x.iso".into(), r"C:\Windows\win.ini".into()]), ExitCode::from(4));
    }

    #[test]
    fn windows_media_is_recognised() {
        let dir = std::env::temp_dir().join(format!("rpm-iso-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sources")).unwrap();
        assert!(!is_windows_media(&dir));
        std::fs::write(dir.join("sources").join("boot.wim"), b"x").unwrap();
        std::fs::write(dir.join("sources").join("install.esd"), b"x").unwrap();
        assert!(is_windows_media(&dir));
        let list = files(&dir).unwrap();
        assert_eq!(list, vec![(PathBuf::from(r"sources\boot.wim"), 1), (PathBuf::from(r"sources\install.esd"), 1)]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
