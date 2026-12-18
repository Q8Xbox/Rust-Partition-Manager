//! A notification in the taskbar's corner, from a program with no window: an icon is added
//! with its message, then taken away once the message has been seen, clicked or closed.
//! Windows 10 and 11 show it as one of their own notifications.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CALLBACK: u32 = WM_APP + 1;
static CLICKED: AtomicBool = AtomicBool::new(false);

extern "system" fn on_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            CALLBACK => {
                // version 4: the event is in the low word
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == NIN_BALLOONUSERCLICK || event == WM_LBUTTONUP || event == NIN_SELECT {
                    CLICKED.store(true, Ordering::SeqCst);
                    PostQuitMessage(0);
                } else if event == NIN_BALLOONTIMEOUT || event == NIN_BALLOONHIDE {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn copy_into(dst: &mut [u16], text: &str) {
    let src: Vec<u16> = text.encode_utf16().take(dst.len() - 1).collect();
    dst[..src.len()].copy_from_slice(&src);
    dst[src.len()] = 0;
}

/// Show an error notification and wait until it is gone (a minute at most). True when it was
/// clicked.
pub fn error(title: &str, text: &str) -> bool {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return false };
        let class = WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: module.into(), lpszClassName: w!("RpmNotify"), ..Default::default() };
        RegisterClassW(&class);
        let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RpmNotify"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(module.into()), None) else {
            return false;
        };
        // the program's own icon (resource 1)
        let icon = LoadIconW(Some(module.into()), PCWSTR(1 as _)).or_else(|_| LoadIconW(None, IDI_ERROR)).unwrap_or_default();
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO,
            uCallbackMessage: CALLBACK,
            hIcon: icon,
            dwInfoFlags: NIIF_ERROR,
            ..Default::default()
        };
        copy_into(&mut data.szTip, title);
        copy_into(&mut data.szInfoTitle, title);
        copy_into(&mut data.szInfo, text);
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            let _ = DestroyWindow(hwnd);
            return false;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        SetTimer(Some(hwnd), 1, 60_000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        let _ = DestroyWindow(hwnd);
        CLICKED.load(Ordering::SeqCst)
    }
}
