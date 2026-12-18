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
//!
//! A job may save only what changed: after a full image, each run writes a differencing VHDX
//! over the one before it, up to `CHAIN` images in a row; then a full image starts the next
//! row. Rows are deleted whole, oldest first, so no image loses the one it builds on.
//!
//! The folder may be on the network (`\\server\share\...`). SYSTEM has no saved passwords, so
//! a user name and password can go with the job: the password is encrypted for this PC (DPAPI)
//! in a file only SYSTEM and administrators can read, and the share is connected for the run.
//!
//! A run that fails starts the "notify" task, which runs for whoever is signed in:
//!   rpm.exe --notify
//! shows a notification for each failure that person has not seen yet.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::os::windows::process::CommandExt;
use std::process::ExitCode;

use rpm_core::model::Disk;
use rpm_core::ops::{Op, Target};
use serde::{Deserialize, Serialize};

/// The Task Scheduler folder the tasks go in.
pub const TASK_FOLDER: &str = r"\Rust Partition Manager\";
/// Images kept per job: the choices offered.
pub const KEEP_CHOICES: [u32; 4] = [2, 3, 5, 10];
/// Images in one row: a full image, then at most six of changes.
pub const CHAIN: usize = 7;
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
    /// After a full image, save only what changed.
    #[serde(default)]
    pub incremental: bool,
    /// The name to connect to a network folder as (its password is kept apart).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
}

/// What the window asks the elevated helper to save: the jobs, and new network passwords
/// (job id → the password encrypted for the signed-in user, base64).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Request {
    pub jobs: Vec<Job>,
    #[serde(default)]
    pub passwords: BTreeMap<String, String>,
}

/// One of a job's images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub path: PathBuf,
    /// "2026-12-20 0300"
    pub stamp: String,
    /// Only what changed since the image before it.
    pub changes: bool,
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

fn secrets_path(store: &Path) -> PathBuf {
    store.join("backup-secrets.json")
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
    let probe = format!("{}\\{} 2026-01-01 0000 changes.vhdx", job.folder.trim_end_matches('\\'), job.name);
    let place = rpm_core::ops::image_place(&probe).map_err(|_| "bad folder".to_string())?;
    if !job.user.is_empty() && (place.is_some() || job.user.len() > 104 || job.user.chars().any(|c| c.is_control() || "\"/[]:|<>+=;,?*".contains(c))) {
        return Err("bad user name".into());
    }
    if job.hour > 23 || !KEEP_CHOICES.contains(&job.keep) || matches!(job.every, Every::Week { day } if day > 6) {
        return Err("bad schedule".into());
    }
    Ok(())
}

/// The disk a job backs up, among the disks there now.
pub fn find_disk<'a>(disks: &'a [Disk], job: &Job) -> Option<&'a Disk> {
    disks.iter().find(|d| d.size == job.size && d.model == job.model && (job.serial.is_empty() || d.serial == job.serial))
}

pub fn image_path(job: &Job, stamp: &str, changes: bool) -> String {
    format!("{}\\{} {stamp}{}.vhdx", job.folder.trim_end_matches('\\'), job.name, if changes { " changes" } else { "" })
}

/// "<stamp>[ changes].vhdx" after the job's name: its stamp, and whether it holds changes.
fn parse_name(rest: &str) -> Option<(String, bool)> {
    let lower = rest.to_ascii_lowercase();
    let base = &rest[..lower.strip_suffix(".vhdx")?.len()];
    let (stamp, changes) = match base.strip_suffix(" changes") {
        Some(s) => (s, true),
        None => (base, false),
    };
    let b = stamp.as_bytes();
    let ok = b.len() == 15 && b.iter().enumerate().all(|(i, c)| match i {
        4 | 7 => *c == b'-',
        10 => *c == b' ',
        _ => c.is_ascii_digit(),
    });
    ok.then(|| (stamp.to_string(), changes))
}

/// The job's images in its folder, oldest first.
pub fn images(job: &Job) -> Vec<Image> {
    let Ok(dir) = std::fs::read_dir(format!("{}\\", job.folder.trim_end_matches('\\'))) else { return vec![] };
    let prefix = format!("{} ", job.name);
    let mut out: Vec<Image> = dir
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (stamp, changes) = parse_name(name.strip_prefix(&prefix)?)?;
            Some(Image { path: PathBuf::from(image_path(job, &stamp, changes)), stamp, changes })
        })
        .collect();
    out.sort_by(|a, b| (&a.stamp, a.changes).cmp(&(&b.stamp, b.changes)));
    out
}

/// Images in rows: a full image and the images of changes after it. Changes with no full image
/// before them make a row of their own (they can no longer be read, and go first).
pub fn chains(images: Vec<Image>) -> Vec<Vec<Image>> {
    let mut out: Vec<Vec<Image>> = Vec::new();
    for i in images {
        match out.last_mut() {
            Some(row) if i.changes => row.push(i),
            _ => out.push(vec![i]),
        }
    }
    out
}

/// Delete the oldest rows while at least `keep` images stay. Returns those deleted.
pub fn prune(job: &Job) -> Vec<PathBuf> {
    let mut rows = chains(images(job));
    let mut total: usize = rows.iter().map(Vec::len).sum();
    let mut gone = Vec::new();
    while rows.len() > 1 && total - rows[0].len() >= job.keep as usize {
        let row = rows.remove(0);
        total -= row.len();
        // newest first: an image never outlives the one it builds on by more than a moment
        for i in row.iter().rev() {
            if std::fs::remove_file(&i.path).is_ok() {
                gone.push(i.path.clone());
            }
        }
    }
    gone
}

/// The image a run of changes builds on: the newest, when its row has room.
fn parent(job: &Job) -> Option<String> {
    if !job.incremental {
        return None;
    }
    let row = chains(images(job)).pop()?;
    (!row[0].changes && row.len() < CHAIN).then(|| row.last().map(|i| i.path.display().to_string())).flatten()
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
    let parent = parent(job);
    Ok(Op::SaveImage { disk: d.number, part, path: image_path(job, stamp, parent.is_some()), parent })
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

/// The task that tells whoever is signed in about a run that failed: at sign-in, and when a
/// run starts it. It runs as each signed-in member of Users, without administrator rights.
pub fn notify_task_script(exe: &Path) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $a = New-ScheduledTaskAction -Execute {} -Argument '--notify'\n\
         $t = New-ScheduledTaskTrigger -AtLogOn\n\
         $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 5) -MultipleInstances IgnoreNew\n\
         $p = New-ScheduledTaskPrincipal -GroupId 'S-1-5-32-545' -RunLevel Limited\n\
         Register-ScheduledTask -TaskPath {} -TaskName 'notify' -Action $a -Trigger $t -Settings $s -Principal $p -Force | Out-Null\n",
        rpm_core::script::quote(&exe.display().to_string()),
        rpm_core::script::quote(TASK_FOLDER),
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
    let Some(req) = args.first().and_then(|a| rpm_core::update::base64_decode(a)).and_then(|b| serde_json::from_slice::<Request>(&b).ok()) else {
        return ExitCode::from(4);
    };
    if req.jobs.len() > MAX_JOBS || req.jobs.iter().any(|j| check(j).is_err()) || req.passwords.keys().any(|id| !req.jobs.iter().any(|j| &j.id == id && !j.user.is_empty())) {
        return ExitCode::from(4);
    }
    // the passwords come encrypted for the person who typed them; this is that person, elevated
    let mut passwords = BTreeMap::new();
    for (id, b64) in &req.passwords {
        let plain = rpm_core::update::base64_decode(b64).and_then(|b| rpm_win::system::unprotect(&b).ok()).and_then(|b| String::from_utf8(b).ok());
        let Some(plain) = plain else {
            let _ = std::fs::write(store().join("backup-error.txt"), "The password could not be read. Approve the prompt as the same user who typed it.");
            return ExitCode::from(2);
        };
        passwords.insert(id.clone(), plain);
    }
    match save_jobs(&store(), &req.jobs, &passwords) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = std::fs::write(store().join("backup-error.txt"), e);
            ExitCode::from(2)
        }
    }
}

/// The saved passwords (job id → password encrypted for this PC, base64).
fn load_secrets(store: &Path) -> BTreeMap<String, String> {
    std::fs::read(secrets_path(store)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// A job's network password (run as SYSTEM or an administrator).
fn secret(store: &Path, id: &str) -> Option<String> {
    let b = rpm_core::update::base64_decode(load_secrets(store).get(id)?)?;
    String::from_utf8(rpm_win::system::unprotect(&b).ok()?).ok()
}

/// Keep the passwords of the jobs that still have a user name, with the new ones. The file is
/// made readable by SYSTEM and administrators only before anything is written into it.
fn save_secrets(store: &Path, jobs: &[Job], new: &BTreeMap<String, String>) -> Result<(), String> {
    let mut all = load_secrets(store);
    all.retain(|id, _| jobs.iter().any(|j| &j.id == id && !j.user.is_empty()));
    for (id, plain) in new {
        let blob = rpm_win::system::protect(plain.as_bytes(), true)?;
        all.insert(id.clone(), rpm_win::storage::base64(&blob));
    }
    let path = secrets_path(store);
    if all.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, b"").map_err(|e| e.to_string())?;
    let system32 = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("System32");
    let acl = std::process::Command::new(system32.join("icacls.exe"))
        .arg(&tmp)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:F", "*S-1-5-32-544:F"])
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    if !acl.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err("Windows did not protect the password file".into());
    }
    std::fs::write(&tmp, serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn save_jobs(store: &Path, jobs: &[Job], passwords: &BTreeMap<String, String>) -> Result<(), String> {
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
    save_secrets(store, jobs, passwords)?;
    let b = serde_json::to_vec_pretty(jobs).map_err(|e| e.to_string())?;
    std::fs::write(jobs_path(store), b).map_err(|e| e.to_string())?;
    let mut script = String::new();
    for j in jobs {
        script.push_str(&task_script(j, &exe));
    }
    if jobs.is_empty() {
        script.push_str(&format!("Unregister-ScheduledTask -TaskPath {} -TaskName 'notify' -Confirm:$false -ErrorAction SilentlyContinue\n", rpm_core::script::quote(TASK_FOLDER)));
    } else {
        script.push_str(&notify_task_script(&exe));
    }
    script.push_str(&tidy_script(&jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>()));
    rpm_win::storage::run(&script).map(|_| ())
}

/// `--backup <id> [now]`: run one job (the task, or "Run now" from the window, which shows the
/// result itself). 0 done, 2 failed, 4 bad input, 5 not elevated.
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
        Ok((file, gone, instead)) => {
            let mut notes = Vec::new();
            if let Some(e) = instead {
                notes.push(format!("a full image, as only the changes could not be saved: {e}"));
            }
            if !gone.is_empty() {
                notes.push(format!("removed {} older", gone.len()));
            }
            Run { at: now, running: false, ok: true, message: notes.join("; "), file }
        }
        Err(e) => Run { at: now, running: false, ok: false, message: e, file: String::new() },
    };
    let ok = run.ok;
    save_run(&store, &job.id, run);
    if !ok && args.get(1).map(String::as_str) != Some("now") {
        tell_signed_in();
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::from(2) }
}

/// Start the "notify" task: whoever is signed in hears of the failure.
fn tell_signed_in() {
    let system32 = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("System32");
    let _ = std::process::Command::new(system32.join("schtasks.exe")).args(["/run", "/tn", &format!("{TASK_FOLDER}notify")]).creation_flags(0x0800_0000).output();
}

/// Connect a job's network folder with its user name and password, for the run.
fn connect(job: &Job, store: &Path) -> Result<Option<rpm_win::net::Share>, String> {
    if job.user.is_empty() {
        return Ok(None);
    }
    let root = rpm_core::ops::share_root(&job.folder).ok_or("the folder is not a network folder")?;
    let password = secret(store, &job.id).ok_or("the network folder's password is missing; add the backup again")?;
    rpm_win::net::connect(&root, &job.user, &password).map(Some)
}

/// Connect the network folder of job `id` to open `image` in it (the elevated image helper).
pub fn connect_for_image(id: &str, image: &str) -> Result<Option<rpm_win::net::Share>, String> {
    let store = store();
    let Some(job) = load_jobs(&store).into_iter().find(|j| j.id == id) else { return Ok(None) };
    let folder = format!("{}\\", job.folder.trim_end_matches('\\')).to_ascii_lowercase();
    if !image.to_ascii_lowercase().starts_with(&folder) {
        return Ok(None);
    }
    connect(&job, &store)
}

/// `--notify`: tell the signed-in person about runs that failed since they last looked.
pub fn notify_helper() -> ExitCode {
    let store = store();
    let (jobs, runs) = (load_jobs(&store), load_runs(&store));
    let mut seen = load_seen();
    let failed: Vec<(&Job, &Run)> = jobs.iter().filter_map(|j| runs.get(&j.id).filter(|r| !r.ok && !r.running && seen.get(&j.id) != Some(&r.at)).map(|r| (j, r))).collect();
    if failed.is_empty() {
        return ExitCode::SUCCESS;
    }
    for (j, r) in &failed {
        seen.insert(j.id.clone(), r.at);
    }
    save_seen(&seen);
    let title = if failed.len() == 1 { l!("فشل نسخ احتياطي مجدول", "A scheduled backup failed").to_string() } else { lf!("فشلت {} من النسخ الاحتياطية المجدولة", "{} scheduled backups failed", failed.len()) };
    let (j, r) = failed[0];
    let text: String = format!("{}: {}", j.what, r.message).chars().take(250).collect();
    if rpm_win::notify::error(&title, &text)
        && let Ok(me) = std::env::current_exe() {
        let _ = std::process::Command::new(me).arg("--tools").spawn();
    }
    ExitCode::SUCCESS
}

fn seen_path() -> PathBuf {
    crate::data_dir().join("backup-seen.json")
}

/// The failures this person has been told of (job id → when the run started).
fn load_seen() -> BTreeMap<String, u64> {
    std::fs::read(seen_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_seen(seen: &BTreeMap<String, u64>) {
    let _ = std::fs::create_dir_all(crate::data_dir());
    if let Ok(b) = serde_json::to_vec(seen) {
        let _ = std::fs::write(seen_path(), b);
    }
}

/// The window showed these runs: their failures need no notification.
pub fn mark_seen(runs: &BTreeMap<String, Run>) {
    let mut seen = load_seen();
    let before = seen.clone();
    for (id, r) in runs.iter().filter(|(_, r)| !r.ok && !r.running) {
        seen.insert(id.clone(), r.at);
    }
    if seen != before {
        save_seen(&seen);
    }
}

/// Run a job: the image's path, the images deleted, and why a full image was saved when only
/// the changes were due.
fn run_job(job: &Job, store: &Path, stamp: &str) -> Result<(String, Vec<PathBuf>, Option<String>), String> {
    let _share = connect(job, store)?;
    let (disks, elsewhere) = rpm_win::disks::read();
    let op = op(job, &disks, stamp)?;
    let save = |op: &Op| -> Result<(), String> {
        rpm_core::ops::simulate(&disks, &elsewhere, std::slice::from_ref(op)).map_err(|(_, e)| crate::text::op_error(&e))?;
        match crate::apply::run_plan(std::slice::from_ref(op), &mut |_| {}, store).failed {
            Some((_, e)) => Err(e),
            None => Ok(()),
        }
    };
    let mut instead = None;
    if let Err(e) = save(&op) {
        let Op::SaveImage { disk, part, path, parent: Some(_) } = &op else { return Err(e) };
        // the row it builds on cannot be read (moved, changed, or of another size now): a
        // full image starts a new row
        let _ = std::fs::remove_file(path);
        let full = Op::SaveImage { disk: *disk, part: *part, path: image_path(job, stamp, false), parent: None };
        save(&full)?;
        instead = Some(e);
        let Op::SaveImage { path, .. } = full else { unreachable!() };
        return Ok((path, prune(job), instead));
    }
    let Op::SaveImage { path, .. } = op else { unreachable!() };
    // only once the new image is there do the old ones go
    Ok((path, prune(job), instead))
}

/// "Run now" from the window: the job runs in the elevated helper; its result appears in
/// backup-runs.json.
pub fn run_now(id: &str) -> Result<(), String> {
    let exe = program_path(&store());
    let exe = if exe.exists() { exe } else { std::env::current_exe().map_err(|e| e.to_string())? };
    std::thread::spawn({
        let id = id.to_string();
        move || {
            let _ = rpm_win::system::run_elevated(&exe, &format!("--backup {id} now"));
        }
    });
    Ok(())
}

/// Save the jobs through the elevated helper (one prompt), with a new network password for a
/// job (id, password). Blocking: call it from a thread.
pub fn save(jobs: &[Job], password: Option<(String, String)>) -> Result<(), String> {
    let mut req = Request { jobs: jobs.to_vec(), passwords: BTreeMap::new() };
    if let Some((id, plain)) = password.filter(|(_, p)| !p.is_empty()) {
        // only this user can read it back; the helper keeps it encrypted for the PC
        let blob = rpm_win::system::protect(plain.as_bytes(), false)?;
        req.passwords.insert(id, rpm_win::storage::base64(&blob));
    }
    let json = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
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
            incremental: false,
            user: String::new(),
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
            Job { user: "me".into(), ..j.clone() },
            Job { folder: r"\\nas\b".into(), user: "a\nb".into(), ..j.clone() },
            Job { folder: r"\\nas\b".into(), user: "a;b".into(), ..j.clone() },
            Job { folder: r"\\.\PhysicalDrive0".into(), ..j.clone() },
        ] {
            assert!(check(&bad).is_err(), "{bad:?}");
        }
        // a network folder, with a name to connect as
        assert_eq!(check(&Job { folder: r"\\nas\backups\pc".into(), user: r"NAS\fahad".into(), ..j.clone() }), Ok(()));
        assert_eq!(check(&Job { folder: r"\\nas\backups".into(), ..j.clone() }), Ok(()));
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
    fn changes_build_on_the_newest_image_and_rows_go_whole() {
        let dir = std::env::temp_dir().join(format!("rpm-chains-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let j = Job { incremental: true, keep: 3, ..job(&dir) };
        let put = |stamp: &str, changes: bool| std::fs::write(image_path(&j, stamp, changes), b"x").unwrap();
        assert_eq!(parent(&j), None, "no image yet: a full one first");
        put("2026-12-01 0300", false);
        assert_eq!(parent(&j), Some(image_path(&j, "2026-12-01 0300", false)));
        for day in 2..=6 {
            put(&format!("2026-12-0{day} 0300"), true);
        }
        assert_eq!(parent(&j), Some(image_path(&j, "2026-12-06 0300", true)), "the newest, changes or not");
        put("2026-12-07 0300", true);
        assert_eq!(chains(images(&j)).len(), 1);
        assert_eq!(parent(&j), None, "a full row: the next is a full image");
        // nothing goes while the only row is the newest
        assert!(prune(&j).is_empty());
        put("2026-12-08 0300", false);
        put("2026-12-09 0300", true);
        assert!(prune(&j).is_empty(), "the new row holds 2 of the 3 kept");
        put("2026-12-10 0300", true);
        let gone = prune(&j);
        assert_eq!(gone.len(), 7, "the whole first row, once the second holds enough");
        assert_eq!(gone.last(), Some(&PathBuf::from(image_path(&j, "2026-12-01 0300", false))), "the full image last");
        assert_eq!(images(&j).iter().map(|i| (i.stamp.as_str(), i.changes)).collect::<Vec<_>>(), vec![("2026-12-08 0300", false), ("2026-12-09 0300", true), ("2026-12-10 0300", true)]);
        // changes whose full image is gone are never built on
        std::fs::remove_file(image_path(&j, "2026-12-08 0300", false)).unwrap();
        assert_eq!(parent(&j), None);
        // another job's images and other files are not this job's
        std::fs::write(dir.join("Disk 12 2026-12-01 0300.vhdx"), b"x").unwrap();
        std::fs::write(dir.join("Disk 1 2026-12-01 0300 more.vhdx"), b"x").unwrap();
        assert_eq!(images(&j).len(), 2);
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
        assert_eq!(op, Op::SaveImage { disk: 4, part: None, path: r"E:\Backups\Disk 1 2026-12-20 0300.vhdx".into(), parent: None });
        // only the changes: with no image yet, a full one
        let inc = Job { incremental: true, folder: std::env::temp_dir().join("rpm-no-such-folder").display().to_string(), ..j.clone() };
        let Op::SaveImage { parent, path, .. } = super::op(&inc, std::slice::from_ref(&d), "2026-12-20 0300").unwrap() else { unreachable!() };
        assert!(parent.is_none() && !path.contains("changes"));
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
        let n = notify_task_script(Path::new(r"C:\Program Files\RustPartitionManager\rpm.exe"));
        assert!(n.contains("-GroupId 'S-1-5-32-545' -RunLevel Limited") && n.contains("-AtLogOn") && n.contains("'--notify'"));
    }
}
