//! Reading the disks straight from Windows: partition tables (IOCTL_DISK_GET_DRIVE_LAYOUT_EX),
//! device descriptions (IOCTL_STORAGE_QUERY_PROPERTY) and mounted volumes (FindFirstVolume +
//! IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS). Every request used here is FILE_ANY_ACCESS, so the
//! window reads the disks without administrator rights, in a few milliseconds, and never writes.

use rpm_core::model::*;
use std::collections::BTreeSet;
use std::ffi::c_void;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;
use windows::core::{GUID, HSTRING, PCWSTR};

pub(crate) struct Device(pub(crate) HANDLE);

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Open a device for queries only (no read or write access is asked for).
fn open(path: &str) -> Option<Device> {
    let h = unsafe {
        CreateFileW(&HSTRING::from(path), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None)
    }
    .ok()?;
    (!h.is_invalid()).then_some(Device(h))
}

/// Run an IOCTL into an 8-byte aligned buffer, growing it while Windows says it is too small.
pub(crate) fn ioctl(dev: &Device, code: u32, input: Option<&[u8]>) -> Option<Vec<u64>> {
    let mut words = 512usize;
    loop {
        let mut buf = vec![0u64; words];
        let mut got = 0u32;
        let r = unsafe {
            DeviceIoControl(
                dev.0,
                code,
                input.map(|i| i.as_ptr() as *const c_void),
                input.map_or(0, |i| i.len() as u32),
                Some(buf.as_mut_ptr() as *mut c_void),
                (words * 8) as u32,
                Some(&mut got),
                None,
            )
        };
        match r {
            Ok(()) => return Some(buf),
            Err(e) if words < 65536 && (e.code().0 as u32 == 0x8007007A || e.code().0 as u32 == 0x800700EA) => words *= 4,
            Err(_) => return None,
        }
    }
}

fn guid_text(g: &GUID) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g.data1, g.data2, g.data3, g.data4[0], g.data4[1], g.data4[2], g.data4[3], g.data4[4], g.data4[5], g.data4[6], g.data4[7]
    )
}

fn wide_text(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end]).trim().to_string()
}

fn ascii_at(buf: &[u8], offset: u32) -> String {
    if offset == 0 || offset as usize >= buf.len() {
        return String::new();
    }
    let s = &buf[offset as usize..];
    let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..end]).trim().to_string()
}

fn bytes(words: &[u64]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 8) }
}

struct Description {
    model: String,
    serial: String,
    bus: Bus,
    removable: bool,
}

fn describe(dev: &Device) -> Description {
    let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let q = unsafe { std::slice::from_raw_parts(&query as *const _ as *const u8, size_of::<STORAGE_PROPERTY_QUERY>()) };
    let Some(buf) = ioctl(dev, IOCTL_STORAGE_QUERY_PROPERTY, Some(q)) else {
        return Description { model: String::new(), serial: String::new(), bus: Bus::Other, removable: false };
    };
    let d = unsafe { &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    let raw = bytes(&buf);
    let vendor = ascii_at(raw, d.VendorIdOffset);
    let product = ascii_at(raw, d.ProductIdOffset);
    let model = if vendor.is_empty() || product.starts_with(&vendor) { product } else { format!("{vendor} {product}") };
    let bus = match d.BusType.0 {
        17 => Bus::Nvme,
        11 | 3 => Bus::Sata, // SATA, ATA
        7 => Bus::Usb,
        10 => Bus::Sas,
        1 | 9 => Bus::Scsi, // SCSI, iSCSI
        8 => Bus::Raid,
        14..=16 => Bus::Virtual, // Virtual, FileBackedVirtual, Spaces
        12 | 13 => Bus::Sd, // SD, MMC
        _ => Bus::Other,
    };
    Description { model, serial: ascii_at(raw, d.SerialNumberOffset), bus, removable: d.RemovableMedia != 0 }
}

fn seek_penalty(dev: &Device) -> Option<bool> {
    let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceSeekPenaltyProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let q = unsafe { std::slice::from_raw_parts(&query as *const _ as *const u8, size_of::<STORAGE_PROPERTY_QUERY>()) };
    let buf = ioctl(dev, IOCTL_STORAGE_QUERY_PROPERTY, Some(q))?;
    let d = unsafe { &*(buf.as_ptr() as *const DEVICE_SEEK_PENALTY_DESCRIPTOR) };
    (d.Size >= 9).then_some(d.IncursSeekPenalty != 0)
}

fn disk_size(dev: &Device) -> Option<u64> {
    let buf = ioctl(dev, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None)?;
    let g = unsafe { &*(buf.as_ptr() as *const DISK_GEOMETRY_EX) };
    u64::try_from(g.DiskSize).ok()
}

/// One physical disk without its volumes.
fn read_disk(number: u32) -> Option<Disk> {
    let dev = open(&format!(r"\\.\PhysicalDrive{number}"))?;
    let size = disk_size(&dev)?;
    let info = describe(&dev);
    let ssd = seek_penalty(&dev).map(|p| !p);
    let mut disk = Disk {
        number,
        model: info.model,
        serial: info.serial,
        bus: info.bus,
        ssd,
        removable: info.removable,
        size,
        style: Style::Raw,
        usable_start: 0,
        usable_end: size,
        partitions: Vec::new(),
    };
    let Some(buf) = ioctl(&dev, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None) else { return Some(disk) };
    let layout = buf.as_ptr() as *const DRIVE_LAYOUT_INFORMATION_EX;
    let (style, count) = unsafe { ((*layout).PartitionStyle, (*layout).PartitionCount) };
    // Never trust a count past the buffer.
    let max = (buf.len() * 8).saturating_sub(48) / size_of::<PARTITION_INFORMATION_EX>();
    let entries = unsafe { std::ptr::addr_of!((*layout).PartitionEntry) as *const PARTITION_INFORMATION_EX };
    match style as i32 {
        s if s == PARTITION_STYLE_GPT.0 => {
            let gpt = unsafe { (*layout).Anonymous.Gpt };
            disk.style = Style::Gpt;
            disk.usable_start = gpt.StartingUsableOffset.max(0) as u64;
            disk.usable_end = (gpt.StartingUsableOffset + gpt.UsableLength).max(0) as u64;
        }
        s if s == PARTITION_STYLE_MBR.0 => {
            disk.style = Style::Mbr;
            disk.usable_start = MIB;
            disk.usable_end = size;
        }
        _ => return Some(disk),
    }
    let mbr_signature = if disk.style == Style::Mbr { unsafe { (*layout).Anonymous.Mbr.Signature } } else { 1 };
    for i in 0..(count as usize).min(max) {
        let e = unsafe { std::ptr::read_unaligned(entries.add(i)) };
        if e.PartitionLength <= 0 {
            continue;
        }
        let (kind, type_code, name, active, hidden) = if e.PartitionStyle == PARTITION_STYLE_GPT {
            let g = unsafe { e.Anonymous.Gpt };
            let kind = kind_from_gpt(&guid_text(&g.PartitionType));
            let hidden = kind == Kind::Basic && g.Attributes.0 & GPT_HIDDEN != 0;
            (kind, format!("{{{}}}", guid_text(&g.PartitionType)), wide_text(&g.Name), false, hidden)
        } else {
            let m = unsafe { e.Anonymous.Mbr };
            if m.PartitionType == 0 {
                continue;
            }
            (kind_from_mbr(m.PartitionType), format!("0x{:02X}", m.PartitionType), String::new(), m.BootIndicator != 0, mbr_hidden(m.PartitionType))
        };
        disk.partitions.push(Partition {
            number: e.PartitionNumber,
            offset: e.StartingOffset as u64,
            size: e.PartitionLength as u64,
            kind,
            type_code,
            name,
            active,
            logical: false,
            hidden,
            volume: None,
        });
    }
    // On MBR, partitions inside an extended one are logical.
    let extended: Vec<(u64, u64)> = disk.partitions.iter().filter(|p| p.kind == Kind::Extended).map(|p| (p.offset, p.end())).collect();
    for p in disk.partitions.iter_mut().filter(|p| p.kind != Kind::Extended) {
        p.logical = extended.iter().any(|&(a, b)| p.offset >= a && p.end() <= b);
    }
    if let Some(first) = disk.partitions.iter().map(|p| p.offset).min() {
        disk.usable_start = disk.usable_start.min(first);
    }
    // A blank disk (all zeros: a new one, or one wiped) is reported as MBR with no signature and
    // no partitions; Windows' own tools call it not initialized, and so does this program.
    if blank_mbr(disk.style, mbr_signature, disk.partitions.len()) {
        disk.style = Style::Raw;
        disk.usable_start = 0;
        disk.usable_end = size;
    }
    disk.sort();
    Some(disk)
}

fn blank_mbr(style: Style, signature: u32, partitions: usize) -> bool {
    style == Style::Mbr && signature == 0 && partitions == 0
}

struct VolumeInfo {
    disk: u32,
    offset: u64,
    volume: Volume,
}

/// The drive Windows runs from, like 'C'.
fn windows_letter() -> Option<char> {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())]).chars().next().map(|c| c.to_ascii_uppercase())
}

fn read_volumes() -> Vec<VolumeInfo> {
    let mut out = Vec::new();
    let windows = windows_letter();
    let mut name = [0u16; 64];
    let Ok(find) = (unsafe { FindFirstVolumeW(&mut name) }) else { return out };
    loop {
        let path = wide_text(&name); // \\?\Volume{GUID}\
        if let Some(v) = read_volume(&path, windows) {
            out.push(v);
        }
        if unsafe { FindNextVolumeW(find, &mut name) }.is_err() {
            break;
        }
    }
    unsafe {
        let _ = FindVolumeClose(find);
    }
    out
}

fn read_volume(path: &str, windows: Option<char>) -> Option<VolumeInfo> {
    let dev = open(path.trim_end_matches('\\'))?;
    let buf = ioctl(&dev, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None)?;
    let ext = unsafe { &*(buf.as_ptr() as *const VOLUME_DISK_EXTENTS) };
    if ext.NumberOfDiskExtents == 0 {
        return None;
    }
    let first = ext.Extents[0];
    let wide = HSTRING::from(path);

    let mut names = vec![0u16; 1024];
    let mut len = 0u32;
    let letter = unsafe { GetVolumePathNamesForVolumeNameW(&wide, Some(&mut names), &mut len) }
        .ok()
        .and_then(|_| {
            names
                .split(|&c| c == 0)
                .map(String::from_utf16_lossy)
                .find(|s| s.len() == 3 && s.ends_with(":\\"))
                .and_then(|s| s.chars().next())
        })
        .map(|c| c.to_ascii_uppercase());

    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    let formatted = unsafe { GetVolumeInformationW(PCWSTR(wide.as_ptr()), Some(&mut label), None, None, None, Some(&mut fs)) }.is_ok();
    let (mut total, mut free) = (0u64, 0u64);
    if formatted {
        let _ = unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), None, Some(&mut total), Some(&mut free)) };
    }
    Some(VolumeInfo {
        disk: first.DiskNumber,
        offset: first.StartingOffset as u64,
        volume: Volume {
            path: path.to_string(),
            letter,
            label: if formatted { wide_text(&label) } else { String::new() },
            fs: if formatted { wide_text(&fs) } else { String::new() },
            capacity: total,
            free,
            windows: letter.is_some() && letter == windows,
            encrypted: letter.is_some_and(bitlocker),
        },
    })
}

/// Whether BitLocker protects the volume at this drive letter, as File Explorer shows it. Unlike
/// the BitLocker WMI class this needs no administrator rights. Volumes without a letter are
/// checked by the raw engine itself, from their first sector, before anything is copied.
fn bitlocker(letter: char) -> bool {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::Win32::UI::Shell::{IShellItem2, PropertiesSystem::PSGetPropertyKeyFromName, SHCreateItemFromParsingName};
    unsafe {
        // Either this thread already has COM (any apartment will do), or it gets it here.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut key = PROPERTYKEY::default();
        if PSGetPropertyKeyFromName(windows::core::w!("System.Volume.BitLockerProtection"), &mut key).is_err() {
            return false;
        }
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(&HSTRING::from(format!("{letter}:\\")), None) else { return false };
        // 0 or missing: no BitLocker on this volume; 2: off. Anything else is on, suspended,
        // locked, or being encrypted or decrypted.
        item.GetInt32(&key).is_ok_and(|v| v != 0 && v != 2)
    }
}

/// Every physical disk with its partitions and volumes, and the drive letters used by anything
/// else (DVD drives, network drives, mounted images): new volumes must not take those.
pub fn read() -> (Vec<Disk>, BTreeSet<char>) {
    let mut disks: Vec<Disk> = (0..64).filter_map(read_disk).collect();
    let volumes = read_volumes();
    let mut on_disks = BTreeSet::new();
    for v in volumes {
        let Some(d) = disks.iter_mut().find(|d| d.number == v.disk) else { continue };
        if let Some(p) = d.partitions.iter_mut().find(|p| p.offset == v.offset) {
            if let Some(l) = v.volume.letter {
                on_disks.insert(l);
            }
            p.volume = Some(v.volume);
        }
    }
    let mask = unsafe { GetLogicalDrives() };
    let elsewhere = (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .filter(|c| !on_disks.contains(c))
        .collect();
    (disks, elsewhere)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_print_like_windows() {
        let g = GUID::from_u128(0xc12a7328_f81f_11d2_ba4b_00a0c93ec93b);
        assert_eq!(guid_text(&g), "C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
        assert_eq!(kind_from_gpt(&guid_text(&g)), Kind::Efi);
    }

    #[test]
    fn reads_this_machine_without_admin() {
        let (disks, _) = read();
        // Every Windows machine has at least the disk it runs from, holding the Windows volume.
        assert!(!disks.is_empty());
        assert!(disks.iter().any(|d| d.partitions.iter().any(|p| p.is_windows())), "{disks:#?}");
        // the answer is only checked for being an answer: this machine may or may not use BitLocker
        let w = disks.iter().flat_map(|d| &d.partitions).find(|p| p.is_windows()).and_then(|p| p.letter()).unwrap();
        let _ = bitlocker(w);
        for d in &disks {
            for w in d.partitions.windows(2) {
                assert!(w[0].offset <= w[1].offset);
            }
        }
    }

    #[test]
    fn a_blank_disk_is_not_initialized() {
        assert!(blank_mbr(Style::Mbr, 0, 0));
        assert!(!blank_mbr(Style::Mbr, 0x1234, 0), "an initialized MBR disk with no partitions");
        assert!(!blank_mbr(Style::Mbr, 0, 1), "partitions without a signature are still partitions");
        assert!(!blank_mbr(Style::Gpt, 0, 0));
    }
}
