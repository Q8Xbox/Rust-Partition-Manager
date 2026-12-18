//! Scheduled backups: a disk or a partition saved to a new VHDX image on a schedule, keeping the
//! newest few. Windows' Task Scheduler starts them as SYSTEM, so they run without a prompt and
//! whether or not anyone is signed in:
//!   rpm.exe --backup <job id>
//!
//! Something that runs with full rights on a timer must not be changeable by a program running
//! without them, or it becomes a way around the administrator prompt. So the jobs, their results
//! and the copy of this program the tasks start all live under Program Files, which only
//! administrators can write to, and only the elevated helper changes them:
//!   rpm.exe --backups <jobs, as base64 JSON>
//! The window reads them from there; it never writes them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rpm_core::model::Disk;
use rpm_core::ops::{Op, Target};
use serde::{Deserialize, Serialize};

/// The Task Scheduler folder the tasks go in.
pub const TASK_FOLDER: &str = r"\Rust Partition Manager\";
/// Images kept per job: the choices offered.
pub const KEEP_CHOICES: [u32; 4] = [2, 3, 5, 10];
const MAX_JOBS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "every", rename_all = "snake_case")]
pub enum Every {
    Day,
    /// 0 Sunday … 6 Saturday.
    Week { day: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    /// The disk, by what stays the same when disk numbers change.
    pub model: String,
    pub serial: String,
    pub size: u64,
    /// One partition (offset, size), or the whole disk.
    pub part: Option<(u64, u64)>,
    /// What it is, for people ("Disk 1 · C:").
    pub what: String,
    /// The folder images go to ("E:\Backups"); file names start with `name`.
    pub folder: String,
    pub name: String,
    #[serde(flatten)]
    pub every: Every,
    pub hour: u8,
    pub keep: u32,
}

/// How a job's last run went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub at: u64,
    pub running: bool,
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub file: String,
}

/// %ProgramFiles%\RustPartitionManager: writable by administrators only.
pub fn store() -> PathBuf {
    let base = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join(crate::DATA_FOLDER)
}

fn jobs_path(store: &Path) -> PathBuf {
    store.join("backups.json")
}

fn runs_path(store: &Path) -> PathBuf {
    store.join("backup-runs.json")
}

pub fn program_path(store: &Path) -> PathBuf {
    store.join("rpm.exe")
}

pub fn load_jobs(store: &Path) -> Vec<Job> {
    std::fs::read(jobs_path(store)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn load_runs(store: &Path) -> BTreeMap<String, Run> {
    std::fs::read(runs_path(store)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_run(store: &Path, id: &str, run: Run) {
    let mut runs = load_runs(store);
    runs.insert(id.to_string(), run);
    if let Ok(b) = serde_json::to_vec_pretty(&runs) {
        let tmp = runs_path(store).with_extension("tmp");
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, runs_path(store));
        }
    }
}

/// A new job id: the time, to the millisecond.
pub fn new_id() -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    format!("job-{ms}")
}

fn id_ok(id: &str) -> bool {
    id.len() <= 40 && id.starts_with("job-") && id[4..].chars().all(|c| c.is_ascii_digit())
}

/// A file name prefix Windows accepts, from what is backed up ("Disk 1 C" → "Disk 1 C").
pub fn file_prefix(what: &str) -> String {
    let s: String = what.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { ' ' }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { "Backup".into() } else { s.chars().take(40).collect() }
}

/// A job a person (or anything else) wrote is checked before it is scheduled or run.
pub fn check(job: &Job) -> Result<(), String> {
    if !id_ok(&job.id) {
        return Err("bad job id".into());
    }
    if file_prefix(&job.name) != job.name {
        return Err("bad image name".into());
    }
    let probe = format!("{}\\{} 2026-01-01 0000.vhdx", job.folder.trim_end_matches('\\'), job.name);
    rpm_core::ops::image_letter(&probe).map_err(|_| "bad folder".to_string())?;
    if job.hour > 23 || !KEEP_CHOICES.contains(&job.keep) || matches!(job.every, Every::Week { day } if day > 6) {
        return Err("bad schedule".into());
    }
    Ok(())
}

/// The disk a job backs up, among the disks there now.
pub fn find_disk<'a>(disks: &'a [Disk], job: &Job) -> Option<&'a Disk> {
    disks.iter().find(|d| d.size == job.size && d.model == job.model && (job.serial.is_empty() || d.serial == job.serial))
}

pub fn image_path(job: &Job, stamp: &str) -> String {
    format!("{}\\{} {stamp}.vhdx", job.folder.trim_end_matches('\\'), job.name)
}

/// The job's images in its folder, oldest first (their names sort by date).
pub fn images(job: &Job) -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir(format!("{}\\", job.folder.trim_end_matches('\\'))) else { return vec![] };
    let prefix = format!("{} ", job.name);
    let mut out: Vec<PathBuf> = dir
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.len() == prefix.len() + "2026-01-01 0000.vhdx".len() && n.starts_with(&prefix) && n.to_ascii_lowercase().ends_with(".vhdx") && n[prefix.len()..prefix.len() + 4].chars().all(|c| c.is_ascii_digit())
            })
        })
        .collect();
    out.sort();
    out
}

/// Delete the oldest images beyond `keep`. Returns those deleted.
pub fn prune(job: &Job) -> Vec<PathBuf> {
    let all = images(job);
    let extra = all.len().saturating_sub(job.keep as usize);
    all.into_iter().take(extra).filter(|p| std::fs::remove_file(p).is_ok()).collect()
}

/// The operation a run does now.
pub fn op(job: &Job, disks: &[Disk], stamp: &str) -> Result<Op, String> {
    let d = find_disk(disks, job).ok_or_else(|| format!("the disk ({}) is not connected", job.model))?;
    let part = match job.part {
        Some((offset, size)) => {
            let p = d.partitions.iter().find(|p| p.offset == offset).ok_or("the partition is no longer there")?;
            Some(Target { disk: d.number, offset, size: p.size.max(size.min(p.size)) })
        }
        None => None,
    };
    Ok(Op::SaveImage { disk: d.number, part, path: image_path(job, stamp) })
}

/// The task's PowerShell: register it (or replace it), or remove it.
pub fn task_script(job: &Job, exe: &Path) -> String {
    let trigger = match job.every {
        Every::Day => format!("New-ScheduledTaskTrigger -Daily -At '{:02}:00'", job.hour),
        Every::Week { day } => {
            let days = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
            format!("New-ScheduledTaskTrigger -Weekly -DaysOfWeek {} -At '{:02}:00'", days[day as usize % 7], job.hour)
        }
    };
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $a = New-ScheduledTaskAction -Execute {} -Argument '--backup {}'\n\
         $t = {trigger}\n\
         $s = New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 12) -MultipleInstances IgnoreNew\n\
         $p = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest\n\
         Register-ScheduledTask -TaskPath {} -TaskName {} -Action $a -Trigger $t -Settings $s -Principal $p -Force | Out-Null\n",
        rpm_core::script::quote(&exe.display().to_string()),
        job.id,
        rpm_core::script::quote(TASK_FOLDER),
        rpm_core::script::quote(&format!("backup-{}", job.id)),
    )
}

/// Remove every backup task not in `keep` (job ids).
pub fn tidy_script(keep: &[String]) -> String {
    let list = keep.iter().map(|k| rpm_core::script::quote(&format!("backup-{k}"))).collect::<Vec<_>>().join(",");
    format!(
        "$keep = @({list})\n\
         Get-ScheduledTask -TaskPath {} -ErrorAction SilentlyContinue | Where-Object {{ $_.TaskName -like 'backup-*' -and $keep -notcontains $_.TaskName }} | Unregister-ScheduledTask -Confirm:$false\n",
        rpm_core::script::quote(TASK_FOLDER)
    )
}

// ------------------------------------------------------------------ helpers

/// `--backups <base64 JSON>`: save the jobs and schedule them (elevated). 0 done, 4 bad input,
/// 5 not elevated, 2 Windows refused.
pub fn save_helper(args: &[String]) -> ExitCode {
    if !rpm_win::system::is_elevated() {
        return ExitCode::from(5);
    }
    let Some(jobs) = args.first().and_then(|a| rpm_core::update::base64_decode(a)).and_then(|b| serde_json::from_slice::<Vec<Job>>(&b).ok()) else {
        return ExitCode::from(4);
    };
    if jobs.len() > MAX_JOBS || jobs.iter().any(|j| check(j).is_err()) {
        return ExitCode::from(4);
    }
    match save_jobs(&store(), &jobs) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = std::fs::write(store().join("backup-error.txt"), e);
            ExitCode::from(2)
        }
    }
}

fn save_jobs(store: &Path, jobs: &[Job]) -> Result<(), String> {
    std::fs::create_dir_all(store).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(store.join("backup-error.txt"));
    // the program the tasks start: this one, copied where only administrators can change it
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = program_path(store);
    if !jobs.is_empty() && std::fs::read(&me).ok() != std::fs::read(&exe).ok() {
        let tmp = exe.with_extension("new");
        std::fs::copy(&me, &tmp).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &exe).map_err(|e| e.to_string())?;
    }
    let b = serde_json::to_vec_pretty(jobs).map_err(|e| e.to_string())?;
    std::fs::write(jobs_path(store), b).map_err(|e| e.to_string())?;
    let mut script = String::new();
    for j in jobs {
        script.push_str(&task_script(j, &exe));
    }
    script.push_str(&tidy_script(&jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>()));
    rpm_win::storage::run(&script).map(|_| ())
}

/// `--backup <id>`: run one job now (the task, or "Run now"). 0 done, 2 failed, 4 bad input,
/// 5 not elevated.
pub fn run_helper(args: &[String]) -> ExitCode {
    if !rpm_win::system::is_elevated() {
        return ExitCode::from(5);
    }
    let store = store();
    let Some(job) = args.first().and_then(|id| load_jobs(&store).into_iter().find(|j| &j.id == id)) else { return ExitCode::from(4) };
    if check(&job).is_err() {
        return ExitCode::from(4);
    }
    let now = crate::update::now();
    save_run(&store, &job.id, Run { at: now, running: true, ..Default::default() });
    let result = run_job(&job, &store, &rpm_win::log::image_stamp());
    let run = match result {
        Ok((file, gone)) => {
            let message = if gone.is_empty() { String::new() } else { format!("removed {} older", gone.len()) };
            Run { at: now, running: false, ok: true, message, file }
        }
        Err(e) => Run { at: now, running: false, ok: false, message: e, file: String::new() },
    };
    let ok = run.ok;
    save_run(&store, &job.id, run);
    if ok { ExitCode::SUCCESS } else { ExitCode::from(2) }
}

fn run_job(job: &Job, store: &Path, stamp: &str) -> Result<(String, Vec<PathBuf>), String> {
    let (disks, elsewhere) = rpm_win::disks::read();
    let op = op(job, &disks, stamp)?;
    rpm_core::ops::simulate(&disks, &elsewhere, std::slice::from_ref(&op)).map_err(|(_, e)| crate::text::op_error(&e))?;
    let outcome = crate::apply::run_plan(std::slice::from_ref(&op), &mut |_| {}, store);
    if let Some((_, e)) = outcome.failed {
        return Err(e);
    }
    let Op::SaveImage { path, .. } = op else { unreachable!() };
    // only once the new image is there do the old ones go
    Ok((path, prune(job)))
}

/// "Run now" from the window: the job runs in the elevated helper; its result appears in
/// backup-runs.json.
pub fn run_now(id: &str) -> Result<(), String> {
    let exe = program_path(&store());
    let exe = if exe.exists() { exe } else { std::env::current_exe().map_err(|e| e.to_string())? };
    std::thread::spawn({
        let id = id.to_string();
        move || {
            let _ = rpm_win::system::run_elevated(&exe, &format!("--backup {id}"));
        }
    });
    Ok(())
}

/// Save the jobs through the elevated helper (one prompt). Blocking: call it from a thread.
pub fn save(jobs: &[Job]) -> Result<(), String> {
    let json = serde_json::to_vec(jobs).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let code = rpm_win::system::run_elevated(&exe, &format!("--backups {}", rpm_win::storage::base64(&json))).map_err(|e| match e {
        rpm_win::system::ElevateError::Refused => l!("رُفض إذن المسؤول، فلم يتغير شيء.", "Administrator permission was refused, so nothing changed.").to_string(),
        rpm_win::system::ElevateError::Failed(m) => m,
    })?;
    match code {
        0 => Ok(()),
        2 => Err(std::fs::read_to_string(store().join("backup-error.txt")).unwrap_or_else(|_| "Windows refused the schedule".into())),
        c => Err(format!("the helper ended with code {c}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(folder: &Path) -> Job {
        Job {
            id: "job-1".into(),
            model: "Disk model 1".into(),
            serial: "S1".into(),
            size: 1 << 40,
            part: None,
            what: "Disk 1".into(),
            folder: folder.display().to_string(),
            name: "Disk 1".into(),
            every: Every::Week { day: 0 },
            hour: 3,
            keep: 2,
        }
    }

    #[test]
    fn jobs_are_checked_before_they_run() {
        let j = job(Path::new(r"E:\Backups"));
        assert_eq!(check(&j), Ok(()));
        for bad in [
            Job { id: "job-1; calc".into(), ..j.clone() },
            Job { name: r"..\x".into(), ..j.clone() },
            Job { folder: r"E:\Backups\..\Windows".into(), ..j.clone() },
            Job { folder: "Backups".into(), ..j.clone() },
            Job { hour: 24, ..j.clone() },
            Job { keep: 7, ..j.clone() },
            Job { every: Every::Week { day: 7 }, ..j.clone() },
        ] {
            assert!(check(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(file_prefix("Disk 1 · C:"), "Disk 1 C");
        assert_eq!(file_prefix("//"), "Backup");
    }

    #[test]
    fn only_the_newest_images_are_kept() {
        let dir = std::env::temp_dir().join(format!("rpm-backups-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let j = job(&dir);
        for s in ["2026-12-06 0300", "2026-12-13 0300", "2026-12-20 0300"] {
            std::fs::write(dir.join(format!("Disk 1 {s}.vhdx")), b"x").unwrap();
        }
        // not this job's: left alone
        std::fs::write(dir.join("Disk 12 2026-12-01 0300.vhdx"), b"x").unwrap();
        std::fs::write(dir.join("Disk 1 notes.vhdx"), b"x").unwrap();
        let gone = prune(&j);
        assert_eq!(gone, vec![dir.join("Disk 1 2026-12-06 0300.vhdx")]);
        assert_eq!(images(&j).len(), 2);
        assert!(dir.join("Disk 12 2026-12-01 0300.vhdx").exists() && dir.join("Disk 1 notes.vhdx").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_job_finds_its_disk_by_model_serial_and_size() {
        let mut d = rpm_core::model::Disk {
            number: 4,
            model: "Disk model 1".into(),
            serial: "S1".into(),
            bus: rpm_core::model::Bus::Sata,
            ssd: Some(true),
            removable: false,
            size: 1 << 40,
            style: rpm_core::model::Style::Gpt,
            usable_start: 1 << 20,
            usable_end: (1 << 40) - (1 << 20),
            partitions: vec![],
        };
        let j = job(Path::new(r"E:\Backups"));
        let op = op(&j, std::slice::from_ref(&d), "2026-12-20 0300").unwrap();
        assert_eq!(op, Op::SaveImage { disk: 4, part: None, path: r"E:\Backups\Disk 1 2026-12-20 0300.vhdx".into() });
        d.serial = "S2".into();
        assert!(super::op(&j, &[d], "x").is_err(), "another disk of the same model");
    }

    #[test]
    fn tasks_run_as_system_with_the_protected_copy() {
        let j = job(Path::new(r"E:\Backups"));
        let s = task_script(&j, Path::new(r"C:\Program Files\RustPartitionManager\rpm.exe"));
        assert!(s.contains("'S-1-5-18'") && s.contains("-Weekly -DaysOfWeek Sunday -At '03:00'") && s.contains("'--backup job-1'"));
        assert!(s.contains(r"'C:\Program Files\RustPartitionManager\rpm.exe'"));
        assert!(tidy_script(&["job-1".into()]).contains("@('backup-job-1')"));
    }
}
