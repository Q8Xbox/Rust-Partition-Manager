//! What the first sector of a volume says about it. Used to find partitions whose table entry
//! was deleted (their data, and this sector, usually remain), and to keep the fields that hold
//! a volume's own position right when it is moved or copied.

use crate::model::Fs;
use serde::{Deserialize, Serialize};

/// A volume recognised from its boot sector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootInfo {
    pub fs: Fs,
    /// Bytes the volume spans, as its partition should be (NTFS's backup sector included).
    pub size: u64,
    pub sector: u32,
    pub serial: u64,
    /// FAT32 keeps its label here; NTFS and exFAT keep it in their metadata ("" then).
    pub label: String,
}

fn u16_at(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}

fn u32_at(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn sector_ok(bps: u64) -> bool {
    matches!(bps, 512 | 1024 | 2048 | 4096)
}

/// Recognise NTFS, FAT32 or exFAT from a volume's first sector (at least 512 bytes).
/// BitLocker replaces a volume's boot sector with its own, named "-FVE-FS-" where a file system
/// keeps its name; the real one is stored encrypted elsewhere.
pub fn bitlocker(b: &[u8]) -> bool {
    b.get(3..11) == Some(b"-FVE-FS-")
}

pub fn read(b: &[u8]) -> Option<BootInfo> {
    if b.len() < 512 || b[510] != 0x55 || b[511] != 0xAA {
        return None;
    }
    if &b[3..11] == b"NTFS    " {
        let bps = u16_at(b, 0x0B);
        let total = u64_at(b, 0x28);
        // the volume is one sector shorter than its partition: the last sector holds a backup
        if !sector_ok(bps) || total == 0 || b[0x0D] == 0 {
            return None;
        }
        return Some(BootInfo { fs: Fs::Ntfs, size: (total + 1).checked_mul(bps)?, sector: bps as u32, serial: u64_at(b, 0x48), label: String::new() });
    }
    if &b[3..11] == b"EXFAT   " {
        let shift = b[0x6C] as u32;
        let len = u64_at(b, 0x48);
        if !(9..=12).contains(&shift) || len == 0 {
            return None;
        }
        return Some(BootInfo { fs: Fs::ExFat, size: len.checked_shl(shift)?, sector: 1 << shift, serial: u32_at(b, 0x64), label: String::new() });
    }
    if &b[0x52..0x5A] == b"FAT32   " {
        let bps = u16_at(b, 0x0B);
        let total = match u32_at(b, 0x20) {
            0 => u16_at(b, 0x13),
            t => t,
        };
        if !sector_ok(bps) || total == 0 || b[0x0D] == 0 {
            return None;
        }
        let label = String::from_utf8_lossy(&b[0x47..0x52]).trim().to_string();
        let label = if label == "NO NAME" { String::new() } else { label };
        return Some(BootInfo { fs: Fs::Fat32, size: total * bps, sector: bps as u32, serial: u32_at(b, 0x43), label });
    }
    None
}

/// NTFS's cluster size, from its boot sector (the unit its free-space bitmap counts in).
pub fn ntfs_cluster(b: &[u8]) -> Option<u64> {
    let info = read(b).filter(|i| i.fs == Fs::Ntfs)?;
    let spc = b[0x0D];
    // values above 0x80 are a power of two written as a negative exponent (for large clusters)
    let sectors = if spc > 0x80 { 1u64 << (256 - spc as u32) } else { spc as u64 };
    Some(sectors * info.sector as u64)
}

/// The NTFS backup boot sector sits in the last sector of its partition. Found at byte `at` of a
/// disk, it gives where the partition started (when its first sector is gone).
pub fn ntfs_start_from_backup(b: &[u8], at: u64) -> Option<u64> {
    let info = read(b).filter(|i| i.fs == Fs::Ntfs)?;
    at.checked_sub(info.size - info.sector as u64)
}

/// Write a volume's position (its first sector on the disk, in `sector`-byte units) into its boot
/// sector. Windows ignores it on data volumes; the boot code of a Windows volume reads it. exFAT
/// is left alone: its boot region carries a checksum over this field.
pub fn set_position(b: &mut [u8], first_sector: u64) {
    let Some(info) = read(b) else { return };
    if let (Fs::Ntfs | Fs::Fat32, Ok(v)) = (info.fs, u32::try_from(first_sector)) {
        b[0x1C..0x20].copy_from_slice(&v.to_le_bytes());
    }
}

/// Give a copied volume its own serial number, so Windows (and people) can tell the two apart.
pub fn set_serial(b: &mut [u8], serial: u64) {
    match read(b).map(|i| i.fs) {
        Some(Fs::Ntfs) => b[0x48..0x50].copy_from_slice(&serial.to_le_bytes()),
        Some(Fs::Fat32) => b[0x43..0x47].copy_from_slice(&(serial as u32).to_le_bytes()),
        _ => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn ntfs(total_sectors: u64) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = 8;
        b[0x28..0x30].copy_from_slice(&total_sectors.to_le_bytes());
        b[0x48..0x50].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        b[510] = 0x55;
        b[511] = 0xAA;
        b
    }

    fn fat32(total_sectors: u32, label: &str) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = 8;
        b[0x20..0x24].copy_from_slice(&total_sectors.to_le_bytes());
        b[0x43..0x47].copy_from_slice(&0xABCD_1234u32.to_le_bytes());
        let mut l = [b' '; 11];
        l[..label.len()].copy_from_slice(label.as_bytes());
        b[0x47..0x52].copy_from_slice(&l);
        b[0x52..0x5A].copy_from_slice(b"FAT32   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        b
    }

    #[test]
    fn recognises_ntfs_and_its_backup() {
        // a 1 GiB partition: 2097152 sectors, the volume one fewer
        let b = ntfs(2_097_151);
        let i = read(&b).unwrap();
        assert_eq!((i.fs, i.size, i.sector), (Fs::Ntfs, 1 << 30, 512));
        // its backup is the partition's last sector: at start + 1 GiB - 512
        let start = 5 << 20;
        assert_eq!(ntfs_start_from_backup(&b, start + (1 << 30) - 512), Some(start));
    }

    #[test]
    fn recognises_fat32_with_its_label() {
        let i = read(&fat32(1_000_000, "USB")).unwrap();
        assert_eq!((i.fs, i.size, i.label.as_str()), (Fs::Fat32, 512_000_000, "USB"));
        assert_eq!(read(&fat32(1_000, "NO NAME")).unwrap().label, "");
    }

    #[test]
    fn rejects_what_is_not_a_boot_sector() {
        assert!(read(&[0u8; 512]).is_none());
        let mut b = ntfs(100);
        b[511] = 0;
        assert!(read(&b).is_none());
        assert!(read(&ntfs(0)).is_none());
        assert!(read(&[0u8; 100]).is_none());
    }

    #[test]
    fn position_and_serial_are_rewritten() {
        let mut b = ntfs(2_097_151);
        set_position(&mut b, 2048);
        assert_eq!(u32_at(&b, 0x1C), 2048);
        assert_eq!(ntfs_cluster(&b), Some(4096));
        b[0x0D] = 0xF4; // 2^12 sectors of 512 bytes: 2 MiB clusters
        assert_eq!(ntfs_cluster(&b), Some(2 << 20));
        set_serial(&mut b, 42);
        assert_eq!(read(&b).unwrap().serial, 42);
        let mut f = fat32(1_000, "A");
        set_serial(&mut f, 0x1_0000_0007);
        assert_eq!(read(&f).unwrap().serial, 7);
    }

    #[test]
    fn bitlocker_boot_sectors_are_recognised() {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"-FVE-FS-");
        assert!(bitlocker(&b));
        b[3..11].copy_from_slice(b"NTFS    ");
        assert!(!bitlocker(&b));
        assert!(!bitlocker(&[0u8; 4]));
    }
}
