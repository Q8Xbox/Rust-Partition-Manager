//! Crash reports, kept on this PC only. If any part of the program panics (the window or one of
//! its elevated helpers), a short report is written to RustPartitionManager\crashes before it
//! closes: the version, Windows version, what broke and where. Nothing is sent anywhere. The next
//! time the window opens it offers the report, with a button that copies it for a GitHub issue.

use std::path::{Path, PathBuf};
use std::time::Instant;

/// How many reports are kept (the oldest go first).
const KEEP: usize = 20;
/// The newest report the window has already offered.
const SHOWN: &str = "shown.txt";
pub const ISSUE_URL: &str = "https://github.com/Q8Xbox/Rust-Partition-Manager/issues/new?template=bug_report.yml";

pub fn dir(data: &Path) -> PathBuf {
    data.join("crashes")
}

/// Write a report whenever this process panics. `role` says which part of the program it is.
pub fn install(role: &'static str) {
    let started = Instant::now();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".into());
        let at = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let text = report(role, &message, &at, &thread, started.elapsed().as_secs(), &rpm_win::log::now(), &rpm_win::log::windows_version());
        if rpm_win::log::is_open() {
            rpm_win::log::line(&format!("the program stopped unexpectedly:\n{text}"));
        }
        let _ = save(&crate::data_dir(), &text);
        previous(info);
    }));
}

/// The report's text. Paths under the user's profile lose the user's folder name.
fn report(role: &str, message: &str, at: &str, thread: &str, secs: u64, time: &str, windows: &str) -> String {
    let text = format!(
        "Rust Partition Manager {}\n{windows}\nPart: {role}\nTime: {time} (after {secs} s)\nThread: {thread}\nPanic: {message}\nAt: {at}\n",
        env!("CARGO_PKG_VERSION")
    );
    match std::env::var("USERPROFILE") {
        Ok(home) if home.len() > 3 => replace_ignoring_case(&text, &home, "%USERPROFILE%"),
        _ => text,
    }
}

fn replace_ignoring_case(text: &str, what: &str, with: &str) -> String {
    let (lower, needle) = (text.to_lowercase(), what.to_lowercase());
    // lowercasing can change byte lengths outside ASCII: then leave the text as it is
    if lower.len() != text.len() {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = 0;
    for (i, _) in lower.match_indices(&needle) {
        out.push_str(&text[rest..i]);
        out.push_str(with);
        rest = i + needle.len();
    }
    out.push_str(&text[rest..]);
    out
}

fn save(data: &Path, text: &str) -> std::io::Result<String> {
    let dir = dir(data);
    std::fs::create_dir_all(&dir)?;
    let name = format!("crash-{}-{}.txt", rpm_win::log::file_stamp(), std::process::id());
    std::fs::write(dir.join(&name), text)?;
    crate::tables::prune_matching(&dir, "crash-", KEEP);
    Ok(name)
}

/// The newest report: (file name, text).
pub fn newest(data: &Path) -> Option<(String, String)> {
    let mut names: Vec<String> = std::fs::read_dir(dir(data))
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("crash-") && n.ends_with(".txt"))
        .collect();
    names.sort();
    let name = names.pop()?;
    let text = std::fs::read_to_string(dir(data).join(&name)).ok()?;
    Some((name, text))
}

/// The newest report, if the window hasn't offered it yet.
pub fn unseen(data: &Path) -> Option<(String, String)> {
    let (name, text) = newest(data)?;
    let shown = std::fs::read_to_string(dir(data).join(SHOWN)).unwrap_or_default();
    (shown.trim() != name).then_some((name, text))
}

/// Don't offer this report again on start-up (it stays in the folder and in About).
pub fn mark_shown(data: &Path, name: &str) {
    let _ = std::fs::write(dir(data).join(SHOWN), name);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_hide_the_user_folder() {
        let home = std::env::var("USERPROFILE").unwrap();
        let t = report("window", &format!("cannot open {}\\Documents\\x.vhdx", home.to_uppercase()), "src\\ui.rs:1:2", "main", 5, "2026-12-18 14:00:00.000", "Windows 25H2");
        assert!(t.contains("Panic: cannot open %USERPROFILE%\\Documents\\x.vhdx"), "{t}");
        assert!(t.contains(env!("CARGO_PKG_VERSION")) && t.contains("Part: window") && t.contains("At: src\\ui.rs:1:2"));
    }

    #[test]
    fn the_newest_report_is_offered_once() {
        let data = std::env::temp_dir().join(format!("rpm-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        assert!(unseen(&data).is_none());
        std::fs::create_dir_all(dir(&data)).unwrap();
        std::fs::write(dir(&data).join("crash-20261218-100000-1.txt"), "old").unwrap();
        std::fs::write(dir(&data).join("crash-20261218-120000-2.txt"), "new").unwrap();
        let (name, text) = unseen(&data).unwrap();
        assert_eq!((name.as_str(), text.as_str()), ("crash-20261218-120000-2.txt", "new"));
        mark_shown(&data, &name);
        assert!(unseen(&data).is_none());
        assert_eq!(newest(&data).unwrap().1, "new");
        let _ = std::fs::remove_dir_all(&data);
    }
}
