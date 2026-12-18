//! Small things the window needs from Windows: elevation, the accent colour, the icon font,
//! the title bar colours, opening a web page.

use std::ffi::c_void;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, w};

/// True when this process runs with administrator rights.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut c_void), size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

/// Why an elevated start did not produce an exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevateError {
    /// The user chose "No" in the permission prompt.
    Refused,
    Failed(String),
}

/// Run `exe args` through the UAC prompt, hidden, and wait for it to finish. Returns its exit code.
pub fn run_elevated(exe: &Path, args: &str) -> Result<u32, ElevateError> {
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            // ERROR_CANCELLED
            return Err(if e.code().0 as u32 == 0x800704C7 { ElevateError::Refused } else { ElevateError::Failed(e.message()) });
        }
        if info.hProcess.is_invalid() {
            return Err(ElevateError::Failed("no process".into()));
        }
        let waited = WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let got = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 || got.is_err() {
            return Err(ElevateError::Failed("lost track of the helper".into()));
        }
        Ok(code)
    }
}

/// Open an https:// page in the default browser.
pub fn open_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("only https addresses are opened".into());
    }
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize > 32 { Ok(()) } else { Err(format!("could not open the browser ({})", r.0 as isize)) }
}

/// Open Windows' own Disk Management, for what this program does not do.
/// True while process `pid` is running (an elevated helper uses it to stop when its window has gone).
pub fn process_alive(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let running = WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        running
    }
}

/// Show a file or folder in File Explorer (a file is selected inside its folder).
pub fn show_in_explorer(path: &Path) {
    let windir = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    let mut cmd = std::process::Command::new(windir.join("explorer.exe"));
    if path.is_file() {
        cmd.arg(format!("/select,{}", path.display()));
    } else {
        cmd.arg(path);
    }
    let _ = cmd.spawn();
}

pub fn open_disk_management() {
    let _ = unsafe { ShellExecuteW(None, w!("open"), w!("diskmgmt.msc"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
}

/// The user's accent colours from the registry (AccentPalette: 7 shades, light to dark).
pub fn accent_palette() -> Option<[u32; 7]> {
    let key = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent").ok()?;
    let b: Vec<u8> = key.get_raw_value("AccentPalette").ok()?.bytes.to_vec();
    if b.len() < 28 {
        return None;
    }
    let mut out = [0u32; 7];
    for (i, c) in b.as_chunks::<4>().0.iter().take(7).enumerate() {
        out[i] = (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
    }
    Some(out)
}

/// Segoe Fluent Icons ships with Windows 11; Windows 10 has Segoe MDL2 Assets with the same code points.
pub fn icon_font() -> &'static str {
    let windir = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    if windir.join("Fonts").join("SegoeIcons.ttf").exists() { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" }
}

/// Whether Windows apps are set to dark mode.
pub fn prefers_dark() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|v| v == 0)
        .unwrap_or(false)
}

fn colorref(rgb: u32) -> u32 {
    (rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16) & 0xFF
}

/// Paint the system title bar in the app's colours (Windows 11; ignored on older systems).
pub fn style_title_bar(hwnd: isize, dark: bool, caption_rgb: u32, text_rgb: u32, border_rgb: u32) {
    let h = HWND(hwnd as *mut c_void);
    let dark = dark as i32;
    let (caption, text, border) = (colorref(caption_rgb), colorref(text_rgb), colorref(border_rgb));
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &caption as *const _ as *const c_void, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_TEXT_COLOR, &text as *const _ as *const c_void, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &border as *const _ as *const c_void, 4);
    }
}

/// Local hour of day, 0–23.
pub fn local_hour() -> u32 {
    unsafe { windows::Win32::System::SystemInformation::GetLocalTime().wHour as u32 }
}

/// Write command-line output to the console the program was started from, if any.
pub fn attach_console() {
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
}

/// Windows' own file dialog for a VHDX image: where to save one (`save`), or which to open.
/// Blocking: call it from a thread of its own (it sets that thread up for COM). The dialog
/// belongs to the window in front, so it stays on top of it.
pub fn pick_image(save: bool, title: &str, suggested: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::*;
    use windows::core::Interface;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dlg: IFileDialog = if save {
            CoCreateInstance::<_, IFileSaveDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?.cast().ok()?
        } else {
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?.cast().ok()?
        };
        let filter = [COMDLG_FILTERSPEC { pszName: w!("VHDX"), pszSpec: w!("*.vhdx") }];
        dlg.SetFileTypes(&filter).ok()?;
        dlg.SetDefaultExtension(w!("vhdx")).ok()?;
        dlg.SetTitle(&HSTRING::from(title)).ok()?;
        if save && !suggested.is_empty() {
            dlg.SetFileName(&HSTRING::from(suggested)).ok()?;
        }
        let must = if save { FOS_NOREADONLYRETURN } else { FOS_FILEMUSTEXIST };
        dlg.SetOptions(dlg.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | must).ok()?;
        let owner = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        dlg.Show(Some(owner)).ok()?;
        let path = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(std::path::PathBuf::from)
    }
}

/// The disk size an image file holds (no administrator rights needed).
pub fn image_size(path: &Path) -> Result<u64, String> {
    use windows::Win32::Storage::Vhd::*;
    unsafe {
        let kind = VIRTUAL_STORAGE_TYPE { DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN, VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_UNKNOWN };
        let mut h = windows::Win32::Foundation::HANDLE::default();
        let mut params = OPEN_VIRTUAL_DISK_PARAMETERS { Version: OPEN_VIRTUAL_DISK_VERSION_2, ..Default::default() };
        params.Anonymous.Version2.GetInfoOnly = true.into();
        OpenVirtualDisk(&kind, &HSTRING::from(path.as_os_str()), VIRTUAL_DISK_ACCESS_NONE, OPEN_VIRTUAL_DISK_FLAG_NONE, Some(&params), &mut h)
            .ok()
            .map_err(|e| e.message())?;
        let mut info = GET_VIRTUAL_DISK_INFO { Version: GET_VIRTUAL_DISK_INFO_SIZE, ..Default::default() };
        let mut len = size_of::<GET_VIRTUAL_DISK_INFO>() as u32;
        let r = GetVirtualDiskInformation(h, &mut len, &mut info, None).ok().map_err(|e| e.message());
        let _ = windows::Win32::Foundation::CloseHandle(h);
        r?;
        Ok(info.Anonymous.Size.VirtualSize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_swap_to_colorref() {
        assert_eq!(colorref(0x112233), 0x332211);
    }

    #[test]
    fn only_https_is_opened() {
        assert!(open_url("file:///C:/Windows").is_err());
    }
}
