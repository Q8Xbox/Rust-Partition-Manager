//! The surface test from the window's side. Reading a physical drive needs administrator rights,
//! so the window starts this same exe elevated (one permission prompt):
//!   rpm.exe --surface <disk> <report file>
//! The helper only reads the disk. It writes its report to the report file about three times a
//! second (to a temporary file first, then renamed, so the window never reads half a report),
//! and stops when the window creates "<report file>.stop". When the window itself runs elevated,
//! the same steps run on a thread of its own.

use rpm_win::surface::{self, Report};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub struct Job {
    pub path: PathBuf,
}

fn stop_file(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".stop");
    PathBuf::from(s)
}

fn write_report(path: &Path, r: &Report) {
    let Ok(b) = serde_json::to_vec(r) else { return };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    if std::fs::write(&tmp, b).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// The window that started a test: its process id is part of the report file's name.
fn owner(path: &Path) -> Option<u32> {
    path.file_name()?.to_str()?.strip_prefix("surface-")?.split('-').next()?.parse().ok()
}

/// The test itself, writing reports to `path` until done, stopped, or its window is gone
/// (a test can run for hours; it must not outlive the window that shows it).
fn run(disk: u32, path: &Path) -> Report {
    let stop = stop_file(path);
    let owner = owner(path);
    surface::scan(disk, &mut |r| {
        write_report(path, r);
        !stop.exists() && owner.is_none_or(rpm_win::system::process_alive)
    })
}

/// Start a test of `disk`. Returns at once; follow it with `read`.
pub fn start(disk: u32) -> Result<Job, String> {
    let dir = crate::apply::results_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = dir.join(format!("surface-{}-{stamp}.json", std::process::id()));
    write_report(&path, &Report { disk, ..Default::default() });
    let job_path = path.clone();
    if rpm_win::system::is_elevated() {
        std::thread::spawn(move || run(disk, &job_path));
    } else {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let args = format!("--surface {disk} \"{}\"", job_path.display());
            let failed = match rpm_win::system::run_elevated(&exe, &args) {
                Ok(_) => None,
                Err(rpm_win::system::ElevateError::Refused) => Some(l!("رُفض إذن المسؤول، فلم يبدأ الفحص.", "Administrator permission was refused, so the test didn't start.").to_string()),
                Err(rpm_win::system::ElevateError::Failed(m)) => Some(m),
            };
            // The helper never ran, or ended without a final report: say so in the report file.
            let last = read(&job_path);
            if failed.is_some() || !last.as_ref().is_some_and(|r| r.finished || r.cancelled || r.error.is_some()) {
                let mut r = last.unwrap_or(Report { disk, ..Default::default() });
                r.error = Some(failed.unwrap_or_else(|| l!("انتهى الفحص دون تقرير أخير.", "The test ended without a final report.").into()));
                write_report(&job_path, &r);
            }
        });
    }
    Ok(Job { path })
}

pub fn read(path: &Path) -> Option<Report> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

pub fn stop(job: &Job) {
    let _ = std::fs::write(stop_file(&job.path), b"stop");
}

/// Remove a finished job's files.
pub fn tidy(job: &Job) {
    let _ = std::fs::remove_file(&job.path);
    let _ = std::fs::remove_file(stop_file(&job.path));
}

/// The helper's side (`--surface <disk> <report file>`). Exit codes: 0 done or stopped,
/// 2 the disk could not be read, 4 bad input, 5 not elevated.
pub fn helper(args: &[String]) -> ExitCode {
    let (Some(disk), Some(path)) = (args.first().and_then(|d| d.parse::<u32>().ok()), args.get(1)) else { return ExitCode::from(4) };
    let path = PathBuf::from(path);
    if disk > 255 || !crate::apply::helper_path_ok(&path, "surface-") {
        return ExitCode::from(4);
    }
    if !rpm_win::system::is_elevated() {
        return ExitCode::from(5);
    }
    let r = run(disk, &path);
    ExitCode::from(if r.error.is_some() { 2 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_refuses_other_files() {
        let base = std::env::temp_dir().join(crate::DATA_FOLDER).join("results");
        assert!(crate::apply::helper_path_ok(&base.join("surface-1-2.json"), "surface-"));
        assert!(!crate::apply::helper_path_ok(&base.join("result-1-2.json"), "surface-"));
        assert_eq!(helper(&["0".into(), r"C:\Windows\win.ini".into()]), ExitCode::from(4));
        assert_eq!(owner(&base.join("surface-4242-99.json")), Some(4242));
        assert!(rpm_win::system::process_alive(std::process::id()));
    }

    #[test]
    fn reports_round_trip_through_the_file() {
        let p = std::env::temp_dir().join(format!("rpm-surface-{}.json", std::process::id()));
        let r = Report { disk: 3, total: 100, done: 50, bad: vec![(0, 10)], ..Default::default() };
        write_report(&p, &r);
        assert_eq!(read(&p), Some(r));
        let _ = std::fs::remove_file(&p);
    }
}
