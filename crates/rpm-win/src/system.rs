//! Small things the window needs from Windows: elevation, the accent colour, the icon font,
//! the title bar colours, opening a web page, the clipboard, high contrast.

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
    pick_file(save, title, suggested, "VHDX", "vhdx", None)
}

/// An image to open, starting in `folder`. Blocking, as `pick_image`.
pub fn pick_image_in(title: &str, folder: &Path) -> Option<std::path::PathBuf> {
    pick_file(false, title, "", "VHDX", "vhdx", Some(folder))
}

/// Windows' own file dialog for an ISO file to open. Blocking, as `pick_image`.
pub fn pick_iso(title: &str) -> Option<std::path::PathBuf> {
    pick_file(false, title, "", "ISO", "iso", None)
}

fn pick_file(save: bool, title: &str, suggested: &str, kind: &str, ext: &str, folder: Option<&Path>) -> Option<std::path::PathBuf> {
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
        let (name, spec, default) = (HSTRING::from(kind), HSTRING::from(format!("*.{ext}")), HSTRING::from(ext));
        let filter = [COMDLG_FILTERSPEC { pszName: windows::core::PCWSTR(name.as_ptr()), pszSpec: windows::core::PCWSTR(spec.as_ptr()) }];
        dlg.SetFileTypes(&filter).ok()?;
        dlg.SetDefaultExtension(&default).ok()?;
        dlg.SetTitle(&HSTRING::from(title)).ok()?;
        if save && !suggested.is_empty() {
            dlg.SetFileName(&HSTRING::from(suggested)).ok()?;
        }
        if let Some(item) = folder.and_then(|f| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(f.as_os_str()), None).ok()) {
            let _ = dlg.SetFolder(&item);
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

/// Windows' own folder picker. Blocking: call it from a thread of its own.
pub fn pick_folder(title: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::UI::Shell::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dlg.SetTitle(&HSTRING::from(title)).ok()?;
        dlg.SetOptions(dlg.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST).ok()?;
        let owner = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        dlg.Show(Some(owner)).ok()?;
        let path = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(std::path::PathBuf::from)
    }
}

/// Windows' "Animation effects" setting (Settings, Accessibility, Visual effects).
pub fn animations_on() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = windows::core::BOOL(1);
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok();
    !ok || on.as_bool()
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

/// Put `text` on the clipboard (as Unicode text).
pub fn copy_text(text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::HANDLE as H;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // another program may hold the clipboard for a moment
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if !opened {
            return Err("the clipboard is in use by another program".into());
        }
        let r = (|| {
            EmptyClipboard().map_err(|e| e.to_string())?;
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|e| e.to_string())?;
            let p = GlobalLock(mem) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(mem));
                return Err("out of memory".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
            let _ = GlobalUnlock(mem);
            // the clipboard owns the memory from here on
            if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(H(mem.0))) {
                let _ = GlobalFree(Some(mem));
                return Err(e.to_string());
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        r
    }
}

/// Windows' high contrast colours, when high contrast is on (0xRRGGBB):
/// [window, window text, highlight, highlight text, disabled text, link, button face, button text].
pub fn high_contrast() -> Option<[u32; 8]> {
    use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some(&mut hc as *mut _ as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok();
    if !ok || (hc.dwFlags & HCF_HIGHCONTRASTON).0 == 0 {
        return None;
    }
    // GetSysColor gives 0x00BBGGRR
    let rgb = |i| {
        let c = unsafe { GetSysColor(i) };
        ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff)
    };
    Some([COLOR_WINDOW, COLOR_WINDOWTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_GRAYTEXT, COLOR_HOTLIGHT, COLOR_BTNFACE, COLOR_BTNTEXT].map(rgb))
}

/// Encrypt with Windows' DPAPI: for this user only, or (`machine`) for any account on this PC,
/// which the file it is kept in must then keep private.
pub fn protect(data: &[u8], machine: bool) -> Result<Vec<u8>, String> {
    use windows::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let flags = CRYPTPROTECT_UI_FORBIDDEN | if machine { CRYPTPROTECT_LOCAL_MACHINE } else { 0 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&input, w!("Rust Partition Manager"), None, None, None, flags, &mut out).map_err(|e| e.message())?;
        Ok(take_blob(out))
    }
}

/// Decrypt what `protect` made (on this PC; by this user, unless it was for the machine).
pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).map_err(|e| e.message())?;
        Ok(take_blob(out))
    }
}

unsafe fn take_blob(b: windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(b.pbData, b.cbData as usize).to_vec();
        // the plain text is cleared before its memory goes back
        std::ptr::write_bytes(b.pbData, 0, b.cbData as usize);
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(b.pbData as _)));
        v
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

    #[test]
    fn protected_text_reads_back_only_through_dpapi() {
        for machine in [false, true] {
            let blob = protect(b"secret 123", machine).unwrap();
            assert!(!blob.windows(6).any(|w| w == b"secret"));
            assert_eq!(unprotect(&blob).unwrap(), b"secret 123");
        }
        assert!(unprotect(b"not a blob").is_err());
    }
}
