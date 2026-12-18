//! A network folder (`\\server\share`) connected with a user name and password for as long as
//! it is used, the way "Map network drive" does without a letter. A scheduled backup runs as
//! SYSTEM, which has no saved passwords of its own, so it connects this way before it writes.

use windows::Win32::Foundation::{ERROR_SESSION_CREDENTIAL_CONFLICT, NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::WNet::*;
use windows::core::{HSTRING, PWSTR};

/// A connection made here; it goes when this is dropped.
pub struct Share {
    root: Option<HSTRING>,
}

/// Connect to `root` (`\\server\share`) as `user`. A connection this session already has to
/// that server, under another name, is used as it is (Windows allows one per server).
pub fn connect(root: &str, user: &str, password: &str) -> Result<Share, String> {
    let mut remote: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    let res = NETRESOURCEW { dwType: RESOURCETYPE_DISK, lpRemoteName: PWSTR(remote.as_mut_ptr()), ..Default::default() };
    let r = unsafe { WNetAddConnection2W(&res, &HSTRING::from(password), &HSTRING::from(user), CONNECT_TEMPORARY) };
    if r == NO_ERROR {
        Ok(Share { root: Some(HSTRING::from(root)) })
    } else if r == ERROR_SESSION_CREDENTIAL_CONFLICT {
        Ok(Share { root: None })
    } else {
        Err(format!("{root}: {}", message(r)))
    }
}

fn message(e: WIN32_ERROR) -> String {
    windows::core::Error::from(e.to_hresult()).message().trim().to_string()
}

impl Drop for Share {
    fn drop(&mut self) {
        if let Some(root) = &self.root {
            unsafe {
                let _ = WNetCancelConnection2W(root, NET_CONNECT_FLAGS(0), true);
            }
        }
    }
}
