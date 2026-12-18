//! Partition type codes in both table styles, for operations that write a table entry
//! themselves: copying a partition, cloning a disk, recovering a lost partition, and
//! converting a disk between GPT and MBR with its partitions kept.

use crate::model::{Fs, GPT_HIDDEN, Kind, Partition, Style, kind_from_gpt, kind_from_mbr, mbr_hidden};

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

// ------------------------------------------------------------------ whole tables

/// PARTITION_STYLE values in DRIVE_LAYOUT_INFORMATION_EX.
const STYLE_MBR: i32 = 0;
const STYLE_GPT: i32 = 1;

/// One entry of a partition table, as Windows' DRIVE_LAYOUT_INFORMATION_EX holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub offset: u64,
    pub length: u64,
    pub number: u32,
    // MBR
    pub mbr_type: u8,
    pub boot: bool,
    pub hidden_sectors: u32,
    // GPT
    pub gpt_type: [u8; 16],
    pub gpt_id: [u8; 16],
    pub attributes: u64,
    pub name: [u16; 36],
}

impl Entry {
    pub fn empty() -> Entry {
        Entry { offset: 0, length: 0, number: 0, mbr_type: 0, boot: false, hidden_sectors: 0, gpt_type: [0; 16], gpt_id: [0; 16], attributes: 0, name: [0; 36] }
    }
}

/// A partition table (byte offsets as in the x64 structures; a test checks them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub style: Style,
    pub signature: u32,
    pub disk_id: [u8; 16],
    pub usable_start: u64,
    pub usable_length: u64,
    pub max_count: u32,
    pub entries: Vec<Entry>,
}

pub const HEAD: usize = 48;
pub const ENTRY: usize = 144;

fn get_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn get_u64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

impl Layout {
    pub fn parse(b: &[u8]) -> Option<Layout> {
        if b.len() < HEAD {
            return None;
        }
        let style = match get_u32(b, 0) as i32 {
            s if s == STYLE_GPT => Style::Gpt,
            s if s == STYLE_MBR => Style::Mbr,
            _ => return None,
        };
        let count = (get_u32(b, 4) as usize).min(b.len().saturating_sub(HEAD) / ENTRY);
        let mut l = Layout { style, signature: 0, disk_id: [0; 16], usable_start: 0, usable_length: 0, max_count: 0, entries: Vec::new() };
        if style == Style::Mbr {
            l.signature = get_u32(b, 8);
        } else {
            l.disk_id.copy_from_slice(&b[8..24]);
            l.usable_start = get_u64(b, 24);
            l.usable_length = get_u64(b, 32);
            l.max_count = get_u32(b, 40);
        }
        for i in 0..count {
            let e = &b[HEAD + i * ENTRY..HEAD + (i + 1) * ENTRY];
            let mut x = Entry::empty();
            x.offset = get_u64(e, 8);
            x.length = get_u64(e, 16);
            x.number = get_u32(e, 24);
            if style == Style::Mbr {
                x.mbr_type = e[32];
                x.boot = e[33] != 0;
                x.hidden_sectors = get_u32(e, 36);
            } else {
                x.gpt_type.copy_from_slice(&e[32..48]);
                x.gpt_id.copy_from_slice(&e[48..64]);
                x.attributes = get_u64(e, 64);
                for (k, c) in x.name.iter_mut().enumerate() {
                    *c = u16::from_le_bytes([e[72 + k * 2], e[73 + k * 2]]);
                }
            }
            l.entries.push(x);
        }
        Some(l)
    }

    /// The structure IOCTL_DISK_SET_DRIVE_LAYOUT_EX takes; every entry is written.
    pub fn bytes(&self) -> Vec<u8> {
        let mut entries = self.entries.clone();
        if self.style == Style::Mbr {
            // MBR tables come in groups of four slots
            while entries.len() < 4 || !entries.len().is_multiple_of(4) {
                entries.push(Entry::empty());
            }
        }
        let mut b = vec![0u8; HEAD + entries.len() * ENTRY];
        let style = if self.style == Style::Gpt { STYLE_GPT } else { STYLE_MBR } as u32;
        b[0..4].copy_from_slice(&style.to_le_bytes());
        b[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        if self.style == Style::Mbr {
            b[8..12].copy_from_slice(&self.signature.to_le_bytes());
        } else {
            b[8..24].copy_from_slice(&self.disk_id);
            b[24..32].copy_from_slice(&self.usable_start.to_le_bytes());
            b[32..40].copy_from_slice(&self.usable_length.to_le_bytes());
            b[40..44].copy_from_slice(&self.max_count.to_le_bytes());
        }
        for (i, x) in entries.iter().enumerate() {
            let e = &mut b[HEAD + i * ENTRY..HEAD + (i + 1) * ENTRY];
            e[0..4].copy_from_slice(&style.to_le_bytes());
            e[8..16].copy_from_slice(&x.offset.to_le_bytes());
            e[16..24].copy_from_slice(&x.length.to_le_bytes());
            e[24..28].copy_from_slice(&x.number.to_le_bytes());
            e[28] = 1; // RewritePartition
            if self.style == Style::Mbr {
                e[32] = x.mbr_type;
                e[33] = x.boot as u8;
                e[34] = (x.mbr_type != 0) as u8; // RecognizedPartition
                e[36..40].copy_from_slice(&x.hidden_sectors.to_le_bytes());
            } else {
                e[32..48].copy_from_slice(&x.gpt_type);
                e[48..64].copy_from_slice(&x.gpt_id);
                e[64..72].copy_from_slice(&x.attributes.to_le_bytes());
                for (k, c) in x.name.iter().enumerate() {
                    e[72 + k * 2..74 + k * 2].copy_from_slice(&c.to_le_bytes());
                }
            }
        }
        b
    }

    /// Partitions in use (MBR's empty slots left out).
    pub fn used(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.length > 0 && (self.style == Style::Gpt || e.mbr_type != 0))
    }

    /// The partitions this table describes, as the planner models them (no volumes: what is on
    /// them is known only once Windows reads the table). MBR's extended containers are left out.
    pub fn partitions(&self) -> Vec<Partition> {
        let containers: Vec<(u64, u64)> =
            self.used().filter(|e| self.style == Style::Mbr && kind_from_mbr(e.mbr_type) == Kind::Extended).map(|e| (e.offset, e.offset + e.length)).collect();
        let mut out: Vec<Partition> = self
            .used()
            .filter_map(|e| {
                let (kind, type_code, name, hidden) = if self.style == Style::Gpt {
                    let guid = guid_text(&e.gpt_type);
                    let kind = kind_from_gpt(&guid);
                    let end = e.name.iter().position(|&c| c == 0).unwrap_or(e.name.len());
                    (kind, format!("{{{guid}}}"), String::from_utf16_lossy(&e.name[..end]), kind == Kind::Basic && e.attributes & GPT_HIDDEN != 0)
                } else {
                    (kind_from_mbr(e.mbr_type), format!("0x{:02X}", e.mbr_type), String::new(), mbr_hidden(e.mbr_type))
                };
                if kind == Kind::Extended {
                    return None;
                }
                let logical = containers.iter().any(|&(a, z)| e.offset >= a && e.offset + e.length <= z);
                Some(Partition { number: e.number, offset: e.offset, size: e.length, kind, type_code, name, active: e.boot, logical, hidden, volume: None })
            })
            .collect();
        out.sort_by_key(|p| p.offset);
        out
    }

    /// MBR: lay out the chain of extended tables again, from the four primary slots and the
    /// logical partitions wherever they are. Windows' layout holds the chain as groups of four
    /// entries after the first four, one group per extended table (EBR): the logical partition
    /// it describes, then a link to the next EBR. Windows writes the EBRs from that. Each EBR
    /// sits in front of its partition: the first at the start of the extended partition, the
    /// others where they were if that still fits, otherwise up to 1 MB in front of their
    /// partition. GPT tables are left as they are.
    pub fn chain(&mut self, sector: u64) -> Result<(), String> {
        if self.style != Style::Mbr {
            return Ok(());
        }
        let sector = sector.max(512);
        let extended = |e: &Entry| e.length > 0 && kind_from_mbr(e.mbr_type) == Kind::Extended;
        while self.entries.len() < 4 {
            self.entries.push(Entry::empty());
        }
        let lba = |x: u64| u32::try_from(x / sector).map_err(|_| "past the reach of MBR".to_string());
        let mut out: Vec<Entry> = self.entries[..4].to_vec();
        for e in out.iter_mut() {
            if e.length == 0 || e.mbr_type == 0 {
                *e = Entry::empty();
            } else {
                e.hidden_sectors = lba(e.offset)?;
            }
        }
        let rest = &self.entries[4..];
        let mut logical: Vec<Entry> = rest.iter().filter(|e| e.length > 0 && e.mbr_type != 0 && !extended(e)).cloned().collect();
        logical.sort_by_key(|e| e.offset);
        let links: Vec<u64> = rest.iter().filter(|e| extended(e)).map(|e| e.offset).collect();
        let containers: Vec<(u64, u64)> = out.iter().filter(|e| extended(e)).map(|e| (e.offset, e.offset + e.length)).collect();
        let (start, end) = match containers.as_slice() {
            [] if logical.is_empty() => {
                self.entries = out;
                return Ok(());
            }
            [] => return Err("logical partitions without an extended partition".into()),
            [c] => *c,
            _ => return Err("more than one extended partition".into()),
        };
        // where each EBR goes
        let mut ebrs = Vec::with_capacity(logical.len());
        let mut prev_end = start;
        for (k, l) in logical.iter().enumerate() {
            let ebr = if k == 0 {
                start
            } else {
                let fits = |x: u64| x >= prev_end && x + sector <= l.offset && x.is_multiple_of(sector);
                match links.iter().copied().filter(|&x| fits(x)).max() {
                    Some(x) => x,
                    None if l.offset >= prev_end + sector => l.offset - (l.offset - prev_end).min(crate::model::MIB) / sector * sector,
                    None => return Err("a logical partition has no room in front of it for its extended table".into()),
                }
            };
            if l.offset < ebr + sector || l.offset + l.length > end {
                return Err("a logical partition does not fit inside the extended partition".into());
            }
            ebrs.push(ebr);
            prev_end = l.offset + l.length;
        }
        if logical.is_empty() {
            // an empty first EBR: nothing is left over from older tables
            out.extend((0..4).map(|_| Entry::empty()));
        }
        for (k, l) in logical.iter().enumerate() {
            let mut e = l.clone();
            e.hidden_sectors = lba(l.offset - ebrs[k])?;
            e.boot = false;
            let link = match (logical.get(k + 1), ebrs.get(k + 1)) {
                (Some(n), Some(&x)) => {
                    Entry { offset: x, length: n.offset + n.length - x, mbr_type: 0x05, hidden_sectors: lba(x - start)?, ..Entry::empty() }
                }
                _ => Entry::empty(),
            };
            out.extend([e, link, Entry::empty(), Entry::empty()]);
        }
        self.entries = out;
        Ok(())
    }

    /// Put a new entry in: GPT appends, MBR takes a free primary slot.
    pub fn add(&mut self, mut e: Entry) -> Result<(), String> {
        if self.style == Style::Gpt {
            if self.used().count() >= self.max_count.max(1) as usize {
                return Err("the partition table is full".into());
            }
            self.entries.retain(|x| x.length > 0);
            self.entries.push(e);
            return Ok(());
        }
        while self.entries.len() < 4 {
            self.entries.push(Entry::empty());
        }
        let slot = self.entries.iter().take(4).position(|x| x.mbr_type == 0 || x.length == 0).ok_or("all four MBR slots are taken")?;
        e.number = 0;
        self.entries[slot] = e;
        Ok(())
    }
}


/// "XXXXXXXX-XXXX-..." from a GUID as stored on the disk (the inverse of `guid_bytes`).
pub fn guid_text(b: &[u8; 16]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MIB;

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
    fn mbr_entry(offset_mib: u64, len_mib: u64, t: u8, hidden: u64) -> Entry {
        Entry { offset: offset_mib * MIB, length: len_mib * MIB, mbr_type: t, hidden_sectors: hidden as u32, number: 1, ..Entry::empty() }
    }

    /// As Windows reads a disk diskpart gave a primary partition, an extended one, and two
    /// logical partitions in it (each EBR 1 MB in front of its partition).
    fn with_logicals() -> Layout {
        let e = Entry::empty;
        let entries = vec![
            mbr_entry(1, 100, 0x07, 2048),
            Entry { number: 0, ..mbr_entry(101, 900, 0x0F, 101 * 2048) },
            e(),
            e(),
            mbr_entry(102, 300, 0x07, 2048),
            Entry { number: 0, ..mbr_entry(402, 301, 0x05, 301 * 2048) },
            e(),
            e(),
            mbr_entry(403, 300, 0x07, 2048),
            e(),
            e(),
            e(),
        ];
        Layout { style: Style::Mbr, signature: 1, disk_id: [0; 16], usable_start: 0, usable_length: 0, max_count: 0, entries }
    }

    #[test]
    fn a_chain_windows_wrote_comes_out_the_same() {
        let mut l = with_logicals();
        l.chain(512).unwrap();
        assert_eq!(l, with_logicals());
        let parts = l.partitions();
        assert_eq!(parts.iter().filter(|p| p.logical).count(), 2);
    }

    #[test]
    fn a_moved_logical_partition_gets_its_chain_rewritten() {
        // the second logical partition moves on: its EBR stays where it was
        let mut l = with_logicals();
        l.entries[8].offset = 500 * MIB;
        l.chain(512).unwrap();
        assert_eq!((l.entries[8].offset, l.entries[8].hidden_sectors), (500 * MIB, 98 * 2048));
        assert_eq!((l.entries[5].offset, l.entries[5].length), (402 * MIB, 398 * MIB));
        // the first one moves on past the old EBR: that EBR moves to 1 MB before its partition
        let mut l = with_logicals();
        l.entries[4].offset = 150 * MIB;
        l.entries[8].offset = 460 * MIB;
        l.chain(512).unwrap();
        assert_eq!(l.entries[4].hidden_sectors, 49 * 2048, "relative to the first EBR, at the start of the extended partition");
        assert_eq!((l.entries[5].offset, l.entries[5].length, l.entries[5].hidden_sectors), (459 * MIB, 301 * MIB, 358 * 2048));
        assert_eq!(l.entries[8].hidden_sectors, 2048);
        // entries in any order come out as groups
        let mut l = with_logicals();
        l.entries.swap(4, 8);
        l.chain(512).unwrap();
        assert_eq!(l, with_logicals());
        assert_eq!(Layout::parse(&l.bytes()).unwrap().entries.len(), 12);
    }

    #[test]
    fn a_chain_that_cannot_be_written_is_refused() {
        // no room for the first EBR
        let mut l = with_logicals();
        l.entries[4].offset = 101 * MIB;
        assert!(l.chain(512).is_err());
        // the second partition right against the first: nowhere for its EBR
        let mut l = with_logicals();
        l.entries[8].offset = 402 * MIB;
        assert!(l.chain(512).is_err());
        // out of the extended partition
        let mut l = with_logicals();
        l.entries[8].offset = 900 * MIB;
        assert!(l.chain(512).is_err());
        // an extended partition with nothing in it keeps an empty first EBR
        let mut l = with_logicals();
        l.entries.truncate(4);
        l.chain(512).unwrap();
        assert_eq!(l.entries.len(), 8);
    }

    #[test]
    fn layouts_round_trip_through_bytes() {
        let mut e = Entry::empty();
        e.offset = MIB;
        e.length = 100 * MIB;
        e.gpt_type = guid_bytes(GPT_BASIC).unwrap();
        e.gpt_id = [7u8; 16];
        e.attributes = GPT_HIDDEN;
        e.name[0] = 'D' as u16;
        let l = Layout { style: Style::Gpt, signature: 0, disk_id: [7u8; 16], usable_start: 17408, usable_length: 1 << 30, max_count: 128, entries: vec![e] };
        assert_eq!(Layout::parse(&l.bytes()).unwrap(), l);
        // MBR fills up to four slots
        let mut m = Layout { style: Style::Mbr, signature: 0xDEAD_BEEF, disk_id: [0; 16], usable_start: 0, usable_length: 0, max_count: 0, entries: vec![] };
        let mut x = Entry::empty();
        x.offset = MIB;
        x.length = MIB * 10;
        x.mbr_type = 0x07;
        x.hidden_sectors = 2048;
        m.add(x.clone()).unwrap();
        let back = Layout::parse(&m.bytes()).unwrap();
        assert_eq!(back.entries.len(), 4);
        assert_eq!(back.signature, 0xDEAD_BEEF);
        assert_eq!(back.used().count(), 1);
        assert_eq!(back.entries[0].hidden_sectors, 2048);
        for _ in 0..3 {
            m.add(x.clone()).unwrap();
        }
        assert!(m.add(x).is_err(), "a fifth primary partition has no slot");
    }

    #[test]
    fn tables_become_partitions() {
        let mut l = Layout { style: Style::Gpt, signature: 0, disk_id: [1; 16], usable_start: 17408, usable_length: 1 << 30, max_count: 128, entries: vec![] };
        for (i, (kind, off)) in [(Kind::Efi, MIB), (Kind::Basic, 200 * MIB), (Kind::Msr, 101 * MIB)].into_iter().enumerate() {
            let mut e = Entry::empty();
            e.offset = off;
            e.length = 99 * MIB;
            e.number = i as u32 + 1;
            e.gpt_type = guid_bytes(gpt_type(kind).unwrap()).unwrap();
            l.entries.push(e);
        }
        l.entries[1].attributes = GPT_HIDDEN;
        l.entries[1].name[..4].copy_from_slice(&[68, 97, 116, 97]);
        let parts = Layout::parse(&l.bytes()).unwrap().partitions();
        assert_eq!(parts.iter().map(|p| p.kind).collect::<Vec<_>>(), vec![Kind::Efi, Kind::Msr, Kind::Basic], "in disk order");
        assert!(parts[2].hidden && parts[2].name == "Data" && parts[2].volume.is_none());
        // MBR: the extended container is not a partition, what is inside it is logical
        let mut m = Layout { style: Style::Mbr, signature: 9, disk_id: [0; 16], usable_start: 0, usable_length: 0, max_count: 0, entries: vec![] };
        for (t, off, len) in [(0x07u8, MIB, 10 * MIB), (0x0F, 20 * MIB, 100 * MIB), (0, 0, 0), (0, 0, 0), (0x07, 21 * MIB, 50 * MIB)] {
            let mut e = Entry::empty();
            (e.mbr_type, e.offset, e.length) = (t, off, len);
            m.entries.push(e);
        }
        let parts = m.partitions();
        assert_eq!(parts.len(), 2);
        assert!(!parts[0].logical && parts[1].logical);
        // too short to be a table
        assert!(Layout::parse(&[1, 0, 0]).is_none());
    }
}
