//! The apply log: one text file per apply, with every command run, how long each step took, and
//! every error, to attach when asking for support. The elevated helper opens it before the first
//! change and closes it after the last; the disk engine and the script runner write to it while
//! it is open, and to nothing while it is closed.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

static SINK: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// The longest command output kept in the log (the start of it).
const OUTPUT_LIMIT: usize = 6000;

/// Start writing to `path` (created, with its folder; an existing file is replaced).
pub fn open(path: &Path) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    Ok(())
}

/// Stop writing; later lines are dropped.
pub fn close() {
    if let Some(mut f) = SINK.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = f.flush();
    }
}

pub fn is_open() -> bool {
    SINK.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// One entry, stamped with the local time. Text over several lines is indented under it.
pub fn line(text: &str) {
    let mut sink = SINK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(f) = sink.as_mut() else { return };
    let mut out = format!("[{}] ", now());
    for (i, l) in text.trim_end().lines().enumerate() {
        if i > 0 {
            out.push_str("\r\n                          ");
        }
        out.push_str(l.trim_end());
    }
    out.push_str("\r\n");
    let _ = f.write_all(out.as_bytes());
    let _ = f.flush();
}

/// A command's output, cut to a length a person can read.
pub fn output(label: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let cut = if text.len() > OUTPUT_LIMIT {
        let mut end = OUTPUT_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n… ({} more bytes)", &text[..end], text.len() - end)
    } else {
        text.to_string()
    };
    line(&format!("{label}:\n{cut}"));
}

/// The local date and time, "2026-12-18 14:03:22.123".
pub fn now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)
}

/// The local date and time for a file name, "20261218-140322".
pub fn file_stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// The local date and time for a backup image's name, "2026-12-20 0300" (it sorts by date).
pub fn image_stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

/// Which Windows this is, "Windows 25H2, build 26300.1234".
pub fn windows_version() -> String {
    let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let Ok(k) = key else { return "Windows (version unknown)".into() };
    let display: String = k.get_value("DisplayVersion").unwrap_or_default();
    let build: String = k.get_value("CurrentBuildNumber").unwrap_or_default();
    let ubr: u32 = k.get_value("UBR").unwrap_or(0);
    format!("Windows {display}, build {build}.{ubr}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_stamped_and_dropped_when_closed() {
        let p = std::env::temp_dir().join(format!("rpm-log-{}.log", std::process::id()));
        line("before: dropped");
        open(&p).unwrap();
        assert!(is_open());
        line("first\nsecond");
        output("out", &"x".repeat(OUTPUT_LIMIT + 10));
        close();
        line("after: dropped");
        let text = std::fs::read_to_string(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert!(text.starts_with('[') && text.contains("] first\r\n"));
        assert!(text.contains("  second\r\n"));
        assert!(text.contains("(10 more bytes)"));
        assert!(!text.contains("dropped"));
        assert_eq!(now().len(), 23);
        assert_eq!(file_stamp().len(), 15);
        assert!(windows_version().contains("build "));
    }
}
