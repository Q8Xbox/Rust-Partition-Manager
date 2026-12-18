//! Command line, for scripts and for checking a release before it is published.
//!   rpm list                 the disks as JSON (read-only)
//!   rpm plan <file.json>     check a plan (a JSON list of operations) against the disks; nothing runs
//!   rpm update verify <dir>  check a release folder exactly as the program would before installing it
//!   rpm version

use std::io::Write;
use std::process::ExitCode;

pub fn run(args: &[String]) -> ExitCode {
    rpm_win::system::attach_console();
    let mut out = std::io::stdout();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["list"] => {
            let (disks, elsewhere) = rpm_win::disks::read();
            let v = serde_json::json!({ "disks": disks, "other_letters": elsewhere });
            let _ = writeln!(out, "{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            ExitCode::SUCCESS
        }
        ["plan", file] => {
            let plan: Vec<rpm_core::ops::Op> = match std::fs::read(file).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
                Ok(p) => p,
                Err(e) => {
                    let _ = writeln!(out, "cannot read the plan: {e}");
                    return ExitCode::from(4);
                }
            };
            let (disks, elsewhere) = rpm_win::disks::read();
            match rpm_core::ops::simulate(&disks, &elsewhere, &plan) {
                Ok(_) => {
                    for op in &plan {
                        let _ = writeln!(out, "ok  {}", crate::text::op_title(&disks, op));
                    }
                    ExitCode::SUCCESS
                }
                Err((i, e)) => {
                    let _ = writeln!(out, "operation {} refused: {}", i + 1, crate::text::op_error(&e));
                    ExitCode::from(3)
                }
            }
        }
        ["update", "verify", dir] => match crate::update::read_local(std::path::Path::new(dir)) {
            Ok((offer, _)) => {
                let _ = writeln!(out, "release {} verified ({} bytes)", offer.manifest.version, offer.manifest.file.size);
                ExitCode::SUCCESS
            }
            Err(e) => {
                let _ = writeln!(out, "release refused: {e}");
                ExitCode::FAILURE
            }
        },
        ["version"] | ["--version"] => {
            let _ = writeln!(out, "Rust Partition Manager {}", crate::update::CURRENT);
            ExitCode::SUCCESS
        }
        _ => {
            let _ = writeln!(out, "usage: rpm [list | plan <file.json> | update verify <dir> | version]");
            ExitCode::from(4)
        }
    }
}
