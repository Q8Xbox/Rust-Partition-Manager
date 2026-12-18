//! Open a backup image to take files from it, without restoring it:
//!   rpm.exe --mount <image> <state file> <window pid> [job id]   (elevated)
//! The helper attaches a temporary image of changes over the backup (in %TEMP%), so nothing
//! Windows writes while the volumes are mounted reaches the backup, and gives its volumes drive
//! letters. It writes the letters to the state file, then waits: when the window deletes that
//! file, or the window is gone, the temporary image is detached and deleted.
//!
//! A job id lets an image in that job's network folder be reached with the job's password.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::{Deserialize, Serialize};

/// What the helper says: the drive letters ("EF"), or why it could not open the image.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub letters: String,
    pub error: String,
}

/// Where the window and the helper meet.
pub fn state_path() -> PathBuf {
    crate::data_dir().join("open-image.json")
}

pub fn read(path: &Path) -> Option<State> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

fn write(path: &Path, s: &State) {
    if let Ok(b) = serde_json::to_vec(s) {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// The temporary image for a window's process.
fn child_path(pid: u32) -> PathBuf {
    std::env::temp_dir().join(format!("RustPartitionManager open {pid}.vhdx"))
}

/// `--mount`: 0 done, 2 the image could not be opened, 4 bad input, 5 not elevated.
pub fn helper(args: &[String]) -> ExitCode {
    if !rpm_win::system::is_elevated() {
        return ExitCode::from(5);
    }
    let (Some(image), Some(state), Some(pid)) = (args.first(), args.get(1).map(PathBuf::from), args.get(2).and_then(|p| p.parse::<u32>().ok())) else {
        return ExitCode::from(4);
    };
    if rpm_core::ops::image_place(image).is_err() || !state.is_absolute() || state.extension().is_none_or(|e| e != "json") {
        return ExitCode::from(4);
    }
    let fail = |e: String| {
        write(&state, &State { letters: String::new(), error: e });
        ExitCode::from(2)
    };
    // the job's network folder, connected with its password while the image is open
    let _share = match args.get(3) {
        Some(id) => match crate::backup::connect_for_image(id, image) {
            Ok(s) => s,
            Err(e) => return fail(e),
        },
        None => None,
    };
    let child = child_path(pid);
    let child_text = child.display().to_string();
    if child.exists() {
        // left from a window that ended without closing it
        let _ = rpm_win::storage::run(&rpm_core::script::image_detach(&child_text, true));
    }
    let letters = match rpm_win::storage::run(&rpm_core::script::image_open(&child_text, image)) {
        Ok(out) => out.lines().rev().find_map(|l| l.trim().strip_prefix("RESULT=")).unwrap_or("").trim().to_string(),
        Err(e) => {
            let _ = rpm_win::storage::run(&rpm_core::script::image_detach(&child_text, true));
            let _ = std::fs::remove_file(&child);
            return fail(e);
        }
    };
    rpm_win::log::line(&format!("the image {image} is open for its files at {letters:?}"));
    write(&state, &State { letters, error: String::new() });
    while state.exists() && rpm_win::system::process_alive(pid) {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // a file still open in Explorer can hold it a moment
    for _ in 0..5 {
        if rpm_win::storage::run(&rpm_core::script::image_detach(&child_text, true)).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    let _ = std::fs::remove_file(&state);
    ExitCode::SUCCESS
}

/// Start the helper (one prompt). Blocking until the image is closed: call it from a thread.
/// Ok(()) when it ended normally; the state file says what happened before that.
pub fn open(image: &str, job: Option<&str>) -> Result<(), String> {
    let state = state_path();
    let _ = std::fs::create_dir_all(crate::data_dir());
    let _ = std::fs::remove_file(&state);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut args = format!("--mount \"{image}\" \"{}\" {}", state.display(), std::process::id());
    if let Some(id) = job {
        args.push_str(&format!(" {id}"));
    }
    match rpm_win::system::run_elevated(&exe, &args) {
        Ok(0) | Ok(2) => Ok(()),
        Ok(c) => Err(format!("the helper ended with code {c}")),
        Err(rpm_win::system::ElevateError::Refused) => Err(l!("رُفض إذن المسؤول، فلم تُفتح الصورة.", "Administrator permission was refused, so the image wasn't opened.").into()),
        Err(rpm_win::system::ElevateError::Failed(m)) => Err(m),
    }
}

/// Close the open image: the helper sees its state file go.
pub fn close() {
    let _ = std::fs::remove_file(state_path());
}
