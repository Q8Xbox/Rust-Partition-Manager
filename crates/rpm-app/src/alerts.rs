//! Disk health alerts. When the window opens, disk health is read once in the background and
//! compared with fixed limits and with the previous reading, kept in health.json: a disk Windows
//! no longer calls healthy, one that runs hot, an SSD near the end of its rated wear, and read or
//! write errors that went up since last time. The Disks page then shows a short warning.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rpm_win::storage::Health;
use serde::{Deserialize, Serialize};

/// Wear (percent of the rated life used) from which an SSD is reported.
pub const WEAR_LIMIT: u64 = 90;
/// Temperature (°C) reported when the disk gives no limit of its own.
pub const HOT: u64 = 70;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Windows' own status, when it is not "Healthy" (Warning, Unhealthy).
    Status(String),
    Hot { now: u64, limit: u64 },
    Worn(u64),
    /// Errors added since the previous reading, and when that was (Unix time).
    Errors { read: u64, write: u64, since: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub disk: Option<u32>,
    pub name: String,
    pub kind: Kind,
}

/// Error counts from the previous reading, per disk.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counts {
    pub read: Option<u64>,
    pub write: Option<u64>,
    /// Unix time of the reading.
    pub when: u64,
}

pub type Saved = BTreeMap<String, Counts>;

pub fn path(data: &Path) -> PathBuf {
    data.join("health.json")
}

/// A disk's name and size: stable across restarts, unlike its number.
fn key(h: &Health) -> String {
    format!("{} {}", h.name.trim(), h.size)
}

pub fn load(data: &Path) -> Saved {
    std::fs::read_to_string(path(data)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// What is worth telling about this reading, given the previous one.
pub fn check(now: &[Health], before: &Saved) -> Vec<Alert> {
    let mut out = Vec::new();
    for h in now {
        let alert = |kind| Alert { disk: h.disk, name: h.name.trim().to_string(), kind };
        if matches!(h.status.as_str(), "Warning" | "Unhealthy") {
            out.push(alert(Kind::Status(h.status.clone())));
        }
        if let Some(t) = h.temperature.filter(|&t| t > 0) {
            let limit = h.temperature_max.filter(|&m| m > 0).unwrap_or(HOT);
            if t >= limit {
                out.push(alert(Kind::Hot { now: t, limit }));
            }
        }
        if let Some(w) = h.wear.filter(|&w| w >= WEAR_LIMIT) {
            out.push(alert(Kind::Worn(w)));
        }
        if let Some(b) = before.get(&key(h)) {
            let grew = |now: Option<u64>, then: Option<u64>| match (now, then) {
                (Some(n), Some(t)) if n > t => n - t,
                _ => 0,
            };
            let (read, write) = (grew(h.read_errors, b.read), grew(h.write_errors, b.write));
            if read + write > 0 {
                out.push(alert(Kind::Errors { read, write, since: b.when }));
            }
        }
    }
    out
}

/// The counts to keep for next time. Disks not read now keep their old counts; a figure Windows
/// did not report this time (it needs administrator rights) keeps the previous one.
pub fn next(now: &[Health], before: &Saved, when: u64) -> Saved {
    let mut out = before.clone();
    for h in now {
        let old = before.get(&key(h));
        if h.read_errors.is_none() && h.write_errors.is_none() && old.is_some() {
            continue;
        }
        out.insert(key(h), Counts { read: h.read_errors.or(old.and_then(|o| o.read)), write: h.write_errors.or(old.and_then(|o| o.write)), when });
    }
    out
}

pub fn save(data: &Path, saved: &Saved) {
    if let Ok(text) = serde_json::to_string_pretty(saved) {
        let _ = std::fs::create_dir_all(data);
        let _ = std::fs::write(path(data), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(n: u32) -> Health {
        Health { disk: Some(n), name: format!("Disk model {n}"), status: "Healthy".into(), size: 1 << 40, ..Default::default() }
    }

    #[test]
    fn a_healthy_disk_says_nothing() {
        let mut h = disk(0);
        h.temperature = Some(41);
        h.temperature_max = Some(70);
        h.wear = Some(12);
        h.read_errors = Some(3);
        assert!(check(&[h], &Saved::new()).is_empty());
    }

    #[test]
    fn limits_are_reported() {
        let mut a = disk(0);
        a.status = "Warning".into();
        a.temperature = Some(72);
        a.temperature_max = Some(70);
        let mut b = disk(1);
        b.temperature = Some(71); // no limit given: 70 is used
        b.wear = Some(93);
        let kinds: Vec<_> = check(&[a, b], &Saved::new()).into_iter().map(|a| (a.disk, a.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                (Some(0), Kind::Status("Warning".into())),
                (Some(0), Kind::Hot { now: 72, limit: 70 }),
                (Some(1), Kind::Hot { now: 71, limit: 70 }),
                (Some(1), Kind::Worn(93)),
            ]
        );
    }

    #[test]
    fn only_new_errors_are_reported() {
        let mut h = disk(2);
        h.read_errors = Some(5);
        h.write_errors = Some(0);
        // first reading: nothing to compare with
        assert!(check(std::slice::from_ref(&h), &Saved::new()).is_empty());
        let saved = next(std::slice::from_ref(&h), &Saved::new(), 1_796_000_000);
        assert!(check(std::slice::from_ref(&h), &saved).is_empty());
        h.read_errors = Some(9);
        h.write_errors = Some(1);
        let alerts = check(std::slice::from_ref(&h), &saved);
        assert_eq!(alerts[0].kind, Kind::Errors { read: 4, write: 1, since: 1_796_000_000 });
        // without administrator rights the counts are missing: the old ones stay
        let mut plain = h.clone();
        plain.read_errors = None;
        plain.write_errors = None;
        assert_eq!(next(&[plain], &saved, 1_797_000_000), saved);
    }

    #[test]
    fn saved_counts_survive_a_round_trip() {
        let dir = std::env::temp_dir().join(format!("rpm-alerts-{}", std::process::id()));
        let mut h = disk(0);
        h.read_errors = Some(1);
        let saved = next(&[h], &Saved::new(), 1_796_000_000);
        save(&dir, &saved);
        assert_eq!(load(&dir), saved);
        let _ = std::fs::remove_dir_all(dir);
    }
}
