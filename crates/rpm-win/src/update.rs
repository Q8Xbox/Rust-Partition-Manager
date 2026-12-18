//! What updating needs from Windows: an HTTPS download (WinHTTP, so the system's TLS, proxy
//! settings and certificate checks apply), SHA-256, and an RSA signature check against a pinned
//! certificate (CNG). No extra crates, nothing listening.

use std::ffi::c_void;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::core::{HSTRING, PCWSTR, w};

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn open(h: *mut c_void, what: &str) -> Result<Handle, String> {
    if h.is_null() { Err(format!("{what}: {}", windows::core::Error::from_thread())) } else { Ok(Handle(h)) }
}

/// GET an https:// address. Refuses bodies larger than `max`, and stops when `progress`
/// (bytes so far, total when known) returns false.
pub fn https_get(url: &str, user_agent: &str, max: u64, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<Vec<u8>, String> {
    let rest = url.strip_prefix("https://").ok_or("only https addresses are fetched")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
    if host.is_empty() || host.contains([':', '@']) {
        return Err("unsupported address".into());
    }
    unsafe {
        let session = open(
            WinHttpOpen(&HSTRING::from(user_agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
            "WinHttpOpen",
        )?;
        // Resolve, connect, send, receive (milliseconds).
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000).map_err(|e| e.to_string())?;
        let connect = open(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0), "WinHttpConnect")?;
        let request = open(
            WinHttpOpenRequest(connect.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
            "WinHttpOpenRequest",
        )?;
        let headers: Vec<u16> = "Cache-Control: no-cache\r\n".encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|e| format!("cannot reach {host}: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| format!("no answer from {host}: {e}"))?;

        let number = |level: u32| -> Option<u64> {
            let mut value = 0u32;
            let mut len = 4u32;
            WinHttpQueryHeaders(request.0, level | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut value as *mut u32 as *mut c_void), &mut len, std::ptr::null_mut())
                .ok()
                .map(|_| value as u64)
        };
        let status = number(WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        if status != 200 {
            return Err(format!("{host} answered {status}"));
        }
        let total = number(WINHTTP_QUERY_CONTENT_LENGTH);
        if total.is_some_and(|t| t > max) {
            return Err("the file is larger than expected".into());
        }

        let mut body = Vec::with_capacity(total.unwrap_or(0).min(max) as usize);
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(request.0, chunk.as_mut_ptr() as *mut c_void, chunk.len() as u32, &mut read).map_err(|e| format!("the download stopped: {e}"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() as u64 > max {
                return Err("the file is larger than expected".into());
            }
            if !progress(body.len() as u64, total) {
                return Err("cancelled".into());
            }
        }
        if total.is_some_and(|t| t != body.len() as u64) {
            return Err("the download was cut short".into());
        }
        Ok(body)
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    // The SHA-256 pseudo-handle needs no setup; this cannot fail for in-memory input.
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    out
}

/// True when `signature` is an RSA PKCS#1 v1.5 SHA-256 signature of `data` by the key of the
/// DER certificate `cert`. Anything malformed is simply not a valid signature.
pub fn verify_rsa_sha256(cert: &[u8], data: &[u8], signature: &[u8]) -> bool {
    unsafe {
        let ctx = CertCreateCertificateContext(X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, cert);
        if ctx.is_null() {
            return false;
        }
        let mut key = BCRYPT_KEY_HANDLE::default();
        let imported = CryptImportPublicKeyInfoEx2(X509_ASN_ENCODING, &(*(*ctx).pCertInfo).SubjectPublicKeyInfo, CRYPT_IMPORT_PUBLIC_KEY_FLAGS(0), None, &mut key);
        let _ = CertFreeCertificateContext(Some(ctx));
        if imported.is_err() {
            return false;
        }
        let hash = sha256(data);
        let padding = BCRYPT_PKCS1_PADDING_INFO { pszAlgId: BCRYPT_SHA256_ALGORITHM };
        let status = BCryptVerifySignature(key, Some(&padding as *const _ as *const c_void), &hash, signature, BCRYPT_PAD_PKCS1);
        let _ = BCryptDestroyKey(key);
        status.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_like_everyone_else() {
        assert_eq!(rpm_core::update::to_hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn junk_is_never_a_signature() {
        assert!(!verify_rsa_sha256(b"not a certificate", b"data", &[0; 384]));
    }

    #[test]
    fn refuses_plain_http() {
        assert!(https_get("http://apps.fsworx.com/rpm/latest.json", "t", 10, &mut |_, _| true).is_err());
        assert!(https_get("https://user@host/x", "t", 10, &mut |_, _| true).is_err());
    }
}
