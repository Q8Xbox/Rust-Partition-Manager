//! The operation planner. Nothing touches a disk when the user picks an action: it becomes a
//! pending operation, applied first to a copy of the disks. The copy is what the window shows,
//! and an operation that would break a rule is refused here, before anything runs. The elevated
//! helper repeats the whole simulation on freshly read disks before it changes a single byte.

use crate::layout;
use crate::model::*;
use crate::table::{self, GPT_HEAD, GPT_MAX, GPT_TAIL};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A partition is named by its disk and start offset: partition numbers move when others are
/// created or deleted, offsets do not. `size` is what the plan expects to find there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub disk: u32,
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Write a new GPT partition table on an empty disk.
    Initialize { disk: u32 },
    /// Switch a disk between GPT and MBR. An empty disk gets a new table; a data disk keeps every
    /// partition where it is (only the table is rewritten); the disk Windows runs from goes from MBR
    /// to GPT through Windows' own mbr2gpt. `convert_route` says which.
    ConvertStyle { disk: u32, style: Style },
    Create { disk: u32, offset: u64, size: u64, fs: Fs, label: String, letter: Option<char> },
    Delete { at: Target },
    /// `full` writes zeros over every sector (slow; the old data cannot be recovered).
    Format {
        at: Target,
        fs: Fs,
        label: String,
        #[serde(default)]
        full: bool,
    },
    /// Grow or shrink the end of a partition (its start stays where it is).
    Resize { at: Target, new_size: u64 },
    /// `None` removes the drive letter.
    SetLetter { at: Target, letter: Option<char> },
    SetLabel { at: Target, label: String },
    /// FAT32 to NTFS in place, keeping every file (Windows' convert.exe).
    ConvertNtfs { at: Target },
    /// Check the file system and repair what can be repaired (Repair-Volume).
    Check { at: Target },
    /// Overwrite the free space so deleted files cannot be recovered (cipher /w).
    WipeFree { at: Target },
    /// Hide a partition (it loses its letter), or show it again with `letter`.
    SetHidden { at: Target, hidden: bool, letter: Option<char> },
    /// Move a partition within the free space around it, with every file.
    Move { at: Target, new_offset: u64 },
    /// Copy a partition, sector by sector, into unallocated space on this disk or another.
    Copy { at: Target, disk: u32, offset: u64, letter: Option<char> },
    /// Replace every partition on `dst` with a copy of those on `src` (a disk clone). `fit`:
    /// onto a disk of another size, one partition takes another size and those after it move
    /// along (see `Fit`); without it every partition keeps its place and size.
    CloneDisk {
        src: u32,
        dst: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fit: Option<Fit>,
    },
    /// Bring back a partition found in unallocated space: its table entry is written again over
    /// data that were never erased.
    Recover { disk: u32, offset: u64, size: u64, fs: Fs, letter: Option<char> },
    /// Copy every file of `gone` into `folder` on `keep`, delete `gone`, and extend `keep` over
    /// the space it leaves.
    Merge { keep: Target, gone: Target, folder: String },
    /// Write the running Windows' boot files again (bcdboot).
    RepairBoot,
    /// Put back a partition table saved before an earlier apply. `layout` is the table as
    /// `table::Layout` bytes, in base64; `size` is the disk's size when it was saved, and it must
    /// still match. Only the table changes: no sector of any partition is touched. `letters` are
    /// the drive letters the partitions had then (by offset): each is given back if it is free.
    RestoreTable {
        disk: u32,
        size: u64,
        layout: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        letters: Vec<(u64, char)>,
    },
    /// Finish a move that stopped part-way (a power cut, an error): the partition of `size`
    /// bytes still listed at `from` goes on to `to`, from where its journal says it stopped.
    ResumeMove { disk: u32, from: u64, to: u64, size: u64 },
    /// Write a disk (`part` None) or one of its partitions to a new VHDX image file at `path`.
    /// Volumes in use are read through a shadow copy; on NTFS only the space in use is copied,
    /// and the file grows only as far as what is written. Windows opens the file as a disk.
    /// `parent`: an earlier image of the same thing; the new file then holds only what changed
    /// since (a differencing VHDX), and needs that one beside it to be opened.
    SaveImage {
        disk: u32,
        part: Option<Target>,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// Put an image made by SaveImage on `disk`, replacing everything on it as a clone does.
    /// `size` is the image's disk size; the disk must be at least that large.
    RestoreImage { path: String, disk: u32, size: u64 },
    /// Erase a whole disk for good: its partition table and every sector. `firmware`: ask the
    /// disk's own controller to sanitize itself (an SSD clears its spare areas too), and write
    /// zeros over every sector if it can't. `size` is the disk's size, which must still match.
    EraseDisk {
        disk: u32,
        size: u64,
        firmware: bool,
    },
}

/// A clone onto a disk of another size: the partition at `offset` on the source becomes `size`
/// bytes on the copy, and every partition after it moves by the difference (a whole number of
/// 1 MiB steps, so they stay aligned as they were). Smaller: Windows first shrinks that
/// partition on the source (moving its files below the new end), the copy is made, and the
/// source grows back; larger: the copy grows once it is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fit {
    pub offset: u64,
    pub size: u64,
}

/// How a disk changes table style (see `Op::ConvertStyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertRoute {
    /// No partitions: a new, empty table.
    Empty,
    /// Partitions stay where they are; only the table is written again.
    Keep,
    /// The disk Windows runs from, through Windows' mbr2gpt.
    Mbr2Gpt,
}

impl Op {
    /// The partition it works on, if any.
    pub fn target(&self) -> Option<Target> {
        match self {
            Op::Initialize { .. } | Op::ConvertStyle { .. } | Op::Create { .. } | Op::CloneDisk { .. } | Op::Recover { .. } | Op::RepairBoot | Op::RestoreTable { .. } | Op::ResumeMove { .. } | Op::RestoreImage { .. } | Op::EraseDisk { .. } => None,
            Op::SaveImage { part, .. } => *part,
            Op::Merge { keep, .. } => Some(*keep),
            Op::Move { at, .. } | Op::Copy { at, .. } => Some(*at),
            Op::Delete { at }
            | Op::Format { at, .. }
            | Op::Resize { at, .. }
            | Op::SetLetter { at, .. }
            | Op::SetLabel { at, .. }
            | Op::ConvertNtfs { at }
            | Op::Check { at }
            | Op::WipeFree { at }
            | Op::SetHidden { at, .. } => Some(*at),
        }
    }

    /// Erases data (asks with a red button).
    pub fn destructive(&self) -> bool {
        matches!(self, Op::Delete { .. } | Op::Format { .. } | Op::Initialize { .. } | Op::CloneDisk { .. } | Op::RestoreTable { .. } | Op::RestoreImage { .. } | Op::EraseDisk { .. })
    }

    /// Works on raw sectors or the partition table itself; long, and not to be interrupted.
    pub fn raw(&self) -> bool {
        matches!(
            self,
            Op::Move { .. } | Op::Copy { .. } | Op::CloneDisk { .. } | Op::Recover { .. } | Op::RestoreTable { .. } | Op::ResumeMove { .. } | Op::SaveImage { .. } | Op::RestoreImage { .. } | Op::EraseDisk { .. }
        )
    }

    /// The disks whose partition table it may change (their tables are saved before an apply).
    pub fn changed_disks(&self) -> Vec<u32> {
        match self {
            Op::Initialize { disk } | Op::ConvertStyle { disk, .. } | Op::Create { disk, .. } | Op::Recover { disk, .. } | Op::RestoreTable { disk, .. } | Op::ResumeMove { disk, .. } | Op::RestoreImage { disk, .. } | Op::EraseDisk { disk, .. } => {
                vec![*disk]
            }
            Op::Copy { disk, .. } => vec![*disk],
            Op::CloneDisk { dst, .. } => vec![*dst],
            Op::Merge { keep, gone, .. } => vec![keep.disk, gone.disk],
            Op::Check { .. } | Op::WipeFree { .. } | Op::RepairBoot | Op::SaveImage { .. } => vec![],
            Op::Delete { at } | Op::Format { at, .. } | Op::Resize { at, .. } | Op::SetLetter { at, .. } | Op::SetLabel { at, .. } | Op::ConvertNtfs { at } | Op::SetHidden { at, .. } | Op::Move { at, .. } => {
                vec![at.disk]
            }
        }
    }
}

/// Why an operation cannot be planned. The window words each one in both languages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpError {
    NoDisk,
    NoPartition,
    /// The partition is not the size the plan expected (the disk changed meanwhile).
    Changed,
    Dynamic,
    NotRaw,
    WindowsVolume,
    Protected(Kind),
    NoVolume,
    ResizeFs,
    TooSmall,
    TooLarge,
    NoRoom,
    MbrFull,
    LetterTaken(char),
    BadLetter,
    BadLabel,
    LabelTooLong(usize),
    FsTooLarge(Fs),
    NotAligned,
    Nothing,
    /// The disk still holds partitions.
    NotEmpty,
    /// Windows starts from this disk.
    SystemDisk,
    /// The disk has no partition table yet (initialize it first).
    Raw,
    /// An MBR table cannot use a disk larger than 2 TiB.
    MbrTooBig,
    /// Only FAT32 converts to NTFS in place.
    NotFat,
    /// The tool works through a drive letter, and the volume has none.
    NeedsLetter,
    /// No file system Windows can check (ReFS repairs itself; unformatted has nothing).
    CheckFs,
    /// The partition is hidden: show it first.
    Hidden,
    /// Splitting needs room for both halves.
    NoSplit,
    /// Inside an MBR extended partition (logical partitions are left as they are).
    Logical,
    /// A disk cannot be cloned onto itself.
    SameDisk,
    /// The destination disk is smaller than what it has to hold (bytes needed).
    DiskTooSmall(u64),
    /// The other table style has no type for this kind of partition.
    NoType(Kind),
    /// Merging takes the partition right after this one, and there is none to take.
    NotNext,
    /// The partition kept has too little free space for the other one's files (bytes needed).
    NoSpaceForFiles(u64),
    /// Not a folder name Windows accepts.
    BadFolder,
    /// BitLocker on the volume Windows runs from: it can be neither locked nor read encrypted
    /// while Windows runs, so it is never copied, moved or cloned.
    Encrypted,
    /// A BitLocker volume moves with its disk set aside, which the disk Windows runs from
    /// cannot be.
    EncryptedOnSystemDisk,
    /// A saved table that cannot be read, or whose partitions do not fit the disk.
    BadTable,
    /// An image file is named by its full path on a drive letter, and ends in .vhdx.
    BadImagePath,
    /// The image file would sit on what it holds (or, to restore, on the disk it replaces).
    ImageOnSource,
    /// The drive the image goes to has too little free space (bytes needed).
    NoSpaceForImage(u64),
}

/// Drive letters a new or changed volume may use.
pub const LETTERS: std::ops::RangeInclusive<char> = 'D'..='Z';

/// What may be done to one partition, with the reason when it may not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rights {
    pub delete: Option<OpError>,
    pub format: Option<OpError>,
    pub resize: Option<OpError>,
    pub split: Option<OpError>,
    pub letter: Option<OpError>,
    pub label: Option<OpError>,
    pub convert: Option<OpError>,
    pub check: Option<OpError>,
    pub wipe: Option<OpError>,
    pub hide: Option<OpError>,
    pub show: Option<OpError>,
    pub moving: Option<OpError>,
    pub copy: Option<OpError>,
    pub merge: Option<OpError>,
}

impl Rights {
    pub fn any(&self) -> bool {
        [
            &self.delete,
            &self.format,
            &self.resize,
            &self.split,
            &self.letter,
            &self.label,
            &self.convert,
            &self.check,
            &self.wipe,
            &self.hide,
            &self.show,
            &self.moving,
            &self.copy,
            &self.merge,
        ]
            .iter()
            .any(|r| r.is_none())
    }

    fn all(e: OpError) -> Rights {
        let e = Some(e);
        Rights {
            delete: e.clone(),
            format: e.clone(),
            resize: e.clone(),
            split: e.clone(),
            letter: e.clone(),
            label: e.clone(),
            convert: e.clone(),
            check: e.clone(),
            wipe: e.clone(),
            hide: e.clone(),
            show: e.clone(),
            moving: e.clone(),
            copy: e.clone(),
            merge: e,
        }
    }
}

fn protected(p: &Partition) -> Option<OpError> {
    match p.kind {
        Kind::Efi | Kind::Msr | Kind::Recovery | Kind::Extended | Kind::Ldm => Some(OpError::Protected(p.kind)),
        _ => None,
    }
}

/// BitLocker volumes are moved and copied as they are on the disk, still encrypted, while they
/// are locked; the one Windows runs from cannot be locked, and a snapshot of it reads decrypted,
/// so that one alone is refused.
fn encrypted(p: &Partition) -> Option<OpError> {
    p.volume.as_ref().is_some_and(|v| v.encrypted && v.windows).then_some(OpError::Encrypted)
}

/// The rules, in one place. `None` in a field means the action is allowed.
pub fn rights(disk: &Disk, p: &Partition) -> Rights {
    if disk.dynamic() {
        return Rights::all(OpError::Dynamic);
    }
    let guard = protected(p);
    let windows = p.is_windows().then_some(OpError::WindowsVolume);
    let hidden = p.hidden.then_some(OpError::Hidden);
    let fs = p.volume.as_ref().and_then(|v| v.fs_kind());
    let mounted = p.volume.is_some();
    let lettered = p.letter().is_some();
    // Windows grows and shrinks NTFS and ReFS in place; nothing else.
    let resize = guard.clone().or_else(|| (!matches!(fs, Some(Fs::Ntfs | Fs::Refs))).then_some(OpError::ResizeFs));
    // Splitting shrinks the partition, then creates a new one in the freed space.
    let split = resize.clone().or_else(|| (p.size.saturating_sub(estimated_min(p)) < MIN_PART).then_some(OpError::NoSplit)).or_else(|| {
        (disk.style == Style::Mbr && disk.primary_count() >= 4).then_some(OpError::MbrFull)
    });
    Rights {
        delete: guard.clone().or(windows.clone()),
        format: guard.clone().or(windows.clone()).or_else(|| (p.kind != Kind::Basic).then_some(OpError::Protected(p.kind))),
        resize,
        split,
        letter: guard.clone().or(windows.clone()).or(hidden.clone()).or_else(|| (!mounted).then_some(OpError::NoVolume)),
        label: guard.clone().or_else(|| (fs.is_none()).then_some(OpError::NoVolume)),
        convert: guard.clone().or(windows.clone()).or_else(|| (fs != Some(Fs::Fat32)).then_some(OpError::NotFat)).or_else(|| (!lettered).then_some(OpError::NeedsLetter)),
        // ReFS checks and repairs itself; Repair-Volume does not take it.
        check: guard.clone().or_else(|| (!matches!(fs, Some(Fs::Ntfs | Fs::Fat32 | Fs::ExFat))).then_some(OpError::CheckFs)),
        wipe: guard.clone().or_else(|| fs.is_none().then_some(OpError::NoVolume)).or_else(|| (!lettered).then_some(OpError::NeedsLetter)),
        hide: guard.clone().or(windows.clone()).or_else(|| (p.kind != Kind::Basic).then_some(OpError::Protected(p.kind))).or_else(|| p.hidden.then_some(OpError::Nothing)),
        show: guard.or_else(|| (!p.hidden).then_some(OpError::Nothing)),
        // A recovery partition may move (to make room for C: to grow); Windows' own volume moves
        // only with Windows stopped, which this program does not do.
        moving: (if p.kind == Kind::Recovery { None } else { protected(p) })
            .or(windows)
            .or_else(|| encrypted(p))
            .or_else(|| (disk.system() && p.volume.as_ref().is_some_and(|v| v.encrypted)).then_some(OpError::EncryptedOnSystemDisk))
            .or_else(|| {
                // the slack a GPT disk keeps at its end (a megabyte or two) is no room to move in
                let (lo, hi) = move_range(disk, p);
                (hi.saturating_sub(lo) < p.size + MIN_PART).then_some(OpError::NoRoom)
            }),
        copy: matches!(p.kind, Kind::Msr | Kind::Extended | Kind::Ldm).then_some(OpError::Protected(p.kind)).or_else(|| encrypted(p)),
        merge: merge_partner(disk, p).err(),
    }
}

/// Room kept in front of a logical partition for its extended table (EBR): one sector of the
/// largest size, before the 1 MB grid.
const EBR_ROOM: u64 = 4096;

/// The span a partition may move within: from the end of the partition before it to the start
/// of the one after it (or the table's limits), aligned. A logical partition stays inside its
/// extended partition, with room in front of it for its extended table.
pub fn move_range(disk: &Disk, p: &Partition) -> (u64, u64) {
    if p.logical
        && let Some(c) = disk.partitions.iter().find(|c| c.kind == Kind::Extended && c.offset <= p.offset && c.end() >= p.end())
    {
        let inside = disk.partitions.iter().filter(|q| q.logical && q.offset != p.offset && q.offset >= c.offset && q.end() <= c.end());
        let lo = inside.clone().filter(|q| q.end() <= p.offset).map(Partition::end).max().unwrap_or(c.offset);
        let hi = inside.filter(|q| q.offset >= p.end()).map(|q| q.offset - EBR_ROOM).min().unwrap_or(c.end());
        return (align_up(lo + EBR_ROOM), hi);
    }
    let others = disk.partitions.iter().filter(|q| q.offset != p.offset);
    let lo = others.clone().filter(|q| q.end() <= p.offset).map(Partition::end).max().unwrap_or(0).max(disk.usable_start);
    let hi = others.filter(|q| q.offset >= p.end()).map(|q| q.offset).min().unwrap_or(u64::MAX).min(disk.limit());
    (align_up(lo), hi)
}

/// Free space a merge leaves in the partition kept, beyond the files it receives.
const MERGE_MARGIN: u64 = 256 * MIB;

/// The partition right after `p` that a merge would take into it, or why there is none.
/// `p` keeps its files and grows; the other one's files are copied into a folder on it.
pub fn merge_partner(disk: &Disk, p: &Partition) -> Result<usize, OpError> {
    if disk.dynamic() {
        return Err(OpError::Dynamic);
    }
    if let Some(e) = protected(p) {
        return Err(e);
    }
    if !matches!(p.volume.as_ref().and_then(Volume::fs_kind), Some(Fs::Ntfs | Fs::Refs)) {
        return Err(OpError::ResizeFs);
    }
    if p.logical {
        return Err(OpError::Logical);
    }
    if p.letter().is_none() {
        return Err(OpError::NeedsLetter);
    }
    let i = (0..disk.partitions.len()).filter(|&i| disk.partitions[i].offset >= p.end()).min_by_key(|&i| disk.partitions[i].offset).ok_or(OpError::NotNext)?;
    let q = &disk.partitions[i];
    if q.kind == Kind::Extended || q.logical {
        return Err(OpError::Logical);
    }
    if let Some(e) = protected(q) {
        return Err(e);
    }
    if q.is_windows() {
        return Err(OpError::WindowsVolume);
    }
    if q.hidden {
        return Err(OpError::Hidden);
    }
    // its files go through its drive letter; an unformatted partition has none to copy
    if q.volume.as_ref().and_then(Volume::fs_kind).is_some() && q.letter().is_none() {
        return Err(OpError::NeedsLetter);
    }
    let incoming = q.volume.as_ref().filter(|v| v.fs_kind().is_some()).map_or(0, Volume::used);
    let room = p.volume.as_ref().map_or(0, |v| v.free);
    if room < incoming + MERGE_MARGIN {
        return Err(OpError::NoSpaceForFiles(incoming + MERGE_MARGIN));
    }
    Ok(i)
}

/// A folder name Windows accepts, made by a merge on the partition kept.
pub fn check_folder(name: &str) -> Result<(), OpError> {
    let n = name.trim();
    let bad = n.is_empty()
        || n.chars().count() > 64
        || n == "."
        || n == ".."
        || n.ends_with('.')
        || n.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c));
    if bad { Err(OpError::BadFolder) } else { Ok(()) }
}

/// Bytes a disk must have to take a clone of `src`.
pub fn clone_need(src: &Disk) -> u64 {
    let last = src.partitions.iter().map(Partition::end).max().unwrap_or(0);
    if src.style == Style::Gpt { last + GPT_TAIL } else { last }
}

/// The partition a clone resizes to fit another disk: the volume Windows runs from, else the
/// largest NTFS one (Windows resizes NTFS in place; a logical partition is left as it is).
pub fn fit_partition(src: &Disk) -> Option<&Partition> {
    let ntfs = |p: &&Partition| p.kind == Kind::Basic && !p.logical && !p.hidden && p.volume.as_ref().and_then(Volume::fs_kind) == Some(Fs::Ntfs);
    src.partitions.iter().filter(ntfs).find(|p| p.is_windows()).or_else(|| src.partitions.iter().filter(ntfs).max_by_key(|p| p.size))
}

/// How a clone of `src` fits `dst`: None when it fits as it is (and `grow` is off: the extra
/// space of a larger disk then stays unallocated). Otherwise the partition `fit_partition`
/// chooses takes all the room there is; whether it may shrink that far, `apply` says.
pub fn clone_fit(src: &Disk, dst: &Disk, grow: bool) -> Option<Fit> {
    let p = fit_partition(src)?;
    let last = src.partitions.iter().map(Partition::end).max()?;
    let limit = if src.style == Style::Gpt { dst.size.saturating_sub(GPT_TAIL) } else { dst.size.min(MBR_LIMIT) };
    let room = limit as i128 - last as i128;
    if room >= 0 && !grow {
        return None;
    }
    let delta = room.div_euclid(ALIGN as i128) * ALIGN as i128;
    let size = p.size as i128 + delta;
    (delta != 0 && size >= MIN_PART as i128).then_some(Fit { offset: p.offset, size: size as u64 })
}

/// The partitions a clone of `src` holds, placed as `fit` says.
pub fn clone_layout(src: &Disk, fit: Option<Fit>) -> Result<Vec<Partition>, OpError> {
    let Some(f) = fit else { return Ok(src.partitions.clone()) };
    let p = src.partitions.iter().find(|p| p.offset == f.offset).ok_or(OpError::NoPartition)?;
    if p.logical {
        return Err(OpError::Logical);
    }
    if p.kind != Kind::Basic || p.volume.as_ref().and_then(Volume::fs_kind) != Some(Fs::Ntfs) {
        return Err(OpError::ResizeFs);
    }
    let delta = f.size as i128 - p.size as i128;
    if delta == 0 {
        return Err(OpError::Nothing);
    }
    if delta % ALIGN as i128 != 0 {
        return Err(OpError::NotAligned);
    }
    let end = p.end();
    Ok(src
        .partitions
        .iter()
        .map(|q| {
            let mut q = q.clone();
            if q.offset == f.offset {
                q.size = f.size;
                if let Some(v) = q.volume.as_mut() {
                    let used = v.used();
                    v.capacity = f.size;
                    v.free = f.size.saturating_sub(used);
                }
            } else if q.offset >= end {
                q.offset = (q.offset as i128 + delta) as u64;
            }
            q
        })
        .collect())
}

/// Whether, and how, a disk can change table style.
pub fn convert_route(d: &Disk, style: Style) -> Result<ConvertRoute, OpError> {
    if d.dynamic() {
        return Err(OpError::Dynamic);
    }
    if d.style == Style::Raw {
        return Err(OpError::Raw);
    }
    if style == d.style || style == Style::Raw {
        return Err(OpError::Nothing);
    }
    // Windows' own reserved partition goes with a GPT table.
    let parts: Vec<&Partition> = d.partitions.iter().filter(|p| p.kind != Kind::Msr).collect();
    if parts.is_empty() {
        if d.system() {
            return Err(OpError::SystemDisk);
        }
        if style == Style::Mbr && d.size > MBR_LIMIT {
            return Err(OpError::MbrTooBig);
        }
        return Ok(ConvertRoute::Empty);
    }
    if parts.iter().any(|p| p.is_windows()) {
        // The disk Windows runs from: only MBR to GPT, by mbr2gpt, which adds an EFI partition
        // and needs a free primary slot for it.
        if style != Style::Gpt {
            return Err(OpError::SystemDisk);
        }
        if parts.iter().any(|p| p.logical || p.kind == Kind::Extended) {
            return Err(OpError::Logical);
        }
        if d.primary_count() > 3 {
            return Err(OpError::MbrFull);
        }
        return Ok(ConvertRoute::Mbr2Gpt);
    }
    // the boot partition of another Windows (EFI, or MBR's active flag): left as it is
    if d.system() {
        return Err(OpError::SystemDisk);
    }
    let parts: Vec<&Partition> = parts.into_iter().filter(|p| p.kind != Kind::Extended).collect();
    let first = parts.iter().map(|p| p.offset).min().unwrap_or(0);
    let last = parts.iter().map(|p| p.end()).max().unwrap_or(0);
    match style {
        Style::Gpt => {
            if parts.len() > GPT_MAX {
                return Err(OpError::MbrFull);
            }
            if let Some(p) = parts.iter().find(|p| table::gpt_type(p.kind).is_none()) {
                return Err(OpError::NoType(p.kind));
            }
            // GPT's two tables need the first 17 KiB and the last 20 KiB of the disk
            if first < GPT_HEAD || last > d.size.saturating_sub(GPT_TAIL) {
                return Err(OpError::NoRoom);
            }
        }
        _ => {
            if parts.len() > 4 {
                return Err(OpError::MbrFull);
            }
            if let Some(p) = parts.iter().find(|p| table::mbr_type(p.kind, p.volume.as_ref().and_then(Volume::fs_kind), p.hidden).is_none()) {
                return Err(OpError::NoType(p.kind));
            }
            if last > MBR_LIMIT {
                return Err(OpError::MbrTooBig);
            }
        }
    }
    Ok(ConvertRoute::Keep)
}

/// Smallest size a partition can shrink to when Windows has not said (it knows better: the
/// window asks it, see rpm-win::storage::supported_size, and can only raise this). Used space
/// plus a margin for the file system's metadata and some room to breathe: 5 % of the used
/// space, at least 1 GiB and at most 20 GiB. Never below `MIN_PART`.
pub fn estimated_min(p: &Partition) -> u64 {
    let used = p.volume.as_ref().map_or(p.size, |v| v.used());
    let margin = (used / 20).clamp(GIB, 20 * GIB);
    align_up((used + margin).max(MIN_PART)).min(p.size)
}

/// Largest size a partition can grow to: itself plus the free space right after it.
pub fn max_size(disk: &Disk, p: &Partition) -> u64 {
    p.size + layout::free_after(disk, p.offset)
}

/// Letters already used: by any volume on the disks, or by a drive elsewhere (network, DVD…).
pub fn letters_in_use(disks: &[Disk], elsewhere: &BTreeSet<char>) -> BTreeSet<char> {
    let mut used: BTreeSet<char> = elsewhere.clone();
    for d in disks {
        for p in &d.partitions {
            if let Some(l) = p.letter() {
                used.insert(l);
            }
        }
    }
    used
}

pub fn free_letters(disks: &[Disk], elsewhere: &BTreeSet<char>) -> Vec<char> {
    let used = letters_in_use(disks, elsewhere);
    LETTERS.filter(|c| !used.contains(c)).collect()
}

/// A label Windows will accept, checked for every file system the same way.
pub fn check_label(label: &str, fs: Option<Fs>) -> Result<(), OpError> {
    if label.chars().any(|c| c.is_control() || "\"*/:<>?\\|+,;=[]".contains(c)) {
        return Err(OpError::BadLabel);
    }
    let max = fs.map_or(32, Fs::max_label);
    if label.chars().count() > max {
        return Err(OpError::LabelTooLong(max));
    }
    Ok(())
}

fn find<'a>(disks: &'a mut [Disk], at: &Target) -> Result<(&'a mut Disk, usize), OpError> {
    let disk = disks.iter_mut().find(|d| d.number == at.disk).ok_or(OpError::NoDisk)?;
    let i = disk.partitions.iter().position(|p| p.offset == at.offset).ok_or(OpError::NoPartition)?;
    // A small tolerance: Windows may round a resized partition to its cluster size.
    if disk.partitions[i].size.abs_diff(at.size) > ALIGN {
        return Err(OpError::Changed);
    }
    Ok((disk, i))
}

/// Apply one operation to the simulated disks, or say why it cannot be done.
pub fn apply(disks: &mut [Disk], elsewhere: &BTreeSet<char>, op: &Op) -> Result<(), OpError> {
    let taken = letters_in_use(disks, elsewhere);
    match op {
        Op::Initialize { disk } => {
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.style != Style::Raw || !d.partitions.is_empty() {
                return Err(OpError::NotRaw);
            }
            d.style = Style::Gpt;
            // GPT keeps 1 MiB at the start (alignment) and 33 sectors at the end for the backup table.
            d.usable_start = MIB;
            d.usable_end = align_down(d.size.saturating_sub(MIB));
        }
        Op::ConvertStyle { disk, style } => {
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            match convert_route(d, *style)? {
                ConvertRoute::Empty => {
                    d.partitions.clear();
                    d.usable_start = MIB;
                    d.usable_end = if *style == Style::Gpt { align_down(d.size.saturating_sub(MIB)) } else { d.size };
                }
                ConvertRoute::Keep | ConvertRoute::Mbr2Gpt => {
                    let first = d.partitions.iter().map(|p| p.offset).min().unwrap_or(MIB);
                    if *style == Style::Gpt {
                        // logical partitions become ordinary ones; their container goes
                        d.partitions.retain(|p| p.kind != Kind::Extended);
                        for p in &mut d.partitions {
                            p.logical = false;
                            p.active = false;
                        }
                        d.usable_start = first.clamp(GPT_HEAD, MIB);
                        d.usable_end = d.size.saturating_sub(GPT_TAIL);
                    } else {
                        d.partitions.retain(|p| p.kind != Kind::Msr);
                        d.usable_start = first.min(MIB);
                        d.usable_end = d.size;
                    }
                    for p in &mut d.partitions {
                        p.type_code = String::new();
                    }
                }
            }
            d.style = *style;
        }
        Op::Create { disk, offset, size, fs, label, letter } => {
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            if offset % ALIGN != 0 || size % ALIGN != 0 {
                return Err(OpError::NotAligned);
            }
            if *size < MIN_PART {
                return Err(OpError::TooSmall);
            }
            if *size > fs.max_size() {
                return Err(OpError::FsTooLarge(*fs));
            }
            let fits = layout::slots(d).iter().any(|s| matches!(*s, layout::Slot::Free { offset: o, size: z } if *offset >= o && offset + size <= o + z));
            if !fits {
                return Err(OpError::NoRoom);
            }
            if d.style == Style::Mbr && d.primary_count() >= 4 {
                return Err(OpError::MbrFull);
            }
            check_label(label, Some(*fs))?;
            if let Some(l) = letter {
                check_letter(*l, &taken)?;
            }
            d.partitions.push(Partition {
                number: 0,
                offset: *offset,
                size: *size,
                kind: Kind::Basic,
                type_code: String::new(),
                name: String::new(),
                active: false,
                logical: false,
                hidden: false,
                volume: Some(Volume {
                    path: String::new(),
                    letter: *letter,
                    label: label.clone(),
                    fs: fs.ps_name().into(),
                    capacity: *size,
                    free: *size,
                    windows: false,
                    encrypted: false,
                }),
            });
            d.sort();
        }
        Op::Delete { at } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).delete {
                return Err(e);
            }
            d.partitions.remove(i);
        }
        Op::Format { at, fs, label, .. } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).format {
                return Err(e);
            }
            let p = &mut d.partitions[i];
            if p.size > fs.max_size() {
                return Err(OpError::FsTooLarge(*fs));
            }
            check_label(label, Some(*fs))?;
            let letter = p.letter();
            p.volume = Some(Volume {
                path: p.volume.as_ref().map(|v| v.path.clone()).unwrap_or_default(),
                letter,
                label: label.clone(),
                fs: fs.ps_name().into(),
                capacity: p.size,
                free: p.size,
                windows: false,
                encrypted: false,
            });
        }
        Op::Resize { at, new_size } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).resize {
                return Err(e);
            }
            let p = &d.partitions[i];
            if *new_size == p.size {
                return Err(OpError::Nothing);
            }
            if new_size % ALIGN != 0 {
                return Err(OpError::NotAligned);
            }
            if *new_size < MIN_PART || (*new_size < p.size && *new_size < estimated_min(p).min(p.size)) {
                return Err(OpError::TooSmall);
            }
            if *new_size > max_size(d, p) {
                return Err(OpError::TooLarge);
            }
            let p = &mut d.partitions[i];
            if let Some(v) = p.volume.as_mut() {
                let used = v.used();
                v.capacity = *new_size;
                v.free = new_size.saturating_sub(used);
            }
            p.size = *new_size;
        }
        Op::SetLetter { at, letter } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).letter {
                return Err(e);
            }
            let current = d.partitions[i].letter();
            if current == *letter {
                return Err(OpError::Nothing);
            }
            if let Some(l) = letter {
                check_letter(*l, &taken)?;
            }
            if let Some(v) = d.partitions[i].volume.as_mut() {
                v.letter = *letter;
            }
        }
        Op::SetLabel { at, label } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).label {
                return Err(e);
            }
            let v = d.partitions[i].volume.as_mut().ok_or(OpError::NoVolume)?;
            if v.label == *label {
                return Err(OpError::Nothing);
            }
            check_label(label, v.fs_kind())?;
            v.label = label.clone();
        }
        Op::ConvertNtfs { at } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).convert {
                return Err(e);
            }
            if let Some(v) = d.partitions[i].volume.as_mut() {
                v.fs = Fs::Ntfs.ps_name().into();
            }
        }
        Op::Check { at } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).check {
                return Err(e);
            }
        }
        Op::WipeFree { at } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).wipe {
                return Err(e);
            }
        }
        Op::SetHidden { at, hidden: true, .. } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).hide {
                return Err(e);
            }
            let p = &mut d.partitions[i];
            p.hidden = true;
            if let Some(v) = p.volume.as_mut() {
                v.letter = None;
            }
        }
        Op::SetHidden { at, hidden: false, letter } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).show {
                return Err(e);
            }
            if let Some(l) = letter {
                check_letter(*l, &taken)?;
            }
            let p = &mut d.partitions[i];
            p.hidden = false;
            if let Some(v) = p.volume.as_mut() {
                v.letter = *letter;
            }
        }
        Op::Move { at, new_offset } => {
            let (d, i) = find(disks, at)?;
            if let Some(e) = rights(d, &d.partitions[i]).moving {
                return Err(e);
            }
            let p = &d.partitions[i];
            if *new_offset == p.offset {
                return Err(OpError::Nothing);
            }
            if new_offset % ALIGN != 0 {
                return Err(OpError::NotAligned);
            }
            let (lo, hi) = move_range(d, p);
            if *new_offset < lo || new_offset + p.size > hi {
                return Err(OpError::NoRoom);
            }
            d.partitions[i].offset = *new_offset;
            d.sort();
        }
        Op::Copy { at, disk, offset, letter } => {
            let src = {
                let (d, i) = find(disks, at)?;
                if let Some(e) = rights(d, &d.partitions[i]).copy {
                    return Err(e);
                }
                d.partitions[i].clone()
            };
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            if d.style == Style::Raw {
                return Err(OpError::Raw);
            }
            if offset % ALIGN != 0 {
                return Err(OpError::NotAligned);
            }
            let fits = layout::slots(d).iter().any(|s| matches!(*s, layout::Slot::Free { offset: o, size: z } if *offset >= o && offset + src.size <= o + z));
            if !fits {
                return Err(OpError::NoRoom);
            }
            if d.style == Style::Mbr && d.primary_count() >= 4 {
                return Err(OpError::MbrFull);
            }
            let fs = src.volume.as_ref().and_then(Volume::fs_kind);
            let typed = if d.style == Style::Gpt { table::gpt_type(src.kind).is_some() } else { table::mbr_type(src.kind, fs, false).is_some() };
            if !typed {
                return Err(OpError::NoType(src.kind));
            }
            if let Some(l) = letter {
                if fs.is_none() {
                    return Err(OpError::NoVolume);
                }
                check_letter(*l, &taken)?;
            }
            d.partitions.push(Partition {
                number: 0,
                offset: *offset,
                size: src.size,
                kind: src.kind,
                type_code: String::new(),
                name: src.name.clone(),
                active: false,
                logical: false,
                hidden: false,
                volume: src.volume.map(|v| Volume { path: String::new(), letter: *letter, windows: false, ..v }),
            });
            d.sort();
        }
        Op::CloneDisk { src, dst, fit } => {
            if src == dst {
                return Err(OpError::SameDisk);
            }
            let s = disks.iter().find(|d| d.number == *src).ok_or(OpError::NoDisk)?.clone();
            if s.dynamic() {
                return Err(OpError::Dynamic);
            }
            if s.style == Style::Raw {
                return Err(OpError::Raw);
            }
            if s.partitions.is_empty() {
                return Err(OpError::Nothing);
            }
            if s.partitions.iter().any(|p| encrypted(p).is_some()) {
                return Err(OpError::Encrypted);
            }
            let d = disks.iter_mut().find(|d| d.number == *dst).ok_or(OpError::NoDisk)?;
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            if d.system() {
                return Err(OpError::SystemDisk);
            }
            let parts = clone_layout(&s, *fit)?;
            let tail = if s.style == Style::Gpt { GPT_TAIL } else { 0 };
            let need = parts.iter().map(Partition::end).max().unwrap_or(0) + tail;
            if let Some(f) = fit {
                // no smaller than its files and some room: the disk it would take, at least
                let p = s.partitions.iter().find(|p| p.offset == f.offset).ok_or(OpError::NoPartition)?;
                let min = estimated_min(p);
                if f.size < min {
                    return Err(OpError::DiskTooSmall(need + (min - f.size)));
                }
                if s.style == Style::Mbr && need > MBR_LIMIT {
                    return Err(OpError::MbrTooBig);
                }
            }
            if d.size < need {
                return Err(OpError::DiskTooSmall(need));
            }
            d.style = s.style;
            d.usable_start = s.usable_start;
            d.usable_end = if s.style == Style::Gpt { d.size - GPT_TAIL } else { d.size };
            // Windows gives the copies letters of its own choosing when the disk comes back
            d.partitions = parts.into_iter().map(|p| Partition { number: 0, volume: p.volume.clone().map(|v| Volume { path: String::new(), letter: None, windows: false, ..v }), ..p }).collect();
        }
        Op::Recover { disk, offset, size, fs, letter } => {
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            if d.style == Style::Raw {
                return Err(OpError::Raw);
            }
            if offset % 512 != 0 || size % 512 != 0 {
                return Err(OpError::NotAligned);
            }
            if *size < MIB {
                return Err(OpError::TooSmall);
            }
            // a lost partition sits where it was, aligned or not: only overlap matters
            let end = offset + size;
            if *offset < d.usable_start || end > d.limit() || d.partitions.iter().any(|p| p.offset < end && *offset < p.end()) {
                return Err(OpError::NoRoom);
            }
            if d.style == Style::Mbr && d.primary_count() >= 4 {
                return Err(OpError::MbrFull);
            }
            if let Some(l) = letter {
                check_letter(*l, &taken)?;
            }
            d.partitions.push(Partition {
                number: 0,
                offset: *offset,
                size: *size,
                kind: Kind::Basic,
                type_code: String::new(),
                name: String::new(),
                active: false,
                logical: false,
                hidden: false,
                // what it holds is known only once Windows mounts it: count it as full
                volume: Some(Volume { path: String::new(), letter: *letter, label: String::new(), fs: fs.ps_name().into(), capacity: *size, free: 0, windows: false, encrypted: false }),
            });
            d.sort();
        }
        Op::Merge { keep, gone, folder } => {
            check_folder(folder)?;
            let (d, k) = find(disks, keep)?;
            let g = merge_partner(d, &d.partitions[k])?;
            let q = &d.partitions[g];
            if q.offset != gone.offset {
                return Err(OpError::NotNext);
            }
            if q.size.abs_diff(gone.size) > ALIGN {
                return Err(OpError::Changed);
            }
            let incoming = q.volume.as_ref().filter(|v| v.fs_kind().is_some()).map_or(0, Volume::used);
            let new_size = align_down(q.end() - keep.offset);
            d.partitions.remove(g);
            let p = &mut d.partitions[k];
            p.size = new_size;
            if let Some(v) = p.volume.as_mut() {
                let used = v.used() + incoming;
                v.capacity = new_size;
                v.free = new_size.saturating_sub(used);
            }
        }
        Op::RestoreTable { disk, size, layout, .. } => {
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.size != *size {
                return Err(OpError::Changed);
            }
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            // Windows is running from it: its table is put back from a recovery environment
            if d.system() {
                return Err(OpError::SystemDisk);
            }
            let l = restorable(layout, d.size)?;
            d.style = l.style;
            if l.style == Style::Gpt {
                d.usable_start = l.usable_start;
                d.usable_end = l.usable_start + l.usable_length;
            } else {
                d.usable_start = MIB;
                d.usable_end = d.size;
            }
            d.partitions = l.partitions();
        }
        Op::EraseDisk { disk, size, .. } => {
            erasable(disks, *disk)?;
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.size != *size {
                return Err(OpError::Changed);
            }
            d.style = Style::Raw;
            d.partitions.clear();
            d.usable_start = 0;
            d.usable_end = d.size;
        }
        Op::ResumeMove { disk, from, to, size } => {
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            let p = d.partitions.iter_mut().find(|p| p.offset == *from && p.size == *size).ok_or(OpError::NoPartition)?;
            p.offset = *to;
            d.partitions.sort_by_key(|p| p.offset);
        }
        Op::SaveImage { disk, part, path, parent } => {
            if let Some(parent) = parent {
                // the earlier image sits beside the new one, under its own name
                let (folder, _) = path.rsplit_once('\\').ok_or(OpError::BadImagePath)?;
                let ok = parent.rsplit_once('\\').is_some_and(|(f, n)| f.eq_ignore_ascii_case(folder) && n.to_ascii_lowercase().ends_with(".vhdx") && !parent.eq_ignore_ascii_case(path));
                if !ok {
                    return Err(OpError::BadImagePath);
                }
            }
            let place = image_place(path)?;
            let d = disks.iter().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            if d.style == Style::Raw {
                return Err(OpError::Raw);
            }
            let sources: Vec<&Partition> = match part {
                Some(at) => {
                    let p = d.partitions.iter().find(|p| p.offset == at.offset).ok_or(OpError::NoPartition)?;
                    if p.size.abs_diff(at.size) > ALIGN {
                        return Err(OpError::Changed);
                    }
                    if let Some(e) = rights(d, p).copy {
                        return Err(e);
                    }
                    vec![p]
                }
                None => {
                    if d.partitions.is_empty() {
                        return Err(OpError::Nothing);
                    }
                    if d.partitions.iter().any(|p| encrypted(p).is_some()) {
                        return Err(OpError::Encrypted);
                    }
                    d.partitions.iter().collect()
                }
            };
            // a network folder's room is the server's to know; Windows says when it runs out
            let Some(letter) = place else { return Ok(()) };
            if sources.iter().any(|p| p.letter() == Some(letter)) {
                return Err(OpError::ImageOnSource);
            }
            // NTFS copies what is in use; anything else is copied whole
            // an extended partition's own data are its logical partitions, counted one by one
            let need: u64 = sources.iter().filter(|p| p.kind != Kind::Extended).map(|p| p.volume.as_ref().filter(|v| v.fs_kind() == Some(Fs::Ntfs)).map_or(p.size, |v| v.used())).sum();
            if let Some(v) = disks.iter_mut().flat_map(|d| d.partitions.iter_mut()).filter_map(|p| p.volume.as_mut()).find(|v| v.letter == Some(letter)) {
                if v.free < need {
                    return Err(OpError::NoSpaceForImage(need));
                }
                v.free -= need;
            } else if !elsewhere.contains(&letter) {
                return Err(OpError::BadImagePath);
            }
        }
        Op::RestoreImage { path, disk, size } => {
            let on_disk = match image_place(path)? {
                Some(letter) => {
                    let on = disks.iter().find(|d| d.partitions.iter().any(|p| p.letter() == Some(letter))).map(|d| d.number);
                    if on.is_none() && !elsewhere.contains(&letter) {
                        return Err(OpError::BadImagePath);
                    }
                    on
                }
                None => None,
            };
            if on_disk == Some(*disk) {
                return Err(OpError::ImageOnSource);
            }
            let d = disks.iter_mut().find(|d| d.number == *disk).ok_or(OpError::NoDisk)?;
            if d.dynamic() {
                return Err(OpError::Dynamic);
            }
            if d.system() {
                return Err(OpError::SystemDisk);
            }
            if d.size < *size {
                return Err(OpError::DiskTooSmall(*size));
            }
            // what the image holds shows once it is on the disk
            d.partitions.clear();
        }
        Op::RepairBoot => {
            if !disks.iter().any(|d| d.partitions.iter().any(Partition::is_windows)) {
                return Err(OpError::NoVolume);
            }
        }
    }
    Ok(())
}

/// Whether a whole disk may be erased: never the one Windows runs from, nor the one holding the
/// boot partition it starts with (when its own disk has none).
pub fn erasable(disks: &[Disk], disk: u32) -> Result<(), OpError> {
    let d = disks.iter().find(|d| d.number == disk).ok_or(OpError::NoDisk)?;
    let boots = |d: &Disk| d.partitions.iter().any(|p| p.kind == Kind::Efi || p.active);
    let windows = disks.iter().find(|d| d.partitions.iter().any(Partition::is_windows));
    if d.partitions.iter().any(Partition::is_windows) || (boots(d) && windows.is_some_and(|w| !boots(w))) {
        return Err(OpError::SystemDisk);
    }
    if d.dynamic() {
        return Err(OpError::Dynamic);
    }
    Ok(())
}

/// The drive letter of an image file's full path ("E:\\Backups\\disk 1.vhdx").
pub fn image_letter(path: &str) -> Result<char, OpError> {
    image_place(path)?.ok_or(OpError::BadImagePath)
}

/// Where an image file goes: on a drive letter (`Some`), or in a network folder
/// (`\\server\share\...`, `None`). Either way a full path ending in .vhdx, with no way out of
/// its folder and nothing a script would read as more than a name. Device paths (`\\.\`,
/// `\\?\`) are not network folders.
pub fn image_place(path: &str) -> Result<Option<char>, OpError> {
    let plain = path.len() > 8
        && path.to_ascii_lowercase().ends_with(".vhdx")
        && !path.contains(['/', '"', '<', '>', '|', '?', '*', '\n', '\r'])
        && !path.split('\\').any(|c| c == ".." || c == "." || c.ends_with(' ') || c.ends_with('.'));
    if !plain {
        return Err(OpError::BadImagePath);
    }
    if let Some(rest) = path.strip_prefix(r"\\") {
        // server, share, then at least the file's name
        let parts: Vec<&str> = rest.split('\\').collect();
        let server_ok = |s: &str| !s.is_empty() && s.len() <= 255 && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_');
        let ok = parts.len() >= 3 && server_ok(parts[0]) && parts[1..].iter().all(|c| !c.is_empty()) && !rest.contains(':') && !parts[1].ends_with('$');
        return if ok { Ok(None) } else { Err(OpError::BadImagePath) };
    }
    let b: Vec<char> = path.chars().collect();
    let ok = b[0].is_ascii_alphabetic() && b[1] == ':' && b[2] == '\\' && !path[2..].contains(':') && !path.contains(r"\\");
    if ok { Ok(Some(b[0].to_ascii_uppercase())) } else { Err(OpError::BadImagePath) }
}

/// The network share an image path is in (`\\server\share`), for connecting to it.
pub fn share_root(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\")?;
    let mut it = rest.split('\\');
    let (server, share) = (it.next()?, it.next()?);
    Some(format!(r"\\{server}\{share}"))
}

/// A saved table, read and checked: every partition inside the disk, none overlapping another.
pub fn restorable(layout: &str, disk_size: u64) -> Result<crate::table::Layout, OpError> {
    let l = crate::update::base64_decode(layout).and_then(|b| crate::table::Layout::parse(&b)).ok_or(OpError::BadTable)?;
    if l.style == Style::Gpt && (l.usable_start == 0 || l.usable_start + l.usable_length > disk_size) {
        return Err(OpError::BadTable);
    }
    let mut spans: Vec<(u64, u64)> = l.partitions().iter().map(|p| (p.offset, p.end())).collect();
    spans.sort_unstable();
    if spans.iter().any(|&(a, z)| a == 0 || z <= a || z > disk_size) || spans.windows(2).any(|w| w[1].0 < w[0].1) {
        return Err(OpError::BadTable);
    }
    Ok(l)
}

fn check_letter(l: char, taken: &BTreeSet<char>) -> Result<(), OpError> {
    if !LETTERS.contains(&l) {
        return Err(OpError::BadLetter);
    }
    if taken.contains(&l) {
        return Err(OpError::LetterTaken(l));
    }
    Ok(())
}

/// The disks as they will be after the whole plan, or the first operation that cannot run.
/// The move that aligns a misaligned partition: to the next 1 MiB boundary, or the one before,
/// whichever the planner allows; None when neither can be done (no room beside it, or the
/// partition can't move).
pub fn align_move(disks: &[Disk], elsewhere: &BTreeSet<char>, disk: u32, offset: u64) -> Option<Op> {
    let d = disks.iter().find(|d| d.number == disk)?;
    let p = d.by_offset(offset)?;
    if !p.misaligned() {
        return None;
    }
    let at = Target { disk, offset, size: p.size };
    [align_up(offset), align_down(offset)]
        .into_iter()
        .filter(|&o| o != offset)
        .map(|new_offset| Op::Move { at, new_offset })
        .find(|op| simulate(disks, elsewhere, std::slice::from_ref(op)).is_ok())
}

pub fn simulate(disks: &[Disk], elsewhere: &BTreeSet<char>, plan: &[Op]) -> Result<Vec<Disk>, (usize, OpError)> {
    let mut sim = disks.to_vec();
    for (i, op) in plan.iter().enumerate() {
        apply(&mut sim, elsewhere, op).map_err(|e| (i, e))?;
    }
    Ok(sim)
}

/// The largest new partition a split can take from the end of `p`.
pub fn split_max(p: &Partition) -> u64 {
    align_down(p.size.saturating_sub(estimated_min(p)))
}

/// A split is two operations: shrink `p` by `new_part`, then create a partition of that size in
/// the space it freed. Both are checked by the planner like any other.
pub fn split_ops(disk: u32, p: &Partition, new_part: u64, fs: Fs, label: String, letter: Option<char>) -> [Op; 2] {
    let new_part = align_down(new_part);
    let keep = align_down(p.size.saturating_sub(new_part));
    [
        Op::Resize { at: Target { disk, offset: p.offset, size: p.size }, new_size: keep },
        Op::Create { disk, offset: p.offset + keep, size: new_part, fs, label, letter },
    ]
}

/// Where a new partition would go in a free gap: at its start, as large as allowed.
pub fn create_defaults(disk: &Disk, gap_offset: u64, gap_size: u64) -> (u64, u64) {
    let size = align_down(gap_size);
    let size = if disk.style == Style::Mbr { size.min(MBR_LIMIT.saturating_sub(gap_offset)) } else { size };
    (gap_offset, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::disk;

    fn none() -> BTreeSet<char> {
        BTreeSet::new()
    }

    fn target(d: &Disk, i: usize) -> Target {
        Target { disk: d.number, offset: d.partitions[i].offset, size: d.partitions[i].size }
    }

    fn free_gap(d: &Disk) -> (u64, u64) {
        layout::slots(d)
            .into_iter()
            .find_map(|s| if let layout::Slot::Free { offset, size } = s { Some((offset, size)) } else { None })
            .unwrap()
    }

    #[test]
    fn windows_and_boot_partitions_are_protected() {
        let d = disk();
        let r = rights(&d, &d.partitions[2]);
        assert_eq!(r.delete, Some(OpError::WindowsVolume));
        assert_eq!(r.format, Some(OpError::WindowsVolume));
        assert_eq!(r.resize, None, "C: may grow or shrink");
        assert_eq!(r.letter, Some(OpError::WindowsVolume));
        assert_eq!(rights(&d, &d.partitions[0]).delete, Some(OpError::Protected(Kind::Efi)));
        assert_eq!(rights(&d, &d.partitions[3]).format, Some(OpError::Protected(Kind::Recovery)));
        let err = apply(&mut [d.clone()], &none(), &Op::Delete { at: target(&d, 2) });
        assert_eq!(err, Err(OpError::WindowsVolume));
    }

    #[test]
    fn create_then_letter_then_delete() {
        let d = disk();
        let (o, s) = free_gap(&d);
        let size = align_down(s / 2);
        let plan = vec![Op::Create { disk: 0, offset: o, size, fs: Fs::Ntfs, label: "Data".into(), letter: Some('D') }];
        let sim = simulate(std::slice::from_ref(&d), &none(), &plan).unwrap();
        assert_eq!(sim[0].partitions.len(), 5);
        assert_eq!(sim[0].partitions[4].letter(), Some('D'));
        // the new partition can be worked on before it exists
        let at = Target { disk: 0, offset: o, size };
        let mut plan2 = plan.clone();
        plan2.push(Op::SetLetter { at, letter: Some('E') });
        plan2.push(Op::Delete { at });
        let sim = simulate(std::slice::from_ref(&d), &none(), &plan2).unwrap();
        assert_eq!(sim[0].partitions.len(), 4);
        // D: is free again
        assert!(free_letters(&sim, &none()).contains(&'D'));
    }

    #[test]
    fn letters_cannot_collide() {
        let d = disk();
        let (o, s) = free_gap(&d);
        let half = align_down(s / 2);
        let plan = vec![
            Op::Create { disk: 0, offset: o, size: half, fs: Fs::Ntfs, label: String::new(), letter: Some('D') },
            Op::Create { disk: 0, offset: o + half, size: half, fs: Fs::ExFat, label: String::new(), letter: Some('D') },
        ];
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &plan).unwrap_err(), (1, OpError::LetterTaken('D')));
        let dvd: BTreeSet<char> = ['E'].into();
        let plan = vec![Op::Create { disk: 0, offset: o, size: half, fs: Fs::Ntfs, label: String::new(), letter: Some('E') }];
        assert_eq!(simulate(std::slice::from_ref(&d), &dvd, &plan).unwrap_err(), (0, OpError::LetterTaken('E')));
        let plan = vec![Op::Create { disk: 0, offset: o, size: half, fs: Fs::Ntfs, label: String::new(), letter: Some('C') }];
        assert_eq!(simulate(&[d], &none(), &plan).unwrap_err(), (0, OpError::BadLetter));
    }

    #[test]
    fn create_must_fit_a_gap() {
        let d = disk();
        let (o, s) = free_gap(&d);
        let over = Op::Create { disk: 0, offset: o, size: align_up(s + MIB), fs: Fs::Ntfs, label: String::new(), letter: None };
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[over]).unwrap_err().1, OpError::NoRoom);
        let overlap = Op::Create { disk: 0, offset: 117 * MIB, size: GIB, fs: Fs::Ntfs, label: String::new(), letter: None };
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[overlap]).unwrap_err().1, OpError::NoRoom);
        let fat = Op::Create { disk: 0, offset: o, size: 40 * GIB, fs: Fs::Fat32, label: String::new(), letter: None };
        assert_eq!(simulate(&[d], &none(), &[fat]).unwrap_err().1, OpError::FsTooLarge(Fs::Fat32));
    }

    #[test]
    fn resize_respects_neighbours_and_used_space() {
        let mut d = disk();
        // drop the recovery partition so C: has free space after it
        d.partitions.remove(3);
        let c = target(&d, 2);
        let max = max_size(&d, &d.partitions[2]);
        assert!(max > c.size);
        let grow = Op::Resize { at: c, new_size: max };
        let sim = simulate(std::slice::from_ref(&d), &none(), &[grow]).unwrap();
        assert_eq!(sim[0].partitions[2].size, max);
        let too_big = Op::Resize { at: c, new_size: max + MIB };
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[too_big]).unwrap_err().1, OpError::TooLarge);
        // C: is half full (20 GiB used): shrinking to 1 GiB would cut into data
        let too_small = Op::Resize { at: c, new_size: GIB };
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[too_small]).unwrap_err().1, OpError::TooSmall);
        let shrink = Op::Resize { at: c, new_size: 30 * GIB };
        let sim = simulate(std::slice::from_ref(&d), &none(), &[shrink]).unwrap();
        assert_eq!(sim[0].partitions[2].volume.as_ref().unwrap().free, 10 * GIB);
        // and the freed space becomes a gap a new partition can use
        assert!(layout::free_total(&sim[0]) > layout::free_total(&d));
    }

    #[test]
    fn a_stale_plan_is_refused() {
        let d = disk();
        let mut at = target(&d, 3);
        at.size += 10 * MIB;
        assert_eq!(simulate(&[d], &none(), &[Op::Delete { at }]).unwrap_err().1, OpError::Changed);
    }

    #[test]
    fn dynamic_disks_are_read_only() {
        let mut d = disk();
        d.partitions[3].kind = Kind::Ldm;
        assert_eq!(rights(&d, &d.partitions[2]).resize, Some(OpError::Dynamic));
    }

    #[test]
    fn labels_are_checked() {
        assert!(check_label("Backup 2026", Some(Fs::Ntfs)).is_ok());
        assert!(check_label("نسخ احتياطي", Some(Fs::Ntfs)).is_ok());
        assert_eq!(check_label("a:b", None), Err(OpError::BadLabel));
        assert_eq!(check_label("twelve chars", Some(Fs::Fat32)), Err(OpError::LabelTooLong(11)));
    }

    #[test]
    fn initialize_only_empty_disks() {
        let mut d = disk();
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[Op::Initialize { disk: 0 }]).unwrap_err().1, OpError::NotRaw);
        d.partitions.clear();
        d.style = Style::Raw;
        let sim = simulate(&[d], &none(), &[Op::Initialize { disk: 0 }]).unwrap();
        assert_eq!(sim[0].style, Style::Gpt);
        assert_eq!(layout::slots(&sim[0]).len(), 1);
    }

    #[test]
    fn split_makes_two_partitions_from_one() {
        let d = disk();
        let c = &d.partitions[2];
        assert_eq!(rights(&d, c).split, None);
        let max = split_max(c);
        assert!(max >= 10 * GIB, "C: is 40 GiB with 20 used");
        let plan = split_ops(0, c, 10 * GIB, Fs::Ntfs, "Data".into(), Some('E'));
        let sim = simulate(std::slice::from_ref(&d), &none(), &plan).unwrap();
        let parts: Vec<_> = sim[0].partitions.iter().filter(|p| p.kind == Kind::Basic).collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].size + parts[1].size, c.size);
        assert_eq!(parts[1].offset, parts[0].end());
        assert_eq!(parts[1].letter(), Some('E'));
        // taking more than the files leave free is refused
        let greedy = split_ops(0, c, align_up(max + GIB), Fs::Ntfs, String::new(), None);
        assert_eq!(simulate(&[d], &none(), &greedy).unwrap_err(), (0, OpError::TooSmall));
    }

    #[test]
    fn hidden_partitions_lose_and_regain_their_letter() {
        let mut d = disk();
        let (o, s) = free_gap(&d);
        let at = Target { disk: 0, offset: o, size: align_down(s) };
        let mut plan = vec![Op::Create { disk: 0, offset: o, size: at.size, fs: Fs::Ntfs, label: String::new(), letter: Some('D') }];
        plan.push(Op::SetHidden { at, hidden: true, letter: None });
        let sim = simulate(std::slice::from_ref(&d), &none(), &plan).unwrap();
        let p = sim[0].by_offset(o).unwrap();
        assert!(p.hidden && p.letter().is_none());
        assert_eq!(rights(&sim[0], p).letter, Some(OpError::Hidden));
        assert_eq!(rights(&sim[0], p).hide, Some(OpError::Nothing));
        plan.push(Op::SetHidden { at, hidden: false, letter: Some('H') });
        let sim = simulate(std::slice::from_ref(&d), &none(), &plan).unwrap();
        assert_eq!(sim[0].by_offset(o).unwrap().letter(), Some('H'));
        // Windows' own partitions are never hidden
        d.partitions[2].hidden = false;
        assert_eq!(rights(&d, &d.partitions[2]).hide, Some(OpError::WindowsVolume));
        assert_eq!(rights(&d, &d.partitions[0]).hide, Some(OpError::Protected(Kind::Efi)));
    }

    #[test]
    fn only_fat32_with_a_letter_converts_to_ntfs() {
        let mut d = disk();
        let (o, s) = free_gap(&d);
        let size = align_down(s.min(8 * GIB));
        let at = Target { disk: 0, offset: o, size };
        let create = |letter| Op::Create { disk: 0, offset: o, size, fs: Fs::Fat32, label: "USB".into(), letter };
        let sim = simulate(std::slice::from_ref(&d), &none(), &[create(Some('U')), Op::ConvertNtfs { at }]).unwrap();
        assert_eq!(sim[0].by_offset(o).unwrap().volume.as_ref().unwrap().fs, "NTFS");
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[create(None), Op::ConvertNtfs { at }]).unwrap_err(), (1, OpError::NeedsLetter));
        assert_eq!(rights(&d, &d.partitions[2]).convert, Some(OpError::WindowsVolume));
        d.partitions[2].volume.as_mut().unwrap().windows = false;
        assert_eq!(rights(&d, &d.partitions[2]).convert, Some(OpError::NotFat));
    }

    #[test]
    fn checks_and_wipes_change_nothing_on_the_map() {
        let d = disk();
        let c = target(&d, 2);
        let sim = simulate(std::slice::from_ref(&d), &none(), &[Op::Check { at: c }, Op::WipeFree { at: c }]).unwrap();
        assert_eq!(sim[0], d);
        assert_eq!(rights(&d, &d.partitions[3]).check, Some(OpError::Protected(Kind::Recovery)));
    }

    #[test]
    fn only_empty_data_disks_change_style() {
        let d = disk();
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[Op::ConvertStyle { disk: 0, style: Style::Mbr }]).unwrap_err().1, OpError::SystemDisk);
        let mut data = d.clone();
        data.partitions.retain(|p| p.kind == Kind::Msr);
        let sim = simulate(std::slice::from_ref(&data), &none(), &[Op::ConvertStyle { disk: 0, style: Style::Mbr }]).unwrap();
        assert_eq!(sim[0].style, Style::Mbr);
        assert!(sim[0].partitions.is_empty());
        assert_eq!(simulate(std::slice::from_ref(&data), &none(), &[Op::ConvertStyle { disk: 0, style: Style::Gpt }]).unwrap_err().1, OpError::Nothing);
        let mut big = data.clone();
        big.size = 4 * TIB;
        assert_eq!(simulate(&[big], &none(), &[Op::ConvertStyle { disk: 0, style: Style::Mbr }]).unwrap_err().1, OpError::MbrTooBig);
        // a data partition stays where it is; MSR has no MBR form and goes
        let mut full = data;
        full.partitions.push(d.partitions[2].clone());
        full.partitions[1].volume.as_mut().unwrap().windows = false;
        assert_eq!(convert_route(&full, Style::Mbr), Ok(ConvertRoute::Keep));
        let sim = simulate(std::slice::from_ref(&full), &none(), &[Op::ConvertStyle { disk: 0, style: Style::Mbr }]).unwrap();
        assert_eq!(sim[0].style, Style::Mbr);
        assert_eq!(sim[0].partitions.len(), 1);
        assert_eq!(sim[0].partitions[0].offset, full.partitions[1].offset);
    }

    /// A 1 TiB GPT data disk: D: (100 GiB, 30 used), E: (50 GiB, 10 used) right after it, then free.
    fn data_disk(number: u32) -> Disk {
        use crate::layout::tests::part;
        let mut d = disk();
        d.number = number;
        d.size = TIB;
        d.usable_end = TIB - MIB;
        d.partitions = vec![part(1, 100 * 1024, Kind::Basic, Some('D')), part(1 + 100 * 1024, 50 * 1024, Kind::Basic, Some('E'))];
        d.partitions[0].volume.as_mut().unwrap().free = 70 * GIB;
        d.partitions[1].volume.as_mut().unwrap().free = 40 * GIB;
        d
    }

    #[test]
    fn moves_stay_in_the_free_space_around() {
        let d = data_disk(1);
        let e = target(&d, 1);
        let (lo, hi) = move_range(&d, &d.partitions[1]);
        assert_eq!(lo, d.partitions[0].end());
        assert_eq!(hi, d.limit());
        let to = e.offset + 10 * GIB;
        let sim = simulate(std::slice::from_ref(&d), &none(), &[Op::Move { at: e, new_offset: to }]).unwrap();
        assert_eq!(sim[0].partitions[1].offset, to);
        assert_eq!(sim[0].partitions[1].size, e.size);
        // into D:, past the end of the disk, or off the 1 MiB grid: refused
        for (bad, err) in [(e.offset - GIB, OpError::NoRoom), (d.limit() - e.size + MIB, OpError::NoRoom), (e.offset + 512, OpError::NotAligned)] {
            assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[Op::Move { at: e, new_offset: bad }]).unwrap_err().1, err);
        }
        // D: has no room at all; Windows never moves; the recovery partition may
        assert_eq!(rights(&d, &d.partitions[0]).moving, Some(OpError::NoRoom));
        let w = disk();
        assert_eq!(rights(&w, &w.partitions[2]).moving, Some(OpError::WindowsVolume));
        assert_eq!(rights(&w, &w.partitions[3]).moving, None);
        assert_eq!(rights(&w, &w.partitions[0]).moving, Some(OpError::Protected(Kind::Efi)));
    }

    /// A 1 TiB MBR disk: D: (100 GiB), an extended partition (900 MiB from 101 GiB) holding two
    /// logical partitions of 300 MiB, each 1 MiB after the one before (as diskpart makes them).
    fn extended_disk(number: u32) -> Disk {
        use crate::layout::tests::part;
        let mut d = data_disk(number);
        d.style = Style::Mbr;
        d.usable_end = d.size;
        let base = 1 + 100 * 1024;
        d.partitions.truncate(1);
        d.partitions.push(part(base, 900, Kind::Extended, None));
        for (i, at) in [base + 1, base + 302].into_iter().enumerate() {
            let mut l = part(at, 300, Kind::Basic, Some(['L', 'M'][i]));
            l.logical = true;
            d.partitions.push(l);
        }
        d
    }

    #[test]
    fn logical_partitions_move_inside_their_extended_partition() {
        let d = extended_disk(1);
        let (c, first, second) = (d.partitions[1].clone(), d.partitions[2].clone(), d.partitions[3].clone());
        // room for an EBR in front, the 1 MiB grid, and the next partition's EBR behind
        assert_eq!(move_range(&d, &second), (first.end() + MIB, c.end()));
        assert_eq!(move_range(&d, &first), (c.offset + MIB, second.offset - 4096));
        assert_eq!(rights(&d, &first).moving, Some(OpError::NoRoom), "boxed in");
        assert_eq!(rights(&d, &second).moving, None);
        let at = Target { disk: 1, offset: second.offset, size: second.size };
        let sim = simulate(std::slice::from_ref(&d), &none(), &[Op::Move { at, new_offset: second.offset + 100 * MIB }]).unwrap();
        assert!(sim[0].partitions.iter().any(|p| p.logical && p.offset == second.offset + 100 * MIB));
        // not right against the partition before it, and never out of the extended partition
        for bad in [first.end(), c.end() - 200 * MIB] {
            assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[Op::Move { at, new_offset: bad }]).unwrap_err().1, OpError::NoRoom);
        }
        // the extended partition itself stays
        assert_eq!(rights(&d, &c).moving, Some(OpError::Protected(Kind::Extended)));
    }

    #[test]
    fn disks_with_logical_partitions_copy_clone_and_image() {
        let w = disk();
        let d = extended_disk(1);
        let mut blank = data_disk(2);
        blank.partitions.clear();
        let sim = simulate(&[w.clone(), d.clone(), blank.clone()], &none(), &[Op::CloneDisk { src: 1, dst: 2, fit: None }]).unwrap();
        assert_eq!(sim[2].partitions.iter().filter(|p| p.logical).count(), 2);
        // a logical partition copied to another disk; and a copy into the free space after the
        // extended partition, as a primary one
        let l = Target { disk: 1, offset: d.partitions[2].offset, size: d.partitions[2].size };
        simulate(&[w.clone(), d.clone(), blank.clone()], &none(), &[Op::Copy { at: l, disk: 2, offset: MIB, letter: None }]).unwrap();
        let after = d.partitions[1].end().next_multiple_of(GIB);
        simulate(&[w.clone(), d.clone()], &none(), &[Op::Copy { at: target(&d, 0), disk: 1, offset: after, letter: None }]).unwrap();
        // a whole-disk image counts the logical partitions once, not again as the extended one
        let op = Op::SaveImage { disk: 1, part: None, path: r"C:\Images\disk 1.vhdx".into(), parent: None };
        let used: u64 = d.partitions.iter().filter_map(|p| p.volume.as_ref()).map(Volume::used).sum();
        assert_eq!(simulate(&[w, d], &none(), &[op]).unwrap_err().1, OpError::NoSpaceForImage(used), "C: in the sample has less room than that");
    }

    #[test]
    fn whole_disks_are_erased_but_never_windows_own() {
        let w = disk();
        let d = data_disk(1);
        let op = |n: u32, size: u64| Op::EraseDisk { disk: n, size, firmware: false };
        let sim = simulate(&[w.clone(), d.clone()], &none(), &[op(1, d.size)]).unwrap();
        assert!(sim[1].partitions.is_empty() && sim[1].style == Style::Raw);
        assert!(op(1, d.size).destructive() && op(1, d.size).raw());
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[op(0, w.size)]).unwrap_err().1, OpError::SystemDisk);
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[op(1, d.size + 1)]).unwrap_err().1, OpError::Changed);
        // an old Windows' EFI partition on another disk may go; the one this Windows starts
        // from (its own disk has none) may not
        let mut other = d.clone();
        other.partitions[0].kind = Kind::Efi;
        assert!(erasable(&[w.clone(), other.clone()], 1).is_ok());
        let mut bare = w.clone();
        bare.partitions.retain(|p| p.kind != Kind::Efi);
        assert_eq!(erasable(&[bare, other], 1), Err(OpError::SystemDisk));
    }

    #[test]
    fn misaligned_partitions_move_to_the_grid() {
        let mut d = data_disk(1);
        // E: starts 63 sectors after D: ends, as Windows XP made them
        d.partitions[1].offset += 63 * 512;
        let e = d.partitions[1].clone();
        assert!(e.misaligned() && !d.partitions[0].misaligned());
        let op = align_move(std::slice::from_ref(&d), &none(), 1, e.offset).expect("room after it");
        assert_eq!(op, Op::Move { at: Target { disk: 1, offset: e.offset, size: e.size }, new_offset: align_up(e.offset) });
        // aligned ones need nothing; one with no room either side gets nothing
        assert_eq!(align_move(std::slice::from_ref(&d), &none(), 1, d.partitions[0].offset), None);
        let mut full = d.clone();
        full.partitions[1].size = full.limit() - full.partitions[1].offset;
        assert_eq!(align_move(std::slice::from_ref(&full), &none(), 1, e.offset), None);
    }

    #[test]
    fn bitlocker_volumes_move_and_copy_encrypted_except_the_running_windows() {
        let mut w = disk();
        let mut d = data_disk(1);
        d.partitions[1].volume.as_mut().unwrap().encrypted = true;
        let r = rights(&d, &d.partitions[1]);
        assert_eq!((r.moving, r.copy, r.resize), (None, None, None));
        let e = target(&d, 1);
        simulate(std::slice::from_ref(&d), &none(), &[Op::Move { at: e, new_offset: e.offset + GIB }]).unwrap();
        let mut big = data_disk(2);
        big.partitions.clear();
        simulate(&[w.clone(), d.clone(), big.clone()], &none(), &[Op::CloneDisk { src: 1, dst: 2, fit: None }]).unwrap();
        // on the disk Windows runs from, an encrypted data volume grows and copies, but does not
        // move: that needs its disk set aside
        let mut data_on_w = w.clone();
        let last = data_on_w.partitions.len() - 1;
        data_on_w.partitions[last].volume.get_or_insert_with(|| d.partitions[1].volume.clone().unwrap()).encrypted = true;
        let r = rights(&data_on_w, &data_on_w.partitions[last]);
        assert_eq!((r.moving, r.copy), (Some(OpError::EncryptedOnSystemDisk), None));
        // the Windows volume, encrypted: nothing copies it
        w.partitions[2].volume.as_mut().unwrap().encrypted = true;
        assert_eq!(rights(&w, &w.partitions[2]).copy, Some(OpError::Encrypted));
        assert_eq!(rights(&w, &w.partitions[2]).resize, None);
        assert_eq!(simulate(&[w.clone(), d, big.clone()], &none(), &[Op::CloneDisk { src: 0, dst: 2, fit: None }]).unwrap_err().1, OpError::Encrypted);
        assert_eq!(simulate(&[w, big], &none(), &[Op::SaveImage { disk: 0, part: None, path: r"F:\x.vhdx".into(), parent: None }]).unwrap_err().1, OpError::Encrypted);
    }

    #[test]
    fn windows_clones_onto_smaller_and_larger_disks() {
        let w = disk();
        let blank = |n: u32, size: u64| {
            let mut d = data_disk(n);
            d.size = size;
            d.usable_end = size - MIB;
            d.partitions.clear();
            d
        };
        let c = w.partitions[2].clone();
        // 30 GB: C: (40 GB, 20 GB of it in use) shrinks; the recovery partition after it moves along
        let small = blank(1, 30 * GIB);
        let f = clone_fit(&w, &small, false).expect("it must shrink to fit");
        assert_eq!(f.offset, c.offset);
        assert!(f.size < c.size && (c.size - f.size).is_multiple_of(MIB));
        let sim = simulate(&[w.clone(), small.clone()], &none(), &[Op::CloneDisk { src: 0, dst: 1, fit: Some(f) }]).unwrap();
        let copy = &sim[1].partitions;
        assert_eq!(copy[2].size, f.size);
        assert_eq!(copy[3].offset, w.partitions[3].offset - (c.size - f.size));
        assert!(copy[3].end() <= small.size - GPT_TAIL);
        assert_eq!(copy[..2], w.partitions[..2].iter().map(|p| Partition { number: 0, ..p.clone() }).collect::<Vec<_>>()[..]);
        // without the fit it is refused, and with the files it holds C: cannot go below 21 GB
        assert!(matches!(simulate(&[w.clone(), small], &none(), &[Op::CloneDisk { src: 0, dst: 1, fit: None }]).unwrap_err().1, OpError::DiskTooSmall(_)));
        let tiny = blank(1, 15 * GIB);
        let f = clone_fit(&w, &tiny, false).unwrap();
        match simulate(&[w.clone(), tiny], &none(), &[Op::CloneDisk { src: 0, dst: 1, fit: Some(f) }]).unwrap_err().1 {
            OpError::DiskTooSmall(n) => assert!(n > 20 * GIB, "{n}"),
            e => panic!("{e:?}"),
        }
        // 200 GB: as it is unless C: is to take the room
        let big = blank(1, 200 * GIB);
        assert_eq!(clone_fit(&w, &big, false), None);
        let f = clone_fit(&w, &big, true).unwrap();
        let sim = simulate(&[w.clone(), big.clone()], &none(), &[Op::CloneDisk { src: 0, dst: 1, fit: Some(f) }]).unwrap();
        let last = sim[1].partitions.iter().map(Partition::end).max().unwrap();
        assert!(last <= big.size - GPT_TAIL && big.size - GPT_TAIL - last < MIB, "the recovery partition ends at the end");
        assert!(sim[1].partitions[2].size > 150 * GIB);
        // only NTFS, never a step off the 1 MiB grid
        assert_eq!(clone_layout(&w, Some(Fit { offset: w.partitions[0].offset, size: GIB })).unwrap_err(), OpError::ResizeFs);
        assert_eq!(clone_layout(&w, Some(Fit { offset: c.offset, size: c.size + 512 })).unwrap_err(), OpError::NotAligned);
    }

    #[test]
    fn an_image_of_changes_sits_beside_the_one_it_builds_on() {
        let w = disk();
        let mut d = data_disk(1);
        d.partitions[0].volume.as_mut().unwrap().free = 90 * GIB;
        let save = |parent: &str| Op::SaveImage { disk: 0, part: None, path: r"D:\img\b.vhdx".into(), parent: Some(parent.into()) };
        simulate(&[w.clone(), d.clone()], &none(), &[save(r"D:\img\a.vhdx")]).unwrap();
        for bad in [r"D:\other\a.vhdx", r"D:\img\b.vhdx", r"D:\img\a.txt"] {
            assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[save(bad)]).unwrap_err().1, OpError::BadImagePath, "{bad}");
        }
    }

    #[test]
    fn saved_tables_go_back_and_moves_resume() {
        use crate::table::{Entry, Layout, guid_bytes};
        let w = disk();
        let d = data_disk(1);
        // the table as it was: one data partition of 10 GiB at 1 MiB
        let mut e = Entry::empty();
        (e.offset, e.length, e.number) = (MIB, 10 * GIB, 1);
        e.gpt_type = guid_bytes(crate::table::GPT_BASIC).unwrap();
        let l = Layout { style: Style::Gpt, signature: 0, disk_id: [3; 16], usable_start: d.usable_start, usable_length: d.usable_end - d.usable_start, max_count: 128, entries: vec![e.clone()] };
        let enc = |l: &Layout| {
            let b = l.bytes();
            // the planner reads base64 (written the same way as storage::base64)
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for c in b.chunks(3) {
                let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
                for k in 0..4 {
                    out.push(if k <= c.len() { A[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
                }
            }
            out
        };
        let restore = Op::RestoreTable { disk: 1, size: d.size, layout: enc(&l), letters: vec![] };
        let sim = simulate(&[w.clone(), d.clone()], &none(), std::slice::from_ref(&restore)).unwrap();
        assert_eq!(sim[1].partitions.len(), 1);
        assert_eq!((sim[1].partitions[0].offset, sim[1].partitions[0].size, sim[1].partitions[0].kind), (MIB, 10 * GIB, Kind::Basic));
        assert_eq!(restore.changed_disks(), vec![1]);
        // a disk of another size, the disk Windows runs from, a table that doesn't fit
        let other = Op::RestoreTable { disk: 1, size: d.size + MIB, layout: enc(&l), letters: vec![] };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[other]).unwrap_err().1, OpError::Changed);
        let on_windows = Op::RestoreTable { disk: 0, size: w.size, layout: enc(&l), letters: vec![] };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[on_windows]).unwrap_err().1, OpError::SystemDisk);
        let mut past = l.clone();
        past.entries[0].length = d.size;
        let bad = Op::RestoreTable { disk: 1, size: d.size, layout: enc(&past), letters: vec![] };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[bad]).unwrap_err().1, OpError::BadTable);
        let mut overlap = l.clone();
        let mut e2 = e.clone();
        e2.offset = 2 * MIB;
        overlap.entries.push(e2);
        assert_eq!(restorable(&enc(&overlap), d.size).unwrap_err(), OpError::BadTable);
        assert_eq!(restorable("not base64!", d.size).unwrap_err(), OpError::BadTable);
        // a move that stopped: the partition still listed where it was goes where it was going
        let p = d.partitions[1].clone();
        let resume = Op::ResumeMove { disk: 1, from: p.offset, to: p.offset + GIB, size: p.size };
        let sim = simulate(&[w.clone(), d.clone()], &none(), std::slice::from_ref(&resume)).unwrap();
        assert!(sim[1].partitions.iter().any(|q| q.offset == p.offset + GIB && q.size == p.size));
        let elsewhere = Op::ResumeMove { disk: 1, from: p.offset + MIB, to: p.offset + GIB, size: p.size };
        assert_eq!(simulate(&[w, d], &none(), &[elsewhere]).unwrap_err().1, OpError::NoPartition);
    }

    #[test]
    fn images_need_a_place_off_what_they_hold() {
        let w = disk();
        let d = data_disk(1);
        let e = d.partitions[1].clone();
        let at = target(&d, 1);
        assert_eq!(image_letter(r"C:\Backups\disk 1.vhdx"), Ok('C'));
        assert_eq!(image_letter(r"c:\a.VHDX"), Ok('C'));
        assert_eq!(image_letter(r"C:\.vhdx"), Err(OpError::BadImagePath), "no name before the extension");
        for bad in [r"C:\b\x.vhd", r"\\server\share\x.vhdx", r"C:\..\x.vhdx", r"C:\a:b\x.vhdx", "C:/x/disk.vhdx", r"C:\a\\b.vhdx"] {
            assert_eq!(image_letter(bad), Err(OpError::BadImagePath), "{bad}");
        }
        // network folders: a server, a share, a name; never a device path or a hidden admin share
        assert_eq!(image_place(r"\\nas\backups\pc\disk 1.vhdx"), Ok(None));
        assert_eq!(image_place(r"\\192.168.1.5\b\x.vhdx"), Ok(None));
        assert_eq!(share_root(r"\\nas\backups\pc\disk 1.vhdx").as_deref(), Some(r"\\nas\backups"));
        for bad in [r"\\.\PhysicalDrive0\x.vhdx", r"\\?\C:\x.vhdx", r"\\nas\x.vhdx", r"\\nas\\x.vhdx", r"\\nas\c$\x.vhdx", r"\\nas\b\..\x.vhdx", r"\\nas\b\a:b.vhdx", r"\\-x\b\x.vhdx"] {
            assert_eq!(image_place(bad), Err(OpError::BadImagePath), "{bad}");
        }
        let to_nas = Op::SaveImage { disk: 1, part: Some(at), path: r"\\nas\backups\part.vhdx".into(), parent: None };
        let sim = simulate(&[w.clone(), d.clone()], &none(), std::slice::from_ref(&to_nas)).unwrap();
        assert_eq!(sim[0], w, "a network folder takes no room on these disks");
        let letter = e.letter().expect("the sample partition has a letter");
        let on_itself = Op::SaveImage { disk: 1, part: Some(at), path: format!(r"{letter}:\img\self.vhdx"), parent: None };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[on_itself]).unwrap_err().1, OpError::ImageOnSource);
        let whole_on_itself = Op::SaveImage { disk: 1, part: None, path: format!(r"{letter}:\img\self.vhdx"), parent: None };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[whole_on_itself]).unwrap_err().1, OpError::ImageOnSource);
        // onto the Windows drive: its free space goes down by what the image needs
        let c_free = w.partitions.iter().find_map(|p| p.volume.as_ref().filter(|v| v.letter == Some('C')).map(|v| v.free)).unwrap();
        let save = Op::SaveImage { disk: 1, part: Some(at), path: r"C:\img\part.vhdx".into(), parent: None };
        let sim = simulate(&[w.clone(), d.clone()], &none(), std::slice::from_ref(&save)).unwrap();
        let after = sim[0].partitions.iter().find_map(|p| p.volume.as_ref().filter(|v| v.letter == Some('C')).map(|v| v.free)).unwrap();
        assert!(after < c_free);
        assert_eq!(sim[1], d, "nothing on the source changes");
        assert!(save.changed_disks().is_empty());
        let mut full = w.clone();
        for p in &mut full.partitions {
            if let Some(v) = p.volume.as_mut().filter(|v| v.letter == Some('C')) {
                v.free = MIB;
            }
        }
        assert!(matches!(simulate(&[full, d.clone()], &none(), std::slice::from_ref(&save)).unwrap_err().1, OpError::NoSpaceForImage(_)));
        // a letter no disk has and Windows doesn't know
        let nowhere = Op::SaveImage { disk: 1, part: None, path: r"Q:\img\disk.vhdx".into(), parent: None };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[nowhere]).unwrap_err().1, OpError::BadImagePath);
        // restoring: never over Windows, never onto the disk holding the file, never too small
        let back = |disk: u32, size: u64, path: &str| Op::RestoreImage { path: path.into(), disk, size };
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[back(0, MIB, &format!(r"{letter}:\img\x.vhdx"))]).unwrap_err().1, OpError::SystemDisk);
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[back(1, MIB, &format!(r"{letter}:\img\x.vhdx"))]).unwrap_err().1, OpError::ImageOnSource);
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[back(1, d.size + 1, r"C:\img\x.vhdx")]).unwrap_err().1, OpError::DiskTooSmall(d.size + 1));
        let sim = simulate(&[w, d], &none(), &[back(1, MIB, r"C:\img\x.vhdx")]).unwrap();
        assert!(sim[1].partitions.is_empty());
        let _ = e;
    }

    #[test]
    fn copies_land_in_free_space_anywhere() {
        let w = disk();
        let d = data_disk(1);
        let (o, _) = free_gap(&d);
        let c = target(&w, 2);
        let plan = [Op::Copy { at: c, disk: 1, offset: o, letter: Some('K') }];
        let sim = simulate(&[w.clone(), d.clone()], &none(), &plan).unwrap();
        let copy = sim[1].by_offset(o).unwrap();
        assert_eq!(copy.size, c.size);
        assert_eq!(copy.letter(), Some('K'));
        assert!(!copy.is_windows(), "a copy of Windows is not the running Windows");
        let used = |p: &Partition| p.volume.as_ref().unwrap().used();
        assert_eq!(used(copy), used(&w.partitions[2]));
        // onto D:, or with a letter in use: refused
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[Op::Copy { at: c, disk: 1, offset: MIB, letter: None }]).unwrap_err().1, OpError::NoRoom);
        assert_eq!(simulate(&[w.clone(), d.clone()], &none(), &[Op::Copy { at: c, disk: 1, offset: o, letter: Some('D') }]).unwrap_err().1, OpError::LetterTaken('D'));
        assert_eq!(rights(&w, &w.partitions[1]).copy, Some(OpError::Protected(Kind::Msr)));
    }

    #[test]
    fn clones_need_a_large_enough_disk_that_isnt_the_system_one() {
        let w = disk();
        let d = data_disk(1);
        let sim = simulate(&[w.clone(), d.clone()], &none(), &[Op::CloneDisk { src: 0, dst: 1, fit: None }]).unwrap();
        assert_eq!(sim[1].partitions.len(), 4);
        assert_eq!(sim[1].partitions[2].offset, w.partitions[2].offset);
        assert!(sim[1].partitions.iter().all(|p| p.letter().is_none() && !p.is_windows()));
        // the rest of the larger disk is free
        assert!(layout::free_total(&sim[1]) > 900 * GIB);
        assert_eq!(simulate(std::slice::from_ref(&w), &none(), &[Op::CloneDisk { src: 0, dst: 0, fit: None }]).unwrap_err().1, OpError::SameDisk);
        assert_eq!(simulate(&[d.clone(), w.clone()], &none(), &[Op::CloneDisk { src: 1, dst: 0, fit: None }]).unwrap_err().1, OpError::SystemDisk);
        let mut small = data_disk(1);
        small.size = 20 * GIB;
        small.partitions.clear();
        assert_eq!(simulate(&[w.clone(), small], &none(), &[Op::CloneDisk { src: 0, dst: 1, fit: None }]).unwrap_err().1, OpError::DiskTooSmall(clone_need(&w)));
    }

    #[test]
    fn lost_partitions_come_back_where_they_were() {
        let d = data_disk(1);
        let (o, _) = free_gap(&d);
        // an old partition at sector 63 style offsets: unaligned is fine, overlapping is not
        let at = o + 63 * 512;
        let sim = simulate(std::slice::from_ref(&d), &none(), &[Op::Recover { disk: 1, offset: at, size: 8 * GIB, fs: Fs::Ntfs, letter: Some('R') }]).unwrap();
        let p = sim[0].by_offset(at).unwrap();
        assert_eq!((p.size, p.letter()), (8 * GIB, Some('R')));
        let over = Op::Recover { disk: 1, offset: d.partitions[1].offset + GIB, size: GIB, fs: Fs::Ntfs, letter: None };
        assert_eq!(simulate(std::slice::from_ref(&d), &none(), &[over]).unwrap_err().1, OpError::NoRoom);
        let odd = Op::Recover { disk: 1, offset: o + 7, size: GIB, fs: Fs::Ntfs, letter: None };
        assert_eq!(simulate(&[d], &none(), &[odd]).unwrap_err().1, OpError::NotAligned);
    }

    #[test]
    fn merges_take_the_next_partition_and_its_files() {
        let d = data_disk(1);
        let (keep, gone) = (target(&d, 0), target(&d, 1));
        assert_eq!(merge_partner(&d, &d.partitions[0]), Ok(1));
        let plan = [Op::Merge { keep, gone, folder: "E - files".into() }];
        let sim = simulate(std::slice::from_ref(&d), &none(), &plan).unwrap();
        assert_eq!(sim[0].partitions.len(), 1);
        let p = &sim[0].partitions[0];
        assert_eq!(p.size, keep.size + gone.size);
        assert_eq!(p.volume.as_ref().unwrap().used(), 30 * GIB + 10 * GIB);
        assert!(free_letters(&sim, &none()).contains(&'E'));
        // E: has nothing after it; D: too full to take E:'s files; bad folder names
        assert_eq!(merge_partner(&d, &d.partitions[1]), Err(OpError::NotNext));
        let mut full = d.clone();
        full.partitions[0].volume.as_mut().unwrap().free = GIB;
        assert!(matches!(merge_partner(&full, &full.partitions[0]), Err(OpError::NoSpaceForFiles(_))));
        for bad in ["", "a/b", "x:", "dots.", ".."] {
            assert_eq!(check_folder(bad), Err(OpError::BadFolder), "{bad}");
        }
        // C: may receive a data partition's files, but not the recovery partition
        let w = disk();
        assert_eq!(merge_partner(&w, &w.partitions[2]), Err(OpError::Protected(Kind::Recovery)));
    }

    #[test]
    fn styles_convert_with_partitions_kept() {
        let d = data_disk(1);
        let sim = simulate(std::slice::from_ref(&d), &none(), &[Op::ConvertStyle { disk: 1, style: Style::Mbr }]).unwrap();
        assert_eq!(sim[0].style, Style::Mbr);
        assert_eq!(sim[0].partitions.iter().map(|p| p.offset).collect::<Vec<_>>(), d.partitions.iter().map(|p| p.offset).collect::<Vec<_>>());
        let back = simulate(&sim, &none(), &[Op::ConvertStyle { disk: 1, style: Style::Gpt }]).unwrap();
        assert_eq!(back[0].style, Style::Gpt);
        // five partitions don't fit MBR's four slots; past 2 TiB MBR can't reach
        let mut five = d.clone();
        for i in 0..3 {
            five.partitions.push(crate::layout::tests::part(200 * 1024 + i * 1024, 1024, Kind::Basic, None));
        }
        assert_eq!(convert_route(&five, Style::Mbr), Err(OpError::MbrFull));
        let mut far = d.clone();
        far.size = 4 * TIB;
        far.partitions[1].offset = 3 * TIB;
        assert_eq!(convert_route(&far, Style::Mbr), Err(OpError::MbrTooBig));
        // the running Windows: GPT stays; MBR goes to GPT by mbr2gpt
        let w = disk();
        assert_eq!(convert_route(&w, Style::Mbr), Err(OpError::SystemDisk));
        let mut legacy = w.clone();
        legacy.style = Style::Mbr;
        legacy.partitions.retain(|p| p.kind != Kind::Efi && p.kind != Kind::Msr);
        assert_eq!(convert_route(&legacy, Style::Gpt), Ok(ConvertRoute::Mbr2Gpt));
    }

    #[test]
    fn boot_repair_needs_a_windows() {
        assert!(simulate(&[disk()], &none(), &[Op::RepairBoot]).is_ok());
        assert_eq!(simulate(&[data_disk(1)], &none(), &[Op::RepairBoot]).unwrap_err().1, OpError::NoVolume);
    }

    #[test]
    fn plans_round_trip_as_json() {
        let plan = vec![
            Op::Delete { at: Target { disk: 1, offset: MIB, size: GIB } },
            Op::Create { disk: 1, offset: MIB, size: GIB, fs: Fs::ExFat, label: "USB".into(), letter: Some('U') },
            Op::Format { at: Target { disk: 1, offset: MIB, size: GIB }, fs: Fs::Ntfs, label: String::new(), full: true },
            Op::SetHidden { at: Target { disk: 1, offset: MIB, size: GIB }, hidden: false, letter: Some('K') },
            Op::Move { at: Target { disk: 1, offset: MIB, size: GIB }, new_offset: 2 * MIB },
            Op::Copy { at: Target { disk: 1, offset: MIB, size: GIB }, disk: 2, offset: MIB, letter: None },
            Op::CloneDisk { src: 0, dst: 2, fit: None },
            Op::Recover { disk: 1, offset: 63 * 512, size: GIB, fs: Fs::Fat32, letter: Some('R') },
            Op::Merge { keep: Target { disk: 1, offset: MIB, size: GIB }, gone: Target { disk: 1, offset: GIB + MIB, size: GIB }, folder: "E".into() },
            Op::RepairBoot,
        ];
        // a plan written before `full` existed still reads
        let old = r#"[{"op":"format","at":{"disk":0,"offset":1048576,"size":1073741824},"fs":"Ntfs","label":""}]"#;
        assert!(matches!(serde_json::from_str::<Vec<Op>>(old).unwrap()[0], Op::Format { full: false, .. }));
        let json = serde_json::to_string(&plan).unwrap();
        assert!(json.contains("\"op\":\"delete\""));
        assert_eq!(serde_json::from_str::<Vec<Op>>(&json).unwrap(), plan);
    }
}
