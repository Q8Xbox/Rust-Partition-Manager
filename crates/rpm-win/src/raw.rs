//! The disk engine: operations Windows' Storage module does not offer, done on the disk's sectors
//! and partition table directly. Moving and copying partitions, cloning a disk, converting a
//! disk between GPT and MBR with its partitions kept, and writing back a lost partition's entry.
//!
//! The order of every operation keeps the old state readable for as long as possible:
//! - data are copied first, and the table changes last, in one IOCTL_DISK_SET_DRIVE_LAYOUT_EX;
//! - if writing a table fails, the table read at the start is written back;
//! - a volume being changed is locked and dismounted first, so nothing writes to it meanwhile.
//!   Windows refuses the lock while a program has files open on it; then nothing has changed.
//!
//! Volumes in use are read through a shadow copy (VSS): a frozen, consistent view of the volume
//! while Windows keeps running. On NTFS only the clusters in use are copied (the volume's
//! free-space bitmap says which), so a half-empty partition copies in half the time.
//!
//! Everything here needs administrator rights; the window runs it in the elevated helper.

use crate::disks::{self, Device};
use crate::storage;
use rpm_core::bootsect;
use rpm_core::model::{Disk, Fs, GPT_HIDDEN, Kind, MIB, Partition, Style, kind_from_mbr, mbr_hidden};
use rpm_core::ops::{self, ConvertRoute, Op, Target};
use rpm_core::script;
use rpm_core::table::{self, Entry, Layout, guid_text};
use std::ffi::c_void;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
use windows::Win32::System::Ioctl::*;
use windows::core::{GUID, HSTRING};

/// Called with (bytes done, bytes in all) while data are copied. While a copy is read back and
/// checked, `bytes in all` carries the `VERIFYING` bit.
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64);

/// Set in the total passed to `Progress` while a copy is being checked.
pub const VERIFYING: u64 = 1 << 63;

/// Bytes read and written at a time.
const CHUNK: u64 = 8 * MIB;
/// Holes in the in-use map smaller than this are copied anyway: fewer, larger reads are faster.
const JOIN: u64 = MIB;

// ------------------------------------------------------------------ devices

fn open(path: &str, write: bool) -> Result<Device, String> {
    let access = if write { GENERIC_READ.0 | GENERIC_WRITE.0 } else { GENERIC_READ.0 };
    let h = unsafe {
        CreateFileW(&HSTRING::from(path), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH, None)
    }
    .map_err(|e| format!("{path}: {}", e.message()))?;
    if h.is_invalid() {
        return Err(format!("{path} could not be opened"));
    }
    Ok(Device(h))
}

fn disk_path(n: u32) -> String {
    format!(r"\\.\PhysicalDrive{n}")
}

/// An IOCTL that returns nothing.
fn control(dev: &Device, code: u32, input: Option<&[u8]>) -> Result<(), String> {
    let mut got = 0u32;
    unsafe { DeviceIoControl(dev.0, code, input.map(|i| i.as_ptr() as *const c_void), input.map_or(0, |i| i.len() as u32), None, 0, Some(&mut got), None) }
        .map_err(|e| e.message())
}

/// Bytes per logical sector.
fn sector_size(dev: &Device) -> Result<u64, String> {
    let g = disks::ioctl(dev, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None).ok_or("the disk did not report its geometry")?;
    let g = unsafe { std::ptr::read_unaligned(g.as_ptr() as *const DISK_GEOMETRY_EX) };
    Ok((g.Geometry.BytesPerSector as u64).clamp(512, 4096))
}

/// Length of a volume device (a shadow copy, or a volume) in bytes.
fn length(dev: &Device) -> Option<u64> {
    let b = disks::ioctl(dev, IOCTL_DISK_GET_LENGTH_INFO, None)?;
    Some(b[0])
}

/// A buffer aligned to 4096 bytes, as unbuffered reads and writes require.
struct Buf {
    raw: Vec<u8>,
    start: usize,
}

impl Buf {
    fn new(len: u64) -> Buf {
        let raw = vec![0u8; len as usize + 4096];
        let start = raw.as_ptr().align_offset(4096);
        Buf { raw, start }
    }

    fn get(&mut self, len: u64) -> &mut [u8] {
        &mut self.raw[self.start..self.start + len as usize]
    }
}

fn overlapped(offset: u64) -> OVERLAPPED {
    let mut ov = OVERLAPPED::default();
    ov.Anonymous.Anonymous.Offset = offset as u32;
    ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    ov
}

fn read_at(dev: &Device, offset: u64, buf: &mut [u8]) -> Result<(), String> {
    let mut ov = overlapped(offset);
    let mut got = 0u32;
    let len = buf.len();
    unsafe { ReadFile(dev.0, Some(buf), Some(&mut got), Some(&mut ov)) }.map_err(|e| format!("reading at {offset}: {}", e.message()))?;
    if got as usize != len {
        return Err(format!("reading at {offset}: only {got} of {len} bytes"));
    }
    Ok(())
}

fn write_at(dev: &Device, offset: u64, buf: &[u8]) -> Result<(), String> {
    let mut ov = overlapped(offset);
    let mut got = 0u32;
    unsafe { WriteFile(dev.0, Some(buf), Some(&mut got), Some(&mut ov)) }.map_err(|e| format!("writing at {offset}: {}", e.message()))?;
    if got as usize != buf.len() {
        return Err(format!("writing at {offset}: only {got} of {} bytes", buf.len()));
    }
    Ok(())
}

/// Read one sector, change it, write it back.
fn patch_sector(dev: &Device, offset: u64, sector: u64, f: impl FnOnce(&mut [u8])) -> Result<(), String> {
    let mut b = Buf::new(sector);
    read_at(dev, offset, b.get(sector))?;
    f(b.get(sector));
    write_at(dev, offset, b.get(sector))
}

/// Ranges sorted, with overlapping and touching ones joined: each byte appears once, in order.
fn normalize(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut v: Vec<(u64, u64)> = ranges.iter().copied().filter(|r| r.1 > 0).collect();
    v.sort();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len());
    for (o, l) in v {
        match out.last_mut() {
            Some(r) if o <= r.0 + r.1 => r.1 = r.1.max(o + l - r.0),
            _ => out.push((o, l)),
        }
    }
    out
}

/// Copy byte ranges (relative to each side's base) from one device to another, in order, or in
/// reverse order when a partition moves towards the end of its own disk over itself. In either
/// order, every byte is read before the copy could write over it.
fn copy(src: &Device, src_base: u64, dst: &Device, dst_base: u64, ranges: &[(u64, u64)], reverse: bool, progress: Progress) -> Result<(), String> {
    let ranges = normalize(ranges);
    let total: u64 = ranges.iter().map(|r| r.1).sum();
    let started = std::time::Instant::now();
    crate::log::line(&format!(
        "copying {total} bytes in {} ranges from {src_base} to {dst_base}{}",
        ranges.len(),
        if reverse { ", last range first" } else { "" }
    ));
    let result = copy_ranges(src, src_base, dst, dst_base, &ranges, total, reverse, progress);
    let secs = started.elapsed().as_secs_f64().max(0.001);
    match &result {
        Ok(()) => crate::log::line(&format!("copied in {secs:.1} s ({:.0} MB/s)", total as f64 / secs / 1e6)),
        Err(e) => crate::log::line(&format!("copying stopped after {secs:.1} s: {e}")),
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn copy_ranges(src: &Device, src_base: u64, dst: &Device, dst_base: u64, ranges: &[(u64, u64)], total: u64, reverse: bool, progress: Progress) -> Result<(), String> {
    copy_pieces(src, src_base, dst, dst_base, &pieces(ranges, CHUNK, reverse), total, None, progress)
}

/// The ranges cut into pieces of at most `piece` bytes, in the order they are copied.
fn pieces(ranges: &[(u64, u64)], piece: u64, reverse: bool) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for &(o, l) in ranges {
        let mut at = 0;
        while at < l {
            let n = piece.min(l - at);
            out.push((o + at, n));
            at += n;
        }
    }
    if reverse {
        out.reverse();
    }
    out
}

/// Where a copy that can be resumed stands, and how it records that.
struct Checkpoints<'a> {
    /// Bytes already copied (in copying order) by an earlier run: skipped.
    skip: u64,
    /// The widest stretch of the source a checkpoint may cover (see `MoveJournal::span`).
    span: u64,
    /// Record that every piece before this many bytes is on the disk.
    save: &'a mut dyn FnMut(u64) -> Result<(), String>,
}

#[allow(clippy::too_many_arguments)]
fn copy_pieces(src: &Device, src_base: u64, dst: &Device, dst_base: u64, pieces: &[(u64, u64)], total: u64, mut journal: Option<Checkpoints>, progress: Progress) -> Result<(), String> {
    let mut done = 0u64;
    let mut buf = Buf::new(pieces.iter().map(|p| p.1).max().unwrap_or(CHUNK).max(4096));
    let mut last = std::time::Instant::now();
    let mut saved_at = std::time::Instant::now();
    // the source stretch the pieces since the last checkpoint came from
    let mut batch: Option<(u64, u64)> = None;
    // a checksum of every piece as it was read, to check the copy against afterwards (the source
    // may be gone by then: a move over itself writes over it)
    let mut sums: Vec<(u64, u64, u32)> = Vec::with_capacity(pieces.len());
    progress(0, total);
    for &(o, n) in pieces {
        if let Some(j) = journal.as_mut() {
            if done < j.skip {
                done += n;
                continue;
            }
            let wider = batch.map_or((o, o + n), |(lo, hi)| (lo.min(o), hi.max(o + n)));
            if batch.is_some() && (wider.1 - wider.0 > j.span || saved_at.elapsed().as_secs() >= 2) {
                // everything so far is on the disk before the journal says so
                unsafe { FlushFileBuffers(dst.0) }.map_err(|e| e.message())?;
                (j.save)(done)?;
                saved_at = std::time::Instant::now();
                batch = Some((o, o + n));
            } else {
                batch = Some(wider);
            }
        }
        #[cfg(test)]
        if tests::power_cut(dst, dst_base + o, n) {
            return Err("power cut".into());
        }
        // the real-disk tests slow a move down to cut it part-way (debug builds only)
        #[cfg(debug_assertions)]
        if let Some(ms) = std::env::var("RPM_TEST_SLOW_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let b = buf.get(n);
        read_at(src, src_base + o, b)?;
        sums.push((o, n, crc32fast::hash(b)));
        write_at(dst, dst_base + o, b)?;
        done += n;
        if last.elapsed().as_millis() >= 250 {
            last = std::time::Instant::now();
            progress(done, total);
        }
    }
    unsafe { FlushFileBuffers(dst.0) }.map_err(|e| e.message())?;
    verify(dst, dst_base, &sums, &mut buf, progress)?;
    if let Some(j) = journal.as_mut() {
        (j.save)(done)?;
    }
    progress(total, total);
    Ok(())
}

/// Read back what was written and compare it with what was read. The device is opened without
/// Windows' cache, so this reads the disk itself.
fn verify(dst: &Device, dst_base: u64, sums: &[(u64, u64, u32)], buf: &mut Buf, progress: Progress) -> Result<(), String> {
    let total: u64 = sums.iter().map(|s| s.1).sum();
    let started = std::time::Instant::now();
    let mut last = started;
    let mut done = 0u64;
    progress(0, total | VERIFYING);
    for &(o, n, sum) in sums {
        let b = buf.get(n);
        read_at(dst, dst_base + o, b)?;
        #[cfg(test)]
        tests::spoil(dst_base + o, b);
        if crc32fast::hash(b) != sum {
            let e = format!(
                "the copy does not match the original at byte {} of the destination ({n} bytes from there). The disk may be failing: check its health before using this partition",
                dst_base + o
            );
            crate::log::line(&format!("verification failed: {e}"));
            return Err(e);
        }
        done += n;
        if last.elapsed().as_millis() >= 250 {
            last = std::time::Instant::now();
            progress(done, total | VERIFYING);
        }
    }
    if total > 0 {
        let secs = started.elapsed().as_secs_f64().max(0.001);
        crate::log::line(&format!("verified {total} bytes in {} pieces in {secs:.1} s: the copy matches", sums.len()));
    }
    Ok(())
}

// ------------------------------------------------------------------ volumes

/// A volume locked by this process: nothing else reads or writes it until dropped, when Windows
/// mounts it again (wherever its partition now is).
struct Lock(Device);

fn lock(volume_path: &str, name: &str) -> Result<Lock, String> {
    let dev = open(volume_path.trim_end_matches('\\'), true)?;
    for _ in 0..12 {
        if control(&dev, FSCTL_LOCK_VOLUME, None).is_ok() {
            crate::log::line(&format!("locked {name} ({volume_path})"));
            return Ok(Lock(dev));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    crate::log::line(&format!("could not lock {name} ({volume_path}): in use"));
    Err(format!("{name} is in use: close the programs and windows that have files open on it, then try again."))
}

impl Lock {
    fn dismount(&self) {
        let _ = control(&self.0, FSCTL_DISMOUNT_VOLUME, None);
    }
}

fn volume_name(p: &Partition) -> String {
    match p.letter() {
        Some(l) => format!("{l}:"),
        None => format!("The partition at {} MB", p.offset / MIB),
    }
}

/// Clusters in use on an NTFS volume, as byte ranges from its start (small holes joined).
/// None when the volume won't say; then everything is copied.
fn used_ranges(vol: &Device, cluster: u64, limit: u64) -> Option<Vec<(u64, u64)>> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    let mut push = |c: u64, n: u64| {
        let (o, l) = (c * cluster, n * cluster);
        match runs.last_mut() {
            Some(r) if o <= r.0 + r.1 + JOIN => r.1 = o + l - r.0,
            _ => runs.push((o, l)),
        }
    };
    let mut lcn: i64 = 0;
    let mut out = vec![0u64; 128 * 1024]; // 1 MiB of bitmap per call: 8 million clusters
    loop {
        let input = lcn.to_le_bytes();
        let mut got = 0u32;
        let r = unsafe {
            DeviceIoControl(vol.0, FSCTL_GET_VOLUME_BITMAP, Some(input.as_ptr() as *const c_void), 8, Some(out.as_mut_ptr() as *mut c_void), (out.len() * 8) as u32, Some(&mut got), None)
        };
        let more = match r {
            Ok(()) => false,
            Err(e) if e.code().0 as u32 == 0x8007_00EA => true, // ERROR_MORE_DATA: one more call
            Err(_) => return None,
        };
        let start = out[0] as i64;
        let clusters = out[1] as i64; // clusters from `start` to the end of the volume
        let bytes = unsafe { std::slice::from_raw_parts(out.as_ptr().add(2) as *const u8, (got as usize).saturating_sub(16)) };
        let n = (clusters.max(0) as u64).min(bytes.len() as u64 * 8);
        let mut i = 0u64;
        while i < n {
            let byte = bytes[(i / 8) as usize];
            if i.is_multiple_of(8) && (byte == 0 || byte == 0xFF) && i + 8 <= n {
                if byte == 0xFF {
                    push(start as u64 + i, 8);
                }
                i += 8;
                continue;
            }
            if byte >> (i % 8) & 1 == 1 {
                push(start as u64 + i, 1);
            }
            i += 1;
        }
        if !more || n == 0 {
            break;
        }
        lcn = start + n as i64;
    }
    for r in &mut runs {
        r.1 = r.1.min(limit.saturating_sub(r.0));
    }
    runs.retain(|r| r.1 > 0);
    Some(runs)
}

/// A shadow copy of a volume, deleted when dropped.
struct Shadow {
    id: String,
    dev: Option<Device>,
}

impl Shadow {
    fn take(volume_path: &str) -> Result<Shadow, String> {
        let out = storage::run(&script::shadow_create(volume_path))?;
        let line = out.lines().rev().find_map(|l| l.trim().strip_prefix("RESULT=")).ok_or("no shadow copy was reported")?;
        let (id, device) = line.split_once('|').ok_or("unexpected shadow copy answer")?;
        let mut s = Shadow { id: id.to_string(), dev: None };
        s.dev = Some(open(device.trim(), false)?);
        crate::log::line(&format!("shadow copy {} of {volume_path} at {}", s.id, device.trim()));
        Ok(s)
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        self.dev = None;
        if let Some(s) = script::shadow_delete(&self.id) {
            let _ = storage::run(&s);
        }
    }
}

/// Where a partition's sectors are read from while Windows keeps running.
struct Source {
    /// Read from `dev` at `base`.
    base: u64,
    /// Byte ranges to copy, from the start of the partition.
    ranges: Vec<(u64, u64)>,
    fs: Option<Fs>,
    shadow: Option<Shadow>,
    _lock: Option<Lock>,
    disk: Option<Device>,
}

impl Source {
    fn dev(&self) -> &Device {
        self.shadow.as_ref().and_then(|s| s.dev.as_ref()).or(self.disk.as_ref()).expect("a source device")
    }
}

/// Open a partition for reading: through a shadow copy (NTFS in use), under a lock (other
/// volumes), or straight from the disk (no volume: nothing in Windows writes there).
fn source(disk: u32, p: &Partition) -> Result<Source, String> {
    let fs = p.volume.as_ref().and_then(|v| v.fs_kind());
    let path = p.volume.as_ref().map(|v| v.path.clone()).filter(|s| !s.is_empty());
    let whole = vec![(0, p.size)];
    let Some(path) = path else {
        return Ok(Source { base: p.offset, ranges: whole, fs, shadow: None, _lock: None, disk: Some(open(&disk_path(disk), false)?) });
    };
    if fs == Some(Fs::Ntfs)
        && let Ok(s) = Shadow::take(&path) {
            let dev = s.dev.as_ref().expect("opened");
            let len = length(dev).unwrap_or(p.size).min(p.size);
            let mut boot = Buf::new(4096);
            read_at(dev, 0, boot.get(4096))?;
            let ranges = bootsect::ntfs_cluster(boot.get(4096)).and_then(|c| used_ranges(dev, c, len)).unwrap_or(vec![(0, len)]);
            return Ok(Source { base: 0, ranges, fs, shadow: Some(s), _lock: None, disk: None });
        }
    match lock(&path, &volume_name(p)) {
        Ok(l) => {
            let mut ranges = whole;
            if fs == Some(Fs::Ntfs) {
                let mut boot = Buf::new(4096);
                if read_at(&l.0, 0, boot.get(4096)).is_ok()
                    && let Some(r) = bootsect::ntfs_cluster(boot.get(4096)).and_then(|c| used_ranges(&l.0, c, p.size)) {
                        ranges = r;
                    }
            }
            Ok(Source { base: p.offset, ranges, fs, shadow: None, _lock: Some(l), disk: Some(open(&disk_path(disk), false)?) })
        }
        // a volume with no letter that won't lock (an EFI partition Windows holds): nothing writes
        // to it while Windows runs, so it is read as it is
        Err(_) if p.letter().is_none() => Ok(Source { base: p.offset, ranges: whole, fs, shadow: None, _lock: None, disk: Some(open(&disk_path(disk), false)?) }),
        Err(e) => Err(e),
    }
}

/// After copying a volume to `offset`: NTFS keeps a copy of its boot sector in its last sector,
/// which a shadow copy or the in-use map may leave out; write it from the first one.
fn finish_ntfs(dst: &Device, offset: u64, sector: u64) -> Result<(), String> {
    let mut b = Buf::new(sector.max(512));
    read_at(dst, offset, b.get(sector))?;
    let Some(info) = bootsect::read(b.get(sector)).filter(|i| i.fs == Fs::Ntfs) else { return Ok(()) };
    let backup = offset + info.size - info.sector as u64;
    write_at(dst, backup, b.get(sector))
}

// ------------------------------------------------------------------ partition tables

/// The disk's partition table, as Windows reports it.
fn read_layout(dev: &Device) -> Result<Layout, String> {
    let words = disks::ioctl(dev, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None).ok_or("the partition table could not be read")?;
    let b = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 8) };
    Layout::parse(b).ok_or_else(|| "the partition table is neither GPT nor MBR".to_string())
}

/// Write a whole table (every entry) and let Windows read it again.
fn write_layout(dev: &Device, l: &Layout) -> Result<(), String> {
    crate::log::line(&format!("writing a {} table with {} partitions:\n{}", text_style(l.style), l.used().count(), describe(l)));
    control(dev, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, Some(&l.bytes())).map_err(|e| format!("writing the partition table: {e}"))?;
    let _ = control(dev, IOCTL_DISK_UPDATE_PROPERTIES, None);
    Ok(())
}

fn text_style(s: Style) -> &'static str {
    match s {
        Style::Gpt => "GPT",
        Style::Mbr => "MBR",
        Style::Raw => "raw",
    }
}

/// One line per partition, for the log.
fn describe(l: &Layout) -> String {
    l.used()
        .map(|e| {
            let t = if l.style == Style::Gpt { guid_text(&e.gpt_type) } else { format!("0x{:02X}", e.mbr_type) };
            format!("  #{} at {} length {} type {t}", e.number, e.offset, e.length)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Start a fresh, empty table of a style (IOCTL_DISK_CREATE_DISK). Sector data are not touched.
fn create_table(dev: &Device, style: Style, signature: u32, disk_id: [u8; 16]) -> Result<(), String> {
    crate::log::line(&format!("starting an empty {} table", text_style(style)));
    let mut b = [0u8; 24];
    if style == Style::Gpt {
        b[0..4].copy_from_slice(&(PARTITION_STYLE_GPT.0 as u32).to_le_bytes());
        b[4..20].copy_from_slice(&disk_id);
        b[20..24].copy_from_slice(&(table::GPT_MAX as u32).to_le_bytes());
    } else {
        b[0..4].copy_from_slice(&(PARTITION_STYLE_MBR.0 as u32).to_le_bytes());
        b[4..8].copy_from_slice(&signature.to_le_bytes());
    }
    control(dev, IOCTL_DISK_CREATE_DISK, Some(&b)).map_err(|e| format!("starting a new partition table: {e}"))?;
    let _ = control(dev, IOCTL_DISK_UPDATE_PROPERTIES, None);
    Ok(())
}

fn new_id() -> [u8; 16] {
    let g = GUID::new().unwrap_or_else(|_| {
        // UuidCreate failing is near impossible; the clock still gives a unique enough value
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        GUID::from_u128(t ^ (std::process::id() as u128) << 64)
    });
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..16].copy_from_slice(&g.data4);
    b
}

fn new_signature() -> u32 {
    let id = new_id();
    u32::from_le_bytes([id[0], id[5], id[10], id[15]]) | 1
}

/// The table entry for a partition of this kind, at this place, in a table of this style.
fn entry_for(style: Style, kind: Kind, fs: Option<Fs>, offset: u64, length: u64, sector: u64, name: &str) -> Result<Entry, String> {
    let mut e = Entry::empty();
    e.offset = offset;
    e.length = length;
    if style == Style::Gpt {
        e.gpt_type = table::gpt_type(kind).and_then(table::guid_bytes).ok_or("no GPT type for this partition")?;
        e.gpt_id = new_id();
        for (k, c) in name.encode_utf16().take(36).enumerate() {
            e.name[k] = c;
        }
    } else {
        e.mbr_type = table::mbr_type(kind, fs, false).ok_or("no MBR type for this partition")?;
        e.hidden_sectors = u32::try_from(offset / sector).map_err(|_| "past the reach of MBR")?;
    }
    Ok(e)
}

/// The disk as Windows reports it now, and a partition on it.
fn fresh(disk: u32) -> Result<Disk, String> {
    let (disks, _) = disks::read();
    disks.into_iter().find(|d| d.number == disk).ok_or_else(|| format!("disk {disk} is gone"))
}

fn find(d: &Disk, at: &Target) -> Result<Partition, String> {
    d.partitions
        .iter()
        .find(|p| p.offset == at.offset && p.size.abs_diff(at.size) <= rpm_core::model::ALIGN)
        .cloned()
        .ok_or_else(|| "the partition is not where the plan expected it".into())
}

/// Let the Storage module see the new table, and give a partition its letter.
fn settle(disk: u32, offset: u64, letter: Option<char>) -> Result<(), String> {
    // Windows mounts the new volume a moment after the table changes
    std::thread::sleep(std::time::Duration::from_millis(1500));
    storage::run(&script::settle(disk, offset, letter)).map(|_| ())
}

// ------------------------------------------------------------------ operations

/// Carry out a raw operation (see `Op::raw`), or a style conversion that keeps partitions.
/// Returns a note for the window, like storage::execute.
/// The planner refuses BitLocker volumes it knows about; this catches the rest (a volume without a
/// drive letter, or one encrypted since the disks were read) from the partition's first sector.
fn refuse_bitlocker(disk: u32, p: &Partition) -> Result<(), String> {
    let dev = open(&disk_path(disk), false)?;
    let sector = sector_size(&dev)?;
    let mut buf = Buf::new(sector);
    read_at(&dev, p.offset, buf.get(sector))?;
    if bootsect::bitlocker(buf.get(sector)) {
        return Err(format!(
            "{} is encrypted with BitLocker, so its sectors are not copied raw. Turn BitLocker off for it (Control Panel, BitLocker Drive Encryption), then try again",
            volume_name(p)
        ));
    }
    Ok(())
}

pub fn execute(op: &Op, progress: Progress) -> Result<String, String> {
    match op {
        Op::Move { at, new_offset } => move_partition(at, *new_offset, progress),
        Op::Copy { at, disk, offset, letter } => copy_partition(at, *disk, *offset, *letter, progress),
        Op::CloneDisk { src, dst } => clone_disk(*src, *dst, progress),
        Op::Recover { disk, offset, size, fs, letter } => recover(*disk, *offset, *size, *fs, *letter),
        Op::ConvertStyle { disk, style } => convert_keep(*disk, *style),
        Op::RestoreTable { disk, size, layout, letters } => restore_table(*disk, *size, layout, letters),
        Op::ResumeMove { disk, from, to, size } => resume_move(*disk, *from, *to, *size, progress),
        Op::SaveImage { disk, part, path } => save_image(*disk, part.as_ref(), path, progress),
        Op::RestoreImage { path, disk, size } => restore_image(path, *disk, *size, progress),
        Op::EraseDisk { disk, size, firmware } => erase_disk(*disk, *size, *firmware, progress),
        _ => Err("not a disk-engine operation".into()),
    }
}

fn move_partition(at: &Target, to: u64, progress: Progress) -> Result<String, String> {
    let d = fresh(at.disk)?;
    let p = find(&d, at)?;
    refuse_bitlocker(at.disk, &p)?;
    let recovery = p.kind == Kind::Recovery;
    if recovery {
        // Windows finds its recovery tools by where they are: it keeps a copy on C: meanwhile
        let _ = storage::run(&script::winre(false));
    }
    let r = move_inner(&d, &p, to, progress);
    let mut note = String::new();
    if recovery && storage::run(&script::winre(true)).is_err() {
        note = "winre".into();
    }
    r.map(|_| note)
}

fn move_inner(d: &Disk, p: &Partition, to: u64, progress: Progress) -> Result<(), String> {
    let dev = open(&disk_path(d.number), true)?;
    let sector = sector_size(&dev)?;
    let table = read_layout(&dev)?;
    let index = table.entries.iter().position(|e| e.offset == p.offset && e.length > 0).ok_or("the partition is not in the table")?;
    // Lock first: from here nothing else writes to it. The in-use map is read before dismounting.
    let mut ranges = vec![(0, p.size)];
    let lock = match p.volume.as_ref().map(|v| v.path.clone()).filter(|s| !s.is_empty()) {
        Some(path) => {
            let l = lock(&path, &volume_name(p))?;
            if p.volume.as_ref().and_then(|v| v.fs_kind()) == Some(Fs::Ntfs) {
                let mut boot = Buf::new(4096);
                if read_at(&l.0, 0, boot.get(4096)).is_ok()
                    && let Some(r) = bootsect::ntfs_cluster(boot.get(4096)).and_then(|c| used_ranges(&l.0, c, p.size)) {
                        ranges = r;
                        // and the backup boot sector at the very end
                        ranges.push((p.size - sector, sector));
                    }
            }
            l.dismount();
            Some(l)
        }
        None => None,
    };
    let e = &table.entries[index];
    let shift = to.abs_diff(p.offset);
    // Over itself, a checkpoint may cover no more of the source than the move's distance: then
    // nothing copied after it has overwritten what it covers, and copying it again is safe.
    let span = if shift >= p.size { u64::MAX } else { shift };
    let mut j = MoveJournal {
        disk: d.number,
        model: d.model.clone(),
        serial: d.serial.clone(),
        size: d.size,
        sector,
        from: p.offset,
        to,
        length: p.size,
        style: table.style,
        gpt_type: e.gpt_type,
        attributes: e.attributes,
        mbr_type: e.mbr_type,
        fs: p.volume.as_ref().and_then(|v| v.fs_kind()),
        letter: p.letter(),
        // towards the end of the disk over itself: the last part first, so nothing is
        // overwritten before it is read
        reverse: to > p.offset,
        ranges: normalize(&ranges),
        piece: CHUNK.min(span),
        span,
        done: 0,
    };
    let journaled = journal_dir().is_some();
    if journaled {
        save_journal(&j)?;
        // Windows must not mount, check or write to the partition while it is half moved,
        // even after a power cut: until the move ends it carries a type Windows leaves alone.
        let mut hidden = table.clone();
        mark_moving(&mut hidden.entries[index], table.style);
        if let Err(e) = write_layout(&dev, &hidden) {
            let _ = write_layout(&dev, &table);
            delete_journal(d.number);
            return Err(e);
        }
    }
    run_move(&dev, &mut j, journaled, progress)?;
    drop(lock);
    // GPT keeps the letter (it follows the partition's id); MBR ties it to the offset
    settle(d.number, to, p.letter())
}

/// Copy what is left of a move, then give the partition its place and type in the table.
/// The journal goes once the table is written.
fn run_move(dev: &Device, j: &mut MoveJournal, journaled: bool, progress: Progress) -> Result<(), String> {
    let list = pieces(&j.ranges, j.piece, j.reverse);
    let total: u64 = list.iter().map(|p| p.1).sum();
    crate::log::line(&format!(
        "moving {} bytes from {} to {} ({} of {total} bytes already done; checkpoints every {} bytes of the source at most)",
        j.length, j.from, j.to, j.done, j.span
    ));
    let started = std::time::Instant::now();
    let copied = if journaled {
        let mut state = j.clone();
        let mut save = |done: u64| {
            state.done = done;
            save_journal(&state)
        };
        let r = copy_pieces(dev, j.from, dev, j.to, &list, total, Some(Checkpoints { skip: j.done, span: j.span, save: &mut save }), progress);
        if let Some(saved) = load_journal(j.disk) {
            j.done = saved.done;
        }
        r
    } else {
        copy_pieces(dev, j.from, dev, j.to, &list, total, None, progress)
    };
    crate::log::line(&format!("copying ended after {:.1} s", started.elapsed().as_secs_f64()));
    if let Err(e) = copied {
        return Err(if journaled {
            format!("{e}. The move stopped part-way; its progress is saved, so it can be finished later (the app offers it when it starts)")
        } else {
            e
        });
    }
    let sector = j.sector;
    if matches!(j.fs, Some(Fs::Ntfs | Fs::Fat32)) {
        patch_sector(dev, j.to, sector, |b| bootsect::set_position(b, j.to / sector))?;
        if j.fs == Some(Fs::Fat32) {
            patch_sector(dev, j.to + 6 * sector, sector, |b| bootsect::set_position(b, j.to / sector))?;
        } else {
            finish_ntfs(dev, j.to, sector)?;
        }
    }
    let old = read_layout(dev)?;
    let mut table = old.clone();
    let e = table.entries.iter_mut().find(|e| e.offset == j.from && e.length == j.length).ok_or("the partition is no longer where the move started")?;
    e.offset = j.to;
    e.gpt_type = j.gpt_type;
    e.attributes = j.attributes;
    e.mbr_type = j.mbr_type;
    // MBR: the sector counts, and for a logical partition its extended table, follow it
    table.chain(sector)?;
    if let Err(e) = write_layout(dev, &table) {
        let _ = write_layout(dev, &old);
        return Err(e);
    }
    if journaled {
        delete_journal(j.disk);
    }
    Ok(())
}

/// Finish a move that stopped part-way, from its journal.
fn resume_move(disk: u32, from: u64, to: u64, size: u64, progress: Progress) -> Result<String, String> {
    let mut j = load_journal(disk).ok_or("there is no unfinished move on this disk")?;
    if (j.from, j.to, j.length) != (from, to, size) {
        return Err("the unfinished move on this disk is not the one planned".into());
    }
    let d = fresh(disk)?;
    if (d.size, &d.model, &d.serial) != (j.size, &j.model, &j.serial) {
        return Err(format!("disk {disk} is not the disk the move started on"));
    }
    let dev = open(&disk_path(disk), true)?;
    if sector_size(&dev)? != j.sector {
        return Err(format!("disk {disk} is not the disk the move started on"));
    }
    let table = read_layout(&dev)?;
    if table.entries.iter().any(|e| e.offset == j.to && e.length == j.length && !moving(e, table.style)) {
        // the table was written before the journal could go: the move is complete
        crate::log::line("the move had already finished; only its journal was left");
        delete_journal(disk);
        return Ok(String::new());
    }
    if !table.entries.iter().any(|e| e.offset == j.from && e.length == j.length) {
        return Err("the partition table no longer matches the unfinished move".into());
    }
    run_move(&dev, &mut j, true, progress)?;
    settle(disk, j.to, j.letter)?;
    Ok(String::new())
}

// ------------------------------------------------------------------ move journal

/// A move in progress, saved where the window can find it after a power cut: the user's data
/// folder\journal\move-disk<N>.json. Pieces are copied in a fixed order, so `done` (bytes, in
/// that order) is all a restart needs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MoveJournal {
    pub disk: u32,
    pub model: String,
    pub serial: String,
    pub size: u64,
    pub sector: u64,
    pub from: u64,
    pub to: u64,
    pub length: u64,
    pub style: Style,
    /// The partition's own entry, given back when the move ends (it is hidden meanwhile).
    pub gpt_type: [u8; 16],
    pub attributes: u64,
    pub mbr_type: u8,
    pub fs: Option<Fs>,
    pub letter: Option<char>,
    pub reverse: bool,
    /// What is copied, relative to the partition's start.
    pub ranges: Vec<(u64, u64)>,
    /// Bytes read and written at a time.
    pub piece: u64,
    /// The widest stretch of the source one checkpoint covers.
    pub span: u64,
    /// Bytes on the disk at the last checkpoint.
    pub done: u64,
}

impl MoveJournal {
    pub fn total(&self) -> u64 {
        self.ranges.iter().map(|r| r.1).sum()
    }
}

/// The type a partition carries while it moves: no Windows version mounts it.
const GPT_MOVING: &str = "52504D4D-4F56-494E-8000-000000000001";
const MBR_MOVING: u8 = 0x7F;

fn moving_guid() -> [u8; 16] {
    table::guid_bytes(GPT_MOVING).unwrap_or([0x52; 16])
}

fn mark_moving(e: &mut Entry, style: Style) {
    if style == Style::Gpt {
        e.gpt_type = moving_guid();
        // read-only, hidden and without a letter, should anything still look at it
        e.attributes |= 0x1000_0000_0000_0000 | GPT_HIDDEN | 0x8000_0000_0000_0000;
    } else {
        e.mbr_type = MBR_MOVING;
    }
}

fn moving(e: &Entry, style: Style) -> bool {
    if style == Style::Gpt { e.gpt_type == moving_guid() } else { e.mbr_type == MBR_MOVING }
}

static JOURNALS: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Where moves keep their journals (the apply helper sets it); without it a move has none.
pub fn set_journal_dir(dir: Option<&std::path::Path>) {
    *JOURNALS.lock().unwrap_or_else(|e| e.into_inner()) = dir.map(|d| d.to_path_buf());
}

fn journal_dir() -> Option<std::path::PathBuf> {
    JOURNALS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn journal_path(disk: u32) -> Option<std::path::PathBuf> {
    journal_dir().map(|d| d.join(format!("move-disk{disk}.json")))
}

/// Written to a new file, flushed to the disk, then put in place of the old one.
fn save_journal(j: &MoveJournal) -> Result<(), String> {
    use std::io::Write;
    let path = journal_path(j.disk).ok_or("no journal folder")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("the move journal: {e}"))?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| format!("the move journal: {e}"))?;
    f.write_all(&serde_json::to_vec(j).map_err(|e| e.to_string())?).map_err(|e| format!("the move journal: {e}"))?;
    f.sync_all().map_err(|e| format!("the move journal: {e}"))?;
    drop(f);
    std::fs::rename(&tmp, &path).map_err(|e| format!("the move journal: {e}"))
}

fn load_journal(disk: u32) -> Option<MoveJournal> {
    journal_path(disk).and_then(|p| read_journal(&p))
}

fn read_journal(p: &std::path::Path) -> Option<MoveJournal> {
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

fn delete_journal(disk: u32) {
    if let Some(p) = journal_path(disk) {
        let _ = std::fs::remove_file(p);
    }
}

/// Moves that stopped part-way, from the journals in `dir` (no administrator rights needed).
pub fn unfinished_moves(dir: &std::path::Path) -> Vec<MoveJournal> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<MoveJournal> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("move-disk") && n.ends_with(".json")))
        .filter_map(|e| read_journal(&e.path()))
        .collect();
    out.sort_by_key(|j| j.disk);
    out
}

fn copy_partition(at: &Target, disk: u32, offset: u64, letter: Option<char>, progress: Progress) -> Result<String, String> {
    let sd = fresh(at.disk)?;
    let p = find(&sd, at)?;
    refuse_bitlocker(at.disk, &p)?;
    let src = source(at.disk, &p)?;
    let dst = open(&disk_path(disk), true)?;
    let sector = sector_size(&dst)?;
    let mut table = read_layout(&dst)?;
    // into unallocated space: Windows lets a program write there, outside any volume
    copy(src.dev(), src.base, &dst, offset, &src.ranges, false, progress)?;
    if matches!(src.fs, Some(Fs::Ntfs | Fs::Fat32)) {
        let serial = u64::from_le_bytes(new_id()[..8].try_into().unwrap());
        patch_sector(&dst, offset, sector, |b| {
            bootsect::set_position(b, offset / sector);
            bootsect::set_serial(b, serial);
        })?;
        if src.fs == Some(Fs::Ntfs) {
            finish_ntfs(&dst, offset, sector)?;
        } else {
            patch_sector(&dst, offset + 6 * sector, sector, |b| {
                bootsect::set_position(b, offset / sector);
                bootsect::set_serial(b, serial);
            })?;
        }
    }
    drop(src);
    let style = table.style;
    table.add(entry_for(style, p.kind, p.volume.as_ref().and_then(|v| v.fs_kind()), offset, p.size, sector, &p.name)?)?;
    write_layout(&dst, &table)?;
    settle(disk, offset, letter).map(|_| String::new())
}

fn clone_disk(src: u32, dst: u32, progress: Progress) -> Result<String, String> {
    // A copy of the disk Windows runs from keeps its identity (disk and partition ids), so it
    // starts like the original; Windows keeps it offline while both are connected.
    let keep = fresh(src)?.partitions.iter().any(Partition::is_windows);
    clone_inner(src, dst, keep, progress)?;
    Ok(if keep { "clone-boot".into() } else { String::new() })
}

/// Replace everything on `dst` with the partitions of `src`; `keep`: with `src`'s disk and
/// partition ids, else new ones.
fn clone_inner(src: u32, dst: u32, keep_identity: bool, progress: Progress) -> Result<(), String> {
    let sd = fresh(src)?;
    let dd = fresh(dst)?;
    for p in &sd.partitions {
        refuse_bitlocker(src, p)?;
    }
    let s_dev = open(&disk_path(src), false)?;
    let source_table = read_layout(&s_dev)?;
    let d_dev = open(&disk_path(dst), true)?;
    let sector = sector_size(&d_dev)?;
    if sector != sector_size(&s_dev)? {
        return Err("the two disks use different sector sizes, so a sector-by-sector clone would not work".into());
    }
    // Everything on the destination goes: lock its volumes first, so no program is cut off midway.
    let mut locks = Vec::new();
    for p in &dd.partitions {
        if let Some(path) = p.volume.as_ref().map(|v| v.path.clone()).filter(|s| !s.is_empty()) {
            let l = lock(&path, &volume_name(p))?;
            l.dismount();
            locks.push(l);
        }
    }
    // An empty table with a new identity: the old volumes disappear, the space is all free.
    create_table(&d_dev, sd.style, new_signature(), new_id())?;
    drop(locks);
    let blank = read_layout(&d_dev)?;
    // MBR keeps boot code in its first sector and sometimes in the gap before the first partition.
    let first = sd.partitions.iter().map(|p| p.offset).min().unwrap_or(MIB);
    if sd.style == Style::Mbr && first > sector {
        let len = (first - sector).min(MIB);
        copy(&s_dev, sector, &d_dev, sector, &[(0, len)], false, &mut |_, _| {})?;
    }
    // an extended partition is copied as its logical partitions; Windows writes its extended
    // tables with the partition table
    let parts: Vec<&Partition> = sd.partitions.iter().filter(|p| p.kind != Kind::Extended).collect();
    let total: u64 = parts.iter().map(|p| p.size).sum();
    let mut before = 0u64;
    for p in parts {
        let s = source(src, p)?;
        let mut report = |d: u64, t: u64| progress(before + d * p.size / t.max(1), total);
        copy(s.dev(), s.base, &d_dev, p.offset, &s.ranges, false, &mut report)?;
        if s.fs == Some(Fs::Ntfs) {
            finish_ntfs(&d_dev, p.offset, sector)?;
        }
        before += p.size;
    }
    // the table last
    let mut t = source_table.clone();
    if t.style == Style::Gpt {
        t.entries.retain(|e| e.length > 0);
        // the usable range is the destination's own, as Windows laid out its new table
        t.usable_start = blank.usable_start;
        t.usable_length = blank.usable_length;
        t.max_count = blank.max_count;
        if !keep_identity {
            t.disk_id = new_id();
            for e in &mut t.entries {
                e.gpt_id = new_id();
            }
        }
    } else {
        // MBR's slots stay in their groups of four
        t.chain(sector)?;
        if !keep_identity {
            t.signature = new_signature();
        }
    }
    write_layout(&d_dev, &t)?;
    if sd.style == Style::Mbr {
        // the boot code in front of the table, as the source has it
        let mut b = Buf::new(sector);
        read_at(&s_dev, 0, b.get(sector))?;
        let code = b.get(sector)[..440].to_vec();
        patch_sector(&d_dev, 0, sector, |x| x[..440].copy_from_slice(&code))?;
    }
    let _ = storage::run(&script::settle(dst, 0, None));
    Ok(())
}

// ------------------------------------------------------------------ image files

/// Run an image script and read the disk number Windows gave the image.
fn image_disk(script: &str) -> Result<u32, String> {
    let out = storage::run(script)?;
    out.lines().rev().find_map(|l| l.trim().strip_prefix("RESULT=")).and_then(|n| n.trim().parse().ok()).ok_or_else(|| "Windows did not say which disk the image is".into())
}

/// A disk, or one partition, into a new VHDX file. A disk image is exact (its disk and
/// partition ids too); a partition image is a disk of its own with that one partition. An
/// image left unfinished is deleted.
fn save_image(disk: u32, part: Option<&Target>, path: &str, progress: Progress) -> Result<String, String> {
    let d = fresh(disk)?;
    let size = match part {
        Some(at) => at.size + 2 * MIB,
        None => d.size,
    };
    let n = image_disk(&script::image_create(path, size))?;
    crate::log::line(&format!("the image {path} is attached as disk {n}"));
    let made = match part {
        Some(at) => open(&disk_path(n), true)
            .and_then(|dev| create_table(&dev, Style::Gpt, 0, new_id()))
            .and_then(|_| copy_partition(at, n, MIB, None, progress).map(|_| ())),
        None => clone_inner(disk, n, true, progress),
    };
    let detached = storage::run(&script::image_detach(path, made.is_err()));
    made?;
    detached.map_err(|e| format!("the image was written but could not be detached: {e}"))?;
    Ok(String::new())
}

/// Put an image back on a disk, replacing what is there, with the identity the image holds.
fn restore_image(path: &str, disk: u32, size: u64, progress: Progress) -> Result<String, String> {
    let d = fresh(disk)?;
    if d.system() {
        return Err("Windows is running from this disk".into());
    }
    if d.size < size {
        return Err(format!("disk {disk} is smaller than the image"));
    }
    let n = image_disk(&script::image_attach(path))?;
    crate::log::line(&format!("the image {path} is attached read-only as disk {n}"));
    let put = fresh(n).and_then(|img| {
        if img.size != size {
            return Err("the image file changed since it was chosen".to_string());
        }
        clone_inner(n, disk, true, progress)
    });
    let _ = storage::run(&script::image_detach(path, false));
    put?;
    // while the image was attached it had the same identity: Windows may have set one aside
    let _ = storage::run(&script::bring_online(disk));
    Ok(String::new())
}

// ------------------------------------------------------------------ erasing a disk

/// STORAGE_SANITIZE_METHOD values for IOCTL_STORAGE_REINITIALIZE_MEDIA.
const SANITIZE_BLOCK_ERASE: u32 = 1;
const SANITIZE_CRYPTO_ERASE: u32 = 2;

/// Erase a whole disk: its volumes are locked and dismounted, its table goes, then the disk's
/// controller sanitizes it (when asked and able) or zeros are written over every sector. The
/// note says which: "firmware", "zeros", or "zeros-instead" (the controller could not).
fn erase_disk(disk: u32, size: u64, firmware: bool, progress: Progress) -> Result<String, String> {
    let (all, _) = disks::read();
    ops::erasable(&all, disk).map_err(|_| "Windows starts from this disk, so it is never erased".to_string())?;
    let d = all.into_iter().find(|d| d.number == disk).ok_or_else(|| format!("disk {disk} is not there"))?;
    if d.size != size {
        return Err(format!("disk {disk} is not the disk that was chosen (its size changed)"));
    }
    let mut locks = Vec::new();
    for p in &d.partitions {
        if let Some(path) = p.volume.as_ref().map(|v| v.path.clone()).filter(|s| !s.is_empty()) {
            let l = lock(&path, &volume_name(p))?;
            l.dismount();
            locks.push(l);
        }
    }
    let dev = open(&disk_path(disk), true)?;
    let sector = sector_size(&dev)?;
    crate::log::line(&format!("erasing disk {disk} ({} bytes, {} partitions)", d.size, d.partitions.len()));
    // no table: Windows has nothing to mount while the sectors go
    control(&dev, IOCTL_DISK_DELETE_DRIVE_LAYOUT, None).map_err(|e| format!("removing the partition table: {e}"))?;
    let _ = control(&dev, IOCTL_DISK_UPDATE_PROPERTIES, None);
    let mut note = "zeros";
    if firmware {
        progress(0, 0);
        match sanitize(&dev, d.size, sector) {
            Ok(how) => {
                crate::log::line(&format!("the disk's controller erased it ({how})"));
                note = "firmware";
            }
            Err(e) => {
                crate::log::line(&format!("the disk's controller did not erase it ({e}); writing zeros instead"));
                note = "zeros-instead";
            }
        }
    }
    if note != "firmware" {
        write_zeros(&dev, d.size, progress)?;
    }
    drop(locks);
    let _ = control(&dev, IOCTL_DISK_UPDATE_PROPERTIES, None);
    let _ = storage::run(&script::settle(disk, 0, None));
    Ok(note.into())
}

/// Ask the controller to sanitize the disk: a cryptographic erase first (it throws away the key
/// the data were stored with, in seconds), else a block erase. A sample of the disk is read
/// before and after: if it did not change, the controller said yes without doing it.
fn sanitize(dev: &Device, size: u64, sector: u64) -> Result<&'static str, String> {
    let at = MIB.min(size.saturating_sub(MIB) / sector * sector);
    let mut before = Buf::new(MIB);
    read_at(dev, at, before.get(MIB))?;
    let sample = before.get(MIB).to_vec();
    let mut last = String::new();
    for (method, name) in [(SANITIZE_CRYPTO_ERASE, "cryptographic erase"), (SANITIZE_BLOCK_ERASE, "block erase")] {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&16u32.to_le_bytes()); // Version
        b[4..8].copy_from_slice(&16u32.to_le_bytes()); // Size
        b[8..12].copy_from_slice(&3600u32.to_le_bytes()); // TimeoutInSeconds
        b[12..16].copy_from_slice(&method.to_le_bytes()); // SanitizeMethod (the low 4 bits)
        match control(dev, IOCTL_STORAGE_REINITIALIZE_MEDIA, Some(&b)) {
            Ok(()) => {
                let mut after = Buf::new(MIB);
                read_at(dev, at, after.get(MIB))?;
                if sample.iter().any(|&x| x != 0) && *after.get(MIB) == sample[..] {
                    return Err(format!("{name} was accepted, but the data are still there"));
                }
                return Ok(name);
            }
            Err(e) => last = format!("{name}: {e}"),
        }
    }
    Err(last)
}

/// Zeros over every sector, start to end.
fn write_zeros(dev: &Device, size: u64, progress: Progress) -> Result<(), String> {
    let started = std::time::Instant::now();
    let mut buf = Buf::new(CHUNK);
    let mut last = started;
    let mut done = 0u64;
    progress(0, size);
    while done < size {
        let n = CHUNK.min(size - done);
        write_at(dev, done, buf.get(n))?;
        done += n;
        if last.elapsed().as_millis() >= 250 {
            last = std::time::Instant::now();
            progress(done, size);
        }
    }
    unsafe { FlushFileBuffers(dev.0) }.map_err(|e| e.message())?;
    let secs = started.elapsed().as_secs_f64().max(0.001);
    crate::log::line(&format!("wrote zeros over {size} bytes in {secs:.1} s ({:.0} MB/s)", size as f64 / secs / 1e6));
    progress(size, size);
    Ok(())
}

fn recover(disk: u32, offset: u64, size: u64, fs: Fs, letter: Option<char>) -> Result<String, String> {
    let dev = open(&disk_path(disk), true)?;
    let sector = sector_size(&dev)?;
    // the volume must still be there, as the scan found it
    let mut b = Buf::new(sector.max(512));
    read_at(&dev, offset, b.get(sector))?;
    match bootsect::read(b.get(sector)) {
        Some(i) if i.fs == fs && i.size <= size => {}
        // NTFS found by its backup boot sector: put the backup back in front (the first sector
        // is the only one damaged, or the volume would not have been found)
        _ if fs == Fs::Ntfs => {
            let mut k = Buf::new(sector.max(512));
            read_at(&dev, offset + size - sector, k.get(sector))?;
            match bootsect::read(k.get(sector)) {
                Some(i) if i.fs == Fs::Ntfs && i.size == size => write_at(&dev, offset, k.get(sector))?,
                _ => return Err("the lost partition's boot sectors have changed since the scan".into()),
            }
        }
        _ => return Err("the lost partition's first sector has changed since the scan".into()),
    }
    let mut table = read_layout(&dev)?;
    let style = table.style;
    table.add(entry_for(style, Kind::Basic, Some(fs), offset, size, sector, "")?)?;
    write_layout(&dev, &table)?;
    settle(disk, offset, letter).map(|_| String::new())
}

fn convert_keep(disk: u32, style: Style) -> Result<String, String> {
    let d = fresh(disk)?;
    if ops::convert_route(&d, style) != Ok(ConvertRoute::Keep) {
        return Err("the disk no longer fits this conversion".into());
    }
    let dev = open(&disk_path(disk), true)?;
    let sector = sector_size(&dev)?;
    let old = read_layout(&dev)?;
    let fs_at = |o: u64| d.partitions.iter().find(|p| p.offset == o).and_then(|p| p.volume.as_ref()).and_then(|v| v.fs_kind());
    let letters: Vec<(u64, Option<char>)> = d.partitions.iter().map(|p| (p.offset, p.letter())).collect();
    let mut new = Layout { style, signature: new_signature(), disk_id: new_id(), usable_start: 0, usable_length: 0, max_count: table::GPT_MAX as u32, entries: Vec::new() };
    for e in old.used() {
        if style == Style::Gpt {
            let kind = kind_from_mbr(e.mbr_type);
            if kind == Kind::Extended {
                continue;
            }
            let mut x = entry_for(Style::Gpt, kind, fs_at(e.offset), e.offset, e.length, sector, "")?;
            if mbr_hidden(e.mbr_type) {
                x.attributes |= GPT_HIDDEN;
            }
            new.entries.push(x);
        } else {
            let kind = rpm_core::model::kind_from_gpt(&guid_text(&e.gpt_type));
            if kind == Kind::Msr {
                continue;
            }
            let hidden = kind == Kind::Basic && e.attributes & GPT_HIDDEN != 0;
            let mut x = Entry::empty();
            x.offset = e.offset;
            x.length = e.length;
            x.mbr_type = table::mbr_type(kind, fs_at(e.offset), hidden).ok_or("no MBR type for a partition")?;
            x.hidden_sectors = u32::try_from(e.offset / sector).map_err(|_| "past the reach of MBR")?;
            new.entries.push(x);
        }
    }
    let mut locks = Vec::new();
    for p in &d.partitions {
        if let Some(path) = p.volume.as_ref().map(|v| v.path.clone()).filter(|s| !s.is_empty()) {
            let l = lock(&path, &volume_name(p))?;
            l.dismount();
            locks.push(l);
        }
    }
    create_table(&dev, style, new.signature, new.disk_id)?;
    if style == Style::Gpt {
        // the usable range Windows chose for the new table
        if let Ok(fresh_table) = read_layout(&dev) {
            new.usable_start = fresh_table.usable_start;
            new.usable_length = fresh_table.usable_length;
            new.max_count = fresh_table.max_count;
        }
    }
    if let Err(e) = write_layout(&dev, &new) {
        // put the old table back exactly as it was
        let restored = create_table(&dev, old.style, old.signature, old.disk_id).and_then(|_| write_layout(&dev, &old));
        return Err(match restored {
            Ok(()) => format!("{e}; the old table was put back"),
            Err(e2) => format!("{e}; putting the old table back also failed: {e2}"),
        });
    }
    drop(locks);
    // letters were tied to the old table's ids: give each volume its letter again
    for (offset, letter) in letters.into_iter().filter(|(_, l)| l.is_some()) {
        let _ = settle(disk, offset, letter);
    }
    Ok(String::new())
}


// ------------------------------------------------------------------ saved tables

/// A disk's partition table as it is now, to put back later (`Op::RestoreTable`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedTable {
    pub disk: u32,
    pub model: String,
    pub serial: String,
    pub size: u64,
    pub sector: u64,
    pub style: Style,
    pub partitions: usize,
    /// The table (`table::Layout` bytes), base64: what `Op::RestoreTable` writes back.
    pub layout: String,
    /// The sectors before the first usable one, base64 (the MBR, and on GPT its header and
    /// entries): not written back, kept so a damaged table can be studied.
    pub head: String,
    /// The drive letters the partitions had, by offset (tables saved before 0.2.4 have none).
    #[serde(default)]
    pub letters: Vec<(u64, char)>,
}

/// Read a disk's table (administrator). A disk without one has nothing to save.
pub fn save_table(disk: u32) -> Result<SavedTable, String> {
    let d = fresh(disk)?;
    if d.style == Style::Raw {
        return Err(format!("disk {disk} has no partition table"));
    }
    let dev = open(&disk_path(disk), false)?;
    let sector = sector_size(&dev)?;
    let mut l = read_layout(&dev)?;
    if l.style == Style::Gpt {
        // empty GPT slots carry nothing
        l.entries.retain(|e| e.length > 0);
    }
    let head_len = if l.style == Style::Gpt { l.usable_start.clamp(sector, MIB) } else { sector };
    let head_len = head_len.div_ceil(sector) * sector;
    let mut buf = Buf::new(head_len);
    read_at(&dev, 0, buf.get(head_len))?;
    Ok(SavedTable {
        disk,
        model: d.model.clone(),
        serial: d.serial.clone(),
        size: d.size,
        sector,
        style: l.style,
        partitions: l.used().filter(|e| l.style == Style::Gpt || rpm_core::model::kind_from_mbr(e.mbr_type) != Kind::Extended).count(),
        layout: storage::base64(&l.bytes()),
        head: storage::base64(buf.get(head_len)),
        letters: d.partitions.iter().filter_map(|p| p.letter().map(|l| (p.offset, l))).collect(),
    })
}

/// Put a saved table back: every volume on the disk is locked and taken offline, the table
/// is written, and the table that was there is put back if Windows refuses the saved one.
fn restore_table(disk: u32, size: u64, layout: &str, letters: &[(u64, char)]) -> Result<String, String> {
    let d = fresh(disk)?;
    if d.size != size {
        return Err(format!("disk {disk} is not the size it was when its table was saved"));
    }
    if d.system() {
        return Err("Windows is running from this disk, so its table can only be put back from a recovery environment".into());
    }
    let saved = ops::restorable(layout, d.size).map_err(|_| "the saved table is damaged or does not fit this disk".to_string())?;
    let dev = open(&disk_path(disk), true)?;
    let old = read_layout(&dev)?;
    crate::log::line(&format!("the table now on disk {disk}:\n{}", describe(&old)));
    let mut locks = Vec::new();
    for p in &d.partitions {
        if let Some(path) = p.volume.as_ref().map(|v| v.path.clone()).filter(|s| !s.is_empty()) {
            let l = lock(&path, &volume_name(p))?;
            l.dismount();
            locks.push(l);
        }
    }
    create_table(&dev, saved.style, saved.signature, saved.disk_id)?;
    if let Err(e) = write_layout(&dev, &saved) {
        let back = create_table(&dev, old.style, old.signature, old.disk_id).and_then(|_| write_layout(&dev, &old));
        return Err(match back {
            Ok(()) => format!("{e}; the table that was there was put back"),
            Err(e2) => format!("{e}; putting back the table that was there also failed: {e2}"),
        });
    }
    drop(locks);
    // Windows mounts the volumes again a moment later, then the letters they had go back
    std::thread::sleep(std::time::Duration::from_millis(1500));
    if letters.is_empty() {
        return Ok(String::new());
    }
    let kept: Vec<String> = match storage::run(&script::give_letters(disk, letters)) {
        Ok(out) => out.lines().filter_map(|l| l.trim().strip_prefix("KEPT ")).map(|l| format!("{l}:")).collect(),
        Err(e) => {
            crate::log::line(&format!("giving the drive letters back: {e}"));
            letters.iter().map(|(_, l)| format!("{l}:")).collect()
        }
    };
    Ok(if kept.is_empty() {
        String::new()
    } else {
        // worded by the window (text::op_result)
        format!("letters:{}", kept.join(" "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpm_core::table::{ENTRY, HEAD};
    use std::mem::{offset_of, size_of};

    #[test]
    fn the_layout_offsets_match_windows_structures() {
        assert_eq!(size_of::<PARTITION_INFORMATION_EX>(), ENTRY);
        assert_eq!(offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry), HEAD);
        assert_eq!(offset_of!(PARTITION_INFORMATION_EX, StartingOffset), 8);
        assert_eq!(offset_of!(PARTITION_INFORMATION_EX, PartitionLength), 16);
        assert_eq!(offset_of!(PARTITION_INFORMATION_EX, PartitionNumber), 24);
        assert_eq!(offset_of!(PARTITION_INFORMATION_EX, RewritePartition), 28);
        assert_eq!(offset_of!(PARTITION_INFORMATION_EX, Anonymous), 32);
        assert_eq!(offset_of!(PARTITION_INFORMATION_GPT, PartitionId), 16);
        assert_eq!(offset_of!(PARTITION_INFORMATION_GPT, Attributes), 32);
        assert_eq!(offset_of!(PARTITION_INFORMATION_GPT, Name), 40);
        assert_eq!(offset_of!(PARTITION_INFORMATION_MBR, HiddenSectors), 4);
        assert_eq!(offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, StartingUsableOffset), 16);
        assert_eq!(offset_of!(DRIVE_LAYOUT_INFORMATION_GPT, MaxPartitionCount), 32);
        assert_eq!(size_of::<CREATE_DISK>(), 24);
        assert_eq!(offset_of!(CREATE_DISK_GPT, MaxPartitionCount), 16);
    }

    #[test]
    fn ranges_are_sorted_and_joined() {
        assert_eq!(normalize(&[(10, 5), (0, 4), (4, 2), (12, 10), (30, 0)]), vec![(0, 6), (10, 12)]);
    }

    #[test]
    fn ids_are_new_and_guids_read_back() {
        assert_ne!(new_id(), new_id());
        let b = table::guid_bytes(table::GPT_EFI).unwrap();
        assert_eq!(guid_text(&b), table::GPT_EFI);
        let e = entry_for(Style::Mbr, Kind::Basic, Some(Fs::Fat32), MIB, MIB, 512, "").unwrap();
        assert_eq!((e.mbr_type, e.hidden_sectors), (0x0C, 2048));
        assert!(entry_for(Style::Mbr, Kind::Msr, None, MIB, MIB, 512, "").is_err());
    }

    #[test]
    fn nothing_opens_without_rights() {
        // a standard user (and a missing disk) gets an error, never a panic
        assert!(open(&disk_path(9999), true).is_err());
        assert!(fresh(9999).is_err());
    }

    thread_local! {
        /// Pieces still copied before the simulated power cut (None: no cut).
        static CUT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }

    /// Called before each piece is copied: at the cut, the piece about to be written is left
    /// torn (garbage over all of it) and the copy stops.
    pub(super) fn power_cut(dst: &Device, at: u64, len: u64) -> bool {
        CUT.with(|c| match c.get() {
            Some(0) => {
                let mut b = Buf::new(len);
                b.get(len).fill(0xEE);
                let _ = write_at(dst, at, b.get(len));
                true
            }
            Some(k) => {
                c.set(Some(k - 1));
                false
            }
            None => false,
        })
    }

    thread_local! {
        /// A destination byte that reads back wrong (None: every byte reads back as written).
        static SPOIL: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    /// Called on every piece read back by `verify`: the spoiled byte, if inside, reads wrong.
    pub(super) fn spoil(at: u64, b: &mut [u8]) {
        if let Some(x) = SPOIL.with(|s| s.get())
            && x >= at
            && x < at + b.len() as u64
        {
            b[(x - at) as usize] ^= 0x55;
        }
    }

    #[test]
    fn a_copy_that_reads_back_wrong_stops_before_it_counts_as_done() {
        let file = std::env::temp_dir().join(format!("rpm-verify-{}.bin", std::process::id()));
        let mut image = vec![0u8; 8 * MIB as usize];
        for (i, b) in image[..2 * MIB as usize].iter_mut().enumerate() {
            *b = pattern(i as u64);
        }
        std::fs::write(&file, &image).unwrap();
        let dev = open(file.to_str().unwrap(), true).unwrap();
        let list = pieces(&[(0, 2 * MIB)], 512 * 1024, false);
        let mut phases = Vec::new();
        copy_pieces(&dev, 0, &dev, 4 * MIB, &list, 2 * MIB, None, &mut |_, t| phases.push(t & VERIFYING != 0)).unwrap();
        assert!(phases.contains(&true), "the check reports its progress");
        SPOIL.with(|s| s.set(Some(4 * MIB + 1_500_000)));
        let mut saved = None;
        let mut save = |d: u64| {
            saved = Some(d);
            Ok(())
        };
        let e = copy_pieces(&dev, 0, &dev, 4 * MIB, &list, 2 * MIB, Some(Checkpoints { skip: 0, span: u64::MAX, save: &mut save }), &mut |_, _| {}).unwrap_err();
        SPOIL.with(|s| s.set(None));
        // the piece that holds the bad byte is named, and the journal never says "all done"
        assert!(e.contains(&format!("byte {}", 4 * MIB + 1024 * 1024)), "{e}");
        assert_ne!(saved, Some(2 * MIB));
        drop(dev);
        let _ = std::fs::remove_file(&file);
    }

    fn pattern(offset: u64) -> u8 {
        (offset / 4096 * 7 + offset % 251) as u8
    }

    #[test]
    fn a_move_cut_anywhere_resumes_to_the_same_result() {
        const K: u64 = 1024;
        let file = std::env::temp_dir().join(format!("rpm-move-{}.bin", std::process::id()));
        let from = 8 * MIB;
        let ranges = normalize(&[(0, MIB), (1536 * K, 2 * MIB), (4 * MIB, 3 * MIB), (7680 * K, 512 * K)]);
        let mut cases = 0;
        for (to, piece_cap) in [(from + MIB, CHUNK), (from - MIB, CHUNK), (from + 512 * K, 256 * K), (from - 256 * K, 256 * K), (from + 12 * MIB, 2 * MIB)] {
            let shift = to.abs_diff(from);
            let span = if shift >= 8 * MIB { u64::MAX } else { shift };
            let piece = piece_cap.min(span);
            let list = pieces(&ranges, piece, to > from);
            let total: u64 = list.iter().map(|p| p.1).sum();
            for cut in 0..=list.len() as u32 {
                let mut image = vec![0u8; 24 * MIB as usize];
                for (i, b) in image[from as usize..(from + 8 * MIB) as usize].iter_mut().enumerate() {
                    *b = pattern(i as u64);
                }
                std::fs::write(&file, &image).unwrap();
                let dev = open(file.to_str().unwrap(), true).unwrap();
                // first run, cut after `cut` pieces (the last value: no cut at all)
                CUT.with(|c| c.set(if (cut as usize) < list.len() { Some(cut) } else { None }));
                let mut saved = 0u64;
                let mut save = |d: u64| {
                    saved = d;
                    Ok(())
                };
                let first = copy_pieces(&dev, from, &dev, to, &list, total, Some(Checkpoints { skip: 0, span, save: &mut save }), &mut |_, _| {});
                CUT.with(|c| c.set(None));
                assert_eq!(first.is_err(), (cut as usize) < list.len());
                // the restart, from the last checkpoint
                let mut ignore = |_| Ok(());
                copy_pieces(&dev, from, &dev, to, &list, total, Some(Checkpoints { skip: saved, span, save: &mut ignore }), &mut |_, _| {}).unwrap();
                drop(dev);
                let after = std::fs::read(&file).unwrap();
                for &(o, l) in &ranges {
                    for x in (o..o + l).step_by(509) {
                        assert_eq!(after[(to + x) as usize], pattern(x), "move to {to}, cut after {cut} pieces, byte {x}");
                    }
                }
                cases += 1;
            }
        }
        let _ = std::fs::remove_file(&file);
        assert!(cases > 40, "{cases} cases");
    }

    #[test]
    fn journals_round_trip_and_moving_entries_are_recognised() {
        let dir = std::env::temp_dir().join(format!("rpm-journal-{}", std::process::id()));
        set_journal_dir(Some(&dir));
        let j = MoveJournal {
            disk: 7,
            model: "m".into(),
            serial: "s".into(),
            size: 1 << 30,
            sector: 512,
            from: MIB,
            to: 2 * MIB,
            length: 100 * MIB,
            style: Style::Gpt,
            gpt_type: table::guid_bytes(table::GPT_BASIC).unwrap(),
            attributes: 0,
            mbr_type: 0,
            fs: Some(Fs::Ntfs),
            letter: Some('E'),
            reverse: true,
            ranges: vec![(0, 100 * MIB)],
            piece: MIB,
            span: MIB,
            done: 5 * MIB,
        };
        save_journal(&j).unwrap();
        assert_eq!(load_journal(7), Some(j.clone()));
        assert_eq!(unfinished_moves(&dir), vec![j.clone()]);
        delete_journal(7);
        assert!(unfinished_moves(&dir).is_empty());
        set_journal_dir(None);
        let _ = std::fs::remove_dir_all(&dir);
        let mut e = Entry::empty();
        e.gpt_type = j.gpt_type;
        assert!(!moving(&e, Style::Gpt));
        mark_moving(&mut e, Style::Gpt);
        assert!(moving(&e, Style::Gpt) && e.attributes & GPT_HIDDEN != 0);
        assert_eq!(rpm_core::model::kind_from_gpt(&guid_text(&e.gpt_type)), Kind::Other);
        let mut m = Entry::empty();
        m.mbr_type = 0x07;
        mark_moving(&mut m, Style::Mbr);
        assert!(moving(&m, Style::Mbr));
    }
}
