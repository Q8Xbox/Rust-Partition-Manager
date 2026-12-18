//! Surface test: read every sector of a disk, start to end, and note the ranges that cannot be
//! read. It only reads (the device is opened with GENERIC_READ and nothing else), but reading a
//! physical drive needs administrator rights, so the window runs it in the elevated helper.
//! Reads bypass the cache (FILE_FLAG_NO_BUFFERING) so the disk itself answers. A chunk that fails
//! is read again in small blocks to find exactly which part is bad.

use crate::disks::{Device, ioctl};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::OVERLAPPED;
use windows::Win32::System::Ioctl::{DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX};
use windows::core::HSTRING;

/// Read size while the disk answers.
pub const CHUNK: u64 = 4 * 1024 * 1024;
/// Read size inside a chunk that failed: the smallest range reported as bad.
pub const PROBE: u64 = 64 * 1024;
/// Bad ranges kept in a report (a dying disk could otherwise fill memory).
const MAX_BAD: usize = 2000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub disk: u32,
    pub total: u64,
    pub done: u64,
    /// Unreadable ranges as (offset, length), merged when they touch.
    pub bad: Vec<(u64, u64)>,
    pub bad_bytes: u64,
    pub elapsed_ms: u64,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

impl Report {
    fn add_bad(&mut self, offset: u64, len: u64) {
        self.bad_bytes += len;
        if let Some(last) = self.bad.last_mut()
            && last.0 + last.1 == offset {
                last.1 += len;
                return;
            }
        if self.bad.len() < MAX_BAD {
            self.bad.push((offset, len));
        }
    }

    /// Bytes per second so far.
    pub fn speed(&self) -> u64 {
        if self.elapsed_ms == 0 { 0 } else { self.done * 1000 / self.elapsed_ms }
    }
}

/// A buffer whose start is aligned to 4096 bytes, as unbuffered reads require.
struct Aligned {
    raw: Vec<u8>,
    start: usize,
}

impl Aligned {
    fn new(len: usize) -> Aligned {
        let raw = vec![0u8; len + 4096];
        let start = raw.as_ptr().align_offset(4096);
        Aligned { raw, start }
    }

    fn slice(&mut self, len: usize) -> &mut [u8] {
        &mut self.raw[self.start..self.start + len]
    }
}

fn read_at(dev: &Device, buf: &mut [u8], offset: u64) -> bool {
    let mut ov = OVERLAPPED::default();
    ov.Anonymous.Anonymous.Offset = offset as u32;
    ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let mut got = 0u32;
    let len = buf.len();
    let ok = unsafe { ReadFile(dev.0, Some(buf), Some(&mut got), Some(&mut ov)) };
    ok.is_ok() && got as usize == len
}

/// Read the whole disk. `progress` is called about three times a second (and at the end) with
/// the report so far; returning false stops the test.
pub fn scan(disk: u32, progress: &mut dyn FnMut(&Report) -> bool) -> Report {
    let started = std::time::Instant::now();
    let mut r = Report { disk, ..Default::default() };
    let path = format!(r"\\.\PhysicalDrive{disk}");
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from(path.as_str()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN,
            None,
        )
    };
    let dev = match handle {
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
    let Some(geo) = ioctl(&dev, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None) else {
        r.error = Some("the disk did not report its size".into());
        return r;
    };
    let geo = unsafe { std::ptr::read_unaligned(geo.as_ptr() as *const DISK_GEOMETRY_EX) };
    let sector = (geo.Geometry.BytesPerSector as u64).clamp(512, 4096);
    // Whole sectors only: the last partial chunk shrinks to a multiple of the sector size.
    r.total = (geo.DiskSize.max(0) as u64) / sector * sector;
    let mut buf = Aligned::new(CHUNK as usize);
    let mut last = std::time::Instant::now();
    let probe = PROBE.max(sector);
    while r.done < r.total {
        let len = CHUNK.min(r.total - r.done);
        if !read_at(&dev, buf.slice(len as usize), r.done) {
            // Find the bad blocks inside this chunk.
            let mut o = 0;
            while o < len {
                let l = probe.min(len - o);
                if !read_at(&dev, buf.slice(l as usize), r.done + o) {
                    r.add_bad(r.done + o, l);
                }
                o += l;
            }
        }
        r.done += len;
        if last.elapsed().as_millis() >= 300 {
            last = std::time::Instant::now();
            r.elapsed_ms = started.elapsed().as_millis() as u64;
            if !progress(&r) {
                r.cancelled = true;
                break;
            }
        }
    }
    r.elapsed_ms = started.elapsed().as_millis() as u64;
    r.finished = !r.cancelled;
    progress(&r);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touching_bad_blocks_merge() {
        let mut r = Report::default();
        r.add_bad(0, PROBE);
        r.add_bad(PROBE, PROBE);
        r.add_bad(10 * PROBE, PROBE);
        assert_eq!(r.bad, vec![(0, 2 * PROBE), (10 * PROBE, PROBE)]);
        assert_eq!(r.bad_bytes, 3 * PROBE);
    }

    #[test]
    fn buffers_are_aligned_for_unbuffered_reads() {
        let mut b = Aligned::new(CHUNK as usize);
        assert_eq!(b.slice(4096).as_ptr() as usize % 4096, 0);
    }

    #[test]
    fn without_rights_it_reports_instead_of_failing() {
        // Disk 9999 does not exist (and a standard user cannot open real ones): an error, no panic.
        let r = scan(9999, &mut |_| true);
        assert!(r.error.is_some() && !r.finished);
    }
}
