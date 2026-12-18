//! Changing disks through Windows' Storage module (the engine behind Disk Management), and
//! reading what only it knows: how far a partition can shrink, and each disk's health.
//! Scripts come from rpm_core::script; this module only runs them.

use rpm_core::ops::{ConvertRoute, Op, Target};
use rpm_core::script;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows PowerShell by full path, so nothing earlier on PATH can stand in for it.
fn powershell() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// Run a script with no window and return its standard output; standard error becomes the error.
/// The script travels as -EncodedCommand (UTF-16LE base64), so no quoting can break it.
pub fn run(script: &str) -> Result<String, String> {
    let started = std::time::Instant::now();
    crate::log::line(&format!("PowerShell:\n{script}"));
    let result = run_inner(script);
    let secs = started.elapsed().as_secs_f64();
    match &result {
        Ok(out) => {
            crate::log::output("output", out);
            crate::log::line(&format!("PowerShell finished in {secs:.1} s"));
        }
        Err(e) => crate::log::line(&format!("PowerShell failed after {secs:.1} s: {e}")),
    }
    result
}

fn run_inner(script: &str) -> Result<String, String> {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut child = Command::new(powershell())
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &base64(&utf16)])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("PowerShell could not start: {e}"))?;
    let mut err = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = err.read_to_end(&mut s);
        s
    });
    let mut out = Vec::new();
    let _ = child.stdout.take().unwrap().read_to_end(&mut out);
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = reader.join().unwrap_or_default();
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if status.success() {
        Ok(text(&out))
    } else {
        let e = text(&err);
        Err(if e.is_empty() { format!("PowerShell ended with code {}", status.code().unwrap_or(-1)) } else { clean_error(&e) })
    }
}

/// PowerShell wraps an error in CLIXML when stderr is redirected; keep only the message.
fn clean_error(e: &str) -> String {
    if !e.starts_with("#< CLIXML") {
        return e.lines().next().unwrap_or(e).trim().to_string();
    }
    let mut msgs = Vec::new();
    let mut rest = e;
    while let Some(i) = rest.find("<S S=\"Error\">") {
        rest = &rest[i + 13..];
        let end = rest.find("</S>").unwrap_or(rest.len());
        let m = rest[..end].replace("_x000D__x000A_", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&").replace("&quot;", "\"");
        msgs.push(m.trim().to_string());
        rest = &rest[end..];
    }
    let joined = msgs.join(" ");
    let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() { "PowerShell reported an error".into() } else { joined }
}

/// Carry out one operation (needs administrator rights). Returns what it reported (a check's
/// verdict, from a script's `RESULT=` line), or an empty string. Operations on sectors and tables
/// go to the disk engine (`raw`), with `progress` called as their data are copied.
pub fn execute(op: &Op, progress: &mut dyn FnMut(u64, u64)) -> Result<String, String> {
    if let Op::ConvertStyle { disk, style } = op {
        let (disks, _) = crate::disks::read();
        let d = disks.iter().find(|d| d.number == *disk).ok_or("the disk is gone")?;
        return match rpm_core::ops::convert_route(d, *style) {
            Ok(ConvertRoute::Keep) => crate::raw::execute(op, progress),
            Ok(ConvertRoute::Mbr2Gpt) => run(&script::mbr2gpt(*disk)).map(|out| result_line(&out)),
            _ => run(&script::script(op)).map(|out| result_line(&out)),
        };
    }
    if op.raw() {
        return crate::raw::execute(op, progress);
    }
    run(&script::script(op)).map(|out| result_line(&out))
}

fn result_line(out: &str) -> String {
    out.lines().rev().find_map(|l| l.trim().strip_prefix("RESULT=")).unwrap_or_default().to_string()
}

/// (smallest, largest) size Windows allows for a partition, from Get-PartitionSupportedSize.
pub fn supported_size(at: &Target) -> Result<(u64, u64), String> {
    let out = run(&script::supported_size(at))?;
    let mut it = out.split_whitespace().map(|n| n.parse::<u64>());
    match (it.next(), it.next()) {
        (Some(Ok(min)), Some(Ok(max))) if min <= max => Ok((min, max)),
        _ => Err(format!("unexpected answer: {out}")),
    }
}

/// Health of one physical disk, as Windows reports it. Missing figures stay None.
#[derive(Debug, Clone, Default)]
pub struct Health {
    pub disk: Option<u32>,
    pub name: String,
    pub media: String,
    pub bus: String,
    pub status: String,
    pub operational: String,
    pub size: u64,
    pub firmware: String,
    pub temperature: Option<u64>,
    pub temperature_max: Option<u64>,
    pub wear: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub read_errors: Option<u64>,
    pub write_errors: Option<u64>,
    pub start_stop: Option<u64>,
}

pub fn health() -> Result<Vec<Health>, String> {
    parse_health(&run(script::HEALTH)?)
}

fn parse_health(json: &str) -> Result<Vec<Health>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("health: {e}"))?;
    let list = match v {
        serde_json::Value::Array(a) => a,
        o @ serde_json::Value::Object(_) => vec![o],
        _ => Vec::new(),
    };
    let s = |o: &serde_json::Value, k: &str| o.get(k).and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
    let n = |o: &serde_json::Value, k: &str| o.get(k).and_then(|v| v.as_u64());
    Ok(list
        .iter()
        .map(|o| Health {
            disk: s(o, "DeviceId").parse().ok(),
            name: s(o, "FriendlyName"),
            media: s(o, "MediaType"),
            bus: s(o, "BusType"),
            status: s(o, "Health"),
            operational: s(o, "Operational"),
            size: n(o, "Size").unwrap_or(0),
            firmware: s(o, "Firmware"),
            // 0 °C means "not reported", not a frozen disk.
            temperature: n(o, "Temperature").filter(|&t| t > 0),
            temperature_max: n(o, "TemperatureMax").filter(|&t| t > 0),
            wear: n(o, "Wear"),
            power_on_hours: n(o, "PowerOnHours"),
            read_errors: n(o, "ReadErrors"),
            write_errors: n(o, "WriteErrors"),
            start_stop: n(o, "StartStop"),
        })
        .collect())
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_core_decoder() {
        for s in ["", "M", "Ma", "Man", "مدير الأقسام"] {
            let enc = base64(s.as_bytes());
            if !s.is_empty() {
                assert_eq!(rpm_core::update::base64_decode(&enc).unwrap(), s.as_bytes());
            }
        }
        assert_eq!(base64(b"Man"), "TWFu");
    }

    #[test]
    fn errors_lose_their_clixml_wrapping() {
        let e = "#< CLIXML\r\n<Objs Version=\"1.1.0.1\"><S S=\"Error\">Size Not Supported_x000D__x000A_</S></Objs>";
        assert_eq!(clean_error(e), "Size Not Supported");
        assert_eq!(clean_error("plain\nsecond"), "plain");
    }

    #[test]
    fn health_reads_one_or_many() {
        let one = r#"{"DeviceId":"0","FriendlyName":"Disk","MediaType":"SSD","Health":"Healthy","Size":512,"Temperature":0,"Wear":3}"#;
        let h = parse_health(one).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].disk, Some(0));
        assert_eq!(h[0].temperature, None);
        assert_eq!(h[0].wear, Some(3));
        let many = format!("[{one},{one}]");
        assert_eq!(parse_health(&many).unwrap().len(), 2);
    }

    #[test]
    fn results_come_from_the_last_result_line() {
        assert_eq!(result_line("noise\nRESULT=clean\n"), "clean");
        assert_eq!(result_line("nothing here"), "");
    }

    #[test]
    fn runs_a_script() {
        assert_eq!(run("Write-Output 'ok'").unwrap(), "ok");
        assert!(run("[Console]::Error.WriteLine('boom'); exit 3").unwrap_err().contains("boom"));
    }
}
