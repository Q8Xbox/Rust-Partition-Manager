//! Partition tables saved before every apply, so a change that left a table wrong can be undone:
//! one file per disk and apply in RustPartitionManager\tables, named
//! table-<date>-<time>-<process>-disk<N>.json. The elevated helper writes them (reading a disk's
//! sectors needs administrator rights); the window lists them in History and turns one into an
//! `Op::RestoreTable`, which goes through the plan like any other change.

use rpm_core::model::Disk;
use rpm_core::ops::Op;
use rpm_win::raw::SavedTable;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How many saved tables are kept (the oldest go first).
const KEEP: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// When it was saved (seconds since 1970).
    pub at: u64,
    #[serde(flatten)]
    pub table: SavedTable,
}

pub fn dir(data: &Path) -> PathBuf {
    data.join("tables")
}

/// A name this program gave a saved table (nothing else is read as one).
fn name_ok(name: &str) -> bool {
    name.starts_with("table-") && name.ends_with(".json") && !name.contains(['/', '\\', ':']) && !name.contains("..")
}

/// Save disk `disk`'s table into `data`\tables; returns the file's name.
pub fn save(data: &Path, disk: u32, at: u64) -> Result<String, String> {
    let table = rpm_win::raw::save_table(disk)?;
    let dir = dir(data);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = format!("table-{}-{}-disk{disk}.json", rpm_win::log::file_stamp(), std::process::id());
    let json = serde_json::to_vec_pretty(&Saved { at, table }).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(&name), json).map_err(|e| e.to_string())?;
    prune(&dir, KEEP);
    Ok(name)
}

/// A saved table by its file name, from this user's data folder.
pub fn load(name: &str) -> Option<Saved> {
    load_in(&crate::data_dir(), name)
}

/// A saved table by its file name, from the data folder `data`.
pub fn load_in(data: &Path, name: &str) -> Option<Saved> {
    if !name_ok(name) {
        return None;
    }
    std::fs::read(dir(data).join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// Keep the newest `keep` files of a folder that this program writes (by name: they start with
/// the date), and delete the rest.
pub(crate) fn prune(dir: &Path, keep: usize) {
    prune_matching(dir, "", keep)
}

/// `prune`, counting only the files whose names start with `prefix` (the others stay).
pub(crate) fn prune_matching(dir: &Path, prefix: &str, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<String> = rd.filter_map(|e| e.ok()).filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.starts_with(prefix)).collect();
    if names.len() <= keep {
        return;
    }
    // table-20261218-140322-..., apply-20261218-140322-...: the date sorts them
    names.sort_by(|a, b| a.split_once('-').map(|x| x.1).cmp(&b.split_once('-').map(|x| x.1)));
    for n in &names[..names.len() - keep] {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

/// Why a saved table cannot go back on the disk it came from, as it is now; None when it can.
pub fn mismatch(s: &Saved, disks: &[Disk]) -> Option<String> {
    let t = &s.table;
    let Some(d) = disks.iter().find(|d| d.number == t.disk) else {
        return Some(lf!("القرص {} غير موجود الآن.", "Disk {} isn't connected now.", t.disk));
    };
    if d.size != t.size || d.model != t.model || d.serial != t.serial {
        return Some(lf!(
            "القرص {} الآن ليس القرص الذي حُفظ جدوله ({}).",
            "Disk {} is not the disk whose table was saved ({}) any more.",
            t.disk,
            t.model
        ));
    }
    None
}

pub fn restore_op(s: &Saved) -> Op {
    Op::RestoreTable { disk: s.table.disk, size: s.table.size, layout: s.table.layout.clone(), letters: s.table.letters.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_own_names_are_read() {
        assert!(name_ok("table-20261218-140322-77-disk1.json"));
        assert!(!name_ok(r"..\..\secret.json"));
        assert!(!name_ok("table-..-x.json"));
        assert!(!name_ok("history.json"));
        assert_eq!(load(r"table-\..\x.json"), None);
    }

    #[test]
    fn the_oldest_files_go_first() {
        let dir = std::env::temp_dir().join(format!("rpm-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["table-20261218-100000-1-disk1.json", "table-20250101-000000-1-disk1.json", "table-20261219-000000-1-disk2.json"] {
            std::fs::write(dir.join(n), b"{}").unwrap();
        }
        prune(&dir, 2);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, vec!["table-20261218-100000-1-disk1.json", "table-20261219-000000-1-disk2.json"]);
    }

    #[test]
    fn saved_tables_round_trip() {
        let s = Saved {
            at: 5,
            table: SavedTable {
                disk: 2,
                model: "Disk".into(),
                serial: "S".into(),
                size: 1 << 30,
                sector: 512,
                style: rpm_core::model::Style::Gpt,
                partitions: 1,
                layout: "AAAA".into(),
                head: String::new(),
                letters: vec![(1 << 20, 'Y')],
            },
        };
        let back: Saved = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        assert!(matches!(restore_op(&s), Op::RestoreTable { disk: 2, size, ref letters, .. } if size == 1 << 30 && letters == &[(1 << 20, 'Y')]));
        // a table saved before letters were kept still reads
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("letters");
        let old: Saved = serde_json::from_value(old).unwrap();
        assert!(old.table.letters.is_empty());
    }
}
