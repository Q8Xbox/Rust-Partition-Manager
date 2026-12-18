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
use rpm_core::table;
use std::ffi::c_void;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
use windows::Win32::System::Ioctl::*;
use windows::core::{GUID, HSTRING};

/// Called with (bytes done, bytes in all) while data are copied.
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64);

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
    let mut done = 0u64;
    let mut buf = Buf::new(CHUNK);
    let mut pieces: Vec<(u64, u64)> = Vec::new();
    for &(o, l) in &ranges {
        let mut at = 0;
        while at < l {
            let n = CHUNK.min(l - at);
            pieces.push((o + at, n));
            at += n;
        }
    }
    if reverse {
        pieces.reverse();
    }
    let mut last = std::time::Instant::now();
    progress(0, total);
    for (o, n) in pieces {
        let b = buf.get(n);
        read_at(src, src_base + o, b)?;
        write_at(dst, dst_base + o, b)?;
        done += n;
        if last.elapsed().as_millis() >= 250 {
            last = std::time::Instant::now();
            progress(done, total);
        }
    }
    unsafe { FlushFileBuffers(dst.0) }.map_err(|e| e.message())?;
    progress(total, total);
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
            return Ok(Lock(dev));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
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

/// One entry of a partition table, as Windows' DRIVE_LAYOUT_INFORMATION_EX holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    offset: u64,
    length: u64,
    number: u32,
    // MBR
    mbr_type: u8,
    boot: bool,
    hidden_sectors: u32,
    // GPT
    gpt_type: [u8; 16],
    gpt_id: [u8; 16],
    attributes: u64,
    name: [u16; 36],
}

impl Entry {
    fn empty() -> Entry {
        Entry { offset: 0, length: 0, number: 0, mbr_type: 0, boot: false, hidden_sectors: 0, gpt_type: [0; 16], gpt_id: [0; 16], attributes: 0, name: [0; 36] }
    }
}

/// A partition table (byte offsets as in the x64 structures; a test checks them).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    style: Style,
    signature: u32,
    disk_id: [u8; 16],
    usable_start: u64,
    usable_length: u64,
    max_count: u32,
    entries: Vec<Entry>,
}

const HEAD: usize = 48;
const ENTRY: usize = 144;

fn get_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn get_u64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

impl Layout {
    fn read(dev: &Device) -> Result<Layout, String> {
        let words = disks::ioctl(dev, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None).ok_or("the partition table could not be read")?;
        let b = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 8) };
        Layout::parse(b).ok_or_else(|| "the partition table is neither GPT nor MBR".to_string())
    }

    fn parse(b: &[u8]) -> Option<Layout> {
        let style = match get_u32(b, 0) as i32 {
            s if s == PARTITION_STYLE_GPT.0 => Style::Gpt,
            s if s == PARTITION_STYLE_MBR.0 => Style::Mbr,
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
    fn bytes(&self) -> Vec<u8> {
        let mut entries = self.entries.clone();
        if self.style == Style::Mbr {
            // MBR tables come in groups of four slots
            while entries.len() < 4 || !entries.len().is_multiple_of(4) {
                entries.push(Entry::empty());
            }
        }
        let mut b = vec![0u8; HEAD + entries.len() * ENTRY];
        let style = if self.style == Style::Gpt { PARTITION_STYLE_GPT.0 } else { PARTITION_STYLE_MBR.0 } as u32;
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
    fn used(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.length > 0 && (self.style == Style::Gpt || e.mbr_type != 0))
    }

    fn write(&self, dev: &Device) -> Result<(), String> {
        control(dev, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, Some(&self.bytes())).map_err(|e| format!("writing the partition table: {e}"))?;
        let _ = control(dev, IOCTL_DISK_UPDATE_PROPERTIES, None);
        Ok(())
    }

    /// Put a new entry in: GPT appends, MBR takes a free primary slot.
    fn add(&mut self, mut e: Entry) -> Result<(), String> {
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

/// Start a fresh, empty table of a style (IOCTL_DISK_CREATE_DISK). Sector data are not touched.
fn create_table(dev: &Device, style: Style, signature: u32, disk_id: [u8; 16]) -> Result<(), String> {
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
pub fn execute(op: &Op, progress: Progress) -> Result<String, String> {
    match op {
        Op::Move { at, new_offset } => move_partition(at, *new_offset, progress),
        Op::Copy { at, disk, offset, letter } => copy_partition(at, *disk, *offset, *letter, progress),
        Op::CloneDisk { src, dst } => clone_disk(*src, *dst, progress),
        Op::Recover { disk, offset, size, fs, letter } => recover(*disk, *offset, *size, *fs, *letter),
        Op::ConvertStyle { disk, style } => convert_keep(*disk, *style),
        _ => Err("not a disk-engine operation".into()),
    }
}

fn move_partition(at: &Target, to: u64, progress: Progress) -> Result<String, String> {
    let d = fresh(at.disk)?;
    let p = find(&d, at)?;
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
    let mut table = Layout::read(&dev)?;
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
    // Towards the end of the disk over itself: the last part first, so nothing is overwritten
    // before it is read.
    copy(&dev, p.offset, &dev, to, &ranges, to > p.offset, progress)?;
    let fs = p.volume.as_ref().and_then(|v| v.fs_kind());
    if matches!(fs, Some(Fs::Ntfs | Fs::Fat32)) {
        patch_sector(&dev, to, sector, |b| bootsect::set_position(b, to / sector))?;
        if fs == Some(Fs::Fat32) {
            patch_sector(&dev, to + 6 * sector, sector, |b| bootsect::set_position(b, to / sector))?;
        } else {
            finish_ntfs(&dev, to, sector)?;
        }
    }
    let old = table.clone();
    table.entries[index].offset = to;
    if table.style == Style::Mbr {
        table.entries[index].hidden_sectors = u32::try_from(to / sector).map_err(|_| "past the reach of MBR")?;
    }
    if let Err(e) = table.write(&dev) {
        let _ = old.write(&dev);
        return Err(e);
    }
    drop(lock);
    // GPT keeps the letter (it follows the partition's id); MBR ties it to the offset
    settle(d.number, to, p.letter())
}

fn copy_partition(at: &Target, disk: u32, offset: u64, letter: Option<char>, progress: Progress) -> Result<String, String> {
    let sd = fresh(at.disk)?;
    let p = find(&sd, at)?;
    let src = source(at.disk, &p)?;
    let dst = open(&disk_path(disk), true)?;
    let sector = sector_size(&dst)?;
    let mut table = Layout::read(&dst)?;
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
    table.write(&dst)?;
    settle(disk, offset, letter).map(|_| String::new())
}

fn clone_disk(src: u32, dst: u32, progress: Progress) -> Result<String, String> {
    let sd = fresh(src)?;
    let dd = fresh(dst)?;
    let s_dev = open(&disk_path(src), false)?;
    let source_table = Layout::read(&s_dev)?;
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
    let blank = Layout::read(&d_dev)?;
    // MBR keeps boot code in its first sector and sometimes in the gap before the first partition.
    let first = sd.partitions.iter().map(|p| p.offset).min().unwrap_or(MIB);
    if sd.style == Style::Mbr && first > sector {
        let len = (first - sector).min(MIB);
        copy(&s_dev, sector, &d_dev, sector, &[(0, len)], false, &mut |_, _| {})?;
    }
    let total: u64 = sd.partitions.iter().map(|p| p.size).sum();
    let mut before = 0u64;
    for p in &sd.partitions {
        let s = source(src, p)?;
        let mut report = |d: u64, t: u64| progress(before + d * p.size / t.max(1), total);
        copy(s.dev(), s.base, &d_dev, p.offset, &s.ranges, false, &mut report)?;
        if s.fs == Some(Fs::Ntfs) {
            finish_ntfs(&d_dev, p.offset, sector)?;
        }
        before += p.size;
    }
    // The table last. A copy of the disk Windows runs from keeps its identity (disk and partition
    // ids), so it starts like the original; Windows keeps it offline while both are connected.
    let keep_identity = sd.partitions.iter().any(Partition::is_windows);
    let mut t = source_table.clone();
    t.entries.retain(|e| e.length > 0 && (t.style == Style::Gpt || e.mbr_type != 0));
    if t.style == Style::Gpt {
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
    } else if !keep_identity {
        t.signature = new_signature();
    }
    t.write(&d_dev)?;
    if sd.style == Style::Mbr {
        // the boot code in front of the table, as the source has it
        let mut b = Buf::new(sector);
        read_at(&s_dev, 0, b.get(sector))?;
        let code = b.get(sector)[..440].to_vec();
        patch_sector(&d_dev, 0, sector, |x| x[..440].copy_from_slice(&code))?;
    }
    let _ = storage::run(&script::settle(dst, 0, None));
    Ok(if keep_identity { "clone-boot".into() } else { String::new() })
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
    let mut table = Layout::read(&dev)?;
    let style = table.style;
    table.add(entry_for(style, Kind::Basic, Some(fs), offset, size, sector, "")?)?;
    table.write(&dev)?;
    settle(disk, offset, letter).map(|_| String::new())
}

fn convert_keep(disk: u32, style: Style) -> Result<String, String> {
    let d = fresh(disk)?;
    if ops::convert_route(&d, style) != Ok(ConvertRoute::Keep) {
        return Err("the disk no longer fits this conversion".into());
    }
    let dev = open(&disk_path(disk), true)?;
    let sector = sector_size(&dev)?;
    let old = Layout::read(&dev)?;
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
        if let Ok(fresh_table) = Layout::read(&dev) {
            new.usable_start = fresh_table.usable_start;
            new.usable_length = fresh_table.usable_length;
            new.max_count = fresh_table.max_count;
        }
    }
    if let Err(e) = new.write(&dev) {
        // put the old table back exactly as it was
        let restored = create_table(&dev, old.style, old.signature, old.disk_id).and_then(|_| old.write(&dev));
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

fn guid_text(b: &[u8; 16]) -> String {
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
    fn layouts_round_trip_through_bytes() {
        let mut e = Entry::empty();
        e.offset = MIB;
        e.length = 100 * MIB;
        e.gpt_type = table::guid_bytes(table::GPT_BASIC).unwrap();
        e.gpt_id = new_id();
        e.attributes = GPT_HIDDEN;
        e.name[0] = 'D' as u16;
        let l = Layout { style: Style::Gpt, signature: 0, disk_id: new_id(), usable_start: 17408, usable_length: 1 << 30, max_count: 128, entries: vec![e] };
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
}
