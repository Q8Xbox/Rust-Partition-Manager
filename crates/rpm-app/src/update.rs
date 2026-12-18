//! Updating the program itself from the developer's update server (`rpm_core::update::FEED_URL`).
//!
//! Trust comes from one place: the developer's code-signing certificate, built into the exe.
//! The manifest must carry a valid signature by its key; the manifest then fixes the size and
//! SHA-256 of the new exe, which is checked in memory before a byte reaches the disk. A release
//! can never be older than the running copy. When the program sits in a folder only an
//! administrator can write (Program Files), an elevated copy repeats every check itself.
//! To move the feed to another server, change `FEED_URL` in rpm-core/src/update.rs.

use rpm_core::update::{self as feed, Manifest};
use std::path::{Path, PathBuf};

/// The public half of the developer's signing certificate (thumbprint 6B83F269…457C; 0.2.0 pinned E64D1D20…EB4F).
pub const SIGNER: &[u8] = include_bytes!("../assets/codesign.cer");
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Who makes the program, shown on the About page and in the exe's details.
pub const DEVELOPER: &str = "أ. فهد سعد الظفيري";
/// The developer's name in Latin letters, for the English interface.
pub const DEVELOPER_EN: &str = "Fahad Saad Aldhafeeri";
pub const INSTAGRAM: &str = "fahadsaldaferi";
pub const INSTAGRAM_URL: &str = "https://www.instagram.com/fahadsaldaferi/";

#[derive(Debug, Clone)]
pub struct Offer {
    pub manifest: Manifest,
    /// The manifest exactly as signed, and its signature, for the elevated copy to check again.
    pub raw: String,
    pub signature: String,
}

fn agent() -> String {
    format!("RustPartitionManager/{CURRENT}")
}

fn host() -> &'static str {
    feed::FEED_URL.trim_start_matches("https://").split('/').next().unwrap_or("")
}

/// Check a manifest against its signature, then read it.
pub fn verify(raw: &[u8], signature: &str) -> Result<Manifest, String> {
    let sig = feed::base64_decode(signature).ok_or("the release signature is malformed")?;
    if !rpm_win::update::verify_rsa_sha256(SIGNER, raw, &sig) {
        return Err("the release is not signed with the developer's key".into());
    }
    feed::parse(raw)
}

/// Ask the update site for the latest release. `None`: this copy is up to date.
pub fn check() -> Result<Option<Offer>, String> {
    let url = feed::FEED_URL;
    let raw = rpm_win::update::https_get(url, &agent(), feed::MAX_MANIFEST_BYTES as u64, &mut |_, _| true)?;
    let sig = rpm_win::update::https_get(&format!("{url}.sig"), &agent(), feed::MAX_SIGNATURE_BYTES as u64, &mut |_, _| true)?;
    let signature = String::from_utf8(sig).map_err(|_| "the release signature is malformed")?;
    let manifest = verify(&raw, &signature)?;
    let raw = String::from_utf8(raw).map_err(|_| "the release manifest is not UTF-8")?;
    Ok(feed::is_newer(&manifest.version, CURRENT).then_some(Offer { manifest, raw, signature }))
}

/// Read a release from a folder (latest.json, latest.json.sig and the exe): the publishing
/// script uses this to check a release with the program itself before it is uploaded.
pub fn read_local(dir: &Path) -> Result<(Offer, Vec<u8>), String> {
    let raw = std::fs::read(dir.join("latest.json")).map_err(|e| format!("latest.json: {e}"))?;
    let signature = std::fs::read_to_string(dir.join("latest.json.sig")).map_err(|e| format!("latest.json.sig: {e}"))?;
    let manifest = verify(&raw, &signature)?;
    let data = read_limited(&dir.join(&manifest.file.name), manifest.file.size)?;
    check_file(&manifest, &data)?;
    let raw = String::from_utf8(raw).map_err(|_| "the release manifest is not UTF-8")?;
    Ok((Offer { manifest, raw, signature }, data))
}

/// Download the new exe into memory and check it against the signed manifest.
pub fn download(offer: &Offer, progress: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<Vec<u8>, String> {
    let url = feed::file_url(feed::FEED_URL, &offer.manifest);
    let data = rpm_win::update::https_get(&url, &agent(), offer.manifest.file.size, progress)?;
    check_file(&offer.manifest, &data)?;
    Ok(data)
}

pub fn check_file(m: &Manifest, data: &[u8]) -> Result<(), String> {
    if data.len() as u64 != m.file.size {
        return Err("the downloaded file has the wrong size".into());
    }
    if feed::to_hex(&rpm_win::update::sha256(data)) != m.file.sha256 {
        return Err("the downloaded file does not match the signed release".into());
    }
    Ok(())
}

fn read_limited(path: &Path, size: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut data = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(size + 1).read_to_end(&mut data)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(data)
}

/// Replace the exe at `exe` with `data`. The running file is renamed aside (Windows allows that),
/// so nothing is lost if the second step fails: it is renamed back.
pub fn replace(exe: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = exe.parent().ok_or_else(|| std::io::Error::other("no folder"))?;
    let name = exe.file_name().ok_or_else(|| std::io::Error::other("no name"))?.to_string_lossy().to_string();
    let fresh = dir.join(format!("{name}.new"));
    std::fs::write(&fresh, data)?;
    let mut old = dir.join(format!("{name}.old"));
    if old.exists() && std::fs::remove_file(&old).is_err() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        old = dir.join(format!("{name}.{stamp}.old"));
    }
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&fresh);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&fresh, exe) {
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&fresh);
        return Err(e);
    }
    Ok(())
}

/// The elevated copy's side (`--install-update <manifest base64> <signature> <file>`): check
/// everything again, from the signature down, then replace its own exe.
pub fn install_verified(raw_b64: &str, signature: &str, file: &Path) -> Result<String, String> {
    let raw = feed::base64_decode(raw_b64).ok_or("the release manifest is malformed")?;
    let m = verify(&raw, signature)?;
    if !feed::is_newer(&m.version, CURRENT) {
        return Err(format!("{} is not newer than {CURRENT}", m.version));
    }
    let data = read_limited(file, m.file.size)?;
    check_file(&m, &data)?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    replace(&exe, &data).map_err(|e| e.to_string())?;
    Ok(m.version)
}

fn staging_path(m: &Manifest) -> PathBuf {
    crate::data_dir().join("update").join(&m.file.name)
}

/// Install a verified download: directly when the exe's folder is writable, else through an
/// elevated copy of the program (one permission prompt).
pub fn install(offer: &Offer, data: &[u8]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    match replace(&exe, data) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && !rpm_win::system::is_elevated() => {
            let staged = staging_path(&offer.manifest);
            std::fs::create_dir_all(staged.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::write(&staged, data).map_err(|e| e.to_string())?;
            let raw = rpm_win::storage::base64(offer.raw.as_bytes());
            let args = format!("--install-update {raw} {} \"{}\"", offer.signature.trim(), staged.display());
            let r = rpm_win::system::run_elevated(&exe, &args);
            let _ = std::fs::remove_file(&staged);
            match r {
                Ok(0) => Ok(()),
                Ok(code) => Err(format!("the installer ended with code {code}")),
                Err(rpm_win::system::ElevateError::Refused) => Err("Administrator permission was refused".into()),
                Err(rpm_win::system::ElevateError::Failed(m)) => Err(m),
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Remove what an earlier update left beside the exe (the replaced copy), and stale downloads.
pub fn tidy() {
    let Ok(exe) = std::env::current_exe() else { return };
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else { return };
    let name = name.to_string_lossy().to_string();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let f = e.file_name().to_string_lossy().to_string();
            let Some(middle) = f.strip_prefix(&format!("{name}.")).and_then(|r| r.strip_suffix("old")) else { continue };
            if middle.is_empty() || middle.strip_suffix('.').is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit())) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(crate::data_dir().join("update"));
}

/// Start the new copy and let this one end.
pub fn restart() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// User choices about updates.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    /// Look for a new version once a day when the window opens.
    #[serde(default = "yes")]
    pub auto_check: bool,
    #[serde(default)]
    pub last_check: u64,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings { auto_check: true, last_check: 0 }
    }
}

fn settings_path() -> PathBuf {
    crate::data_dir().join("updates.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read(settings_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = settings_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(p, b);
        }
    }

    pub fn due(&self, now: u64) -> bool {
        self.auto_check && now.saturating_sub(self.last_check) >= feed::CHECK_EVERY_SECS
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Where updating stands in the window.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Idle,
    Checking,
    Current,
    Available,
    /// Bytes so far, total.
    Downloading(u64, u64),
    Installing,
    Installed,
    Failed(String),
}

pub struct Updates {
    pub settings: Settings,
    pub phase: Phase,
    pub offer: Option<Offer>,
    /// The check was started by "Update the app": install what it finds.
    pub then_install: bool,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Updates {
    pub fn new() -> Self {
        Updates { settings: Settings::load(), phase: Phase::Idle, offer: None, then_install: false, cancel: Default::default() }
    }

    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Checking | Phase::Downloading(..) | Phase::Installing)
    }

    /// The phase as the window draws it (see `up-phase` in app.slint).
    pub fn phase_code(&self) -> i32 {
        match self.phase {
            Phase::Idle => 0,
            Phase::Checking => 1,
            Phase::Available => 2,
            Phase::Downloading(..) => 3,
            Phase::Installing => 4,
            Phase::Installed => 5,
            Phase::Failed(_) => 6,
            Phase::Current => 7,
        }
    }

    pub fn progress(&self) -> f32 {
        match self.phase {
            Phase::Downloading(done, total) if total > 0 => done as f32 / total as f32,
            _ => 0.0,
        }
    }

    fn version(&self) -> String {
        self.offer.as_ref().map(|o| crate::text::ltr(&o.manifest.version)).unwrap_or_default()
    }

    /// Title and detail of the update card.
    pub fn texts(&self) -> (String, String) {
        use crate::text::{ltr, size};
        let last = if self.settings.last_check > 0 {
            lf!("آخر تحقق: {}.", "Last checked: {}.", crate::text::ago(self.settings.last_check))
        } else {
            l!("لم يتحقق البرنامج من التحديثات بعد.", "The app hasn't checked for updates yet.").into()
        };
        match &self.phase {
            Phase::Idle => (l!("تحقق من وجود إصدار أحدث", "Check for a newer version").into(), last),
            Phase::Checking => (l!("جارٍ التحقق من وجود إصدار أحدث…", "Checking for a newer version…").into(), lf!("يسأل {} عن آخر إصدار.", "Asking {} for the latest version.", ltr(host()))),
            Phase::Current => (l!("لديك أحدث إصدار", "You have the latest version").into(), last),
            Phase::Available => {
                let detail = self
                    .offer
                    .as_ref()
                    .map(|o| {
                        lf!(
                            "صدر في {}، وحجمه {}. توقيعه سليم، ويُتحقق من الملف نفسه قبل أن يحلّ محل هذه النسخة.",
                            "Released on {}, size {}. Its signature is valid, and the file itself is checked before it replaces this copy.",
                            ltr(&o.manifest.date),
                            size(o.manifest.file.size)
                        )
                    })
                    .unwrap_or_default();
                (lf!("الإصدار {} متاح", "Version {} is available", self.version()), detail)
            }
            Phase::Downloading(done, total) => (lf!("جارٍ تنزيل الإصدار {}", "Downloading version {}", self.version()), lf!("{} من {}", "{} of {}", size(*done), size(*total))),
            Phase::Installing => (
                lf!("جارٍ تثبيت الإصدار {}…", "Installing version {}…", self.version()),
                l!("قد يطلب Windows إذن المسؤول إن كان البرنامج في مجلد محمي.", "Windows may ask for administrator permission if the app is in a protected folder.").into(),
            ),
            Phase::Installed => (
                lf!("ثُبّت الإصدار {}", "Version {} is installed", self.version()),
                l!("أعد تشغيل البرنامج ليعمل الإصدار الجديد. النسخة السابقة تُحذف تلقائيًا بعد ذلك.", "Restart the app to use the new version. The previous copy is deleted automatically after that.").into(),
            ),
            Phase::Failed(e) => (l!("تعذّر التحديث", "Couldn't update the app").into(), error_text(e)),
        }
    }

    pub fn notes(&self) -> Vec<String> {
        self.offer.as_ref().map(|o| o.manifest.notes_in(crate::lang::en()).to_vec()).unwrap_or_default()
    }
}

/// Plain words for what went wrong; nothing was installed in any of these cases.
pub fn error_text(e: &str) -> String {
    let h = crate::text::ltr(host());
    if e.contains("cannot reach") || e.contains("no answer") || e.contains("download stopped") || e.contains("cut short") {
        lf!("تعذّر الوصول إلى {}. تحقق من اتصالك بالإنترنت، ثم حاول مرة أخرى.", "Couldn't reach {}. Check your internet connection, then try again.", h)
    } else if e.contains("answered 404") {
        l!("لا يوجد إصدار منشور على موقع التحديثات بعد.", "No version has been published on the update site yet.").into()
    } else if e.contains("not signed") || e.contains("does not match") || e.contains("wrong size") || e.contains("malformed") || e.contains("larger than expected") {
        l!(
            "رُفض التحديث لأن توقيعه أو محتواه لا يطابق ما نشره المطوّر. لم يُثبَّت شيء، وهذه النسخة كما هي.",
            "The update was rejected because its signature or content doesn't match the developer's release. Nothing was installed, and this copy is unchanged."
        )
        .into()
    } else if e.contains("cancelled") {
        l!("أوقفتَ التنزيل. لم يتغيّر شيء.", "You stopped the download. Nothing changed.").into()
    } else if e.contains("Administrator permission was refused") {
        l!("رُفض إذن المسؤول، فلم يُثبَّت التحديث. البرنامج في مجلد لا يكتب فيه إلا المسؤول.", "Administrator permission was refused, so the update wasn't installed. The app is in a folder only an administrator can write to.").into()
    } else {
        lf!("لم يُثبَّت شيء. التفاصيل: {}", "Nothing was installed. Details: {}", crate::text::fsi(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_certificate_is_a_certificate() {
        assert!(SIGNER.len() > 500 && SIGNER[0] == 0x30);
        assert!(!rpm_win::update::verify_rsa_sha256(SIGNER, b"x", &[0; 384]));
        assert!(verify(b"{}", "AAAA").is_err());
    }

    #[test]
    fn replaces_and_keeps_the_old_copy_aside() {
        let dir = std::env::temp_dir().join(format!("rpm-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rpm.exe");
        std::fs::write(&exe, b"old").unwrap();
        replace(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("rpm.exe.old")).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_feed_is_a_plain_https_host() {
        let h = host();
        assert!(feed::FEED_URL.starts_with("https://") && !h.is_empty() && !h.contains(['@', ':']));
    }
}
