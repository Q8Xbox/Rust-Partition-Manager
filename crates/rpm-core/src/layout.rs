//! A disk as the map draws it: partitions and the free gaps between them, in disk order.

use crate::model::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Index into `Disk::partitions`.
    Part(usize),
    /// Unallocated space where a new partition fits (already 1 MiB aligned).
    Free { offset: u64, size: u64 },
}

impl Slot {
    pub fn offset(&self, disk: &Disk) -> u64 {
        match *self {
            Slot::Part(i) => disk.partitions[i].offset,
            Slot::Free { offset, .. } => offset,
        }
    }

    pub fn size(&self, disk: &Disk) -> u64 {
        match *self {
            Slot::Part(i) => disk.partitions[i].size,
            Slot::Free { size, .. } => size,
        }
    }
}

/// Partitions and usable gaps in disk order. Logical partitions are shown in place of their
/// extended container, and space inside an extended partition is not offered (a new logical
/// partition needs diskpart, which this version does not drive).
pub fn slots(disk: &Disk) -> Vec<Slot> {
    let mut out = Vec::new();
    if disk.style == Style::Raw {
        return out;
    }
    // Occupied ranges: every partition, the extended container included.
    let mut taken: Vec<(u64, u64)> = disk.partitions.iter().map(|p| (p.offset, p.end())).collect();
    taken.sort();
    let mut cursor = disk.usable_start;
    let limit = disk.limit();
    let push_gap = |out: &mut Vec<Slot>, from: u64, to: u64| {
        let (a, b) = (align_up(from), align_down(to.min(limit)));
        if b > a && b - a >= MIN_GAP {
            out.push(Slot::Free { offset: a, size: b - a });
        }
    };
    let mut order: Vec<usize> = (0..disk.partitions.len()).filter(|&i| disk.partitions[i].kind != Kind::Extended).collect();
    order.sort_by_key(|&i| disk.partitions[i].offset);
    for (start, end) in taken {
        if start > cursor {
            push_gap(&mut out, cursor, start);
        }
        cursor = cursor.max(end);
    }
    push_gap(&mut out, cursor, limit);
    for i in order {
        out.push(Slot::Part(i));
    }
    out.sort_by_key(|s| s.offset(disk));
    out
}

/// Free space directly after a partition (what extending it can take).
pub fn free_after(disk: &Disk, offset: u64) -> u64 {
    let Some(p) = disk.by_offset(offset) else { return 0 };
    let end = p.end();
    let next = disk
        .partitions
        .iter()
        .filter(|q| q.offset >= end && !(p.logical && q.kind == Kind::Extended))
        .map(|q| q.offset)
        .min();
    let limit = if p.logical {
        // A logical partition can only grow inside its extended container.
        disk.partitions
            .iter()
            .find(|e| e.kind == Kind::Extended && e.offset <= p.offset && e.end() >= p.end())
            .map_or(end, |e| e.end())
    } else {
        disk.limit()
    };
    let stop = next.unwrap_or(limit).min(limit);
    align_down(stop).saturating_sub(end)
}

/// Total unallocated space the map shows.
pub fn free_total(disk: &Disk) -> u64 {
    slots(disk).iter().map(|s| if let Slot::Free { size, .. } = s { *size } else { 0 }).sum()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn part(offset_mib: u64, size_mib: u64, kind: Kind, letter: Option<char>) -> Partition {
        Partition {
            number: 0,
            offset: offset_mib * MIB,
            size: size_mib * MIB,
            kind,
            type_code: String::new(),
            name: String::new(),
            active: false,
            logical: false,
            hidden: false,
            volume: (kind == Kind::Basic || kind == Kind::Efi).then(|| Volume {
                path: String::new(),
                letter,
                label: String::new(),
                fs: if kind == Kind::Efi { "FAT32".into() } else { "NTFS".into() },
                capacity: size_mib * MIB,
                free: size_mib * MIB / 2,
                windows: false,
                encrypted: false,
            }),
        }
    }

    /// A 100 GiB GPT disk: EFI, MSR, C: (40 GiB), recovery, then free space to the end.
    pub fn disk() -> Disk {
        let mut d = Disk {
            number: 0,
            model: "Test".into(),
            serial: String::new(),
            bus: Bus::Nvme,
            ssd: Some(true),
            removable: false,
            size: 100 * GIB,
            style: Style::Gpt,
            usable_start: MIB,
            usable_end: 100 * GIB - MIB,
            partitions: vec![
                part(1, 100, Kind::Efi, None),
                part(101, 16, Kind::Msr, None),
                part(117, 40 * 1024, Kind::Basic, Some('C')),
                part(117 + 40 * 1024, 600, Kind::Recovery, None),
            ],
        };
        for (i, p) in d.partitions.iter_mut().enumerate() {
            p.number = i as u32 + 1;
        }
        d.partitions[2].volume.as_mut().unwrap().windows = true;
        d
    }

    #[test]
    fn gaps_are_found_and_aligned() {
        let d = disk();
        let s = slots(&d);
        assert_eq!(s.len(), 5);
        let Slot::Free { offset, size } = s[4] else { panic!("last slot should be free") };
        assert_eq!(offset, (117 + 40 * 1024 + 600) * MIB);
        assert_eq!(offset + size, 100 * GIB - MIB);
        assert_eq!(free_total(&d), size);
    }

    #[test]
    fn tiny_gaps_are_ignored() {
        let mut d = disk();
        d.partitions[1].offset += MIB; // a 1 MiB hole before MSR
        d.partitions[1].size -= MIB;
        assert_eq!(slots(&d).iter().filter(|s| matches!(s, Slot::Free { .. })).count(), 1);
    }

    #[test]
    fn free_after_stops_at_the_next_partition() {
        let d = disk();
        assert_eq!(free_after(&d, 117 * MIB), 0);
        let rec = 117 + 40 * 1024;
        assert_eq!(free_after(&d, rec * MIB), 100 * GIB - MIB - (rec + 600) * MIB);
    }

    #[test]
    fn mbr_space_stops_at_two_tebibytes() {
        let mut d = disk();
        d.style = Style::Mbr;
        d.size = 3 * TIB;
        d.usable_end = 3 * TIB;
        let last = *slots(&d).last().unwrap();
        assert_eq!(last.offset(&d) + last.size(&d), MBR_LIMIT);
    }
}
