//! Partition type codes in both table styles, for operations that write a table entry
//! themselves: copying a partition, cloning a disk, recovering a lost partition, and
//! converting a disk between GPT and MBR with its partitions kept.

use crate::model::{Fs, Kind};

pub const GPT_BASIC: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
pub const GPT_EFI: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
pub const GPT_MSR: &str = "E3C9E316-0B5C-4DB8-817D-F92DF00215AE";
pub const GPT_RECOVERY: &str = "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC";
pub const GPT_LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
pub const GPT_SWAP: &str = "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F";

/// Room GPT keeps after the last partition for its backup table (33 sectors of 512 bytes, or
/// 5 of 4096), rounded up so it holds for both sector sizes.
pub const GPT_TAIL: u64 = 20480;
/// Room GPT keeps before the first partition (34 sectors of 512 bytes).
pub const GPT_HEAD: u64 = 17408;
/// GPT holds this many entries in Windows' tables.
pub const GPT_MAX: usize = 128;

/// The GPT type for a kind of partition, when it has one this program writes.
pub fn gpt_type(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Basic => Some(GPT_BASIC),
        Kind::Efi => Some(GPT_EFI),
        Kind::Msr => Some(GPT_MSR),
        Kind::Recovery => Some(GPT_RECOVERY),
        Kind::Linux => Some(GPT_LINUX),
        Kind::LinuxSwap => Some(GPT_SWAP),
        Kind::Extended | Kind::Ldm | Kind::Other => None,
    }
}

/// The MBR type byte for a kind of partition. A data partition's byte depends on its file
/// system (FAT32 has its own), and on whether it is hidden. MSR has no MBR form.
pub fn mbr_type(kind: Kind, fs: Option<Fs>, hidden: bool) -> Option<u8> {
    let t = match kind {
        Kind::Basic => match fs {
            Some(Fs::Fat32) => 0x0C,
            // NTFS, exFAT and ReFS share 0x07 (the file system says which it is)
            _ => 0x07,
        },
        Kind::Efi => 0xEF,
        Kind::Recovery => 0x27,
        Kind::Linux => 0x83,
        Kind::LinuxSwap => 0x82,
        Kind::Msr | Kind::Extended | Kind::Ldm | Kind::Other => return None,
    };
    // the hidden variants set bit 4 (0x07 → 0x17, 0x0C → 0x1C)
    Some(if hidden && kind == Kind::Basic { t | 0x10 } else { t })
}

/// A GUID written as text ("XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX") as its 16 bytes in the
/// mixed-endian order GPT stores (and Windows' GUID structure holds).
pub fn guid_bytes(text: &str) -> Option<[u8; 16]> {
    let hex: String = text.trim_matches(['{', '}']).chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0)).collect();
    let mut out = [0u8; 16];
    // data1 (4 bytes), data2 (2) and data3 (2) are little-endian; the last 8 are as written
    out[0..4].copy_from_slice(&[b[3], b[2], b[1], b[0]]);
    out[4..6].copy_from_slice(&[b[5], b[4]]);
    out[6..8].copy_from_slice(&[b[7], b[6]]);
    out[8..16].copy_from_slice(&b[8..16]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{kind_from_gpt, kind_from_mbr};

    #[test]
    fn every_type_maps_back_to_its_kind() {
        for k in [Kind::Basic, Kind::Efi, Kind::Msr, Kind::Recovery, Kind::Linux, Kind::LinuxSwap] {
            assert_eq!(kind_from_gpt(gpt_type(k).unwrap()), k);
        }
        for k in [Kind::Basic, Kind::Efi, Kind::Recovery, Kind::Linux, Kind::LinuxSwap] {
            assert_eq!(kind_from_mbr(mbr_type(k, None, false).unwrap()), k);
        }
        assert_eq!(mbr_type(Kind::Msr, None, false), None);
        assert_eq!(gpt_type(Kind::Other), None);
    }

    #[test]
    fn data_types_follow_the_file_system() {
        assert_eq!(mbr_type(Kind::Basic, Some(Fs::Ntfs), false), Some(0x07));
        assert_eq!(mbr_type(Kind::Basic, Some(Fs::Fat32), false), Some(0x0C));
        assert_eq!(mbr_type(Kind::Basic, Some(Fs::Ntfs), true), Some(0x17));
        assert_eq!(mbr_type(Kind::Recovery, None, true), Some(0x27), "only data types have hidden variants");
    }

    #[test]
    fn guids_are_stored_mixed_endian() {
        let b = guid_bytes(GPT_BASIC).unwrap();
        assert_eq!(&b[..8], &[0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44]);
        assert_eq!(&b[8..], &[0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]);
        assert!(guid_bytes("nope").is_none());
    }
}
