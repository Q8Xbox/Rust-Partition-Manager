//! What Windows 11 asks of a PC, read without administrator rights: UEFI firmware, Secure Boot,
//! TPM 2.0, memory, processor. The processor list Microsoft publishes is long and changes, so
//! the generation check here is an estimate from the model name, and says so.

use windows::Win32::System::SystemInformation::{FIRMWARE_TYPE, FirmwareTypeUefi, GetFirmwareType, GetPhysicallyInstalledSystemMemory};
use windows::Win32::System::TpmBaseServices::{TPM_DEVICE_INFO, Tbsi_GetDeviceInfo};
use winreg::RegKey;
use winreg::enums::HKEY_LOCAL_MACHINE;

#[derive(Debug, Clone, Default)]
pub struct Win11 {
    pub uefi: Option<bool>,
    pub secure_boot: Option<bool>,
    /// 2 = TPM 2.0, 1 = TPM 1.2, 0 = none found, None = could not tell.
    pub tpm: Option<u32>,
    /// Installed memory in bytes.
    pub ram: u64,
    pub cores: usize,
    pub mhz: Option<u32>,
    pub cpu: String,
    /// SSE4.2 and POPCNT: Windows 11 24H2 does not start without them.
    pub instructions: bool,
    /// Estimated from the model name; None when the name gives no clue.
    pub cpu_supported: Option<bool>,
    /// "Windows 11 Pro 24H2"
    pub os: String,
    pub build: u32,
}

fn hklm(path: &str) -> Option<RegKey> {
    RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(path).ok()
}

fn tpm_version() -> Option<u32> {
    let mut info = TPM_DEVICE_INFO::default();
    let r = unsafe { Tbsi_GetDeviceInfo(size_of::<TPM_DEVICE_INFO>() as u32, &mut info as *mut _ as *mut core::ffi::c_void) };
    match r {
        0 => Some(match info.tpmVersion {
            2 => 2,
            1 => 1,
            _ => 0,
        }),
        // TBS_E_TPM_NOT_FOUND, TBS_E_SERVICE_DISABLED
        0x8028_400F | 0x8028_4010 => Some(0),
        _ => None,
    }
}

/// Supported-generation estimate: Intel Core 8th generation and later, AMD Ryzen 2000 and later.
pub fn cpu_supported(name: &str) -> Option<bool> {
    let n = name.to_ascii_lowercase();
    if n.contains("core(tm) ultra") || n.contains("core ultra") || n.contains("ryzen ai") || n.contains("snapdragon") {
        return Some(true);
    }
    let digits_after = |key: &str| -> Option<(String, String)> {
        let i = n.find(key)? + key.len();
        let rest = &n[i..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let suffix: String = rest[digits.len()..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        (!digits.is_empty()).then_some((digits, suffix))
    };
    for key in ["i3-", "i5-", "i7-", "i9-"] {
        if let Some((d, suffix)) = digits_after(key) {
            // 10700 → 10th, 8700 → 8th, 1165G7 / 1260P (laptops) → 11th / 12th.
            let generation: u32 = if d.len() >= 5 || (d.len() == 4 && d.starts_with('1') && !suffix.is_empty() && d[..2].parse::<u32>().is_ok_and(|g| (10..=14).contains(&g))) {
                d[..2].parse().ok()?
            } else {
                d[..1].parse().ok()?
            };
            return Some(generation >= 8);
        }
    }
    for key in ["ryzen 3 ", "ryzen 5 ", "ryzen 7 ", "ryzen 9 ", "threadripper "] {
        if let Some((d, _)) = digits_after(key) {
            return Some(d.len() >= 4 && d[..1].parse::<u32>().is_ok_and(|g| g >= 2));
        }
    }
    None
}

pub fn read() -> Win11 {
    let mut w = Win11 { cores: std::thread::available_parallelism().map_or(1, |n| n.get()), ..Default::default() };
    let mut fw = FIRMWARE_TYPE::default();
    if unsafe { GetFirmwareType(&mut fw) }.is_ok() {
        w.uefi = Some(fw == FirmwareTypeUefi);
    }
    w.secure_boot = match hklm(r"SYSTEM\CurrentControlSet\Control\SecureBoot\State") {
        Some(k) => Some(k.get_value::<u32, _>("UEFISecureBootEnabled").unwrap_or(0) == 1),
        // No key at all: the firmware has no Secure Boot (legacy BIOS).
        None => (w.uefi == Some(false)).then_some(false),
    };
    w.tpm = tpm_version();
    let mut kb = 0u64;
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) }.is_ok() {
        w.ram = kb * 1024;
    }
    if let Some(k) = hklm(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") {
        w.cpu = k.get_value::<String, _>("ProcessorNameString").unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        w.mhz = k.get_value::<u32, _>("~MHz").ok();
    }
    #[cfg(target_arch = "x86_64")]
    {
        w.instructions = std::arch::is_x86_feature_detected!("sse4.2") && std::arch::is_x86_feature_detected!("popcnt");
    }
    w.cpu_supported = cpu_supported(&w.cpu);
    if let Some(k) = hklm(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") {
        w.build = k.get_value::<String, _>("CurrentBuildNumber").ok().and_then(|b| b.parse().ok()).unwrap_or(0);
        let mut name = k.get_value::<String, _>("ProductName").unwrap_or_default();
        // Windows 11 still calls itself "Windows 10" here; the build number tells them apart.
        if w.build >= 22000 {
            name = name.replace("Windows 10", "Windows 11");
        }
        let display = k.get_value::<String, _>("DisplayVersion").unwrap_or_default();
        w.os = if display.is_empty() { name } else { format!("{name} {display}") };
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_generations_are_read_from_the_name() {
        assert_eq!(cpu_supported("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz"), Some(true));
        assert_eq!(cpu_supported("Intel(R) Core(TM) i7-7700K CPU @ 4.20GHz"), Some(false));
        assert_eq!(cpu_supported("Intel(R) Core(TM) i9-13900K"), Some(true));
        assert_eq!(cpu_supported("11th Gen Intel(R) Core(TM) i7-1165G7 @ 2.80GHz"), Some(true));
        assert_eq!(cpu_supported("12th Gen Intel(R) Core(TM) i5-1240P"), Some(true));
        assert_eq!(cpu_supported("Intel(R) Core(TM) i5-4590 CPU"), Some(false));
        assert_eq!(cpu_supported("AMD Ryzen 7 5800X 8-Core Processor"), Some(true));
        assert_eq!(cpu_supported("AMD Ryzen 5 1600 Six-Core Processor"), Some(false));
        assert_eq!(cpu_supported("Intel(R) Core(TM) Ultra 7 155H"), Some(true));
        assert_eq!(cpu_supported("Intel(R) Xeon(R) CPU E5-2680 v4"), None);
    }

    #[test]
    fn reads_this_pc() {
        let w = read();
        assert!(w.ram > 0 && w.cores > 0);
        assert!(!w.cpu.is_empty());
        assert!(w.build > 0);
    }
}
