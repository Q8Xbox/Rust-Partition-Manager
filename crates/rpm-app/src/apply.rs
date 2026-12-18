//! Carrying out a plan. The window runs as the signed-in user; changing a disk needs
//! administrator rights, so the window starts this same exe elevated (one permission prompt):
//!   rpm.exe --apply <plan as base64 JSON> <result file>
//! The plan travels on the command line, which cannot be changed after the prompt. The helper
//! trusts nothing it is given: it reads the disks again, simulates the whole plan on what it
//! found, and stops before the first change if anything differs. Then it runs the operations in
//! order and stops at the first failure. When the window itself is elevated, the same steps run
//! in-process. Long operations (moving, copying, cloning) report how far they are in a small
//! progress file next to the result file, which the window reads while it waits.

use rpm_core::ops::{self, Op};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Outcome {
    /// Operations completed, from the start of the plan.
    pub done: usize,
    /// The operation that failed, and Windows' message.
    pub failed: Option<(usize, String)>,
    /// The plan no longer matched the disks; nothing ran.
    #[serde(default)]
    pub stale: bool,
    /// What each completed operation reported (a check's verdict), by position; often empty.
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Where a plan is: the operation running, and for one that copies data, bytes done of all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub op: usize,
    pub done: u64,
    pub total: u64,
}

/// Re-read the disks, check the plan against them, then run it.
pub fn run_plan(plan: &[Op], report: &mut dyn FnMut(Step)) -> Outcome {
    let (disks, elsewhere) = rpm_win::disks::read();
    if let Err((i, e)) = ops::simulate(&disks, &elsewhere, plan) {
        return Outcome { done: 0, failed: Some((i, crate::text::op_error(&e))), stale: true, notes: vec![] };
    }
    let mut notes = Vec::new();
    for (i, op) in plan.iter().enumerate() {
        report(Step { op: i, done: 0, total: 0 });
        match rpm_win::storage::execute(op, &mut |done, total| report(Step { op: i, done, total })) {
            Ok(note) => notes.push(note),
            Err(e) => return Outcome { done: i, failed: Some((i, e)), stale: false, notes },
        }
    }
    Outcome { done: plan.len(), failed: None, stale: false, notes }
}

/// The progress file that goes with a result file.
pub fn progress_path(result: &Path) -> PathBuf {
    result.with_extension("progress.json")
}

/// Write each step to `path` (at most about three times a second, but always a new operation).
fn progress_writer(path: PathBuf) -> impl FnMut(Step) {
    let mut last = std::time::Instant::now();
    let mut op = usize::MAX;
    move |s: Step| {
        if s.op == op && last.elapsed().as_millis() < 300 && s.done < s.total {
            return;
        }
        op = s.op;
        last = std::time::Instant::now();
        if let Ok(b) = serde_json::to_vec(&s) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

pub fn read_progress(path: &Path) -> Option<Step> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// A new result file's path for `apply` (its progress file is `progress_path` of it).
pub fn new_result_path() -> PathBuf {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    results_dir().join(format!("result-{}-{stamp}.json", std::process::id()))
}

pub(crate) fn results_dir() -> PathBuf {
    crate::data_dir().join("results")
}

/// The helper writes only a file named result-*.json inside a folder RustPartitionManager\results.
fn result_path_ok(p: &Path) -> bool {
    helper_path_ok(p, "result-")
}

/// A file an elevated helper may write: `<prefix>*.json` in RustPartitionManager\results.
pub(crate) fn helper_path_ok(p: &Path, prefix: &str) -> bool {
    let name_ok = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix) && n.ends_with(".json") && !n.contains(['/', '\\']));
    let dir = p.parent();
    let dir_ok = dir.and_then(|d| d.file_name()).is_some_and(|n| n == "results")
        && dir.and_then(|d| d.parent()).and_then(|d| d.file_name()).is_some_and(|n| n.eq_ignore_ascii_case(crate::DATA_FOLDER));
    name_ok && dir_ok && p.is_absolute()
}

/// The window's side: run the plan, elevated if needed, writing the result to `result` and the
/// progress beside it. Blocking; call from a worker thread.
pub fn apply(plan: &[Op], result: &Path) -> Result<Outcome, String> {
    let dir = results_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let progress = progress_path(result);
    if rpm_win::system::is_elevated() {
        let outcome = run_plan(plan, &mut progress_writer(progress.clone()));
        let _ = std::fs::remove_file(&progress);
        return Ok(outcome);
    }
    let json = serde_json::to_vec(plan).map_err(|e| e.to_string())?;
    let encoded = rpm_win::storage::base64(&json);
    if encoded.len() > 24_000 {
        return Err(l!("الخطة أطول مما يُرسل مرة واحدة. طبّق جزءًا منها أولًا.", "The plan is too long to send at once. Apply part of it first.").into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let args = format!("--apply {encoded} \"{}\"", result.display());
    let code = rpm_win::system::run_elevated(&exe, &args).map_err(|e| match e {
        rpm_win::system::ElevateError::Refused => l!("رُفض إذن المسؤول، فلم يتغير شيء.", "Administrator permission was refused, so nothing changed.").to_string(),
        rpm_win::system::ElevateError::Failed(m) => m,
    })?;
    let outcome = std::fs::read(result).ok().and_then(|b| serde_json::from_slice::<Outcome>(&b).ok());
    let _ = std::fs::remove_file(result);
    let _ = std::fs::remove_file(&progress);
    match outcome {
        Some(o) => Ok(o),
        // The helper ran as another administrator account (its data folder differs), or crashed.
        None if code == 0 => Ok(Outcome { done: plan.len(), failed: None, stale: false, notes: vec![] }),
        None => Err(lf!("انتهى المساعد برمز {} دون تقرير. حدّث القائمة لترى حالة الأقراص.", "The helper ended with code {} without a report. Refresh to see the disks' state.", code)),
    }
}

/// The helper's side (`--apply`). Exit codes: 0 all done, 2 an operation failed, 3 stale plan, 4 bad input, 5 not elevated.
pub fn helper(args: &[String]) -> ExitCode {
    let (Some(encoded), Some(result)) = (args.first(), args.get(1)) else { return ExitCode::from(4) };
    let result = PathBuf::from(result);
    if !result_path_ok(&result) {
        return ExitCode::from(4);
    }
    if !rpm_win::system::is_elevated() {
        return ExitCode::from(5);
    }
    let Some(plan) = rpm_core::update::base64_decode(encoded).and_then(|b| serde_json::from_slice::<Vec<Op>>(&b).ok()) else {
        return ExitCode::from(4);
    };
    if plan.is_empty() || plan.len() > 64 {
        return ExitCode::from(4);
    }
    let outcome = run_plan(&plan, &mut progress_writer(progress_path(&result)));
    if let Ok(b) = serde_json::to_vec(&outcome) {
        let _ = std::fs::write(&result, b);
    }
    ExitCode::from(if outcome.stale { 3 } else if outcome.failed.is_some() { 2 } else { 0 })
}

// ------------------------------------------------------------------ history

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub title: String,
    /// true: done, false: failed; None: not reached.
    pub ok: Option<bool>,
    #[serde(default)]
    pub error: String,
    /// What the operation reported, worded (a check's verdict).
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub at: u64,
    pub entries: Vec<Entry>,
}

fn history_path() -> PathBuf {
    crate::data_dir().join("history.json")
}

pub fn load_history() -> Vec<Session> {
    std::fs::read(history_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Newest first, at most 200 sessions.
pub fn record(history: &mut Vec<Session>, session: Session) {
    history.insert(0, session);
    history.truncate(200);
    let p = history_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(b) = serde_json::to_vec_pretty(history) {
        let _ = std::fs::write(p, b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_writes_only_its_own_result_files() {
        let base = std::env::temp_dir().join(crate::DATA_FOLDER).join("results");
        assert!(result_path_ok(&base.join("result-1-2.json")));
        assert!(!result_path_ok(&base.join("evil.dll")));
        assert!(!result_path_ok(&std::env::temp_dir().join("results").join("result-1.json")));
        assert!(!result_path_ok(Path::new("result-1.json")));
    }

    #[test]
    fn progress_files_sit_beside_results() {
        let base = std::env::temp_dir().join(crate::DATA_FOLDER).join("results");
        let p = progress_path(&base.join("result-1-2.json"));
        assert_eq!(p.file_name().unwrap(), "result-1-2.progress.json");
        // still a file the helper may write
        assert!(result_path_ok(&p));
        let dir = std::env::temp_dir().join(format!("rpm-progress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("result-9.progress.json");
        let mut w = progress_writer(f.clone());
        w(Step { op: 2, done: 5, total: 10 });
        assert_eq!(read_progress(&f), Some(Step { op: 2, done: 5, total: 10 }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn outcomes_round_trip() {
        let o = Outcome { done: 1, failed: Some((1, "x".into())), stale: false, notes: vec!["clean".into()] };
        let b = serde_json::to_vec(&o).unwrap();
        let back: Outcome = serde_json::from_slice(&b).unwrap();
        assert_eq!(back.failed, Some((1, "x".into())));
        assert_eq!(back.notes, vec!["clean".to_string()]);
        // a report from an older helper, without notes, still reads
        let old: Outcome = serde_json::from_str(r#"{"done":2,"failed":null}"#).unwrap();
        assert!(old.notes.is_empty());
    }
}
