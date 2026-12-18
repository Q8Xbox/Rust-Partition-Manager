//! Finding lost partitions: a deleted partition's data, and its boot sector, stay on the disk
//! until something writes over them. This reads the unallocated space only, looking for NTFS,
//! FAT32 and exFAT boot sectors (and NTFS's backup copy at a volume's end), and reports the
//! volumes that fit where they were found. It only reads; bringing one back is the planner's
//! `Op::Recover`.
//!
//! - Quick: the places partitions usually start (the start of each gap, every MiB in its first
//!   part, old cylinder boundaries), following on from the end of each volume found.
//! - Deep: every sector of the unallocated space, read start to end.

use crate::disks::Device;
use rpm_core::bootsect;
use rpm_core::model::{Disk, Fs, MIB};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::OVERLAPPED;
use windows::core::HSTRING;

/// Bytes read at a time in a deep scan.
const CHUNK: u64 = 4 * MIB;
/// How far into each gap the quick scan tries every MiB.
const QUICK_SPAN: u64 = 256 * MIB;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub offset: u64,
    pub size: u64,
    pub fs: Fs,
    pub label: String,
    /// Found by NTFS's backup boot sector (the first one is damaged).
    pub from_backup: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub disk: u32,
    pub deep: bool,
    pub total: u64,
    pub done: u64,
    pub found: Vec<Found>,
    pub elapsed_ms: u64,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

/// Unallocated ranges of a disk as they are, unaligned: where a lost partition can be.
pub fn gaps(d: &Disk) -> Vec<(u64, u64)> {
    let mut taken: Vec<(u64, u64)> = d.partitions.iter().map(|p| (p.offset, p.end())).collect();
    taken.sort();
    let mut out = Vec::new();
    let mut cursor = d.usable_start.max(512);
    for (a, b) in taken {
        if a > cursor + MIB {
            out.push((cursor, a));
        }
        cursor = cursor.max(b);
    }
    if d.usable_end > cursor + MIB {
        out.push((cursor, d.usable_end));
    }
    out
}

/// What a sector found at `at` says, if it is a volume that fits inside the gap `(lo, hi)`.
/// A boot sector is the start of its volume; an NTFS backup is its end.
pub fn judge(sector: &[u8], at: u64, lo: u64, hi: u64) -> Vec<Found> {
    let Some(info) = bootsect::read(sector) else { return vec![] };
    let mut out = Vec::new();
    if at + info.size <= hi {
        out.push(Found { offset: at, size: info.size, fs: info.fs, label: info.label.clone(), from_backup: false });
    }
    if let Some(start) = bootsect::ntfs_start_from_backup(sector, at)
        && start >= lo && start != at && start + info.size <= hi {
            out.push(Found { offset: start, size: info.size, fs: Fs::Ntfs, label: String::new(), from_backup: true });
        }
    out
}

/// Volumes that don't overlap each other, in disk order. A volume found by its first sector
/// wins over anything only a backup sector suggests (every boot sector also reads as the backup
/// of an imagined volume ending there).
pub fn tidy(mut found: Vec<Found>) -> Vec<Found> {
    found.sort_by_key(|f| (f.from_backup, f.offset));
    let mut out: Vec<Found> = Vec::new();
    for f in found {
        if out.iter().any(|g| f.offset < g.offset + g.size && g.offset < f.offset + f.size) {
            continue;
        }
        out.push(f);
    }
    out.sort_by_key(|f| f.offset);
    out
}

fn read_at(dev: &Device, buf: &mut [u8], offset: u64) -> bool {
    let mut ov = OVERLAPPED::default();
    ov.Anonymous.Anonymous.Offset = offset as u32;
    ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let mut got = 0u32;
    let len = buf.len();
    unsafe { ReadFile(dev.0, Some(buf), Some(&mut got), Some(&mut ov)) }.is_ok() && got as usize == len
}

struct Aligned {
    raw: Vec<u8>,
    start: usize,
}

impl Aligned {
    fn new(len: u64) -> Aligned {
        let raw = vec![0u8; len as usize + 4096];
        let start = raw.as_ptr().align_offset(4096);
        Aligned { raw, start }
    }

    fn slice(&mut self, len: u64) -> &mut [u8] {
        &mut self.raw[self.start..self.start + len as usize]
    }
}

/// Places a partition usually starts inside a gap: its start, every MiB in its first part, and
/// the cylinder boundaries old tools used (sector 63, then every 16065 sectors).
fn quick_points(lo: u64, hi: u64, sector: u64) -> Vec<u64> {
    let mut v = vec![lo.div_ceil(sector) * sector];
    let mut m = lo.div_ceil(MIB) * MIB;
    while m < hi && m < lo + QUICK_SPAN {
        v.push(m);
        m += MIB;
    }
    let cyl = 16065 * 512;
    let mut c = if lo <= 63 * 512 { 63 * 512 } else { (lo - 63 * 512).div_ceil(cyl) * cyl + 63 * 512 };
    while c < hi && c < lo + QUICK_SPAN {
        v.push(c);
        c += cyl;
    }
    // a volume that ended where the gap ends left its NTFS backup in the gap's last sector
    if hi >= sector {
        v.push(hi / sector * sector - sector);
    }
    v.sort();
    v.dedup();
    v.retain(|&p| p >= lo && p + sector <= hi);
    v
}

/// Scan one disk. `progress` is called a few times a second; returning false stops.
pub fn scan(disk: u32, deep: bool, progress: &mut dyn FnMut(&Report) -> bool) -> Report {
    let started = std::time::Instant::now();
    let mut r = Report { disk, deep, ..Default::default() };
    let (disks, _) = crate::disks::read();
    let Some(d) = disks.into_iter().find(|d| d.number == disk) else {
        r.error = Some("the disk is gone".into());
        return r;
    };
    let path = format!(r"\\.\PhysicalDrive{disk}");
    let dev = match unsafe {
        CreateFileW(&HSTRING::from(path.as_str()), GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN, None)
    } {
        Ok(h) if !h.is_invalid() => Device(h),
        Ok(_) => {
            r.error = Some("the disk could not be opened".into());
            return r;
        }
        Err(e) => {
            r.error = Some(e.message());
            return r;
        }
    };
    let sector = crate::disks::ioctl(&dev, windows::Win32::System::Ioctl::IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None)
        .map(|g| unsafe { std::ptr::read_unaligned(g.as_ptr() as *const windows::Win32::System::Ioctl::DISK_GEOMETRY_EX) }.Geometry.BytesPerSector as u64)
        .unwrap_or(512)
        .clamp(512, 4096);
    let gaps = gaps(&d);
    r.total = gaps.iter().map(|g| g.1 - g.0).sum();
    let mut found = Vec::new();
    let mut last = std::time::Instant::now();
    let mut before = 0u64;
    let mut buf = Aligned::new(CHUNK);
    'gaps: for &(lo, hi) in &gaps {
        if deep {
            let mut at = lo.div_ceil(sector) * sector;
            while at + sector <= hi {
                let len = CHUNK.min((hi - at) / sector * sector);
                let ok = read_at(&dev, buf.slice(len), at);
                let mut skip_to = at + len;
                if ok {
                    let b = buf.slice(len);
                    let mut o = 0;
                    while o < len {
                        let s = &b[o as usize..(o + sector) as usize];
                        // cheap test first: the boot signature
                        if s[510] == 0x55 && s[511] == 0xAA {
                            let hits = judge(s, at + o, lo, hi);
                            if let Some(f) = hits.iter().find(|f| !f.from_backup) {
                                // the rest of this volume is its own data: carry on after it
                                skip_to = skip_to.max(f.offset + f.size);
                            }
                            found.extend(hits);
                        }
                        o += sector;
                    }
                }
                at = skip_to.min(hi).div_ceil(sector) * sector;
                r.done = before + (at.min(hi) - lo);
                if last.elapsed().as_millis() >= 300 {
                    last = std::time::Instant::now();
                    r.elapsed_ms = started.elapsed().as_millis() as u64;
                    r.found = tidy(found.clone());
                    if !progress(&r) {
                        r.cancelled = true;
                        break 'gaps;
                    }
                }
            }
        } else {
            let mut points = quick_points(lo, hi, sector);
            let mut i = 0;
            while i < points.len() {
                let p = points[i];
                i += 1;
                if !read_at(&dev, buf.slice(sector), p) {
                    continue;
                }
                let hits = judge(buf.slice(sector), p, lo, hi);
                for f in &hits {
                    // a volume often follows the one before it: try right after its end
                    let next = f.offset + f.size;
                    for q in [next.div_ceil(sector) * sector, next.div_ceil(MIB) * MIB] {
                        if q + sector <= hi && !points[i..].contains(&q) {
                            points.insert(i, q);
                        }
                    }
                }
                found.extend(hits);
                r.done = before + (p - lo).min(hi - lo);
            }
        }
        before += hi - lo;
        r.done = before;
    }
    r.found = tidy(found);
    r.elapsed_ms = started.elapsed().as_millis() as u64;
    r.finished = !r.cancelled;
    progress(&r);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpm_core::model::{Bus, GIB, Kind, Partition, Style};

    fn ntfs(total_sectors: u64) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        b[0x0D] = 8;
        b[0x28..0x30].copy_from_slice(&total_sectors.to_le_bytes());
        b[510] = 0x55;
        b[511] = 0xAA;
        b
    }

    fn disk_with(parts: &[(u64, u64)]) -> Disk {
        Disk {
            number: 1,
            model: String::new(),
            serial: String::new(),
            bus: Bus::Sata,
            ssd: None,
            removable: false,
            size: 100 * GIB,
            style: Style::Gpt,
            usable_start: 17408,
            usable_end: 100 * GIB - 20480,
            partitions: parts
                .iter()
                .map(|&(o, s)| Partition { number: 1, offset: o, size: s, kind: Kind::Basic, type_code: String::new(), name: String::new(), active: false, logical: false, hidden: false, volume: None })
                .collect(),
        }
    }

    #[test]
    fn gaps_are_the_unallocated_space() {
        let d = disk_with(&[(MIB, 10 * GIB), (20 * GIB, 10 * GIB)]);
        let g = gaps(&d);
        assert_eq!(g, vec![(17408, MIB), (MIB + 10 * GIB, 20 * GIB), (30 * GIB, 100 * GIB - 20480)].into_iter().filter(|r| r.1 - r.0 > MIB).collect::<Vec<_>>());
    }

    #[test]
    fn volumes_are_judged_by_where_they_fit() {
        // a 1 GiB NTFS volume at 2 GiB, in a gap from 1 to 10 GiB
        let b = ntfs((GIB / 512) - 1);
        let f = judge(&b, 2 * GIB, GIB, 10 * GIB);
        assert_eq!(f.len(), 2, "as a start, and as a backup ending here");
        assert_eq!((f[0].offset, f[0].size, f[0].from_backup), (2 * GIB, GIB, false));
        assert_eq!(f[1].offset, GIB + 512);
        // too large for the gap: nothing
        assert!(judge(&b, 9 * GIB + MIB, 9 * GIB, 10 * GIB).iter().all(|f| f.from_backup));
        // the real start wins over the imagined volume its backup reading suggests
        let t = tidy(f);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].offset, t[0].from_backup), (2 * GIB, false));
        // a backup alone (its first sector gone) is kept
        let only = vec![Found { offset: GIB, size: GIB, fs: Fs::Ntfs, label: String::new(), from_backup: true }];
        assert_eq!(tidy(only).len(), 1);
    }

    #[test]
    fn quick_points_cover_the_usual_starts() {
        let p = quick_points(MIB, 10 * GIB, 512);
        assert!(p.contains(&MIB) && p.contains(&(2 * MIB)) && p.contains(&(255 * MIB)));
        assert!(!p.contains(&(300 * MIB)));
        assert!(p.contains(&(10 * GIB - 512)), "the gap's last sector, for an NTFS backup");
        let old = quick_points(512, GIB, 512);
        assert!(old.contains(&(63 * 512)) && old.contains(&((16065 + 63) * 512)));
    }

    #[test]
    fn a_scan_without_rights_reports() {
        let r = scan(9999, false, &mut |_| true);
        assert!(r.error.is_some() && !r.finished);
    }
}
