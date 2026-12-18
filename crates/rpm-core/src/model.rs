//! What a disk looks like: partitions in disk order, each with its volume when Windows mounts one.
//! Filled from the partition table (rpm-win) and changed only by the planner (ops.rs).

use serde::{Deserialize, Serialize};

pub const MIB: u64 = 1024 * 1024;
pub const GIB: u64 = 1024 * MIB;
pub const TIB: u64 = 1024 * GIB;
/// New partitions start and end on 1 MiB boundaries, as Windows itself does.
pub const ALIGN: u64 = MIB;
/// Space smaller than this between partitions is alignment slack, not usable free space.
pub const MIN_GAP: u64 = 16 * MIB;
/// The smallest partition the planner creates or shrinks to.
pub const MIN_PART: u64 = 16 * MIB;
/// An MBR table cannot address past 2 TiB (with 512-byte sectors).
pub const MBR_LIMIT: u64 = 2 * TIB;
/// GPT attribute bit 62: Windows gives the volume no drive letter and hides it.
pub const GPT_HIDDEN: u64 = 0x4000_0000_0000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Style {
    Gpt,
    Mbr,
    /// Not initialised: no partition table yet.
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Bus {
    Nvme,
    Sata,
    Usb,
    Sas,
    Scsi,
    Raid,
    Virtual,
    Sd,
    Other,
}

/// What a partition is for, from its type code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// EFI system partition: the boot loader lives here.
    Efi,
    /// Microsoft reserved: no volume, used by Windows for its own bookkeeping.
    Msr,
    /// Windows Recovery Environment or an OEM recovery image.
    Recovery,
    /// An ordinary data partition (NTFS, exFAT, FAT32, ReFS or unformatted).
    Basic,
    Linux,
    LinuxSwap,
    /// MBR extended partition: a container for logical partitions.
    Extended,
    /// Dynamic disk (LDM) metadata or data.
    Ldm,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fs {
    Ntfs,
    ExFat,
    Fat32,
    Refs,
}

impl Fs {
    /// The name PowerShell's Format-Volume expects.
    pub fn ps_name(self) -> &'static str {
        match self {
            Fs::Ntfs => "NTFS",
            Fs::ExFat => "exFAT",
            Fs::Fat32 => "FAT32",
            Fs::Refs => "ReFS",
        }
    }

    pub fn from_name(s: &str) -> Option<Fs> {
        match s.to_ascii_uppercase().as_str() {
            "NTFS" => Some(Fs::Ntfs),
            "EXFAT" => Some(Fs::ExFat),
            "FAT32" | "FAT" => Some(Fs::Fat32),
            "REFS" => Some(Fs::Refs),
            _ => None,
        }
    }

    /// Longest volume label the file system stores.
    pub fn max_label(self) -> usize {
        match self {
            Fs::Fat32 => 11,
            Fs::ExFat => 15,
            Fs::Ntfs | Fs::Refs => 32,
        }
    }

    /// Windows formats FAT32 only up to 32 GiB.
    pub fn max_size(self) -> u64 {
        match self {
            Fs::Fat32 => 32 * GIB,
            _ => u64::MAX,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    /// \\?\Volume{GUID}\ (empty for a volume the planner has not created yet).
    pub path: String,
    pub letter: Option<char>,
    pub label: String,
    /// File system name as Windows reports it ("NTFS", "FAT32", …); empty when unformatted.
    pub fs: String,
    pub capacity: u64,
    pub free: u64,
    /// The running Windows lives here (it holds %SystemRoot%).
    pub windows: bool,
    /// Encrypted with BitLocker (or being encrypted, decrypted, suspended or locked). Its sectors
    /// on the disk are not the files Windows shows, so they are never copied raw.
    #[serde(default)]
    pub encrypted: bool,
}

impl Volume {
    pub fn used(&self) -> u64 {
        self.capacity.saturating_sub(self.free)
    }

    pub fn fs_kind(&self) -> Option<Fs> {
        Fs::from_name(&self.fs)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    /// Windows' partition number; 0 for a partition the planner has not created yet.
    pub number: u32,
    pub offset: u64,
    pub size: u64,
    pub kind: Kind,
    /// "{GUID}" on GPT, "0x07" style on MBR.
    pub type_code: String,
    /// GPT partition name (often empty).
    pub name: String,
    /// MBR boot flag.
    pub active: bool,
    /// Inside an MBR extended partition.
    pub logical: bool,
    /// Hidden from Windows: no drive letter is given to it (GPT attribute, or a hidden MBR type).
    #[serde(default)]
    pub hidden: bool,
    pub volume: Option<Volume>,
}

impl Partition {
    pub fn end(&self) -> u64 {
        self.offset + self.size
    }

    pub fn letter(&self) -> Option<char> {
        self.volume.as_ref().and_then(|v| v.letter)
    }

    /// Not on a 4 KiB boundary: every read and write of the volume then straddles two physical
    /// sectors, which slows SSDs and 4K-sector drives (partitions made by Windows XP and older
    /// start at sector 63).
    pub fn misaligned(&self) -> bool {
        !self.offset.is_multiple_of(4096)
    }

    pub fn is_windows(&self) -> bool {
        self.volume.as_ref().is_some_and(|v| v.windows)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub number: u32,
    pub model: String,
    pub serial: String,
    pub bus: Bus,
    /// Solid-state (no seek penalty) when Windows can tell.
    pub ssd: Option<bool>,
    pub removable: bool,
    pub size: u64,
    pub style: Style,
    /// The range partitions may occupy (GPT: between the two partition tables).
    pub usable_start: u64,
    pub usable_end: u64,
    /// In disk order.
    pub partitions: Vec<Partition>,
}

impl Disk {
    /// A dynamic disk (LDM) is managed by its own database; this program only shows it.
    pub fn dynamic(&self) -> bool {
        self.partitions.iter().any(|p| p.kind == Kind::Ldm)
    }

    /// The disk Windows starts from: it holds the running Windows or its boot partition.
    pub fn system(&self) -> bool {
        self.partitions.iter().any(|p| p.is_windows() || p.kind == Kind::Efi || p.active)
    }

    pub fn primary_count(&self) -> usize {
        self.partitions.iter().filter(|p| !p.logical).count()
    }

    /// Where a new partition may end: the table's usable end, and 2 TiB on MBR.
    pub fn limit(&self) -> u64 {
        match self.style {
            Style::Mbr => self.usable_end.min(MBR_LIMIT),
            _ => self.usable_end,
        }
    }

    pub fn by_offset(&self, offset: u64) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.offset == offset)
    }

    pub fn sort(&mut self) {
        self.partitions.sort_by_key(|p| p.offset);
    }
}

/// Kind of a GPT partition from its type GUID (any case, with or without braces).
pub fn kind_from_gpt(guid: &str) -> Kind {
    match guid.trim_matches(['{', '}']).to_ascii_uppercase().as_str() {
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" => Kind::Efi,
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => Kind::Msr,
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC" => Kind::Recovery,
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" => Kind::Basic,
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4" => Kind::Linux,
        "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F" => Kind::LinuxSwap,
        "5808C8AA-7E8F-42E0-85D2-E1E90434CFB3" | "AF9B60A0-1431-4F62-BC68-3311714A69AD" => Kind::Ldm,
        _ => Kind::Other,
    }
}

/// Kind of an MBR partition from its type byte.
pub fn kind_from_mbr(t: u8) -> Kind {
    match t {
        0x01 | 0x04 | 0x06 | 0x07 | 0x0B | 0x0C | 0x0E => Kind::Basic,
        t if mbr_hidden(t) => Kind::Basic,
        0x05 | 0x0F | 0x85 => Kind::Extended,
        0x27 | 0x12 => Kind::Recovery,
        0x42 => Kind::Ldm,
        0x82 => Kind::LinuxSwap,
        0x83 => Kind::Linux,
        0xEF => Kind::Efi,
        _ => Kind::Other,
    }
}

/// The hidden variants of the MBR data types (FAT, NTFS, FAT32 with the 0x10 bit set).
pub fn mbr_hidden(t: u8) -> bool {
    matches!(t, 0x11 | 0x14 | 0x16 | 0x17 | 0x1B | 0x1C | 0x1E)
}

pub fn align_up(v: u64) -> u64 {
    v.div_ceil(ALIGN) * ALIGN
}

pub fn align_down(v: u64) -> u64 {
    v / ALIGN * ALIGN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_codes() {
        assert_eq!(kind_from_gpt("{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}"), Kind::Efi);
        assert_eq!(kind_from_gpt("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"), Kind::Basic);
        assert_eq!(kind_from_gpt("00000000-0000-0000-0000-000000000000"), Kind::Other);
        assert_eq!(kind_from_mbr(0x07), Kind::Basic);
        assert_eq!(kind_from_mbr(0x0F), Kind::Extended);
        assert_eq!(kind_from_mbr(0x27), Kind::Recovery);
        assert_eq!(kind_from_mbr(0x17), Kind::Basic);
        assert!(mbr_hidden(0x17) && !mbr_hidden(0x07));
    }

    #[test]
    fn alignment() {
        assert_eq!(align_up(1), MIB);
        assert_eq!(align_up(MIB), MIB);
        assert_eq!(align_down(MIB + 5), MIB);
        assert_eq!(Fs::from_name("exfat"), Some(Fs::ExFat));
        assert_eq!(Fs::Fat32.max_label(), 11);
    }
}
