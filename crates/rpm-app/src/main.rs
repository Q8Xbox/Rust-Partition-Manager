#![windows_subsystem = "windows"]

//! Rust Partition Manager — مدير الأقسام. One executable, four roles:
//!   rpm.exe                                  the window (runs as the signed-in user)
//!   rpm.exe list | update verify <dir> | …   command line
//!   rpm.exe --apply <plan> <result>          elevated helper that changes the disks
//!   rpm.exe --install-update <m> <sig> <f>   elevated helper that installs a verified update
//!   rpm.exe --surface <disk> <report>        elevated helper that reads a disk for bad sectors
//!   rpm.exe --recover <disk> <quick|deep> <report>  elevated helper that looks for lost partitions
//!   rpm.exe --backup <job> | --backups <jobs> | --notify   scheduled backups (see backup.rs)
//!   rpm.exe --mount <image> <state> <pid> [job]   elevated helper that opens an image's files

// First, so l! and lf! are in scope in every module below.
#[macro_use]
mod lang;

mod apply;
mod alerts;
mod backup;
mod crash;
mod mount;
mod tables;
mod cli;
mod space;
mod recover;
mod surface;
mod text;
mod ui;
mod update;
mod usb;
#[cfg(test)]
mod vhdx_tests;

use std::process::ExitCode;

/// Name of the data folder under %LOCALAPPDATA%.
pub const DATA_FOLDER: &str = "RustPartitionManager";

/// Settings, history and staged updates: %LOCALAPPDATA%\RustPartitionManager.
pub fn data_dir() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(DATA_FOLDER)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    lang::load();
    crash::install(match args.first().map(String::as_str) {
        None => "window",
        Some("--apply") => "apply helper",
        Some("--surface") => "surface test helper",
        Some("--recover") => "partition search helper",
        Some("--install-update") => "update installer",
        Some("--backup") => "scheduled backup",
        Some("--usb") => "USB installer helper",
        Some("--backups") => "backup schedule helper",
        Some("--notify") => "backup notification",
        Some("--mount") => "image files helper",
        Some("--tools") => "window",
        Some("--test-panic") => "test",
        Some(_) => "command line",
    });
    match args.first().map(String::as_str) {
        Some("--apply") => apply::helper(&args[1..]),
        Some("--surface") => surface::helper(&args[1..]),
        Some("--recover") => recover::helper(&args[1..]),
        Some("--backup") => backup::run_helper(&args[1..]),
        Some("--usb") => usb::helper(&args[1..]),
        Some("--backups") => backup::save_helper(&args[1..]),
        Some("--notify") => backup::notify_helper(),
        Some("--mount") => mount::helper(&args[1..]),
        Some("--tools") => ui::run(Some("tools")),
        Some("--install-update") => match (args.get(1), args.get(2), args.get(3)) {
            (Some(raw), Some(sig), Some(file)) => match update::install_verified(raw, sig, std::path::Path::new(file)) {
                Ok(_) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            },
            _ => ExitCode::from(4),
        },
        // test of the crash report (debug builds only)
        #[cfg(debug_assertions)]
        Some("--test-panic") => panic!("a test of the crash report"),
        #[cfg(feature = "shots")]
        Some("--shots") => ui::shots(std::path::Path::new(args.get(1).map(String::as_str).unwrap_or("shots")), args.get(2).map(String::as_str) == Some("en")),
        Some(_) => cli::run(&args),
        None => ui::run(None),
    }
}
