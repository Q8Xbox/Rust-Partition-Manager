//! The update feed: what a release manifest may say, and how versions compare.
//!
//! A release is two files beside each other on the update site:
//!   latest.json      the manifest below, as UTF-8 JSON
//!   latest.json.sig  base64 of an RSA PKCS#1 v1.5 SHA-256 signature over the exact bytes of latest.json,
//!                    made with the program's own code-signing key (the app pins its certificate).
//! The executable sits beside them under `file.name`. Nothing in the manifest is trusted until the
//! signature checks out, and even then the file name, size and hash are checked to be sane here.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Where releases are published. Only this address is ever asked.
pub const FEED_URL: &str = "https://apps.fsworx.com/rpm/latest.json";
/// The manifest format this version understands.
pub const FORMAT: u32 = 1;
/// Upper bounds on what is downloaded, before anything is verified.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_SIGNATURE_BYTES: usize = 4 * 1024;
pub const MAX_EXE_BYTES: u64 = 64 * 1024 * 1024;
/// Automatic checks happen at most this often.
pub const CHECK_EVERY_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub version: String,
    /// yyyy-mm-dd, for display only.
    pub date: String,
    /// One line per note, shown as written (Arabic).
    #[serde(default)]
    pub notes: Vec<String>,
    /// The same notes in English, for the English interface. Optional: older releases have none,
    /// and older copies of the program ignore the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes_en: Vec<String>,
    pub file: ReleaseFile,
}

impl Manifest {
    /// The notes in the interface language, falling back to the Arabic ones.
    pub fn notes_in(&self, english: bool) -> &[String] {
        if english && !self.notes_en.is_empty() { &self.notes_en } else { &self.notes }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFile {
    /// A bare file name beside latest.json, e.g. "rpm-0.6.0.exe".
    pub name: String,
    pub size: u64,
    /// Lower-case hex SHA-256 of the file.
    pub sha256: String,
}

/// A version as three numbers. Anything else in the string is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let mut parts = s.trim().split('.');
        let mut next = || -> Option<u32> {
            let p = parts.next()?;
            if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let v = Version(next()?, next()?, next()?);
        parts.next().is_none().then_some(v)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Parse and sanity-check a manifest whose signature has already been verified.
pub fn parse(bytes: &[u8]) -> Result<Manifest, String> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("the release manifest is too large".into());
    }
    let m: Manifest = serde_json::from_slice(bytes).map_err(|e| format!("the release manifest cannot be read: {e}"))?;
    if m.format != FORMAT {
        return Err(format!("the release manifest is format {}, this version reads format {FORMAT}", m.format));
    }
    let v = Version::parse(&m.version).ok_or("the release manifest has no valid version")?;
    if m.file.name != exe_name(v) {
        return Err(format!("unexpected release file name {:?}", m.file.name));
    }
    if m.file.size == 0 || m.file.size > MAX_EXE_BYTES {
        return Err("the release file size is out of range".into());
    }
    if m.file.sha256.len() != 64 || !m.file.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("the release file hash is malformed".into());
    }
    let too_long = |v: &[String]| v.len() > 100 || v.iter().any(|n| n.chars().count() > 500);
    if too_long(&m.notes) || too_long(&m.notes_en) || m.date.chars().count() > 20 {
        return Err("the release notes are too long".into());
    }
    Ok(m)
}

/// The only file name a release of version `v` may have.
pub fn exe_name(v: Version) -> String {
    format!("rpm-{v}.exe")
}

/// The address of the release file: beside the manifest.
pub fn file_url(feed: &str, m: &Manifest) -> String {
    let base = feed.rsplit_once('/').map_or(feed, |(b, _)| b);
    format!("{base}/{}", m.file.name)
}

/// True when `offered` is newer than `current`. A feed can never move a copy backwards.
pub fn is_newer(offered: &str, current: &str) -> bool {
    match (Version::parse(offered), Version::parse(current)) {
        (Some(o), Some(c)) => o.cmp(&c) == Ordering::Greater,
        _ => false,
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Standard base64 (the signature file), ignoring whitespace.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for (i, chunk) in clean.chunks(4).enumerate() {
        let last = i == clean.len() / 4 - 1;
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &chunk[..4 - pad] {
            n = (n << 6) | val(c)?;
        }
        n <<= 6 * pad as u32;
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&bytes[..3 - pad]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str, name: &str) -> String {
        format!(
            r#"{{"format":1,"version":"{version}","date":"2026-12-17","notes":["سطر"],"file":{{"name":"{name}","size":10,"sha256":"{}"}}}}"#,
            "ab".repeat(32)
        )
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert_eq!(Version::parse("0.10.2"), Some(Version(0, 10, 2)));
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("1.2.x").is_none());
        assert!(Version::parse("1.-2.3").is_none());
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.6.0", "0.6.0"));
        assert!(!is_newer("0.5.9", "0.6.0"));
        assert!(!is_newer("junk", "0.6.0"));
    }

    #[test]
    fn manifests_are_checked() {
        let ok = parse(manifest("0.7.0", "rpm-0.7.0.exe").as_bytes()).unwrap();
        assert_eq!(ok.notes, vec!["سطر".to_string()]);
        assert!(ok.notes_en.is_empty());
        assert_eq!(ok.notes_in(true), ok.notes.as_slice());
        assert_eq!(file_url(FEED_URL, &ok), FEED_URL.replace("latest.json", "rpm-0.7.0.exe"));
        // The file must be named after the version, and stay beside the manifest.
        assert!(parse(manifest("0.7.0", "rpm-0.6.0.exe").as_bytes()).is_err());
        assert!(parse(manifest("0.7.0", "../rpm-0.7.0.exe").as_bytes()).is_err());
        assert!(parse(manifest("0.7.0", "https://elsewhere/rpm-0.7.0.exe").as_bytes()).is_err());
        assert!(parse(manifest("seven", "rwm-seven.exe").as_bytes()).is_err());
        let wrong_format = manifest("0.7.0", "rpm-0.7.0.exe").replace("\"format\":1", "\"format\":2");
        assert!(parse(wrong_format.as_bytes()).is_err());
        let bad_hash = manifest("0.7.0", "rpm-0.7.0.exe").replace(&"ab".repeat(32), &"AB".repeat(32));
        assert!(parse(bad_hash.as_bytes()).is_err());
        let huge = manifest("0.7.0", "rpm-0.7.0.exe").replace("\"size\":10", "\"size\":999999999999");
        assert!(parse(huge.as_bytes()).is_err());
    }

    #[test]
    fn base64_round_trips() {
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert_eq!(base64_decode("TQ==\r\n").unwrap(), b"M");
        assert!(base64_decode("TQ=").is_none());
        assert!(base64_decode("TQ==TWFu").is_none());
        assert!(base64_decode("T!==").is_none());
        assert_eq!(to_hex(&[0, 255, 16]), "00ff10");
    }
}
