//! The window: reads the disks, keeps the plan of pending operations, and draws both the disks as
//! they are and as they will be. All rules live in rpm_core::ops; this module only asks them.

use crate::apply;
use crate::recover;
use crate::space;
use crate::surface;
use crate::tables;
use crate::text::{self, fsi, ltr, size, size_short};
use crate::update::{self, Phase};
use rpm_core::layout::{self, Slot};
use rpm_core::model::*;
use rpm_core::ops::{self, Op, Target};
use rpm_win::storage::Health;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;

slint::include_modules!();

// tray modes (see Tray in app.slint)
const TRAY_HIDDEN: i32 = 0;
const TRAY_STAGED: i32 = 1;
const TRAY_BUSY: i32 = 2;
const TRAY_DONE: i32 = 3;
const TRAY_ERROR: i32 = 4;
/// A move stopped part-way and can be finished.
const TRAY_RESUME: i32 = 5;

/// The screen check (see screens.rs).
#[cfg(all(test, feature = "shots"))]
mod screens;

#[derive(Debug, Clone)]
enum DlgKind {
    Create { disk: u32, offset: u64, gap: u64 },
    Resize { at: Target, min: u64, max: u64 },
    Split { at: Target },
    Format { at: Target },
    Letter { at: Target },
    Label { at: Target },
    Delete { at: Target },
    Initialize { disk: u32 },
    Show { at: Target },
    /// Nothing to choose: the dialog only confirms these operations.
    Confirm(Vec<Op>),
    /// `lo`: the lowest start it may move to; `room`: unallocated bytes around it in all.
    Move { at: Target, lo: u64, room: u64 },
    /// Places a copy can go: (disk, offset, gap size).
    Copy { at: Target, dests: Vec<(u32, u64, u64)> },
    Clone { src: u32, dsts: Vec<u32> },
    /// Put an image file on one of `dsts`.
    RestoreImage { path: String, size: u64, dsts: Vec<u32> },
    Merge { keep: Target, gone: Target },
    Recover { disk: u32, found: rpm_win::recover::Found },
    /// Erase a whole disk (`size`: its size, which must still match).
    Erase { disk: u32, size: u64 },
}

// dialog modes (see OpDialog in app.slint)
const DLG_CREATE: i32 = 1;
const DLG_RESIZE: i32 = 2;
const DLG_FORMAT: i32 = 3;
const DLG_LETTER: i32 = 4;
const DLG_LABEL: i32 = 5;
const DLG_DELETE: i32 = 6;
const DLG_INITIALIZE: i32 = 7;
const DLG_SPLIT: i32 = 8;
const DLG_CONFIRM: i32 = 9;
const DLG_SHOW: i32 = 10;
const DLG_MOVE: i32 = 11;
const DLG_COPY: i32 = 12;
const DLG_CLONE: i32 = 13;
const DLG_MERGE: i32 = 14;
const DLG_RECOVER: i32 = 15;
const DLG_ERASE: i32 = 16;

/// Something a scheduled backup can save: (what, disk, partition offset and size or the whole disk).
type BackupSource = (String, u32, Option<(u64, u64)>);

struct Dialog {
    kind: DlgKind,
    fs_list: Vec<Fs>,
    letters: Vec<Option<char>>,
}

struct Model {
    /// The disks as Windows reports them.
    disks: Vec<Disk>,
    elsewhere: BTreeSet<char>,
    /// Pending operations, in the order they will run.
    plan: Vec<Op>,
    /// The disks after the plan (what the window draws).
    view: Vec<Disk>,
    page: String,
    selected: String,
    loading: bool,
    busy: bool,
    /// A finished apply's message, shown until closed or until the plan changes.
    result: Option<(i32, String, String)>,
    health: Option<Result<Vec<Health>, String>>,
    health_loading: bool,
    /// What the health readings warn about, and the previous readings they were compared with
    /// (loaded once, so reading again in the same session keeps comparing with that).
    health_alerts: Vec<crate::alerts::Alert>,
    health_base: Option<crate::alerts::Saved>,
    // scheduled backups (read from the protected folder; see backup.rs)
    backups: Vec<crate::backup::Job>,
    backup_runs: std::collections::BTreeMap<String, crate::backup::Run>,
    /// What the new-backup dialog offers.
    backup_sources: Vec<BackupSource>,
    backup_note: String,
    backup_saving: bool,
    backup_ticks: u32,
    /// A backup image open for its files (see mount.rs).
    open_image: Option<OpenImage>,
    // a USB drive that installs Windows
    usb_iso: Option<std::path::PathBuf>,
    usb_disk: Option<u32>,
    usb_armed: bool,
    usb_job: Option<crate::usb::Job>,
    usb: Option<crate::usb::Report>,
    usb_done: bool,
    history: Vec<apply::Session>,
    /// Moves that stopped part-way (their journals), read with the disks.
    moves: Vec<rpm_win::raw::MoveJournal>,
    updates: update::Updates,
    dialog: Option<Dialog>,
    elevated: bool,
    // space analysis
    space: Option<space::Scan>,
    space_root: String,
    space_trail: Vec<usize>,
    space_progress: Option<Arc<space::Progress>>,
    // tools
    win11: Option<rpm_win::win11::Win11>,
    win11_loading: bool,
    surface_disk: Option<u32>,
    surface_job: Option<surface::Job>,
    surface: Option<rpm_win::surface::Report>,
    recover_disk: Option<u32>,
    recover_deep: bool,
    recover_job: Option<recover::Job>,
    recover: Option<rpm_win::recover::Report>,
    // applying: the progress file the helper writes, and the last step read from it
    apply_progress: Option<std::path::PathBuf>,
    step: Option<apply::Step>,
}

thread_local! {
    static MODEL: RefCell<Option<Model>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Model) -> R) -> R {
    MODEL.with(|m| f(m.borrow_mut().as_mut().expect("model initialised")))
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn tag(text: impl Into<SharedString>, tone: i32) -> TagItem {
    TagItem { text: text.into(), tone }
}

// ------------------------------------------------------------------ keys

fn part_key(disk: u32, offset: u64) -> String {
    format!("d{disk}:p{offset}")
}

fn free_key(disk: u32, offset: u64) -> String {
    format!("d{disk}:f{offset}")
}

/// (disk, is free space, offset)
fn parse_key(k: &str) -> Option<(u32, bool, u64)> {
    let rest = k.strip_prefix('d')?;
    let (d, r) = rest.split_once(':')?;
    let free = r.starts_with('f');
    let off = r.get(1..)?.parse().ok()?;
    Some((d.parse().ok()?, free, off))
}

// ------------------------------------------------------------------ plan

impl Model {
    /// Re-simulate the plan. Operations that no longer fit (the disks changed, or an earlier
    /// operation was removed) are dropped; returns how many.
    fn resimulate(&mut self) -> usize {
        let mut kept = Vec::new();
        let mut sim = self.disks.clone();
        let mut dropped = 0;
        for op in self.plan.drain(..) {
            if ops::apply(&mut sim, &self.elsewhere, &op).is_ok() {
                kept.push(op);
            } else {
                dropped += 1;
            }
        }
        self.plan = kept;
        self.view = sim;
        dropped
    }

    /// Each operation's title as of the moment it runs (names before the change).
    fn titles(&self) -> Vec<String> {
        let mut sim = self.disks.clone();
        let mut out = Vec::new();
        for op in &self.plan {
            out.push(text::op_title(&sim, op));
            let _ = ops::apply(&mut sim, &self.elsewhere, op);
        }
        out
    }

    fn view_disk(&self, n: u32) -> Option<&Disk> {
        self.view.iter().find(|d| d.number == n)
    }
}

// ------------------------------------------------------------------ render

fn seg_label(p: &Partition) -> String {
    if let Some(l) = p.letter() {
        return format!("{l}:");
    }
    match p.kind {
        Kind::Efi => "EFI".into(),
        Kind::Msr => "MSR".into(),
        Kind::Recovery => l!("استرداد", "Recovery").into(),
        Kind::Linux | Kind::LinuxSwap => "Linux".into(),
        _ => p.volume.as_ref().map(|v| v.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| "—".into()),
    }
}

fn tone_of(p: &Partition) -> i32 {
    match p.kind {
        Kind::Basic => 0,
        Kind::Efi | Kind::Msr | Kind::Recovery => 1,
        _ => 2,
    }
}

/// True when this partition differs from what is on the disk now (it is part of the plan).
fn changed(real: Option<&Disk>, p: &Partition) -> bool {
    let Some(r) = real.and_then(|d| d.by_offset(p.offset)) else { return true };
    let key = |q: &Partition| q.volume.as_ref().map(|v| (v.letter, v.label.clone(), v.fs.clone()));
    r.size != p.size || r.hidden != p.hidden || key(r) != key(p)
}

fn free_changed(real: Option<&Disk>, offset: u64, sz: u64) -> bool {
    let Some(r) = real else { return true };
    !layout::slots(r).iter().any(|s| matches!(*s, Slot::Free { offset: o, size: z } if o == offset && z == sz))
}

fn usage_text(v: &Volume) -> String {
    if v.capacity == 0 {
        return l!("غير منسّق", "Not formatted").into();
    }
    lf!("{} فارغة", "{} free", size(v.free))
}

/// Disks a clone of `src` can go onto, as the planner would accept them.
fn clone_targets(m: &Model, src: u32) -> Vec<u32> {
    if m.view_disk(src).is_none() {
        return vec![];
    }
    m.view
        .iter()
        .filter(|d| d.number != src)
        .filter(|d| {
            let mut sim = m.view.clone();
            // a smaller disk too, when the largest partition can shrink to fit it
            let fit = m.view_disk(src).and_then(|s| ops::clone_fit(s, d, false));
            ops::apply(&mut sim, &m.elsewhere, &Op::CloneDisk { src, dst: d.number, fit }).is_ok()
        })
        .map(|d| d.number)
        .collect()
}

/// Unallocated places a copy of the partition at `at` can go: (disk, offset, gap size).
fn copy_targets(m: &Model, at: &Target) -> Vec<(u32, u64, u64)> {
    let mut v = Vec::new();
    for d in &m.view {
        for s in layout::slots(d) {
            if let Slot::Free { offset, size } = s {
                let mut sim = m.view.clone();
                if size >= at.size && ops::apply(&mut sim, &m.elsewhere, &Op::Copy { at: *at, disk: d.number, offset, letter: None }).is_ok() {
                    v.push((d.number, offset, size));
                }
            }
        }
    }
    v
}

fn render_disks(ui: &AppWindow, m: &Model) {
    let titles = m.titles();
    // pending descriptions by partition or gap
    let mut notes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (op, title) in m.plan.iter().zip(&titles) {
        let key = match op {
            Op::Initialize { .. } | Op::ConvertStyle { .. } => continue,
            Op::Create { disk, offset, .. } => part_key(*disk, *offset),
            Op::Delete { at } => {
                // the freed space: the gap that now holds this offset
                let gap = m.view_disk(at.disk).and_then(|d| {
                    layout::slots(d).into_iter().find_map(|s| match s {
                        Slot::Free { offset, size } if offset <= at.offset + ALIGN && at.offset < offset + size => Some(offset),
                        _ => None,
                    })
                });
                match gap {
                    Some(o) => free_key(at.disk, o),
                    None => continue,
                }
            }
            _ => match op.target() {
                Some(at) => part_key(at.disk, at.offset),
                None => continue,
            },
        };
        notes.entry(key).or_default().push(title.clone());
    }

    let mut views = Vec::new();
    let mut total = 0u64;
    let mut used = 0u64;
    let mut cap = 0u64;
    let mut free_space = 0u64;
    for d in &m.view {
        let real = m.disks.iter().find(|r| r.number == d.number);
        total += d.size;
        let slots = layout::slots(d);
        let span: u64 = slots.iter().map(|s| s.size(d)).sum::<u64>().max(1);
        let mut segs = Vec::new();
        let mut rows = Vec::new();
        for s in &slots {
            match *s {
                Slot::Part(i) => {
                    let p = &d.partitions[i];
                    let key = part_key(d.number, p.offset);
                    let staged = changed(real, p);
                    let used_frac = p.volume.as_ref().filter(|v| v.capacity > 0).map_or(-1.0, |v| v.used() as f32 / v.capacity as f32);
                    if let Some(v) = &p.volume {
                        used += v.used();
                        cap += v.capacity;
                    }
                    segs.push(Seg {
                        key: key.clone().into(),
                        label: seg_label(p).into(),
                        sub: size_short(p.size).into(),
                        share: p.size as f32 / span as f32,
                        used: used_frac.max(0.0),
                        tone: tone_of(p),
                        staged,
                    });
                    let r = ops::rights(d, p);
                    let mut tags = Vec::new();
                    if staged {
                        tags.push(tag(l!("معلّق", "Pending"), 2));
                    }
                    if p.is_windows() {
                        tags.push(tag("Windows", 1));
                    }
                    if p.kind == Kind::Efi {
                        tags.push(tag(l!("إقلاع", "Boot"), 0));
                    }
                    if p.active {
                        tags.push(tag(l!("نشط", "Active"), 0));
                    }
                    if p.logical {
                        tags.push(tag(l!("منطقي", "Logical"), 0));
                    }
                    if p.hidden {
                        tags.push(tag(l!("مخفي", "Hidden"), 0));
                    }
                    if p.misaligned() {
                        tags.push(tag(l!("غير محاذٍ", "Not aligned"), 3));
                    }
                    let fs = p.volume.as_ref().map(|v| v.fs.clone()).filter(|f| !f.is_empty());
                    let mut detail = vec![];
                    if let Some(f) = &fs {
                        detail.push(ltr(f));
                    }
                    detail.push(text::kind_name(p.kind).to_string());
                    if p.number > 0 && !staged {
                        detail.push(lf!("رقم {}", "number {}", p.number));
                    }
                    let lock = if r.any() { String::new() } else { r.delete.as_ref().map(text::op_error).unwrap_or_default() };
                    rows.push(PartRow {
                        key: key.clone().into(),
                        title: text::part_name(p).into(),
                        detail: detail.join(" · ").into(),
                        size: size(p.size).into(),
                        used: used_frac,
                        used_text: p.volume.as_ref().map(usage_text).unwrap_or_default().into(),
                        tone: tone_of(p),
                        tags: model(tags),
                        staged_text: notes.get(&key).map(|v| v.join(crate::lang::comma())).unwrap_or_default().into(),
                        free: false,
                        lock_text: lock.into(),
                        can_create: false,
                        can_resize: r.resize.is_none(),
                        can_delete: r.delete.is_none(),
                        can_format: r.format.is_none(),
                        can_letter: r.letter.is_none(),
                        can_label: r.label.is_none(),
                        can_split: r.split.is_none(),
                        can_check: r.check.is_none(),
                        can_convert: r.convert.is_none(),
                        can_wipe: r.wipe.is_none(),
                        can_hide: r.hide.is_none(),
                        can_show: r.show.is_none(),
                        can_move: r.moving.is_none(),
                        // somewhere on some disk has room for it
                        can_copy: r.copy.is_none() && m.view.iter().any(|e| layout::slots(e).iter().any(|s| matches!(*s, Slot::Free { size, .. } if size >= p.size))),
                        can_merge: r.merge.is_none(),
                        can_image: r.copy.is_none(),
                        can_align: p.misaligned() && ops::align_move(&m.view, &m.elsewhere, d.number, p.offset).is_some(),
                    });
                }
                Slot::Free { offset, size: sz } => {
                    free_space += sz;
                    let key = free_key(d.number, offset);
                    let staged = free_changed(real, offset, sz);
                    segs.push(Seg {
                        key: key.clone().into(),
                        label: l!("غير مخصص", "Unallocated").into(),
                        sub: size_short(sz).into(),
                        share: sz as f32 / span as f32,
                        used: 0.0,
                        tone: 3,
                        staged,
                    });
                    let can_create = !d.dynamic() && !(d.style == Style::Mbr && d.primary_count() >= 4);
                    rows.push(PartRow {
                        key: key.clone().into(),
                        title: l!("مساحة غير مخصصة", "Unallocated space").into(),
                        detail: if can_create {
                            l!("يمكن إنشاء قسم جديد هنا.", "A new partition can be created here.").into()
                        } else if d.dynamic() {
                            text::op_error(&ops::OpError::Dynamic).into()
                        } else {
                            text::op_error(&ops::OpError::MbrFull).into()
                        },
                        size: size(sz).into(),
                        used: -1.0,
                        used_text: SharedString::new(),
                        tone: 3,
                        tags: model(if staged { vec![tag(l!("معلّق", "Pending"), 2)] } else { vec![] }),
                        staged_text: notes.get(&key).map(|v| v.join(crate::lang::comma())).unwrap_or_default().into(),
                        free: true,
                        lock_text: SharedString::new(),
                        can_create,
                        can_resize: false,
                        can_delete: false,
                        can_format: false,
                        can_letter: false,
                        can_label: false,
                        can_split: false,
                        can_check: false,
                        can_convert: false,
                        can_wipe: false,
                        can_hide: false,
                        can_show: false,
                        can_move: false,
                        can_copy: false,
                        can_merge: false,
                        can_image: false,
                        can_align: false,
                    });
                }
            }
        }
        if !crate::lang::en() {
            // the start of the disk sits at the start side: the right in Arabic
            segs.reverse();
        }
        let mut tags = vec![tag(text::bus_name(d.bus), 0)];
        if let Some(ssd) = d.ssd {
            tags.push(tag(if ssd { "SSD" } else { "HDD" }, 0));
        }
        tags.push(tag(text::style_name(d.style), 0));
        if d.system() {
            tags.push(tag(l!("قرص النظام", "System disk"), 1));
        }
        if d.removable {
            tags.push(tag(l!("قابل للإزالة", "Removable"), 0));
        }
        if d.dynamic() {
            tags.push(tag(l!("ديناميكي", "Dynamic"), 3));
        }
        let free_total = layout::free_total(d);
        let parts = d.partitions.iter().filter(|p| p.kind != Kind::Extended).count();
        let mut sub = crate::lang::count(parts, ["قسم واحد", "قسمان", "أقسام", "قسمًا"], ["partition", "partitions"]);
        if free_total > 0 {
            sub.push_str(&lf!(" · {} غير مخصصة", " · {} unallocated", size(free_total)));
        }
        let raw = d.style == Style::Raw;
        let note = if raw {
            l!("هذا القرص فارغ ولا يحمل جدول أقسام. هيّئه بجدول GPT لتنشئ عليه أقسامًا.", "This disk is empty and has no partition table. Initialize it as GPT to create partitions on it.").to_string()
        } else if d.dynamic() {
            l!("قرص ديناميكي: يعرضه البرنامج للقراءة فقط. استعمل «إدارة الأقراص» لتعديله.", "Dynamic disk: shown read-only. Use Disk Management to change it.").to_string()
        } else {
            String::new()
        };
        let staged = real.is_none_or(|r| r.style != d.style) || d.partitions.iter().any(|p| changed(real, p));
        // GPT ⇄ MBR, offered only when the planner would accept it (an empty data disk).
        let other = if d.style == Style::Gpt { Style::Mbr } else { Style::Gpt };
        let can_convert = !raw && {
            let mut sim = m.view.clone();
            ops::apply(&mut sim, &m.elsewhere, &Op::ConvertStyle { disk: d.number, style: other }).is_ok()
        };
        views.push(DiskView {
            key: format!("d{}", d.number).into(),
            number: d.number as i32,
            glyph: if d.bus == Bus::Usb || d.removable { "\u{E88E}".into() } else { "\u{EDA2}".into() },
            title: text::disk_title(d).into(),
            sub: sub.into(),
            size: size(d.size).into(),
            tags: model(tags),
            segs: model(segs),
            rows: model(rows),
            raw,
            staged,
            note: note.into(),
            can_convert,
            convert_text: lf!("تحويل إلى {}", "Convert to {}", text::style_name(other)).into(),
            can_clone: !clone_targets(m, d.number).is_empty(),
            can_erase: ops::erasable(&m.view, d.number).is_ok(),
        });
    }
    ui.set_disks(model(views));

    let stats = vec![
        Stat {
            glyph: "\u{EDA2}".into(),
            label: l!("الأقراص", "Disks").into(),
            value: text::disks_count(m.view.len()).into(),
            sub: lf!("السعة الكلية {}", "{} in total", size(total)).into(),
        },
        Stat {
            glyph: "\u{EB05}".into(),
            label: l!("المساحة المستخدمة", "Space in use").into(),
            value: size(used).into(),
            sub: (used * 100).checked_div(cap).map(|pct| lf!("{}٪ من {} في الأقسام", "{}% of {} in partitions", pct, size(cap))).unwrap_or_default().into(),
        },
        Stat {
            glyph: "\u{E710}".into(),
            label: l!("غير مخصصة", "Unallocated").into(),
            value: size(free_space).into(),
            sub: l!("جاهزة لأقسام جديدة", "Ready for new partitions").into(),
        },
    ];
    ui.set_stats(model(stats));
}

fn health_status(s: &str) -> (i32, String) {
    match s {
        "Healthy" => (1, l!("سليم", "Healthy").into()),
        "Warning" => (2, l!("تحذير", "Warning").into()),
        "Unhealthy" => (3, l!("غير سليم", "Unhealthy").into()),
        _ => (0, l!("غير معروف", "Unknown").into()),
    }
}

fn render_health(ui: &AppWindow, m: &Model) {
    ui.set_health_loading(m.health_loading);
    let na = || l!("لا يذكره Windows", "Not reported").to_string();
    let mut views = Vec::new();
    let mut note = String::new();
    match &m.health {
        Some(Ok(list)) => {
            let mut list: Vec<_> = list.iter().collect();
            list.sort_by_key(|h| h.disk.unwrap_or(u32::MAX));
            for &h in &list {
                let (tone, status) = health_status(&h.status);
                let disk = h.disk.and_then(|n| m.disks.iter().find(|d| d.number == n));
                let title = if !h.name.is_empty() { fsi(&h.name) } else { disk.map(text::disk_title).unwrap_or_default() };
                let mut sub = Vec::new();
                if let Some(n) = h.disk {
                    sub.push(lf!("القرص {}", "Disk {}", n));
                }
                if !h.media.is_empty() && h.media != "Unspecified" {
                    sub.push(ltr(&h.media));
                }
                if !h.bus.is_empty() {
                    sub.push(ltr(&h.bus));
                }
                if h.size > 0 {
                    sub.push(size(h.size));
                }
                let opt = |v: Option<u64>, f: &dyn Fn(u64) -> String| v.map(f).unwrap_or_else(na);
                let lines = vec![
                    InfoLine { label: l!("حالة التشغيل", "Operational status").into(), value: (if h.operational.is_empty() { na() } else { ltr(&h.operational) }).into() },
                    InfoLine {
                        label: l!("الحرارة", "Temperature").into(),
                        value: match (h.temperature, h.temperature_max) {
                            (Some(t), Some(mx)) => lf!("{} °م (الحد {} °م)", "{} °C (limit {} °C)", t, mx),
                            (Some(t), None) => lf!("{} °م", "{} °C", t),
                            _ => na(),
                        }
                        .into(),
                    },
                    InfoLine { label: l!("الاهتراء", "Wear").into(), value: opt(h.wear, &|w| lf!("{}٪ مستهلك", "{}% used", w)).into() },
                    InfoLine { label: l!("ساعات التشغيل", "Power-on hours").into(), value: opt(h.power_on_hours, &|x| lf!("{} ساعة (نحو {} يومًا)", "{} hours (about {} days)", x, x / 24)).into() },
                    InfoLine {
                        label: l!("أخطاء القراءة والكتابة", "Read and write errors").into(),
                        value: match (h.read_errors, h.write_errors) {
                            (None, None) => na(),
                            (r, w) => lf!("قراءة {}، كتابة {}", "{} read, {} write", r.unwrap_or(0), w.unwrap_or(0)),
                        }
                        .into(),
                    },
                    InfoLine { label: l!("البرنامج الثابت", "Firmware").into(), value: (if h.firmware.is_empty() { na() } else { ltr(&h.firmware) }).into() },
                ];
                let mut card_note = match tone {
                    3 => l!("انسخ بياناتك احتياطيًا الآن، واستبدل القرص في أقرب وقت.", "Back up your data now, and replace the disk soon.").to_string(),
                    2 => l!("يتوقع Windows مشكلة قريبة في هذا القرص. انسخ بياناتك احتياطيًا.", "Windows expects a problem with this disk soon. Back up your data.").to_string(),
                    _ => String::new(),
                };
                // limits passed and new errors, beyond Windows' own status
                let mut tone = tone;
                for a in m.health_alerts.iter().filter(|a| a.disk == h.disk && a.name == h.name.trim() && !matches!(a.kind, crate::alerts::Kind::Status(_))) {
                    if !card_note.is_empty() {
                        card_note.push(' ');
                    }
                    card_note.push_str(&alert_detail(&a.kind));
                    tone = tone.max(2);
                }
                views.push(HealthView {
                    glyph: if tone == 1 { "\u{E73E}".into() } else if tone == 0 { "\u{E9CE}".into() } else { "\u{E7BA}".into() },
                    title: title.into(),
                    sub: sub.join(" · ").into(),
                    tone,
                    status: status.into(),
                    lines: model(lines),
                    note: card_note.into(),
                });
            }
            if !m.elevated && list.iter().all(|h| h.wear.is_none() && h.power_on_hours.is_none()) {
                note = l!(
                    "الحرارة والاهتراء والأخطاء يعطيها Windows للمسؤول فقط. شغّل البرنامج كمسؤول لتراها.",
                    "Windows gives temperature, wear and error counts to administrators only. Run the app as administrator to see them."
                )
                .into();
            }
        }
        Some(Err(e)) => note = lf!("تعذّرت قراءة صحة الأقراص: {}", "Couldn't read disk health: {}", fsi(e)),
        None => {}
    }
    ui.set_health(model(views));
    ui.set_health_note(note.into());
    ui.set_health_alerts(model(alert_lines(m)));
}

/// What one health alert says, without naming the disk.
fn alert_detail(k: &crate::alerts::Kind) -> String {
    use crate::alerts::Kind;
    match k {
        Kind::Status(s) => {
            let (_, word) = health_status(s);
            lf!("يصفه Windows بأنه «{}».", "Windows reports it as {}.", word)
        }
        Kind::Hot { now, limit } => lf!("حرارته {} °م، وحدّها {} °م.", "It is at {} °C; its limit is {} °C.", now, limit),
        Kind::Worn(w) => lf!("استُهلك {}٪ من عمره المقدّر.", "{}% of its rated life is used.", w),
        Kind::Errors { read, write, since } => {
            lf!("أخطاء جديدة منذ آخر فحص ({}): قراءة {}، كتابة {}.", "New errors since the last check ({}): {} read, {} write.", text::ago(*since), read, write)
        }
    }
}

/// One line per alert for the Disks page: the disk, then what is wrong.
fn alert_lines(m: &Model) -> Vec<slint::SharedString> {
    m.health_alerts
        .iter()
        .map(|a| {
            let who = match a.disk {
                Some(n) if !a.name.is_empty() => lf!("القرص {} ({})", "Disk {} ({})", n, fsi(&a.name)),
                Some(n) => lf!("القرص {}", "Disk {}", n),
                None => fsi(&a.name),
            };
            format!("{who}: {}", alert_detail(&a.kind)).into()
        })
        .collect()
}

fn render_history(ui: &AppWindow, m: &Model) {
    let items: Vec<HistItem> = m
        .history
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let ok = s.entries.iter().filter(|e| e.ok == Some(true)).count();
            let failed = s.entries.iter().any(|e| e.ok == Some(false));
            let title = if failed {
                lf!("طُبّقت {} من {}، ثم توقف التطبيق", "{} of {} applied, then it stopped", ok, s.entries.len())
            } else {
                lf!("طُبّقت {}", "Applied {}", text::ops_count(ok))
            };
            let lines = s
                .entries
                .iter()
                .map(|e| match e.ok {
                    Some(true) if !e.note.is_empty() => tag(format!("{} — {}", e.title, e.note), 4),
                    Some(true) => tag(e.title.clone(), 4),
                    Some(false) => tag(format!("{} — {}", e.title, fsi(&e.error)), 3),
                    None => tag(lf!("{} (لم تُنفّذ)", "{} (not run)", e.title), 0),
                })
                .collect();
            let tables: Vec<VolChip> = s
                .tables
                .iter()
                .filter_map(|name| {
                    let disk = name.rsplit_once("-disk")?.1.strip_suffix(".json")?.parse::<u32>().ok()?;
                    Some(VolChip { key: name.into(), label: lf!("القرص {}", "disk {}", disk).into(), sub: Default::default() })
                })
                .collect();
            HistItem {
                index: i as i32,
                title: title.into(),
                when: text::ago(s.at).into(),
                lines: model(lines),
                log: apply::log_path(&s.log).is_some_and(|p| p.is_file()),
                tables: model(tables),
            }
        })
        .collect();
    ui.set_history(model(items));
}

fn render_updates(ui: &AppWindow, m: &Model) {
    let u = &m.updates;
    let (t, d) = u.texts();
    ui.set_up_phase(u.phase_code());
    ui.set_up_title(t.into());
    ui.set_up_detail(d.into());
    ui.set_up_progress(u.progress());
    ui.set_up_notes(model(u.notes().into_iter().map(SharedString::from).collect()));
    ui.set_up_auto(u.settings.auto_check);
    ui.set_app_version(lf!("الإصدار {}", "Version {}", ltr(update::CURRENT)).into());
    ui.set_developer(lf!("تطوير {}", "Developed by {}", l!(update::DEVELOPER, update::DEVELOPER_EN)).into());
    ui.set_instagram(update::INSTAGRAM.into());
    let host = rpm_core::update::FEED_URL.trim_start_matches("https://").rsplit_once('/').map_or("", |(h, _)| h).to_string();
    let lines = vec![
        InfoLine { label: l!("المطوّر", "Developer").into(), value: l!(update::DEVELOPER, update::DEVELOPER_EN).into() },
        InfoLine { label: l!("إنستغرام", "Instagram").into(), value: ltr(&format!("@{}", update::INSTAGRAM)).into() },
        InfoLine { label: l!("موقع التحديثات", "Update site").into(), value: ltr(&host).into() },
        InfoLine { label: l!("شهادة التوقيع", "Signing certificate").into(), value: ltr("6B83F269…457C").into() },
        InfoLine {
            label: l!("الصلاحيات", "Permissions").into(),
            value: if m.elevated { l!("يعمل كمسؤول", "Running as administrator") } else { l!("مستخدم عادي، ويطلب الإذن عند التطبيق", "Standard user; asks when applying") }.into(),
        },
        InfoLine { label: l!("مجلد البيانات", "Data folder").into(), value: fsi(&crate::data_dir().display().to_string()).into() },
        InfoLine { label: l!("المحرّك", "Engine").into(), value: l!("Rust وواجهة Slint، والتعديل عبر وحدة Storage في Windows", "Rust with a Slint interface; changes through Windows' Storage module").into() },
    ];
    ui.set_about_lines(model(lines));
}

fn render_tray(ui: &AppWindow, m: &Model) {
    let titles = m.titles();
    let (mode, t, d) = if m.busy {
        let caution = l!("لا تفصل الأقراص ولا تُطفئ الجهاز حتى ينتهي.", "Don't unplug disks or turn off the PC until it finishes.").to_string();
        let detail = match m.step {
            Some(s) if s.total > 0 && s.verifying => lf!(
                "العملية {} من {}: التحقق من النسخة {}٪ ({} من {}). {}",
                "Operation {} of {}: checking the copy, {}% ({} of {}). {}",
                s.op + 1,
                m.plan.len(),
                s.done.min(s.total) * 100 / s.total,
                size(s.done.min(s.total)),
                size(s.total),
                caution
            ),
            Some(s) if s.total > 0 => lf!(
                "العملية {} من {}: {}٪ ({} من {}). {}",
                "Operation {} of {}: {}% ({} of {}). {}",
                s.op + 1,
                m.plan.len(),
                s.done.min(s.total) * 100 / s.total,
                size(s.done.min(s.total)),
                size(s.total),
                caution
            ),
            Some(s) if m.plan.len() > 1 => lf!("العملية {} من {}: {}", "Operation {} of {}: {}", s.op + 1, m.plan.len(), titles.get(s.op).cloned().unwrap_or_default()),
            _ => caution,
        };
        (TRAY_BUSY, lf!("جارٍ تطبيق {}…", "Applying {}…", text::ops_count(m.plan.len())), detail)
    } else if let Some((mode, t, d)) = &m.result {
        (*mode, t.clone(), d.clone())
    } else if let Some(j) = m.moves.first().filter(|_| m.plan.is_empty()) {
        (
            TRAY_RESUME,
            lf!("توقف نقل قسم على القرص {} قبل أن يكتمل", "A move on disk {} stopped before it finished", j.disk),
            lf!(
                "نُقل {} من {}. القسم مخفي عن Windows حتى يكتمل النقل.",
                "{} of {} moved. The partition stays hidden from Windows until the move is finished.",
                size(j.done.min(j.total())),
                size(j.total())
            ),
        )
    } else if !m.plan.is_empty() {
        (TRAY_STAGED, lf!("{} بانتظار التطبيق", "{} waiting to be applied", text::ops_count(m.plan.len())), titles.last().cloned().unwrap_or_default())
    } else {
        (TRAY_HIDDEN, String::new(), String::new())
    };
    ui.set_tray_mode(mode);
    ui.set_tray_text(t.into());
    ui.set_tray_detail(d.into());
    let items: Vec<PlanItem> = m
        .plan
        .iter()
        .zip(&titles)
        .enumerate()
        .map(|(i, (op, t))| PlanItem { index: i as i32, title: t.clone().into(), note: text::op_note(op).into(), danger: op.destructive() })
        .collect();
    ui.set_plan_danger(m.plan.iter().any(Op::destructive));
    ui.set_plan(model(items));
    ui.set_pending(m.plan.len() as i32);
}

fn render(ui: &AppWindow) {
    with(|m| {
        ui.set_page(m.page.clone().into());
        ui.set_loading(m.loading);
        ui.set_busy(m.busy);
        ui.set_elevated(m.elevated);
        ui.set_selected(m.selected.clone().into());
        render_disks(ui, m);
        render_tray(ui, m);
        render_health(ui, m);
        render_history(ui, m);
        render_updates(ui, m);
        render_space(ui, m);
        render_win11(ui, m);
        render_surface(ui, m);
        render_recover(ui, m);
        render_backups(ui, m);
        render_usb(ui, m);
    });
}

// ------------------------------------------------------------------ USB installer

fn render_usb(ui: &AppWindow, m: &Model) {
    let targets = crate::usb::targets(&m.disks);
    let chips: Vec<VolChip> = targets
        .iter()
        .map(|d| VolChip { key: d.number.to_string().into(), label: lf!("القرص {}", "Disk {}", d.number).into(), sub: format!("{} · {}", fsi(&d.model), size(d.size)).into() })
        .collect();
    let disk = m.usb_disk.and_then(|n| targets.iter().find(|d| d.number == n)).copied();
    ui.set_usb_disks(model(chips));
    ui.set_usb_disk(disk.map(|d| d.number.to_string()).unwrap_or_default().into());
    ui.set_usb_iso(m.usb_iso.as_ref().map(|p| p.display().to_string()).unwrap_or_default().into());
    ui.set_usb_armed(m.usb_armed && m.usb_job.is_none());
    let r = m.usb.as_ref();
    let state = match (r, m.usb_job.is_some()) {
        (_, true) => 1,
        (Some(r), false) if r.error.is_some() => 4,
        (Some(r), false) if r.finished => 2,
        _ => 0,
    };
    ui.set_usb_state(state);
    let iso_name = m.usb_iso.as_ref().and_then(|p| p.file_name()).map(|n| ltr(&n.to_string_lossy())).unwrap_or_default();
    let (title, detail, progress) = match (state, r) {
        (1, Some(r)) => {
            let frac = if r.total == 0 { 0.0 } else { r.done as f32 / r.total as f32 };
            let detail = match r.phase {
                0 => l!("تجهيز القرص…", "Getting the drive ready…").to_string(),
                1 => lf!("نسخ الملفات: {} من {}", "Copying files: {} of {}", size(r.done.min(r.total)), size(r.total)),
                2 => l!("تقسيم install.wim إلى أجزاء يسعها FAT32 (بضع دقائق)…", "Splitting install.wim into parts FAT32 can hold (a few minutes)…").to_string(),
                _ => l!("كتابة شيفرة الإقلاع…", "Writing the boot code…").to_string(),
            };
            (lf!("جارٍ تجهيز قرص USB من {}", "Making the USB drive from {}", iso_name), detail, if r.phase == 1 { frac } else if r.phase >= 2 { 1.0 } else { 0.0 })
        }
        (1, None) => (l!("ينتظر إذن المسؤول…", "Waiting for administrator permission…").to_string(), String::new(), 0.0),
        (2, Some(r)) => (
            l!("قرص USB جاهز", "The USB drive is ready").to_string(),
            if r.note == "uefi-only" {
                l!(
                    "يُقلع منه أي جهاز بنظام UEFI (معظم أجهزة ما بعد 2012). تعذّرت كتابة شيفرة إقلاع BIOS القديم.",
                    "UEFI PCs (most made since 2012) start from it. The boot code for older BIOS PCs couldn't be written."
                )
                .to_string()
            } else {
                l!("ابدأ الجهاز منه لتثبيت Windows. يعمل على أجهزة UEFI وBIOS القديمة.", "Start a PC from it to install Windows. It works on UEFI and older BIOS PCs.").to_string()
            },
            1.0,
        ),
        (4, Some(r)) => (l!("لم يكتمل قرص USB", "The USB drive wasn't finished").to_string(), fsi(r.error.as_deref().unwrap_or_default()), 0.0),
        _ if m.usb_armed && disk.is_some() => {
            let d = disk.unwrap();
            let letters: Vec<String> = d.partitions.iter().filter_map(|p| p.letter()).map(|c| format!("{c}:")).collect();
            let mut detail = l!("لا رجعة في هذا. اضغط «امسحه وابدأ» للمتابعة.", "This can't be undone. Click “Erase it and start” to go on.").to_string();
            if !letters.is_empty() {
                detail = lf!("ومنها {}. ", "That includes {}. ", ltr(&letters.join(" "))) + &detail;
            }
            (lf!("سيُمسح كل ما على القرص {} ({})", "Everything on disk {} ({}) will be erased", d.number, size(d.size)), detail, 0.0)
        }
        _ if targets.is_empty() => (
            l!("صِل قرص USB بسعة 8 غيغابايت أو أكثر", "Connect a USB drive of 8 GB or more").to_string(),
            l!("يظهر هنا حين تصله، ثم اختر ملف ISO لـ Windows 10 أو 11.", "It shows here once connected; then choose a Windows 10 or 11 ISO file.").to_string(),
            0.0,
        ),
        _ if m.usb_iso.is_none() => (
            l!("اختر ملف ISO لـ Windows", "Choose a Windows ISO file").to_string(),
            l!("تنزّله من موقع Microsoft (Windows 11 أو 10). يُمسح كل ما على قرص USB.", "Download it from Microsoft (Windows 11 or 10). Everything on the USB drive is erased.").to_string(),
            0.0,
        ),
        _ => (
            iso_name.clone(),
            l!(
                "يُمسح قرص USB المختار ويُكتب عليه مثبّت Windows: قسم FAT32 يعمل على أجهزة UEFI وBIOS.",
                "The chosen USB drive is erased and gets the Windows installer: a FAT32 partition that works on UEFI and BIOS PCs."
            )
            .to_string(),
            0.0,
        ),
    };
    ui.set_usb_title(title.into());
    ui.set_usb_detail(detail.into());
    ui.set_usb_progress(progress);
}

// ------------------------------------------------------------------ scheduled backups

/// An image being opened, or open, for its files.
struct OpenImage {
    /// The image's file name.
    name: String,
    /// What the helper said; None while it opens the image.
    state: Option<crate::mount::State>,
}

fn render_backups(ui: &AppWindow, m: &Model) {
    let rows: Vec<BackupRow> = m
        .backups
        .iter()
        .map(|j| {
            let when = match j.every {
                crate::backup::Every::Day => lf!("كل يوم الساعة {:02}:00", "Every day at {:02}:00", j.hour),
                crate::backup::Every::Week { day } => lf!("كل {} الساعة {:02}:00", "Every {} at {:02}:00", weekday(day), j.hour),
            };
            let changes = if j.incremental { format!(" · {}", l!("التغييرات فقط", "only changes")) } else { String::new() };
            let sub = format!("{when} · {}{changes} · {}", lf!("يُبقي {}", "keeps {}", j.keep), ltr(&j.folder));
            let (last, tone, running) = match m.backup_runs.get(&j.id) {
                None => (l!("لم يعمل بعد.", "Not run yet.").to_string(), 0, false),
                Some(r) if r.running => (lf!("يعمل منذ {}.", "Running since {}.", text::ago(r.at)), 0, true),
                Some(r) if r.ok => (lf!("آخر نسخة: {}، {}.", "Last backup: {}, {}.", text::ago(r.at), ltr(text::file_name(&r.file))), 1, false),
                Some(r) => (lf!("فشل آخر تشغيل ({}): {}", "The last run failed ({}): {}", text::ago(r.at), fsi(&r.message)), 3, false),
            };
            BackupRow { id: j.id.clone().into(), title: fsi(&j.what).into(), sub: sub.into(), last: last.into(), tone, running }
        })
        .collect();
    ui.set_backups(model(rows));
    ui.set_backup_note(m.backup_note.clone().into());
    ui.set_backup_saving(m.backup_saving);
    let (state, text) = match &m.open_image {
        None => (0, String::new()),
        Some(o) => match &o.state {
            None => (1, lf!("تُفتح {}…", "Opening {}…", ltr(&o.name))),
            Some(s) if s.letters.is_empty() => (2, lf!("{} مفتوحة، لكن لا قسم فيها يقرأ Windows ملفاته.", "{} is open, but Windows reads the files of none of its partitions.", ltr(&o.name))),
            Some(s) => {
                let letters = s.letters.chars().map(|c| format!("{c}:")).collect::<Vec<_>>().join(l!("، ", ", "));
                (2, lf!("{} مفتوحة في {}. انسخ منها ما تريد؛ لا يُحفظ فيها أي تغيير، وتُغلق مع البرنامج.", "{} is open at {}. Copy what you need; nothing changed there is kept, and it closes with the app.", ltr(&o.name), ltr(&letters)))
            }
        },
    };
    ui.set_open_image_state(state);
    ui.set_open_image_text(text.into());
}

fn weekday(day: u8) -> &'static str {
    let en = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let ar = ["أحد", "اثنين", "ثلاثاء", "أربعاء", "خميس", "جمعة", "سبت"];
    if crate::lang::en() { en[day as usize % 7] } else { ar[day as usize % 7] }
}

/// Read the jobs and their last runs again (the tasks write the runs).
fn reload_backups(m: &mut Model) -> bool {
    let store = crate::backup::store();
    let (jobs, runs) = (crate::backup::load_jobs(&store), crate::backup::load_runs(&store));
    let changed = jobs != m.backups || runs != m.backup_runs;
    // what the window shows needs no notification
    crate::backup::mark_seen(&runs);
    m.backups = jobs;
    m.backup_runs = runs;
    changed
}

fn open_backup(ui: &AppWindow) {
    let sources = with(|m| {
        let mut out = Vec::new();
        for d in m.disks.iter().filter(|d| d.style != Style::Raw && !d.dynamic() && !d.partitions.is_empty()) {
            out.push((lf!("القرص {} كله · {}", "All of disk {} · {}", d.number, d.model.trim()), d.number, None));
            for p in d.partitions.iter().filter(|p| ops::rights(d, p).copy.is_none() && p.volume.as_ref().is_some_and(|v| v.fs_kind().is_some())) {
                out.push((lf!("القرص {} · {}", "Disk {} · {}", d.number, text::part_name(p)), d.number, Some((p.offset, p.size))));
            }
        }
        m.backup_sources = out.clone();
        out
    });
    ui.set_bk_sources(model(sources.iter().map(|s| SharedString::from(s.0.clone())).collect()));
    ui.set_bk_source(0);
    ui.set_bk_folder(SharedString::new());
    let mut whens = vec![SharedString::from(l!("كل يوم", "Every day"))];
    whens.extend((0..7).map(|d| SharedString::from(lf!("كل {}", "Every {}", weekday(d)))));
    ui.set_bk_whens(model(whens));
    ui.set_bk_when(1);
    ui.set_bk_hours(model((0..24).map(|h| SharedString::from(format!("{h:02}:00"))).collect()));
    ui.set_bk_hour(12);
    ui.set_bk_keeps(model(crate::backup::KEEP_CHOICES.iter().map(|k| SharedString::from(lf!("{} صور", "{} images", k))).collect()));
    ui.set_bk_keep(1);
    ui.set_bk_incremental(false);
    ui.set_bk_user(SharedString::new());
    ui.set_bk_password(SharedString::new());
    check_backup(ui);
    ui.set_show_backup(true);
}

/// The job the dialog describes, and what is wrong with it.
fn backup_job(ui: &AppWindow) -> Result<crate::backup::Job, String> {
    with(|m| {
        let (what, disk, part) = m.backup_sources.get(ui.get_bk_source().max(0) as usize).cloned().ok_or_else(|| l!("لا شيء يُنسخ.", "There is nothing to back up.").to_string())?;
        let d = m.disks.iter().find(|d| d.number == disk).ok_or_else(|| l!("القرص غير موجود.", "The disk is gone.").to_string())?;
        let folder = ui.get_bk_folder().trim().trim_end_matches('\\').to_string();
        let share = folder.starts_with(r"\\");
        ui.set_bk_share(share);
        if folder.is_empty() {
            return Err(String::new());
        }
        let user = if share { ui.get_bk_user().trim().to_string() } else { String::new() };
        let when = ui.get_bk_when().max(0) as u8;
        let job = crate::backup::Job {
            id: crate::backup::new_id(),
            model: d.model.clone(),
            serial: d.serial.clone(),
            size: d.size,
            part,
            what: what.clone(),
            folder: folder.clone(),
            name: crate::backup::file_prefix(&what),
            every: if when == 0 { crate::backup::Every::Day } else { crate::backup::Every::Week { day: when - 1 } },
            hour: ui.get_bk_hour().clamp(0, 23) as u8,
            keep: crate::backup::KEEP_CHOICES.get(ui.get_bk_keep().max(0) as usize).copied().unwrap_or(3),
            incremental: ui.get_bk_incremental(),
            user: user.clone(),
        };
        if let Err(e) = crate::backup::check(&job) {
            return Err(if e == "bad user name" {
                l!("اسم المستخدم فيه حروف لا تُقبل.", "The user name has characters that aren't allowed.").into()
            } else {
                l!("اكتب مسارًا كاملًا لمجلد، مثل E:\\Backups أو \\\\server\\share.", "Type a full folder path, such as E:\\Backups or \\\\server\\share.").into()
            });
        }
        // a network folder with its own user name is reached only when the backup runs
        if user.is_empty() && !std::path::Path::new(&format!("{folder}\\")).is_dir() {
            return Err(if share {
                l!("لا يمكن الوصول إلى مجلد الشبكة هذا. إن كان يطلب اسم مستخدم وكلمة مرور فاكتبهما.", "That network folder can't be reached. If it asks for a user name and password, type them.").into()
            } else {
                l!("هذا المجلد غير موجود.", "That folder doesn't exist.").into()
            });
        }
        // the same checks an image saved by hand gets: not on what it copies, and room for it
        let op = crate::backup::op(&job, &m.disks, "2026-01-01 0000")?;
        ops::simulate(&m.disks, &m.elsewhere, &[op]).map_err(|(_, e)| text::op_error(&e))?;
        Ok(job)
    })
}

fn check_backup(ui: &AppWindow) {
    match backup_job(ui) {
        Ok(_) => {
            ui.set_bk_ok(true);
            ui.set_bk_error(SharedString::new());
        }
        Err(e) => {
            ui.set_bk_ok(false);
            ui.set_bk_error(e.into());
        }
    }
}

/// Save the jobs through the elevated helper, then read them back.
fn save_backups(ui: &AppWindow, jobs: Vec<crate::backup::Job>, password: Option<(String, String)>, close_dialog: bool) {
    with(|m| {
        m.backup_saving = true;
        m.backup_note.clear();
    });
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = crate::backup::save(&jobs, password);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with(|m| {
                m.backup_saving = false;
                reload_backups(m);
                if let Err(e) = &r {
                    m.backup_note = lf!("لم تُحفظ الجدولة: {}", "The schedule wasn't saved: {}", fsi(e));
                }
            });
            if close_dialog && r.is_ok() {
                ui.set_show_backup(false);
            } else if let Err(e) = r {
                ui.set_bk_error(e.into());
            }
            render(&ui);
        });
    });
}

// ------------------------------------------------------------------ reading

fn reload(ui: &AppWindow) {
    with(|m| m.loading = true);
    ui.set_loading(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let (disks, elsewhere) = rpm_win::disks::read();
        let moves = unfinished_moves();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let dropped = with(|m| {
                m.moves = moves;
                m.disks = disks;
                m.elsewhere = elsewhere;
                m.loading = false;
                let dropped = m.resimulate();
                if dropped > 0 {
                    m.result = Some((
                        TRAY_ERROR,
                        lf!("أُزيلت {} من الخطة", "{} removed from the plan", text::ops_count(dropped)),
                        l!("تغيّرت الأقراص منذ قراءتها، فلم تعد هذه العمليات ممكنة.", "The disks changed since they were read, so these operations no longer fit.").into(),
                    ));
                }
                dropped
            });
            let _ = dropped;
            render(&ui);
        });
    });
}

fn load_health(ui: &AppWindow) {
    if with(|m| m.health_loading) {
        return;
    }
    with(|m| m.health_loading = true);
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let h = rpm_win::storage::health();
        let _ = slint::invoke_from_event_loop(move || {
            with(|m| {
                if let Ok(list) = &h {
                    let data = crate::data_dir();
                    let base = m.health_base.get_or_insert_with(|| crate::alerts::load(&data));
                    m.health_alerts = crate::alerts::check(list, base);
                    let next = crate::alerts::next(list, &crate::alerts::load(&data), update::now());
                    crate::alerts::save(&data, &next);
                }
                m.health = Some(h);
                m.health_loading = false;
            });
            if let Some(ui) = weak.upgrade() {
                render(&ui);
            }
        });
    });
}

// ------------------------------------------------------------------ dialogs

fn mib(v: u64) -> f32 {
    (v / MIB) as f32
}

fn gb_text(bytes: u64) -> String {
    let gb = bytes as f64 / GIB as f64;
    let s = format!("{gb:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn letter_names(letters: &[Option<char>]) -> Vec<SharedString> {
    letters.iter().map(|l| match l { Some(c) => format!("{c}:").into(), None => l!("بلا حرف", "No letter").into() }).collect()
}

fn open_dialog(ui: &AppWindow, action: &str, key: &str) {
    let Some((disk_n, free, offset)) = parse_key(key) else { return };
    let opened = with(|m| -> Option<(Dialog, String, String, String, bool)> {
        let d = m.view_disk(disk_n)?;
        let free_letters = ops::free_letters(&m.view, &m.elsewhere);
        if free {
            let (o, sz) = layout::slots(d).into_iter().find_map(|s| match s {
                Slot::Free { offset: o, size } if o == offset => Some((o, size)),
                _ => None,
            })?;
            let (o, sz) = ops::create_defaults(d, o, sz);
            let mut letters: Vec<Option<char>> = free_letters.iter().copied().map(Some).collect();
            letters.push(None);
            return Some((
                Dialog { kind: DlgKind::Create { disk: disk_n, offset: o, gap: sz }, fs_list: rpm_core::script::offered_fs(sz), letters },
                l!("إنشاء قسم جديد", "Create a new partition").into(),
                lf!("في المساحة غير المخصصة على {}.", "In the unallocated space on {}.", text::disk_title(d)),
                l!("أضف إلى الخطة", "Add to the plan").into(),
                false,
            ));
        }
        let p = d.by_offset(offset)?;
        let at = Target { disk: disk_n, offset, size: p.size };
        let name = text::part_name(p);
        Some(match action {
            "resize" => {
                let min = ops::estimated_min(p).max(MIN_PART);
                let max = ops::max_size(d, p);
                (
                    Dialog { kind: DlgKind::Resize { at, min, max }, fs_list: vec![], letters: vec![] },
                    lf!("تغيير حجم {}", "Resize {}", name),
                    l!(
                        "القسم يبدأ من مكانه ويتغير طرفه فقط: التقليص يحرر مساحة غير مخصصة بعده، والتوسيع يأخذ المساحة غير المخصصة التي تليه.",
                        "The partition keeps its start and only its end moves: shrinking frees unallocated space after it, extending takes the unallocated space that follows."
                    )
                    .into(),
                    l!("أضف إلى الخطة", "Add to the plan").into(),
                    false,
                )
            }
            "format" => (
                Dialog { kind: DlgKind::Format { at }, fs_list: rpm_core::script::offered_fs(p.size), letters: vec![] },
                lf!("تنسيق {}", "Format {}", name),
                l!("تُمسح كل الملفات في هذا القسم نهائيًا عند التطبيق.", "Every file on this partition is permanently erased when applied.").into(),
                l!("أضف التنسيق إلى الخطة", "Add format to the plan").into(),
                true,
            ),
            "letter" => {
                let mut letters: Vec<Option<char>> = Vec::new();
                if let Some(c) = p.letter() {
                    letters.push(Some(c));
                }
                letters.extend(free_letters.iter().copied().map(Some));
                letters.push(None);
                (
                    Dialog { kind: DlgKind::Letter { at }, fs_list: vec![], letters },
                    lf!("حرف {}", "Drive letter of {}", name),
                    l!("الحرف الذي يظهر به القسم في المستكشف. بلا حرف يبقى القسم مخفيًا وملفاته سليمة.", "The letter File Explorer shows it under. Without one the partition is hidden; its files stay intact.").into(),
                    l!("أضف إلى الخطة", "Add to the plan").into(),
                    false,
                )
            }
            "label" => (
                Dialog { kind: DlgKind::Label { at }, fs_list: vec![], letters: vec![] },
                lf!("تسمية {}", "Rename {}", name),
                l!("الاسم الذي يظهر في المستكشف بجوار الحرف.", "The name File Explorer shows beside the letter.").into(),
                l!("أضف إلى الخطة", "Add to the plan").into(),
                false,
            ),
            "split" => {
                let max = ops::split_max(p);
                let mut letters: Vec<Option<char>> = free_letters.iter().copied().map(Some).collect();
                letters.push(None);
                (
                    Dialog { kind: DlgKind::Split { at }, fs_list: rpm_core::script::offered_fs(max), letters },
                    lf!("تقسيم {}", "Split {}", name),
                    l!(
                        "يتقلص القسم وتبقى ملفاته كما هي، ثم يُنشأ قسم جديد في المساحة التي تحررت في آخره.",
                        "The partition shrinks with its files intact, then a new partition is made in the space freed at its end."
                    )
                    .into(),
                    l!("أضف إلى الخطة", "Add to the plan").into(),
                    false,
                )
            }
            "check" => (
                Dialog { kind: DlgKind::Confirm(vec![Op::Check { at }]), fs_list: vec![], letters: vec![] },
                lf!("فحص {}", "Check {}", name),
                text::op_note(&Op::Check { at }).into(),
                l!("أضف الفحص إلى الخطة", "Add the check to the plan").into(),
                false,
            ),
            "convert" => (
                Dialog { kind: DlgKind::Confirm(vec![Op::ConvertNtfs { at }]), fs_list: vec![], letters: vec![] },
                lf!("تحويل {} إلى NTFS", "Convert {} to NTFS", name),
                l!(
                    "يتحول نظام الملفات من FAT32 إلى NTFS وتبقى الملفات كما هي، فتُرفع حدود حجم الملف (4 غيغابايت في FAT32). تُغلق البرامج التي تستعمل القسم أثناء التحويل.",
                    "The file system changes from FAT32 to NTFS with every file kept, lifting FAT32's 4 GB file size limit. Programs using the partition are cut off during the conversion."
                )
                .into(),
                l!("أضف التحويل إلى الخطة", "Add the conversion to the plan").into(),
                false,
            ),
            "align" => {
                let op = ops::align_move(&m.view, &m.elsewhere, disk_n, offset)?;
                let Op::Move { new_offset, .. } = op else { return None };
                let shift = new_offset.abs_diff(offset);
                (
                    Dialog { kind: DlgKind::Confirm(vec![op]), fs_list: vec![], letters: vec![] },
                    lf!("محاذاة {}", "Align {}", name),
                    lf!(
                        "يبدأ القسم عند موضع لا يقع على حد 4 كيلوبايت، فكل قراءة وكتابة فيه تمتد على قطاعين فعليين، وهذا يبطئ أقراص SSD والأقراص ذات القطاعات 4K. يُنقل القسم {} ليبدأ عند حد 1 ميغابايت، وتبقى ملفاته كما هي.",
                        "The partition starts at a place that is not on a 4 KB boundary, so every read and write straddles two physical sectors, which slows SSDs and 4K-sector drives. It moves by {} to start on a 1 MB boundary; its files stay as they are.",
                        size(shift)
                    ),
                    l!("أضف المحاذاة إلى الخطة", "Add the alignment to the plan").into(),
                    false,
                )
            }
            "wipe" => (
                Dialog { kind: DlgKind::Confirm(vec![Op::WipeFree { at }]), fs_list: vec![], letters: vec![] },
                lf!("مسح المساحة الفارغة في {}", "Wipe the free space on {}", name),
                l!(
                    "يكتب Windows فوق كل المساحة الفارغة ثلاث مرات (أصفار ثم آحاد ثم بيانات عشوائية)، فلا تُسترجع الملفات المحذوفة سابقًا. الملفات الموجودة لا تُمس. قد يستغرق ساعات على الأقسام الكبيرة.",
                    "Windows writes over all the free space three times (zeros, ones, then random data), so previously deleted files can't be recovered. Existing files aren't touched. May take hours on large partitions."
                )
                .into(),
                l!("أضف المسح إلى الخطة", "Add the wipe to the plan").into(),
                false,
            ),
            "hide" => (
                Dialog { kind: DlgKind::Confirm(vec![Op::SetHidden { at, hidden: true, letter: None }]), fs_list: vec![], letters: vec![] },
                lf!("إخفاء {}", "Hide {}", name),
                text::op_note(&Op::SetHidden { at, hidden: true, letter: None }).into(),
                l!("أضف الإخفاء إلى الخطة", "Add to the plan").into(),
                false,
            ),
            "show" => (
                Dialog { kind: DlgKind::Show { at }, fs_list: vec![], letters: free_letters.iter().copied().map(Some).collect() },
                lf!("إظهار {}", "Show {}", name),
                l!("يظهر القسم في المستكشف بالحرف الذي تختاره.", "The partition shows in File Explorer under the letter you choose.").into(),
                l!("أضف إلى الخطة", "Add to the plan").into(),
                false,
            ),
            "move" => {
                let (lo, hi) = ops::move_range(d, p);
                let room = hi.saturating_sub(lo).saturating_sub(p.size);
                (
                    Dialog { kind: DlgKind::Move { at, lo, room }, fs_list: vec![], letters: vec![] },
                    lf!("نقل {}", "Move {}", name),
                    l!(
                        "يبقى حجمه وملفاته كما هي، ويتغير مكانه في القرص: حرّك المؤشر لتختار كم يبقى من المساحة غير المخصصة قبله. يُقفل القسم أثناء النقل، فأغلق البرامج التي تستعمله، ولا تُطفئ الجهاز حتى ينتهي.",
                        "Its size and files stay the same; only its place on the disk changes. Choose how much unallocated space stays before it. The partition is locked while it moves, so close programs that use it, and keep the PC on until it finishes."
                    )
                    .into(),
                    l!("أضف النقل إلى الخطة", "Add the move to the plan").into(),
                    false,
                )
            }
            "copy" => {
                let dests = copy_targets(m, &at);
                let mut letters: Vec<Option<char>> = if p.volume.is_some() { free_letters.iter().copied().map(Some).collect() } else { vec![] };
                letters.push(None);
                (
                    Dialog { kind: DlgKind::Copy { at, dests }, fs_list: vec![], letters },
                    lf!("نسخ {}", "Copy {}", name),
                    l!(
                        "تُكتب نسخة منه بنفس الحجم في مساحة غير مخصصة تختارها، على هذا القرص أو غيره، ويبقى الأصل كما هو. القسم المستعمل يُنسخ من لقطة ثابتة يأخذها Windows له.",
                        "A copy of the same size is written to unallocated space you choose, on this disk or another; the original stays as it is. A partition in use is copied from a frozen snapshot Windows takes of it."
                    )
                    .into(),
                    l!("أضف النسخ إلى الخطة", "Add the copy to the plan").into(),
                    false,
                )
            }
            "merge" => {
                let g = ops::merge_partner(d, p).ok()?;
                let q = &d.partitions[g];
                let gone = Target { disk: disk_n, offset: q.offset, size: q.size };
                (
                    Dialog { kind: DlgKind::Merge { keep: at, gone }, fs_list: vec![], letters: vec![] },
                    lf!("دمج {} في {}", "Merge {} into {}", text::part_name(q), name),
                    lf!(
                        "تُنسخ كل ملفات {} إلى مجلد في {}، ثم يُحذف ويتوسع {} مكانه. إن تعذّر نسخ أي ملف توقف الدمج قبل الحذف.",
                        "Every file on {} is copied into a folder on {}; then it is deleted and {} grows over its space. If any file fails to copy, the merge stops before deleting.",
                        text::part_name(q),
                        name,
                        name
                    ),
                    l!("أضف الدمج إلى الخطة", "Add the merge to the plan").into(),
                    false,
                )
            }
            "delete" => (
                Dialog { kind: DlgKind::Delete { at }, fs_list: vec![], letters: vec![] },
                lf!("حذف {}؟", "Delete {}?", name),
                lf!(
                    "يُحذف القسم ({}) وكل ملفاته نهائيًا عند التطبيق، وتصير مساحته غير مخصصة.",
                    "The partition ({}) and every file on it are permanently deleted when applied; its space becomes unallocated.",
                    size(p.size)
                ),
                l!("أضف الحذف إلى الخطة", "Add delete to the plan").into(),
                true,
            ),
            _ => return None,
        })
    });
    let Some((dialog, title, body, action_text, danger)) = opened else { return };
    ui.set_dlg_title(title.into());
    ui.set_dlg_body(body.into());
    ui.set_dlg_action(action_text.into());
    ui.set_dlg_danger(danger);
    ui.set_dlg_hint(SharedString::new());
    ui.set_dlg_fs(0);
    ui.set_dlg_letter(0);
    ui.set_dlg_full(false);
    ui.set_dlg_slider_label(SharedString::new());
    ui.set_dlg_fs_list(model(dialog.fs_list.iter().map(|f| SharedString::from(f.ps_name())).collect()));
    ui.set_dlg_letters(model(letter_names(&dialog.letters)));
    let mode = match &dialog.kind {
        DlgKind::Create { gap, .. } => {
            ui.set_dlg_min(mib(MIN_PART));
            ui.set_dlg_max(mib(*gap));
            ui.set_dlg_value(mib(*gap));
            ui.set_dlg_label(SharedString::new());
            DLG_CREATE
        }
        DlgKind::Split { at } => {
            let max = with(|m| m.view_disk(at.disk).and_then(|d| d.by_offset(at.offset)).map(ops::split_max)).unwrap_or(MIN_PART);
            ui.set_dlg_min(mib(MIN_PART));
            ui.set_dlg_max(mib(max));
            ui.set_dlg_value(mib(align_down(max / 2).max(MIN_PART)));
            ui.set_dlg_label(SharedString::new());
            ui.set_dlg_hint(
                lf!(
                    "حجم القسم الجديد: من {} إلى {} (تقديرًا من المساحة المستخدمة).",
                    "Size of the new partition: from {} to {} (estimated from the space in use).",
                    size(MIN_PART),
                    size(max)
                )
                .into(),
            );
            DLG_SPLIT
        }
        DlgKind::Show { .. } => DLG_SHOW,
        DlgKind::Confirm(_) => DLG_CONFIRM,
        DlgKind::Resize { at, min, max } => {
            ui.set_dlg_min(mib(*min.min(&at.size)));
            ui.set_dlg_max(mib(*max));
            ui.set_dlg_value(mib(at.size));
            ui.set_dlg_hint(resize_hint(*min, *max, false).into());
            query_supported_size(ui, *at);
            DLG_RESIZE
        }
        DlgKind::Format { at } => {
            let label = with(|m| m.view_disk(at.disk).and_then(|d| d.by_offset(at.offset)).and_then(|p| p.volume.as_ref().map(|v| v.label.clone())).unwrap_or_default());
            ui.set_dlg_label(label.into());
            DLG_FORMAT
        }
        DlgKind::Letter { .. } => DLG_LETTER,
        DlgKind::Label { at } => {
            let label = with(|m| m.view_disk(at.disk).and_then(|d| d.by_offset(at.offset)).and_then(|p| p.volume.as_ref().map(|v| v.label.clone())).unwrap_or_default());
            ui.set_dlg_label(label.into());
            DLG_LABEL
        }
        DlgKind::Delete { .. } => DLG_DELETE,
        DlgKind::Initialize { .. } => DLG_INITIALIZE,
        DlgKind::Move { at, lo, room } => {
            ui.set_dlg_min(0.0);
            ui.set_dlg_max(mib(align_down(*room)));
            ui.set_dlg_value(mib(at.offset.saturating_sub(*lo)));
            ui.set_dlg_slider_label(l!("المساحة غير المخصصة قبله", "Unallocated space before it").into());
            ui.set_dlg_hint(lf!("حوله {} غير مخصصة في المجموع.", "There's {} of unallocated space around it in all.", size(*room)).into());
            DLG_MOVE
        }
        DlgKind::Copy { dests, .. } => {
            let names: Vec<SharedString> = dests
                .iter()
                .map(|&(n, o, z)| lf!("القرص {} · {} غير مخصصة تبدأ عند {}", "Disk {} · {} unallocated, starting at {}", n, size(z), size(o)).into())
                .collect();
            ui.set_dlg_choices(model(names));
            ui.set_dlg_choice(0);
            ui.set_dlg_choice_label(l!("أين تُكتب النسخة", "Where the copy goes").into());
            DLG_COPY
        }
        DlgKind::Clone { .. } | DlgKind::RestoreImage { .. } => DLG_CLONE,
        DlgKind::Merge { gone, .. } => {
            let folder = with(|m| {
                let q = m.view_disk(gone.disk).and_then(|d| d.by_offset(gone.offset));
                let label = q.and_then(|q| q.volume.as_ref()).map(|v| v.label.trim().to_string()).filter(|l| !l.is_empty() && ops::check_folder(l).is_ok());
                match (q.and_then(|q| q.letter()), label) {
                    (Some(c), Some(l)) => format!("{c} - {l}"),
                    (Some(c), None) => lf!("ملفات {}", "Files from {}", c),
                    (None, Some(l)) => l,
                    (None, None) => l!("ملفات القسم المدموج", "Merged files").into(),
                }
            });
            ui.set_dlg_label(folder.into());
            DLG_MERGE
        }
        DlgKind::Recover { .. } => DLG_RECOVER,
        DlgKind::Erase { .. } => DLG_ERASE,
    };
    with(|m| m.dialog = Some(dialog));
    sync_size(ui);
    validate(ui);
    ui.set_dlg_mode(mode);
}

fn open_initialize(ui: &AppWindow, disk: u32) {
    let title = with(|m| m.view_disk(disk).map(text::disk_title)).unwrap_or_default();
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Initialize { disk }, fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(lf!("تهيئة {}", "Initialize {}", title).into());
    ui.set_dlg_body(
        l!(
            "يكتب جدول أقسام GPT على هذا القرص الفارغ، فتصير مساحته كلها غير مخصصة وجاهزة لأقسام جديدة.",
            "Writes a GPT partition table on this empty disk, so all of its space becomes unallocated and ready for new partitions."
        )
        .into(),
    );
    ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
    ui.set_dlg_danger(false);
    validate(ui);
    ui.set_dlg_mode(DLG_INITIALIZE);
}

/// Convert an empty disk between GPT and MBR (only offered when the planner accepts it).
fn open_convert_style(ui: &AppWindow, disk: u32) {
    let Some((title, style, route)) = with(|m| {
        m.view_disk(disk).map(|d| {
            let style = if d.style == Style::Gpt { Style::Mbr } else { Style::Gpt };
            (text::disk_title(d), style, ops::convert_route(d, style).ok())
        })
    }) else {
        return;
    };
    let op = Op::ConvertStyle { disk, style };
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Confirm(vec![op.clone()]), fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(lf!("تحويل {} إلى {}", "Convert {} to {}", title, ltr(text::style_name(style))).into());
    let body = match (route, style) {
        (Some(ops::ConvertRoute::Mbr2Gpt), _) => l!(
            "يحوّل Windows قرص النظام من MBR إلى GPT بأداته mbr2gpt دون مسح أي ملف، ويضيف قسم إقلاع EFI. بعدها يجب ضبط البرنامج الثابت (BIOS) على وضع UEFI قبل الإقلاع، وإلا لن يبدأ Windows. يفحص Windows القرص أولًا ولا يغيّر شيئًا إن لم يصلح للتحويل.",
            "Windows converts the system disk from MBR to GPT with its mbr2gpt tool, without erasing a file, and adds an EFI boot partition. Afterwards the firmware (BIOS) must be set to UEFI mode before the PC starts, or Windows won't start. Windows checks the disk first and changes nothing if it can't convert."
        ),
        (Some(ops::ConvertRoute::Keep), Style::Mbr) => l!(
            "تبقى الأقسام وملفاتها في أماكنها، ويُكتب جدول MBR مكان GPT. تنفصل وحدات التخزين لحظات ثم تعود بحروفها، فأغلق البرامج التي تستعملها. MBR يتسع لأربعة أقسام أساسية ويصل إلى 2 تيرابايت.",
            "Partitions and their files stay where they are; an MBR table replaces GPT. The volumes go offline for a moment and come back with their letters, so close programs that use them. MBR holds four primary partitions and reaches 2 TB."
        ),
        (Some(ops::ConvertRoute::Keep), _) => l!(
            "تبقى الأقسام وملفاتها في أماكنها، ويُكتب جدول GPT مكان MBR. تنفصل وحدات التخزين لحظات ثم تعود بحروفها، فأغلق البرامج التي تستعملها.",
            "Partitions and their files stay where they are; a GPT table replaces MBR. The volumes go offline for a moment and come back with their letters, so close programs that use them."
        ),
        (_, Style::Mbr) => l!(
            "يُكتب جدول MBR مكان GPT على هذا القرص الفارغ. MBR يناسب الأجهزة القديمة، ويتسع لأربعة أقسام أساسية ولا يستعمل أكثر من 2 تيرابايت.",
            "An MBR table replaces GPT on this empty disk. MBR suits older PCs; it holds four primary partitions and uses at most 2 TB."
        ),
        _ => l!(
            "يُكتب جدول GPT مكان MBR على هذا القرص الفارغ. GPT هو المعيار الحديث: أقسام كثيرة وأقراص أكبر من 2 تيرابايت.",
            "A GPT table replaces MBR on this empty disk. GPT is the modern standard: many partitions and disks over 2 TB."
        ),
    };
    ui.set_dlg_body(body.into());
    ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
    ui.set_dlg_danger(route == Some(ops::ConvertRoute::Mbr2Gpt));
    validate(ui);
    ui.set_dlg_mode(DLG_CONFIRM);
}

/// Erase a whole disk: zeros over every sector, or the disk's own secure erase.
fn open_erase(ui: &AppWindow, disk: u32) {
    let Some((title, size, ssd, volumes)) = with(|m| {
        m.view_disk(disk).map(|d| {
            let volumes: Vec<String> = d.partitions.iter().filter_map(|p| p.letter()).map(|c| format!("{c}:")).collect();
            (text::disk_title(d), d.size, d.ssd == Some(true), volumes)
        })
    }) else {
        return;
    };
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Erase { disk, size }, fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(lf!("مسح {} نهائيًا", "Erase {} for good", title).into());
    let mut body = l!(
        "يذهب كل ما على هذا القرص: الأقسام والملفات وجدول الأقسام، ولا يُسترجع شيء بأي برنامج.",
        "Everything on this disk goes: partitions, files and the partition table. No program can bring any of it back."
    )
    .to_string();
    if !volumes.is_empty() {
        body.push(' ');
        body.push_str(&lf!("ومنها: {}.", "That includes {}.", ltr(&volumes.join(" "))));
    }
    ui.set_dlg_body(body.into());
    ui.set_dlg_action(l!("أضف المسح إلى الخطة", "Add the erase to the plan").into());
    ui.set_dlg_danger(true);
    ui.set_dlg_full(false);
    ui.set_dlg_choices(model(vec![
        SharedString::from(l!("كتابة أصفار فوق كل قطاع (يناسب كل الأقراص، ويطول مع الحجم)", "Zeros over every sector (any disk; takes longer the bigger it is)")),
        SharedString::from(l!("المسح الآمن للقرص نفسه (SSD: سريع ويشمل المساحات الاحتياطية)", "The disk's own secure erase (SSD: fast, spare areas included)")),
    ]));
    ui.set_dlg_choice(if ssd { 1 } else { 0 });
    ui.set_dlg_choice_label(l!("طريقة المسح", "How to erase it").into());
    ui.set_dlg_hint(
        l!(
            "إن لم يقدر القرص على المسح الآمن تُكتب الأصفار بدلًا منه. الكتابة فوق SSD لا تصل إلى مساحاته الاحتياطية المخفية.",
            "If the disk can't erase itself, zeros are written instead. Writing over an SSD doesn't reach the spare areas it keeps hidden."
        )
        .into(),
    );
    validate(ui);
    ui.set_dlg_mode(DLG_ERASE);
}

/// Clone a disk onto another (everything on the other one goes).
fn open_clone(ui: &AppWindow, src: u32) {
    let Some((title, dsts, names, windows)) = with(|m| {
        let d = m.view_disk(src)?;
        let dsts = clone_targets(m, src);
        let names: Vec<SharedString> = dsts.iter().filter_map(|n| m.view_disk(*n)).map(|e| SharedString::from(format!("{} · {}", text::disk_title(e), size(e.size)))).collect();
        Some((text::disk_title(d), dsts, names, d.partitions.iter().any(|p| p.is_windows())))
    }) else {
        return;
    };
    let none = dsts.is_empty();
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Clone { src, dsts }, fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(lf!("استنساخ {}", "Clone {}", title).into());
    let mut body = l!(
        "يصير القرص الذي تختاره نسخة من هذا القرص بأقسامه وملفاته، وتُحذف كل أقسامه وملفاته الحالية. على قرص بحجم آخر يأخذ أكبر قسم حجمًا يناسبه، وتنتقل الأقسام التي بعده معه.",
        "The disk you choose becomes a copy of this one, with its partitions and files. All of its current partitions and files are deleted. On a disk of another size, the largest partition takes a size that fits, and the partitions after it move along."
    )
    .to_string();
    if windows {
        body.push(' ');
        body.push_str(l!(
            "هذا قرص Windows: تُنسخ أقسامه من لقطات ثابتة أثناء عمله، وتحمل النسخة هويته لتُقلع مثله، لذا يُبقيها Windows غير متصلة ما دام القرصان موصولين معًا.",
            "This is the Windows disk: its partitions are copied from frozen snapshots while it runs, and the copy carries its identity so it starts like it. Windows keeps the copy offline while both disks are connected."
        ));
    }
    ui.set_dlg_body(body.into());
    ui.set_dlg_action(l!("أضف الاستنساخ إلى الخطة", "Add the clone to the plan").into());
    ui.set_dlg_danger(true);
    ui.set_dlg_choices(model(names));
    ui.set_dlg_choice(0);
    ui.set_dlg_choice_label(l!("القرص الهدف (يُمسح كله)", "Target disk (erased completely)").into());
    ui.set_dlg_full(true);
    validate(ui);
    if none {
        ui.set_dlg_error(l!("لا قرص آخر يتسع لهذه النسخة (ولا يُستنسخ فوق قرص Windows).", "No other disk can take this copy (and the Windows disk is never cloned over).").into());
    }
    ui.set_dlg_mode(DLG_CLONE);
}

// ------------------------------------------------------------------ image files

/// Ask Windows' file dialog for an image path on a thread of its own, then go on in the window.
fn pick_image(ui: &AppWindow, save: bool, title: String, suggested: String, then: impl FnOnce(&AppWindow, String) + Send + 'static) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let Some(path) = rpm_win::system::pick_image(save, &title, &suggested) else { return };
        let path = path.display().to_string();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                then(&ui, path);
            }
        });
    });
}

/// A file name for a new image: what it holds and the date.
fn image_name(what: &str) -> String {
    let clean: String = what.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    format!("{} {}.vhdx", clean.split_whitespace().collect::<Vec<_>>().join(" "), &rpm_win::log::file_stamp()[..8])
}

/// Save a disk (`part` None) or a partition to an image file: the file dialog, then the plan.
fn open_save_image(ui: &AppWindow, disk: u32, part: Option<Target>) {
    let Some(what) = with(|m| {
        let d = m.view_disk(disk)?;
        Some(match part {
            Some(at) => d.by_offset(at.offset).map(text::part_name).unwrap_or_default(),
            None => text::disk_title(d),
        })
    }) else {
        return;
    };
    let title = lf!("حفظ {} في صورة", "Save {} to an image", what);
    pick_image(ui, true, title.clone(), image_name(&what), move |ui, path| {
        let op = Op::SaveImage { disk, part, path, parent: None };
        with(|m| m.dialog = Some(Dialog { kind: DlgKind::Confirm(vec![op.clone()]), fs_list: vec![], letters: vec![] }));
        ui.set_dlg_title(title.into());
        ui.set_dlg_body(text::op_note(&op).into());
        ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
        ui.set_dlg_danger(false);
        validate(ui);
        ui.set_dlg_mode(DLG_CONFIRM);
    });
}

/// Put an image file back on a disk: the file dialog, then which disk.
fn open_restore_image(ui: &AppWindow) {
    pick_image(ui, false, l!("اختر صورة لاستعادتها", "Choose an image to restore").into(), String::new(), |ui, path| {
        let bytes = match rpm_win::system::image_size(std::path::Path::new(&path)) {
            Ok(s) => s,
            Err(e) => {
                with(|m| m.result = Some((TRAY_ERROR, l!("تعذّرت قراءة الصورة", "The image couldn't be read").into(), e)));
                render(ui);
                return;
            }
        };
        let (dsts, names) = with(|m| {
            let dsts: Vec<u32> = m
                .view
                .iter()
                .filter(|d| {
                    let mut sim = m.view.clone();
                    ops::apply(&mut sim, &m.elsewhere, &Op::RestoreImage { path: path.clone(), disk: d.number, size: bytes }).is_ok()
                })
                .map(|d| d.number)
                .collect();
            let names: Vec<SharedString> = dsts.iter().filter_map(|n| m.view_disk(*n)).map(|e| SharedString::from(format!("{} · {}", text::disk_title(e), size(e.size)))).collect();
            (dsts, names)
        });
        let none = dsts.is_empty();
        let op_note = text::op_note(&Op::RestoreImage { path: path.clone(), disk: 0, size: bytes });
        let file = text::file_name(&path).to_string();
        with(|m| m.dialog = Some(Dialog { kind: DlgKind::RestoreImage { path, size: bytes, dsts }, fs_list: vec![], letters: vec![] }));
        ui.set_dlg_title(lf!("استعادة {}", "Restore {}", file).into());
        ui.set_dlg_body(format!("{op_note}\n\n{}", lf!("الصورة لقرص حجمه {}.", "The image holds a disk of {}.", size(bytes))).into());
        ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
        ui.set_dlg_danger(true);
        ui.set_dlg_choices(model(names));
        ui.set_dlg_choice(0);
        ui.set_dlg_choice_label(l!("القرص الهدف (يُمسح كله)", "Target disk (erased completely)").into());
        validate(ui);
        if none {
            ui.set_dlg_error(l!("لا قرص يتسع لهذه الصورة (ولا تُستعاد فوق قرص Windows ولا فوق القرص الذي يحملها).", "No disk can take this image (and it is never restored over the Windows disk or the disk that holds it).").into());
        }
        ui.set_dlg_mode(DLG_CLONE);
    });
}

/// Bring back a partition the search found.
fn open_recover(ui: &AppWindow, index: usize) {
    let Some((disk, found)) = with(|m| m.recover.as_ref().and_then(|r| r.found.get(index).cloned().map(|f| (r.disk, f)))) else { return };
    let letters: Vec<Option<char>> = with(|m| ops::free_letters(&m.view, &m.elsewhere)).into_iter().map(Some).chain([None]).collect();
    ui.set_dlg_letters(model(letter_names(&letters)));
    ui.set_dlg_letter(0);
    ui.set_dlg_title(lf!("استعادة القسم المفقود ({})", "Bring back the lost partition ({})", ltr(found.fs.ps_name())).into());
    let mut body = lf!(
        "قسم {} عند {} على القرص {}. يُكتب مدخله في جدول الأقسام من جديد فوق بياناته التي لم تُمسح. افحص ملفاته قبل أن تكتب أي شيء جديد على القرص.",
        "A {} partition at {} on disk {}. Its entry is written back to the partition table, over data that were never erased. Look through its files before writing anything new to the disk.",
        size(found.size),
        size(found.offset),
        disk
    );
    if found.from_backup {
        body.push(' ');
        body.push_str(l!("قطاعه الأول تالف، فيُكتب مكانه نسخته الاحتياطية.", "Its first sector is damaged, so its backup copy is written in its place."));
    }
    ui.set_dlg_body(body.into());
    ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
    ui.set_dlg_danger(false);
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Recover { disk, found }, fs_list: vec![], letters }));
    validate(ui);
    ui.set_dlg_mode(DLG_RECOVER);
}

fn open_repair_boot(ui: &AppWindow) {
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Confirm(vec![Op::RepairBoot]), fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(l!("إصلاح ملفات الإقلاع", "Repair the boot files").into());
    ui.set_dlg_body(text::op_note(&Op::RepairBoot).into());
    ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
    ui.set_dlg_danger(false);
    validate(ui);
    ui.set_dlg_mode(DLG_CONFIRM);
}

fn unfinished_moves() -> Vec<rpm_win::raw::MoveJournal> {
    rpm_win::raw::unfinished_moves(&crate::data_dir().join("journal"))
}

/// Finish a move that stopped part-way (through the plan, like any change).
fn open_resume_move(ui: &AppWindow) {
    let Some(j) = with(|m| m.moves.first().cloned()) else { return };
    let op = Op::ResumeMove { disk: j.disk, from: j.from, to: j.to, size: j.length };
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Confirm(vec![op.clone()]), fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(text::op_title(&[], &op).into());
    let state = lf!(
        "نُقل {} من {} قبل أن يتوقف. لا تفصل القرص ولا تُطفئ الجهاز حتى ينتهي.",
        "{} of {} had moved when it stopped. Don't unplug the disk or turn off the PC until it finishes.",
        size(j.done.min(j.total())),
        size(j.total())
    );
    ui.set_dlg_body(format!("{}\n\n{state}", text::op_note(&op)).into());
    ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
    ui.set_dlg_danger(false);
    validate(ui);
    ui.set_dlg_mode(DLG_CONFIRM);
}

/// Put a partition table saved before an earlier apply back (through the plan, like any change).
fn open_restore_table(ui: &AppWindow, name: &str) {
    let Some(saved) = tables::load(name) else {
        with(|m| m.result = Some((TRAY_ERROR, l!("تعذّرت قراءة الجدول المحفوظ", "The saved table couldn't be read").into(), name.to_string())));
        render(ui);
        return;
    };
    if let Some(why) = with(|m| tables::mismatch(&saved, &m.disks)) {
        with(|m| m.result = Some((TRAY_ERROR, l!("لا يُستعاد هذا الجدول", "This table can't be restored").into(), why)));
        render(ui);
        return;
    }
    let op = tables::restore_op(&saved);
    with(|m| m.dialog = Some(Dialog { kind: DlgKind::Confirm(vec![op.clone()]), fs_list: vec![], letters: vec![] }));
    ui.set_dlg_title(text::op_title(&[], &op).into());
    let t = &saved.table;
    let saved_note = lf!(
        "حُفظ {} قبل التغييرات: جدول {} فيه {} من {}.",
        "Saved {} before the changes: a {} table with {} on {}.",
        text::ago(saved.at),
        ltr(text::style_name(t.style)),
        text::parts_count(t.partitions),
        t.model
    );
    ui.set_dlg_body(format!("{}\n\n{saved_note}", text::op_note(&op)).into());
    ui.set_dlg_action(l!("أضف إلى الخطة", "Add to the plan").into());
    ui.set_dlg_danger(true);
    validate(ui);
    ui.set_dlg_mode(DLG_CONFIRM);
}

fn resize_hint(min: u64, max: u64, from_windows: bool) -> String {
    if max <= min {
        return l!(
            "لا يمكن تغيير حجمه الآن: ملفاته تملؤه تقريبًا فلا يتقلص، ولا توجد بعده مساحة غير مخصصة ليتوسع.",
            "It can't be resized right now: its files nearly fill it, so it can't shrink, and there's no unallocated space after it to grow into."
        )
        .into();
    }
    let source = if from_windows { l!("بحسب Windows", "according to Windows") } else { l!("تقديرًا من المساحة المستخدمة", "estimated from the space in use") };
    lf!("من {} إلى {} ({}).", "From {} to {} ({}).", size(min), size(max), source)
}

/// Ask Windows how far the partition really shrinks (it knows about unmovable files).
fn query_supported_size(ui: &AppWindow, at: Target) {
    // Only for a partition that exists on the disk now, unchanged.
    let real = with(|m| m.disks.iter().find(|d| d.number == at.disk).and_then(|d| d.by_offset(at.offset)).is_some_and(|p| p.size == at.size));
    if !real {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = rpm_win::storage::supported_size(&at);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Ok((win_min, win_max)) = r else { return };
            let still = with(|m| match &mut m.dialog {
                Some(Dialog { kind: DlgKind::Resize { at: a, min, max }, .. }) if *a == at => {
                    *min = align_up(win_min.max(*min)).max(MIN_PART);
                    *max = align_down(win_max).min(*max).max(at.size.min(*max));
                    Some((*min, *max))
                }
                _ => None,
            });
            if let Some((min, max)) = still {
                ui.set_dlg_min(mib(min.min(at.size)));
                ui.set_dlg_max(mib(max));
                ui.set_dlg_hint(resize_hint(min, max, true).into());
                sync_size(&ui);
                validate(&ui);
            }
        });
    });
}

/// The slider moved: round to whole megabytes and show the figure.
fn sync_size(ui: &AppWindow) {
    let v = ui.get_dlg_value().round().clamp(ui.get_dlg_min(), ui.get_dlg_max());
    ui.set_dlg_value(v);
    let bytes = v as u64 * MIB;
    ui.set_dlg_size_text(size(bytes).into());
    ui.set_dlg_size_input(gb_text(bytes).into());
}

/// The operations the dialog describes right now (a split is two).
fn dialog_ops(ui: &AppWindow) -> Option<Vec<Op>> {
    with(|m| {
        let d = m.dialog.as_ref()?;
        let bytes = ui.get_dlg_value().round().max(0.0) as u64 * MIB;
        let fs = d.fs_list.get(ui.get_dlg_fs().max(0) as usize).copied().unwrap_or(Fs::Ntfs);
        let label = ui.get_dlg_label().trim().to_string();
        let letter = d.letters.get(ui.get_dlg_letter().max(0) as usize).copied().flatten();
        Some(match &d.kind {
            DlgKind::Create { disk, offset, .. } => vec![Op::Create { disk: *disk, offset: *offset, size: bytes, fs, label, letter }],
            DlgKind::Resize { at, .. } => vec![Op::Resize { at: *at, new_size: bytes }],
            DlgKind::Split { at } => {
                let p = m.view_disk(at.disk)?.by_offset(at.offset)?;
                ops::split_ops(at.disk, p, bytes, fs, label, letter).to_vec()
            }
            DlgKind::Format { at } => vec![Op::Format { at: *at, fs, label, full: ui.get_dlg_full() }],
            DlgKind::Letter { at } => vec![Op::SetLetter { at: *at, letter }],
            DlgKind::Label { at } => vec![Op::SetLabel { at: *at, label }],
            DlgKind::Delete { at } => vec![Op::Delete { at: *at }],
            DlgKind::Initialize { disk } => vec![Op::Initialize { disk: *disk }],
            DlgKind::Show { at } => vec![Op::SetHidden { at: *at, hidden: false, letter }],
            DlgKind::Confirm(ops) => ops.clone(),
            DlgKind::Move { at, lo, .. } => vec![Op::Move { at: *at, new_offset: lo + bytes }],
            DlgKind::Copy { at, dests } => {
                let &(disk, offset, _) = dests.get(ui.get_dlg_choice().max(0) as usize)?;
                vec![Op::Copy { at: *at, disk, offset, letter }]
            }
            DlgKind::Clone { src, dsts } => {
                let dst = *dsts.get(ui.get_dlg_choice().max(0) as usize)?;
                let fit = ops::clone_fit(m.view_disk(*src)?, m.view_disk(dst)?, ui.get_dlg_full());
                vec![Op::CloneDisk { src: *src, dst, fit }]
            }
            DlgKind::RestoreImage { path, size, dsts } => vec![Op::RestoreImage { path: path.clone(), disk: *dsts.get(ui.get_dlg_choice().max(0) as usize)?, size: *size }],
            DlgKind::Merge { keep, gone } => vec![Op::Merge { keep: *keep, gone: *gone, folder: label }],
            DlgKind::Erase { disk, size } => vec![Op::EraseDisk { disk: *disk, size: *size, firmware: ui.get_dlg_choice() == 1 }],
            DlgKind::Recover { disk, found } => vec![Op::Recover { disk: *disk, offset: found.offset, size: found.size, fs: found.fs, letter }],
        })
    })
}

fn apply_all(sim: &mut [Disk], elsewhere: &BTreeSet<char>, ops: &[Op]) -> Result<(), ops::OpError> {
    for op in ops {
        ops::apply(sim, elsewhere, op)?;
    }
    Ok(())
}

/// What a clone onto the chosen disk does to sizes, under the choice; and the switch that lets
/// the partition take a larger disk's extra space (shown only then).
fn clone_hint(ui: &AppWindow) {
    let Some((hint, toggle)) = with(|m| {
        let Some(DlgKind::Clone { src, dsts }) = m.dialog.as_ref().map(|d| &d.kind) else { return None };
        let s = m.view_disk(*src)?;
        let d = m.view_disk(*dsts.get(ui.get_dlg_choice().max(0) as usize)?)?;
        let Some(p) = ops::fit_partition(s) else { return Some((String::new(), String::new())) };
        let name = text::part_name(p);
        Some(match (ops::clone_fit(s, d, false), ops::clone_fit(s, d, true)) {
            (Some(f), _) => (
                lf!(
                    "يصير {} بحجم {} في القرص الجديد (حجمه الآن {}). يصغّره Windows في هذا القرص أولًا لتُصنع النسخة، ثم يعيده إلى حجمه.",
                    "{} becomes {} on the new disk (it's {} now). Windows first shrinks it on this disk to make the copy, then gives it its size back.",
                    name,
                    size(f.size),
                    size(p.size)
                ),
                String::new(),
            ),
            (None, Some(f)) if ui.get_dlg_full() => (
                lf!("يصير {} بحجم {} في القرص الجديد.", "{} becomes {} on the new disk.", name, size(f.size)),
                lf!("يأخذ {} المساحة الزائدة", "Let {} take the extra space", name),
            ),
            (None, Some(f)) => (
                lf!("تبقى المساحة الزائدة ({}) غير مخصصة.", "The extra space ({}) stays unallocated.", size(f.size - p.size)),
                lf!("يأخذ {} المساحة الزائدة", "Let {} take the extra space", name),
            ),
            (None, None) => (String::new(), String::new()),
        })
    }) else {
        return;
    };
    ui.set_dlg_hint(hint.into());
    ui.set_dlg_toggle_label(toggle.into());
}

/// Check the dialog's operations against the plan so far; the button stays off until they fit.
fn validate(ui: &AppWindow) {
    clone_hint(ui);
    let Some(ops) = dialog_ops(ui) else { return };
    let r = with(|m| {
        let mut sim = m.view.clone();
        apply_all(&mut sim, &m.elsewhere, &ops)
    });
    // erasing a disk waits for the "I understand" switch
    let unconfirmed = with(|m| matches!(m.dialog.as_ref().map(|d| &d.kind), Some(DlgKind::Erase { .. }))) && !ui.get_dlg_full();
    match r {
        Ok(()) if unconfirmed => {
            ui.set_dlg_ok(false);
            ui.set_dlg_error(SharedString::new());
        }
        Ok(()) => {
            ui.set_dlg_ok(true);
            ui.set_dlg_error(SharedString::new());
        }
        Err(e) => {
            ui.set_dlg_ok(false);
            // "Nothing would change" is the starting state of most dialogs: no red text for it.
            ui.set_dlg_error(if e == ops::OpError::Nothing { SharedString::new() } else { text::op_error(&e).into() });
        }
    }
}

fn confirm_dialog(ui: &AppWindow) {
    let Some(ops) = dialog_ops(ui) else { return };
    let added = with(|m| {
        let mut sim = m.view.clone();
        if apply_all(&mut sim, &m.elsewhere, &ops).is_err() {
            return false;
        }
        m.plan.extend(ops.iter().cloned());
        m.view = sim;
        m.result = None;
        m.dialog = None;
        // keep the selection on what the last operation produced
        m.selected = match ops.last() {
            Some(Op::Create { disk, offset, .. } | Op::Copy { disk, offset, .. } | Op::Recover { disk, offset, .. }) => part_key(*disk, *offset),
            Some(Op::Move { at, new_offset }) => part_key(at.disk, *new_offset),
            Some(Op::Merge { keep, .. }) => part_key(keep.disk, keep.offset),
            Some(Op::Delete { at }) => m
                .view_disk(at.disk)
                .and_then(|d| {
                    layout::slots(d).into_iter().find_map(|s| match s {
                        Slot::Free { offset, size } if offset <= at.offset + ALIGN && at.offset < offset + size => Some(free_key(at.disk, offset)),
                        _ => None,
                    })
                })
                .unwrap_or_default(),
            _ => m.selected.clone(),
        };
        true
    });
    if added {
        ui.set_dlg_mode(0);
        render(ui);
    } else {
        validate(ui);
    }
}

// ------------------------------------------------------------------ applying

fn apply_plan(ui: &AppWindow) {
    let plan = with(|m| {
        if m.busy || m.plan.is_empty() {
            return None;
        }
        m.busy = true;
        m.result = None;
        Some((m.plan.clone(), m.titles()))
    });
    let Some((plan, titles)) = plan else { return };
    let result = apply::new_result_path();
    with(|m| {
        m.apply_progress = Some(apply::progress_path(&result));
        m.step = None;
    });
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let outcome = apply::apply(&plan, &result);
        let (disks, elsewhere) = rpm_win::disks::read();
        let moves = unfinished_moves();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            with(|m| {
                m.moves = moves;
                m.busy = false;
                m.apply_progress = None;
                m.step = None;
                m.disks = disks;
                m.elsewhere = elsewhere;
                match outcome {
                    Ok(o) => {
                        // what completed operations reported, worded (a check's verdict)
                        let results: Vec<String> = plan.iter().enumerate().map(|(i, op)| o.notes.get(i).map(|n| text::op_result(op, n)).unwrap_or_default()).collect();
                        let entries = titles
                            .iter()
                            .enumerate()
                            .map(|(i, t)| apply::Entry {
                                title: t.clone(),
                                ok: if i < o.done { Some(true) } else if o.failed.as_ref().is_some_and(|f| f.0 == i) && !o.stale { Some(false) } else { None },
                                error: o.failed.as_ref().filter(|f| f.0 == i).map(|f| f.1.clone()).unwrap_or_default(),
                                note: results[i].clone(),
                            })
                            .collect();
                        if o.done > 0 || o.failed.is_some() {
                            apply::record(&mut m.history, apply::Session { at: update::now(), entries, log: o.log.clone(), tables: o.tables.clone() });
                        }
                        m.result = Some(match &o.failed {
                            None => (
                                TRAY_DONE,
                                lf!("طُبّقت {}", "Applied {}", text::ops_count(o.done)),
                                match results.iter().find(|r| !r.is_empty()) {
                                    Some(r) => r.clone(),
                                    None => l!("القائمة تعرض الأقراص كما هي الآن. التفاصيل في «السجل».", "The list shows the disks as they are now. Details are in History.").into(),
                                },
                            ),
                            Some((i, e)) if o.stale => (
                                TRAY_ERROR,
                                l!("لم يتغير شيء: الأقراص تغيّرت منذ قراءتها", "Nothing changed: the disks changed since they were read").into(),
                                lf!("العملية {}: {}", "Operation {}: {}", i + 1, e),
                            ),
                            Some((i, e)) => (
                                TRAY_ERROR,
                                lf!("توقف التطبيق عند العملية {} من {}", "Stopped at operation {} of {}", i + 1, plan.len()),
                                fsi(e),
                            ),
                        });
                        // What ran is done; what did not run stays in the plan if it still fits.
                        m.plan = plan[o.done.min(plan.len())..].to_vec();
                        if o.failed.is_some() && !o.stale {
                            m.plan.clear();
                        }
                    }
                    Err(e) => {
                        m.result = Some((TRAY_ERROR, l!("لم يُطبَّق شيء", "Nothing was applied").into(), e));
                    }
                }
                m.resimulate();
            });
            render(&ui);
        });
    });
}

// ------------------------------------------------------------------ space analysis

fn files_count(n: u64) -> String {
    crate::lang::count(n as usize, ["ملف واحد", "ملفان", "ملفات", "ملفًا"], ["file", "files"])
}

/// Drives that can be analysed: every volume with a letter.
fn space_volumes(m: &Model) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for d in &m.disks {
        for p in &d.partitions {
            let (Some(v), Some(l)) = (&p.volume, p.letter()) else { continue };
            if v.capacity == 0 {
                continue;
            }
            out.push((format!("{l}:\\"), text::part_name(p), lf!("{} مستخدمة من {}", "{} used of {}", size(v.used()), size(v.capacity))));
        }
    }
    out.sort();
    out
}

fn render_space(ui: &AppWindow, m: &Model) {
    let vols = space_volumes(m);
    ui.set_space_vols(model(vols.iter().map(|(k, l, s)| VolChip { key: k.clone().into(), label: l.clone().into(), sub: s.clone().into() }).collect()));
    ui.set_space_root(m.space_root.clone().into());
    ui.set_space_busy(m.space_progress.is_some());
    if let Some(p) = &m.space_progress {
        ui.set_space_progress(
            lf!("قُرئ {} حتى الآن · {}", "{} read so far · {}", files_count(p.files.load(Ordering::Relaxed)), size(p.bytes.load(Ordering::Relaxed))).into(),
        );
    }
    let scan = m.space.as_ref().filter(|s| s.path.to_string_lossy() == m.space_root);
    ui.set_space_ready(scan.is_some());
    let Some(scan) = scan else {
        ui.set_space_rows(model(vec![]));
        ui.set_space_files(model(vec![]));
        return;
    };
    let node = scan.node(&m.space_trail);
    let total = node.size.max(1);
    let mut rows: Vec<(u64, SpaceRow)> = node
        .dirs
        .iter()
        .enumerate()
        .map(|(i, d)| {
            (
                d.size,
                SpaceRow {
                    index: i as i32,
                    kind: 0,
                    name: fsi(&d.name).into(),
                    sub: files_count(d.files).into(),
                    size: size(d.size).into(),
                    share: d.size as f32 / total as f32,
                    can_open: !d.dirs.is_empty() || d.own_files > 0,
                },
            )
        })
        .collect();
    if node.own_files > 0 {
        rows.push((
            node.own,
            SpaceRow {
                index: -1,
                kind: 1,
                name: l!("ملفات في هذا المجلد", "Files in this folder").into(),
                sub: files_count(node.own_files).into(),
                size: size(node.own).into(),
                share: node.own as f32 / total as f32,
                can_open: false,
            },
        ));
    }
    if node.rest_count > 0 {
        rows.push((
            node.rest,
            SpaceRow {
                index: -1,
                kind: 2,
                name: crate::lang::count(node.rest_count as usize, ["مجلد أصغر", "مجلدان أصغر", "مجلدات أصغر", "مجلدًا أصغر"], ["smaller folder", "smaller folders"]).into(),
                sub: SharedString::new(),
                size: size(node.rest).into(),
                share: node.rest as f32 / total as f32,
                can_open: false,
            },
        ));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    ui.set_space_rows(model(rows.into_iter().map(|(_, r)| r).collect()));
    ui.set_space_where(fsi(&scan.path_of(&m.space_trail).display().to_string()).into());
    ui.set_space_can_up(!m.space_trail.is_empty());
    let mut summary = lf!("{} في {}", "{} in {}", size(node.size), files_count(node.files));
    if m.space_trail.is_empty() {
        summary.push_str(&lf!(" · قُرئت في {} ثانية", " · read in {} seconds", format!("{:.0}", scan.seconds.max(1.0))));
    }
    ui.set_space_summary(summary.into());
    // what was not counted: folders the user may not open, and Windows' own hidden files
    let used = m.disks.iter().flat_map(|d| &d.partitions).find(|p| p.letter().is_some_and(|l| format!("{l}:\\") == m.space_root)).and_then(|p| p.volume.as_ref()).map(|v| v.used());
    let mut note = String::new();
    if let Some(used) = used.filter(|&u| u > scan.root.size + GIB && m.space_trail.is_empty()) {
        note = lf!(
            "لم يُحسب {} من المساحة المستخدمة: ملفات النظام المحمية (مثل ملف الصفحات والسبات ونقاط الاستعادة) ومجلدات لا يُسمح بقراءتها ({}).",
            "{} of the used space wasn't counted: protected system files (like the page file, hibernation and restore points) and folders you may not open ({}).",
            size(used - scan.root.size),
            scan.denied
        );
    }
    if scan.cancelled {
        note = l!("أُوقفت القراءة قبل أن تكتمل، فالأرقام جزئية.", "Reading was stopped before it finished, so the figures are partial.").into();
    }
    ui.set_space_note(note.into());
    let files = scan
        .largest
        .iter()
        .take(20)
        .enumerate()
        .map(|(i, (sz, path))| SpaceFile {
            index: i as i32,
            name: fsi(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).into(),
            folder: fsi(&path.parent().map(|p| p.display().to_string()).unwrap_or_default()).into(),
            size: size(*sz).into(),
        })
        .collect();
    ui.set_space_files(model(files));
}

fn start_space(ui: &AppWindow) {
    let root = with(|m| {
        if m.space_progress.is_some() || m.space_root.is_empty() {
            return None;
        }
        let p = Arc::new(space::Progress::default());
        m.space_progress = Some(p.clone());
        m.space_trail.clear();
        Some((m.space_root.clone(), p))
    });
    let Some((root, progress)) = root else { return };
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let scan = space::scan(std::path::Path::new(&root), &progress);
        let _ = slint::invoke_from_event_loop(move || {
            with(|m| {
                m.space_progress = None;
                m.space_trail.clear();
                m.space = Some(scan);
            });
            if let Some(ui) = weak.upgrade() {
                render(&ui);
            }
        });
    });
}

// ------------------------------------------------------------------ tools

fn render_win11(ui: &AppWindow, m: &Model) {
    ui.set_win11_loading(m.win11_loading);
    let Some(w) = &m.win11 else {
        ui.set_win11_rows(model(vec![]));
        return;
    };
    let state = |ok: Option<bool>| match ok {
        Some(true) => 1,
        Some(false) => 2,
        None => 0,
    };
    let unknown = || l!("تعذّرت معرفته", "Couldn't tell").to_string();
    let system_size = m.disks.iter().find(|d| d.partitions.iter().any(|p| p.is_windows())).map(|d| d.size);
    let rows = vec![
        CheckRow {
            label: l!("المعالج (تقدير من اسمه)", "Processor (estimated from its name)").into(),
            value: (if w.cpu.is_empty() { unknown() } else { fsi(&w.cpu) }).into(),
            state: state(w.cpu_supported),
        },
        CheckRow {
            label: l!("الأنوية والسرعة", "Cores and speed").into(),
            value: match w.mhz {
                Some(mhz) => lf!("{} · {} ميغاهرتز", "{} · {} MHz", crate::lang::count(w.cores, ["نواة واحدة", "نواتان", "أنوية", "نواة"], ["core", "cores"]), mhz),
                None => crate::lang::count(w.cores, ["نواة واحدة", "نواتان", "أنوية", "نواة"], ["core", "cores"]),
            }
            .into(),
            state: state(Some(w.cores >= 2 && w.mhz.is_none_or(|m| m >= 1000))),
        },
        CheckRow {
            label: l!("تعليمات SSE4.2 وPOPCNT", "SSE4.2 and POPCNT instructions").into(),
            value: if w.instructions { l!("موجودة", "Present") } else { l!("غير موجودة: لا يعمل Windows 11 24H2", "Missing: Windows 11 24H2 won't run") }.into(),
            state: state(Some(w.instructions)),
        },
        CheckRow { label: l!("الذاكرة", "Memory").into(), value: size(w.ram).into(), state: state((w.ram > 0).then_some(w.ram >= 4 * GIB)) },
        CheckRow {
            label: l!("قرص النظام", "System disk").into(),
            value: system_size.map(size).unwrap_or_else(unknown).into(),
            state: state(system_size.map(|s| s >= 64_000_000_000)),
        },
        CheckRow {
            label: l!("البرنامج الثابت", "Firmware").into(),
            value: match w.uefi {
                Some(true) => "UEFI".into(),
                Some(false) => l!("BIOS قديم (Legacy)", "Legacy BIOS").to_string(),
                None => unknown(),
            }
            .into(),
            state: state(w.uefi),
        },
        CheckRow {
            label: l!("الإقلاع الآمن", "Secure Boot").into(),
            value: match w.secure_boot {
                Some(true) => l!("مفعّل", "On").to_string(),
                Some(false) if w.uefi == Some(true) => l!("غير مفعّل (يُفعَّل من إعدادات UEFI)", "Off (turn it on in the UEFI settings)").into(),
                Some(false) => l!("غير متاح", "Not available").into(),
                None => unknown(),
            }
            .into(),
            state: match (w.secure_boot, w.uefi) {
                (Some(true), _) => 1,
                (Some(false), Some(true)) => 3,
                (Some(false), _) => 2,
                _ => 0,
            },
        },
        CheckRow {
            label: "TPM".into(),
            value: match w.tpm {
                Some(2) => "TPM 2.0".to_string(),
                Some(1) => l!("TPM 1.2 (يلزم 2.0)", "TPM 1.2 (2.0 is required)").into(),
                Some(_) => l!("غير موجود أو معطّل في إعدادات UEFI", "Not found, or turned off in the UEFI settings").into(),
                None => unknown(),
            }
            .into(),
            state: state(w.tpm.map(|v| v == 2)),
        },
    ];
    let failed = rows.iter().filter(|r| r.state == 2).count();
    let unsure = rows.iter().filter(|r| r.state == 0 || r.state == 3).count();
    let (title, tone) = if failed > 0 {
        (lf!("لا يلبي هذا الجهاز {} من متطلبات Windows 11", "This PC misses {} of Windows 11's requirements", crate::lang::count(failed, ["بندًا واحدًا", "بندين", "بنود", "بندًا"], ["item", "items"])), 3)
    } else if unsure > 0 {
        (l!("يلبي هذا الجهاز المتطلبات، مع بنود تحتاج إلى نظرة", "This PC meets the requirements, with items worth a look").to_string(), 2)
    } else {
        (l!("يلبي هذا الجهاز متطلبات Windows 11", "This PC meets Windows 11's requirements").to_string(), 1)
    };
    ui.set_win11_title(title.into());
    ui.set_win11_sub(lf!("يعمل الآن بـ {} (الإصدار {})", "Now running {} (build {})", fsi(&w.os), w.build).into());
    ui.set_win11_tone(tone);
    ui.set_win11_rows(model(rows));
}

fn load_win11(ui: &AppWindow) {
    if with(|m| std::mem::replace(&mut m.win11_loading, true)) {
        return;
    }
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let w = rpm_win::win11::read();
        let _ = slint::invoke_from_event_loop(move || {
            with(|m| {
                m.win11 = Some(w);
                m.win11_loading = false;
            });
            if let Some(ui) = weak.upgrade() {
                render(&ui);
            }
        });
    });
}

fn duration_text(secs: u64) -> String {
    let (h, mi) = (secs / 3600, secs % 3600 / 60);
    let hours = || crate::lang::count(h as usize, ["ساعة", "ساعتان", "ساعات", "ساعة"], ["hour", "hours"]);
    if h > 0 && mi == 0 {
        hours()
    } else if h > 0 {
        lf!("{} و{}", "{} {}", hours(), crate::lang::count(mi as usize, ["دقيقة", "دقيقتان", "دقائق", "دقيقة"], ["min", "min"]))
    } else if mi > 0 {
        crate::lang::count(mi as usize, ["دقيقة", "دقيقتان", "دقائق", "دقيقة"], ["minute", "minutes"])
    } else {
        l!("أقل من دقيقة", "under a minute").into()
    }
}

// surface states (see the tools page in app.slint)
const SURFACE_IDLE: i32 = 0;
const SURFACE_RUNNING: i32 = 1;
const SURFACE_DONE: i32 = 2;
const SURFACE_STOPPED: i32 = 3;
const SURFACE_FAILED: i32 = 4;
const MAP_ROWS: usize = 12;
const MAP_COLS: usize = 64;

fn render_surface(ui: &AppWindow, m: &Model) {
    let disks: Vec<VolChip> = m
        .disks
        .iter()
        .map(|d| VolChip { key: d.number.to_string().into(), label: lf!("القرص {}", "Disk {}", d.number).into(), sub: format!("{} · {}", fsi(&d.model), size(d.size)).into() })
        .collect();
    ui.set_surface_disks(model(disks));
    ui.set_surface_disk(m.surface_disk.map(|d| d.to_string()).unwrap_or_default().into());
    let r = m.surface.as_ref().filter(|r| Some(r.disk) == m.surface_disk);
    let state = match (r, m.surface_job.is_some()) {
        (_, true) => SURFACE_RUNNING,
        (Some(r), false) if r.error.is_some() => SURFACE_FAILED,
        (Some(r), false) if r.finished => SURFACE_DONE,
        (Some(_), false) => SURFACE_STOPPED,
        (None, false) => SURFACE_IDLE,
    };
    ui.set_surface_state(state);
    let Some(r) = r else {
        ui.set_surface_progress(0.0);
        ui.set_surface_title(SharedString::new());
        ui.set_surface_detail(SharedString::new());
        ui.set_surface_map(model(vec![]));
        ui.set_surface_bad(model(vec![]));
        return;
    };
    let frac = if r.total == 0 { 0.0 } else { r.done as f64 / r.total as f64 };
    ui.set_surface_progress(frac as f32);
    let title = match state {
        SURFACE_DONE if r.bad.is_empty() => l!("اكتمل الفحص: كل القطاعات تُقرأ", "Test complete: every sector reads").to_string(),
        SURFACE_DONE => lf!("اكتمل الفحص: {} لا تُقرأ", "Test complete: {} unreadable", size(r.bad_bytes)),
        SURFACE_STOPPED => lf!("أُوقف الفحص عند {}٪", "Test stopped at {}%", (frac * 100.0) as u32),
        SURFACE_FAILED => lf!("تعذّر الفحص: {}", "The test couldn't run: {}", fsi(r.error.as_deref().unwrap_or_default())),
        _ if r.total == 0 => l!("بانتظار إذن المسؤول…", "Waiting for administrator permission…").into(),
        _ => lf!("جارٍ الفحص: {}٪", "Testing: {}%", format!("{:.1}", frac * 100.0)),
    };
    let speed = r.speed();
    let mut detail = lf!("قُرئ {} من {}", "{} of {} read", size(r.done), size(r.total));
    if speed > 0 {
        detail.push_str(&lf!(" · {} في الثانية", " · {} per second", size(speed)));
        if state == SURFACE_RUNNING {
            detail.push_str(&lf!(" · المتبقي نحو {}", " · about {} left", duration_text(r.total.saturating_sub(r.done) / speed)));
        } else {
            detail.push_str(&lf!(" · استغرق {}", " · took {}", duration_text(r.elapsed_ms / 1000)));
        }
    }
    if !r.bad.is_empty() {
        detail.push_str(" · ");
        detail.push_str(&crate::lang::count(r.bad.len(), ["منطقة تالفة واحدة", "منطقتان تالفتان", "مناطق تالفة", "منطقة تالفة"], ["bad area", "bad areas"]));
    }
    ui.set_surface_title(title.into());
    ui.set_surface_detail(detail.into());
    // The map: each cell is a stretch of the disk. 0 not read yet, 1 read, 2 has bad sectors, 3 reading now.
    let n = MAP_ROWS * MAP_COLS;
    let mut cells = vec![0i32; n];
    if r.total > 0 {
        let cell_of = |o: u64| ((o as u128 * n as u128 / r.total as u128) as usize).min(n - 1);
        let done_cells = (r.done as u128 * n as u128 / r.total as u128) as usize;
        for c in cells.iter_mut().take(done_cells.min(n)) {
            *c = 1;
        }
        if state == SURFACE_RUNNING && done_cells < n {
            cells[done_cells] = 3;
        }
        for &(o, l) in &r.bad {
            for c in &mut cells[cell_of(o)..=cell_of(o + l.saturating_sub(1))] {
                *c = 2;
            }
        }
    }
    let rows = cells.chunks(MAP_COLS).map(|c| {
        let mut c = c.to_vec();
        if !crate::lang::en() {
            c.reverse();
        }
        CellRow { cells: model(c) }
    });
    ui.set_surface_map(model(rows.collect()));
    let bad = r
        .bad
        .iter()
        .take(50)
        .map(|&(o, l)| SharedString::from(lf!("عند {} · {}", "At {} · {}", size(o), size(l))))
        .collect();
    ui.set_surface_bad(model(bad));
}

fn start_surface(ui: &AppWindow) {
    let Some(disk) = with(|m| if m.surface_job.is_some() { None } else { m.surface_disk }) else { return };
    match surface::start(disk) {
        Ok(job) => with(|m| {
            m.surface = surface::read(&job.path);
            m.surface_job = Some(job);
        }),
        Err(e) => with(|m| m.surface = Some(rpm_win::surface::Report { disk, error: Some(e), ..Default::default() })),
    }
    render(ui);
}

fn render_recover(ui: &AppWindow, m: &Model) {
    let disks: Vec<VolChip> = m
        .disks
        .iter()
        .map(|d| VolChip { key: d.number.to_string().into(), label: lf!("القرص {}", "Disk {}", d.number).into(), sub: format!("{} · {}", fsi(&d.model), size(d.size)).into() })
        .collect();
    ui.set_recover_disks(model(disks));
    ui.set_recover_disk(m.recover_disk.map(|d| d.to_string()).unwrap_or_default().into());
    ui.set_recover_deep(m.recover_deep);
    let r = m.recover.as_ref().filter(|r| Some(r.disk) == m.recover_disk);
    let state = match (r, m.recover_job.is_some()) {
        (_, true) => SURFACE_RUNNING,
        (Some(r), false) if r.error.is_some() => SURFACE_FAILED,
        (Some(r), false) if r.finished => SURFACE_DONE,
        (Some(_), false) => SURFACE_STOPPED,
        (None, false) => SURFACE_IDLE,
    };
    ui.set_recover_state(state);
    let Some(r) = r else {
        ui.set_recover_progress(0.0);
        ui.set_recover_title(SharedString::new());
        ui.set_recover_detail(SharedString::new());
        ui.set_recover_found(model(vec![]));
        return;
    };
    let frac = if r.total == 0 { 0.0 } else { r.done.min(r.total) as f64 / r.total as f64 };
    ui.set_recover_progress(if state == SURFACE_DONE { 1.0 } else { frac as f32 });
    // still lost: not back on the disk, nor in the plan
    let view = m.view_disk(r.disk);
    let lost: Vec<(usize, &rpm_win::recover::Found)> = r
        .found
        .iter()
        .enumerate()
        .filter(|(_, f)| !view.is_some_and(|d| d.partitions.iter().any(|p| p.offset < f.offset + f.size && f.offset < p.offset + p.size)))
        .collect();
    let count = crate::lang::count(lost.len(), ["قسم مفقود واحد", "قسمان مفقودان", "أقسام مفقودة", "قسمًا مفقودًا"], ["lost partition", "lost partitions"]);
    let title = match state {
        SURFACE_DONE if lost.is_empty() && !r.deep => l!("لم يُعثر على أقسام مفقودة. جرّب البحث العميق.", "No lost partitions found. Try the deep search.").to_string(),
        SURFACE_DONE if lost.is_empty() => l!("لم يُعثر على أقسام مفقودة", "No lost partitions found").to_string(),
        SURFACE_DONE => lf!("وُجد {}", "Found {}", count),
        SURFACE_STOPPED => lf!("أُوقف البحث عند {}٪", "Search stopped at {}%", (frac * 100.0) as u32),
        SURFACE_FAILED => lf!("تعذّر البحث: {}", "The search couldn't run: {}", fsi(r.error.as_deref().unwrap_or_default())),
        _ if r.total == 0 && r.done == 0 => l!("بانتظار إذن المسؤول…", "Waiting for administrator permission…").into(),
        _ => lf!("جارٍ البحث: {}٪", "Searching: {}%", (frac * 100.0) as u32),
    };
    let mut detail = if r.total == 0 && state != SURFACE_RUNNING {
        l!("لا مساحة غير مخصصة على هذا القرص يُبحث فيها.", "This disk has no unallocated space to search.").to_string()
    } else {
        lf!("فُحصت {} من {} غير مخصصة", "{} of {} unallocated space searched", size(r.done.min(r.total)), size(r.total))
    };
    if state != SURFACE_RUNNING && r.elapsed_ms > 0 {
        detail.push_str(&lf!(" · استغرق {}", " · took {}", duration_text(r.elapsed_ms / 1000)));
    }
    ui.set_recover_title(title.into());
    ui.set_recover_detail(detail.into());
    let rows = lost
        .into_iter()
        .map(|(i, f)| {
            let mut t = lf!("{} بنظام {}", "{} {}", size(f.size), ltr(f.fs.ps_name()));
            if !f.label.is_empty() {
                t.push_str(&format!(" · «{}»", fsi(&f.label)));
            }
            let mut sub = lf!("على القرص {} عند {}", "On disk {} at {}", r.disk, size(f.offset));
            if f.from_backup {
                sub.push_str(l!(" · وُجد بنسخته الاحتياطية", " · found by its backup copy"));
            }
            FoundRow { index: i as i32, title: t.into(), sub: sub.into() }
        })
        .collect();
    ui.set_recover_found(model(rows));
}

fn start_recover(ui: &AppWindow) {
    let Some((disk, deep)) = with(|m| if m.recover_job.is_some() { None } else { m.recover_disk.map(|d| (d, m.recover_deep)) }) else { return };
    match recover::start(disk, deep) {
        Ok(job) => with(|m| {
            m.recover = recover::read(&job.path);
            m.recover_job = Some(job);
        }),
        Err(e) => with(|m| m.recover = Some(rpm_win::recover::Report { disk, deep, error: Some(e), ..Default::default() })),
    }
    render(ui);
}

/// Every half second: progress of a space analysis, a surface test, a search for lost
/// partitions, and of a plan being applied.
fn tick(ui: &AppWindow) {
    apply_high_contrast(ui);
    let changed = with(|m| {
        let mut changed = m.space_progress.is_some() && m.page == "space";
        if let Some(job) = &m.recover_job
            && let Some(r) = recover::read(&job.path) {
                let over = r.finished || r.cancelled || r.error.is_some();
                m.recover = Some(r);
                if over {
                    recover::tidy(job);
                    m.recover_job = None;
                }
                changed = true;
            }
        if m.busy
            && let Some(p) = &m.apply_progress {
                let s = apply::read_progress(p);
                if s.is_some() && s != m.step {
                    m.step = s;
                    changed = true;
                }
            }
        if let Some(job) = &m.usb_job
            && let Some(r) = crate::usb::read(&job.path) {
                let over = r.finished || r.error.is_some();
                m.usb = Some(r);
                if over {
                    crate::usb::tidy(job);
                    m.usb_job = None;
                    m.usb_done = true;
                }
                changed = true;
            }
        if let Some(o) = m.open_image.as_mut().filter(|o| o.state.is_none())
            && let Some(s) = crate::mount::read(&crate::mount::state_path()) {
                if let Some(c) = s.letters.chars().next() {
                    rpm_win::system::show_in_explorer(std::path::Path::new(&format!("{c}:\\")));
                }
                o.state = Some(s);
                changed = true;
            }
        if m.page == "tools" {
            m.backup_ticks += 1;
            if m.backup_ticks % 4 == 0 && reload_backups(m) {
                changed = true;
            }
        }
        if let Some(job) = &m.surface_job
            && let Some(r) = surface::read(&job.path) {
                let over = r.finished || r.cancelled || r.error.is_some();
                m.surface = Some(r);
                if over {
                    surface::tidy(job);
                    m.surface_job = None;
                }
                changed = true;
            }
        changed
    });
    if changed {
        with(|m| {
            render_space(ui, m);
            render_surface(ui, m);
            render_recover(ui, m);
            render_backups(ui, m);
            render_usb(ui, m);
            render_tray(ui, m);
        });
    }
    // the USB drive changed: read the disks again
    if with(|m| std::mem::take(&mut m.usb_done)) {
        reload(ui);
    }
}

// ------------------------------------------------------------------ updates

fn check_update(ui: &AppWindow, then_install: bool) {
    if with(|m| m.updates.busy()) {
        return;
    }
    with(|m| {
        m.updates.phase = Phase::Checking;
        m.updates.then_install = then_install;
    });
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r = update::check();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let install = with(|m| {
                m.updates.settings.last_check = update::now();
                m.updates.settings.save();
                match r {
                    Ok(Some(offer)) => {
                        m.updates.offer = Some(offer);
                        m.updates.phase = Phase::Available;
                        m.updates.then_install
                    }
                    Ok(None) => {
                        m.updates.phase = Phase::Current;
                        false
                    }
                    Err(e) => {
                        m.updates.phase = Phase::Failed(e);
                        false
                    }
                }
            });
            render(&ui);
            if install {
                install_update(&ui);
            }
        });
    });
}

fn install_update(ui: &AppWindow) {
    let offer = with(|m| {
        if m.updates.busy() {
            return None;
        }
        let o = m.updates.offer.clone()?;
        m.updates.cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        m.updates.phase = Phase::Downloading(0, o.manifest.file.size);
        Some((o, m.updates.cancel.clone()))
    });
    let Some((offer, cancel)) = offer else { return };
    render(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let set = |weak: &slint::Weak<AppWindow>, phase: Phase| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                with(|m| m.updates.phase = phase);
                if let Some(ui) = weak.upgrade() {
                    render(&ui);
                }
            });
        };
        let total = offer.manifest.file.size;
        let mut last = std::time::Instant::now();
        let r = update::download(&offer, &mut |done, _| {
            if last.elapsed().as_millis() > 150 {
                last = std::time::Instant::now();
                set(&weak, Phase::Downloading(done, total));
            }
            !cancel.load(std::sync::atomic::Ordering::Relaxed)
        });
        match r {
            Ok(data) => {
                set(&weak, Phase::Installing);
                match update::install(&offer, &data) {
                    Ok(()) => set(&weak, Phase::Installed),
                    Err(e) => set(&weak, Phase::Failed(e)),
                }
            }
            Err(e) => set(&weak, Phase::Failed(e)),
        }
    });
}

// ------------------------------------------------------------------ window

fn theme_path() -> std::path::PathBuf {
    crate::data_dir().join("theme")
}

fn rgb(c: u32) -> slint::Color {
    slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Follow the user's Windows accent, unless it is amber/yellow: that hue means "waiting" here.
fn apply_accent(ui: &AppWindow) {
    let Some(p) = rpm_win::system::accent_palette() else { return };
    let base = rgb(p[3]);
    let (r, g, b) = (base.red() as f32 / 255.0, base.green() as f32 / 255.0, base.blue() as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let sat = if max == 0.0 { 0.0 } else { (max - min) / max };
    let hue = if max == min {
        0.0
    } else if max == r {
        60.0 * (((g - b) / (max - min)).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / (max - min) + 2.0)
    } else {
        60.0 * ((r - g) / (max - min) + 4.0)
    };
    if sat > 0.3 && (20.0..=70.0).contains(&hue) {
        return;
    }
    let theme = ui.global::<Theme>();
    theme.set_accent_light(rgb(p[4]));
    theme.set_accent_dark(rgb(p[1]));
}

/// Follow Windows' high contrast setting: on, every colour comes from the user's contrast theme.
fn apply_high_contrast(ui: &AppWindow) {
    set_high_contrast(ui, rpm_win::system::high_contrast());
    let still = !rpm_win::system::animations_on();
    if ui.global::<Theme>().get_still() != still {
        ui.global::<Theme>().set_still(still);
    }
}

fn set_high_contrast(ui: &AppWindow, colors: Option<[u32; 8]>) {
    let theme = ui.global::<Theme>();
    let Some([window, text, highlight, highlight_text, gray, link, button, button_text]) = colors else {
        if theme.get_hc() {
            theme.set_hc(false);
        }
        return;
    };
    theme.set_hc_window(rgb(window));
    theme.set_hc_text(rgb(text));
    theme.set_hc_highlight(rgb(highlight));
    theme.set_hc_highlight_text(rgb(highlight_text));
    theme.set_hc_gray(rgb(gray));
    theme.set_hc_link(rgb(link));
    theme.set_hc_button(rgb(button));
    theme.set_hc_button_text(rgb(button_text));
    if !theme.get_hc() {
        theme.set_hc(true);
    }
}

fn window_handle(ui: &AppWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    ui.window()
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        })
        .flatten()
}

fn style_title_bar(ui: &AppWindow, dark: bool) {
    if let Some(h) = window_handle(ui) {
        if dark {
            rpm_win::system::style_title_bar(h, true, 0x202020, 0xffffff, 0x3a3a3a);
        } else {
            rpm_win::system::style_title_bar(h, false, 0xf3f3f3, 0x1a1a1a, 0xcfcfcf);
        }
    }
}

fn build() -> Option<AppWindow> {
    let elevated = rpm_win::system::is_elevated();
    MODEL.with(|m| {
        *m.borrow_mut() = Some(Model {
            disks: Vec::new(),
            elsewhere: BTreeSet::new(),
            plan: Vec::new(),
            view: Vec::new(),
            page: "disks".into(),
            selected: String::new(),
            loading: true,
            busy: false,
            result: None,
            health: None,
            health_loading: false,
            health_alerts: Vec::new(),
            health_base: None,
            backups: crate::backup::load_jobs(&crate::backup::store()),
            backup_runs: crate::backup::load_runs(&crate::backup::store()),
            backup_sources: Vec::new(),
            backup_note: String::new(),
            backup_saving: false,
            backup_ticks: 0,
            open_image: None,
            usb_iso: None,
            usb_disk: None,
            usb_armed: false,
            usb_job: None,
            usb: None,
            usb_done: false,
            history: apply::load_history(),
            moves: unfinished_moves(),
            updates: update::Updates::new(),
            dialog: None,
            elevated,
            space: None,
            space_root: String::new(),
            space_trail: Vec::new(),
            space_progress: None,
            win11: None,
            win11_loading: false,
            surface_disk: None,
            surface_job: None,
            surface: None,
            recover_disk: None,
            recover_deep: false,
            recover_job: None,
            recover: None,
            apply_progress: None,
            step: None,
        })
    });
    let ui = AppWindow::new().ok()?;
    ui.global::<Theme>().set_icon_font(rpm_win::system::icon_font().into());
    apply_high_contrast(&ui);
    ui.global::<L>().set_en(crate::lang::en());
    apply_accent(&ui);
    match std::fs::read_to_string(theme_path()).map(|s| s.trim().to_string()).as_deref() {
        Ok("dark") => ui.invoke_set_dark(true),
        Ok("light") => ui.invoke_set_dark(false),
        _ => ui.invoke_set_dark(rpm_win::system::prefers_dark()),
    }

    let w = ui.as_weak();
    ui.on_select_page(move |p| {
        let Some(ui) = w.upgrade() else { return };
        let (first_health, first_tools) = with(|m| {
            m.page = p.to_string();
            if p == "space" && m.space_root.is_empty() {
                // start on the drive Windows runs from
                m.space_root = space_volumes(m).into_iter().map(|v| v.0).find(|k| k.starts_with('C')).unwrap_or_default();
            }
            if p == "tools" && m.surface_disk.is_none() {
                m.surface_disk = m.disks.first().map(|d| d.number);
            }
            if p == "tools" && m.recover_disk.is_none() {
                // the first disk with unallocated space, where something may have been lost
                m.recover_disk = m.disks.iter().find(|d| layout::free_total(d) > 0).or(m.disks.first()).map(|d| d.number);
            }
            (p == "health" && m.health.is_none(), p == "tools" && m.win11.is_none())
        });
        render(&ui);
        if first_health {
            load_health(&ui);
        }
        if first_tools {
            load_win11(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_select(move |k| {
        with(|m| m.selected = k.to_string());
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_action(move |a, k| {
        let Some(ui) = w.upgrade() else { return };
        if a == "image" {
            if let Some((disk, false, offset)) = parse_key(&k)
                && let Some(at) = with(|m| m.view_disk(disk).and_then(|d| d.by_offset(offset)).map(|p| Target { disk, offset, size: p.size }))
            {
                open_save_image(&ui, disk, Some(at));
            }
            return;
        }
        open_dialog(&ui, &a, &k);
    });
    let w = ui.as_weak();
    ui.on_restore_image(move || {
        if let Some(ui) = w.upgrade() {
            open_restore_image(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_usb_pick_iso(move || {
        let weak = w.clone();
        let title = l!("ملف ISO لـ Windows", "A Windows ISO file").to_string();
        std::thread::spawn(move || {
            let picked = rpm_win::system::pick_iso(&title);
            let _ = slint::invoke_from_event_loop(move || {
                let (Some(ui), Some(p)) = (weak.upgrade(), picked) else { return };
                with(|m| {
                    m.usb_iso = Some(p);
                    m.usb_armed = false;
                    m.usb = None;
                });
                render(&ui);
            });
        });
    });
    let w = ui.as_weak();
    ui.on_usb_pick(move |k| {
        with(|m| {
            if m.usb_job.is_none() {
                m.usb_disk = k.parse().ok();
                m.usb_armed = false;
                m.usb = None;
            }
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_usb_disarm(move || {
        with(|m| m.usb_armed = false);
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_usb_start(move || {
        let Some(ui) = w.upgrade() else { return };
        with(|m| {
            if m.usb_job.is_some() {
                return;
            }
            let Some(d) = m.usb_disk.and_then(|n| crate::usb::targets(&m.disks).into_iter().find(|d| d.number == n).cloned()) else { return };
            let Some(iso) = m.usb_iso.clone() else { return };
            if !m.usb_armed {
                // the first click only says what will be erased
                m.usb_armed = true;
                return;
            }
            m.usb_armed = false;
            match crate::usb::start(d.number, d.size, &iso) {
                Ok(job) => {
                    m.usb_job = Some(job);
                    m.usb = None;
                }
                Err(e) => m.usb = Some(crate::usb::Report { disk: d.number, error: Some(e), ..Default::default() }),
            }
        });
        render(&ui);
    });
    let w = ui.as_weak();
    ui.on_backup_add(move || {
        if let Some(ui) = w.upgrade() {
            open_backup(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_backup_changed(move || {
        if let Some(ui) = w.upgrade() {
            check_backup(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_backup_browse(move || {
        let weak = w.clone();
        let title = l!("أين تُحفظ صور النسخ الاحتياطي", "Where backup images go").to_string();
        std::thread::spawn(move || {
            let picked = rpm_win::system::pick_folder(&title);
            let _ = slint::invoke_from_event_loop(move || {
                if let (Some(ui), Some(p)) = (weak.upgrade(), picked) {
                    ui.set_bk_folder(p.display().to_string().into());
                    check_backup(&ui);
                }
            });
        });
    });
    let w = ui.as_weak();
    ui.on_backup_save(move || {
        let Some(ui) = w.upgrade() else { return };
        let Ok(job) = backup_job(&ui) else { return };
        let password = (!job.user.is_empty()).then(|| (job.id.clone(), ui.get_bk_password().to_string()));
        let mut jobs = with(|m| m.backups.clone());
        jobs.push(job);
        save_backups(&ui, jobs, password, true);
    });
    let w = ui.as_weak();
    ui.on_backup_remove(move |id| {
        let Some(ui) = w.upgrade() else { return };
        let jobs: Vec<_> = with(|m| m.backups.iter().filter(|j| j.id != id.as_str()).cloned().collect());
        save_backups(&ui, jobs, None, false);
    });
    let w = ui.as_weak();
    ui.on_backup_run(move |id| {
        let Some(ui) = w.upgrade() else { return };
        with(|m| {
            m.backup_note = match crate::backup::run_now(&id) {
                Ok(()) => l!("بدأ النسخ الاحتياطي. تظهر نتيجته هنا حين ينتهي.", "The backup started. Its result shows here when it ends.").into(),
                Err(e) => fsi(&e),
            };
        });
        render(&ui);
    });
    let w = ui.as_weak();
    ui.on_backup_open(move |id| {
        let Some(job) = with(|m| m.backups.iter().find(|j| j.id == id.as_str()).cloned()) else { return };
        let weak = w.clone();
        let title = l!("اختر صورة لفتح ملفاتها", "Choose an image to open its files").to_string();
        std::thread::spawn(move || {
            let Some(path) = rpm_win::system::pick_image_in(&title, std::path::Path::new(&format!("{}\\", job.folder.trim_end_matches('\\')))) else { return };
            let image = path.display().to_string();
            let name = text::file_name(&image).to_string();
            let _ = slint::invoke_from_event_loop({
                let weak = weak.clone();
                move || {
                    with(|m| m.open_image = Some(OpenImage { name, state: None }));
                    if let Some(ui) = weak.upgrade() {
                        render(&ui);
                    }
                }
            });
            // until it is closed
            let r = crate::mount::open(&image, Some(&job.id));
            let _ = slint::invoke_from_event_loop(move || {
                with(|m| {
                    let failed = m.open_image.as_ref().and_then(|o| o.state.as_ref()).map(|s| s.error.clone()).filter(|e| !e.is_empty());
                    m.open_image = None;
                    if let Some(e) = r.err().or(failed) {
                        m.backup_note = lf!("لم تُفتح الصورة: {}", "The image wasn't opened: {}", fsi(&e));
                    }
                });
                if let Some(ui) = weak.upgrade() {
                    render(&ui);
                }
            });
        });
    });
    ui.on_open_image_show(move || {
        if let Some(c) = with(|m| m.open_image.as_ref().and_then(|o| o.state.as_ref()).and_then(|s| s.letters.chars().next())) {
            rpm_win::system::show_in_explorer(std::path::Path::new(&format!("{c}:\\")));
        }
    });
    ui.on_open_image_close(crate::mount::close);
    let w = ui.as_weak();
    ui.on_disk_action(move |a, n| {
        let Some(ui) = w.upgrade() else { return };
        match a.as_str() {
            "convert-style" => open_convert_style(&ui, n as u32),
            "clone" => open_clone(&ui, n as u32),
            "image" => open_save_image(&ui, n as u32, None),
            "erase" => open_erase(&ui, n as u32),
            "surface" => {
                with(|m| {
                    m.page = "tools".into();
                    if m.surface_job.is_none() {
                        m.surface_disk = Some(n as u32);
                    }
                });
                let first = with(|m| m.win11.is_none());
                render(&ui);
                if first {
                    load_win11(&ui);
                }
            }
            _ => {}
        }
    });
    // space analysis
    let w = ui.as_weak();
    ui.on_space_pick(move |k| {
        with(|m| {
            if m.space_progress.is_none() {
                m.space_root = k.to_string();
                m.space_trail.clear();
            }
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_space_scan(move || {
        if let Some(ui) = w.upgrade() {
            start_space(&ui);
        }
    });
    ui.on_space_cancel(|| {
        with(|m| {
            if let Some(p) = &m.space_progress {
                p.cancel.store(true, Ordering::Relaxed);
            }
        })
    });
    let w = ui.as_weak();
    ui.on_space_open(move |i| {
        with(|m| {
            let ok = m.space.as_ref().is_some_and(|s| s.node(&m.space_trail).dirs.get(i as usize).is_some());
            if ok {
                m.space_trail.push(i as usize);
            }
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_space_up(move || {
        with(|m| {
            m.space_trail.pop();
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    ui.on_space_show_folder(|| {
        if let Some(p) = with(|m| m.space.as_ref().map(|s| s.path_of(&m.space_trail))) {
            rpm_win::system::show_in_explorer(&p);
        }
    });
    ui.on_space_show_file(|i| {
        if let Some(p) = with(|m| m.space.as_ref().and_then(|s| s.largest.get(i as usize)).map(|f| f.1.clone())) {
            rpm_win::system::show_in_explorer(&p);
        }
    });
    // tools
    let w = ui.as_weak();
    ui.on_recheck_win11(move || {
        if let Some(ui) = w.upgrade() {
            load_win11(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_surface_pick(move |k| {
        with(|m| {
            if m.surface_job.is_none() {
                m.surface_disk = k.parse().ok();
            }
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_surface_start(move || {
        if let Some(ui) = w.upgrade() {
            start_surface(&ui);
        }
    });
    ui.on_surface_stop(|| {
        with(|m| {
            if let Some(job) = &m.surface_job {
                surface::stop(job);
            }
        })
    });
    let w = ui.as_weak();
    ui.on_recover_pick(move |k| {
        with(|m| {
            if m.recover_job.is_none() {
                m.recover_disk = k.parse().ok();
            }
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_recover_mode(move |deep| {
        with(|m| m.recover_deep = deep);
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_recover_start(move || {
        if let Some(ui) = w.upgrade() {
            start_recover(&ui);
        }
    });
    ui.on_recover_stop(|| {
        with(|m| {
            if let Some(job) = &m.recover_job {
                recover::stop(job);
            }
        })
    });
    let w = ui.as_weak();
    ui.on_recover_restore(move |i| {
        if let Some(ui) = w.upgrade() {
            open_recover(&ui, i.max(0) as usize);
        }
    });
    ui.on_history_log(|i| {
        let name = with(|m| m.history.get(i.max(0) as usize).map(|s| s.log.clone())).unwrap_or_default();
        if let Some(p) = apply::log_path(&name) {
            rpm_win::system::show_in_explorer(&p);
        }
    });
    let w = ui.as_weak();
    ui.on_history_restore(move |name| {
        if let Some(ui) = w.upgrade() {
            open_restore_table(&ui, &name);
        }
    });
    let w = ui.as_weak();
    ui.on_repair_boot(move || {
        if let Some(ui) = w.upgrade() {
            open_repair_boot(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_initialize(move |n| {
        if let Some(ui) = w.upgrade() {
            open_initialize(&ui, n as u32);
        }
    });
    let w = ui.as_weak();
    ui.on_refresh(move || {
        if let Some(ui) = w.upgrade() {
            reload(&ui);
        }
    });
    ui.on_open_diskmgmt(rpm_win::system::open_disk_management);
    let w = ui.as_weak();
    ui.on_apply(move || {
        if let Some(ui) = w.upgrade() {
            apply_plan(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_discard(move || {
        with(|m| {
            m.plan.clear();
            m.result = None;
            m.resimulate();
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_remove_op(move |i| {
        let Some(ui) = w.upgrade() else { return };
        let dropped = with(|m| {
            if (i as usize) < m.plan.len() {
                m.plan.remove(i as usize);
            }
            m.result = None;
            m.resimulate()
        });
        if dropped > 0 {
            with(|m| {
                m.result = Some((
                    TRAY_ERROR,
                    lf!("أُزيلت معها {}", "{} removed with it", text::ops_count(dropped)),
                    l!("كانت تعتمد على العملية التي أزلتها.", "They depended on the operation you removed.").into(),
                ))
            });
        }
        if with(|m| m.plan.is_empty()) {
            ui.set_show_review(false);
        }
        render(&ui);
    });
    let w = ui.as_weak();
    ui.on_resume_move(move || {
        if let Some(ui) = w.upgrade() {
            open_resume_move(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_dismiss(move || {
        with(|m| m.result = None);
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_language_changed(move |en| {
        let Some(ui) = w.upgrade() else { return };
        crate::lang::set(en);
        ui.global::<L>().set_en(en);
        render(&ui);
    });
    let w = ui.as_weak();
    ui.on_theme_changed(move |was_dark| {
        let _ = std::fs::create_dir_all(crate::data_dir());
        let _ = std::fs::write(theme_path(), if was_dark { "light" } else { "dark" });
        if let Some(ui) = w.upgrade() {
            style_title_bar(&ui, !was_dark);
        }
    });
    let w = ui.as_weak();
    ui.on_refresh_health(move || {
        if let Some(ui) = w.upgrade() {
            load_health(&ui);
        }
    });

    // dialog
    let w = ui.as_weak();
    ui.on_dlg_changed(move || {
        if let Some(ui) = w.upgrade() {
            sync_size(&ui);
            validate(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_dlg_size_typed(move |t| {
        let Some(ui) = w.upgrade() else { return };
        let t = t.replace([',', '٫'], ".");
        if let Ok(gb) = t.trim().parse::<f64>() {
            let v = ((gb * 1024.0).round() as f32).clamp(ui.get_dlg_min(), ui.get_dlg_max());
            ui.set_dlg_value(v);
            ui.set_dlg_size_text(size(v as u64 * MIB).into());
            validate(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_dlg_confirm(move || {
        if let Some(ui) = w.upgrade() {
            confirm_dialog(&ui);
        }
    });
    let w = ui.as_weak();
    ui.on_dlg_cancel(move || {
        with(|m| m.dialog = None);
        if let Some(ui) = w.upgrade() {
            ui.set_dlg_mode(0);
        }
    });

    // updates
    let w = ui.as_weak();
    ui.on_check_update(move || {
        if let Some(ui) = w.upgrade() {
            check_update(&ui, false);
        }
    });
    let w = ui.as_weak();
    ui.on_update_now(move || {
        let Some(ui) = w.upgrade() else { return };
        if with(|m| m.updates.phase == Phase::Available) {
            install_update(&ui);
        } else {
            check_update(&ui, true);
        }
    });
    let w = ui.as_weak();
    ui.on_install_update(move || {
        if let Some(ui) = w.upgrade() {
            install_update(&ui);
        }
    });
    ui.on_cancel_update(|| with(|m| m.updates.cancel.store(true, std::sync::atomic::Ordering::Relaxed)));
    let w = ui.as_weak();
    ui.on_restart_app(move || match update::restart() {
        Ok(()) => {
            let _ = slint::quit_event_loop();
        }
        Err(e) => {
            with(|m| m.updates.phase = Phase::Failed(e));
            if let Some(ui) = w.upgrade() {
                render(&ui);
            }
        }
    });
    ui.on_open_instagram(|| {
        let _ = rpm_win::system::open_url(update::INSTAGRAM_URL);
    });
    let w = ui.as_weak();
    ui.on_crash_copy(move || {
        let Some(ui) = w.upgrade() else { return };
        ui.set_crash_copied(rpm_win::system::copy_text(ui.get_crash_report().as_str()).is_ok());
    });
    ui.on_crash_open_issue(|| {
        let _ = rpm_win::system::open_url(crate::crash::ISSUE_URL);
    });
    let w = ui.as_weak();
    ui.on_crash_close(move || {
        let Some(ui) = w.upgrade() else { return };
        ui.set_show_crash(false);
        ui.set_crash_copied(false);
    });
    let w = ui.as_weak();
    ui.on_crash_show(move || {
        let Some(ui) = w.upgrade() else { return };
        if let Some((_, text)) = crate::crash::newest(&crate::data_dir()) {
            ui.set_crash_report(text.into());
            ui.set_crash_copied(false);
            ui.set_show_crash(true);
        }
    });
    let w = ui.as_weak();
    ui.on_auto_update_changed(move |on| {
        with(|m| {
            m.updates.settings.auto_check = on;
            m.updates.settings.save();
        });
        if let Some(ui) = w.upgrade() {
            render(&ui);
        }
    });

    render(&ui);
    Some(ui)
}

/// The window, on `page` ("tools" from a backup's notification) or the disks.
pub fn run(page: Option<&str>) -> ExitCode {
    update::tidy();
    let Some(ui) = build() else { return ExitCode::FAILURE };
    if let Some(p) = page {
        with(|m| m.page = p.to_string());
    }
    if ui.show().is_err() {
        return ExitCode::FAILURE;
    }
    reload(&ui);
    // a light health check in the background: the Disks page warns if a disk needs a look
    load_health(&ui);
    // the app closed unexpectedly last time: offer the report it saved, once
    let data = crate::data_dir();
    ui.set_has_crash(crate::crash::newest(&data).is_some());
    if let Some((name, text)) = crate::crash::unseen(&data) {
        ui.set_crash_report(text.into());
        ui.set_show_crash(true);
        crate::crash::mark_shown(&data, &name);
    }
    if with(|m| m.updates.settings.due(update::now())) {
        check_update(&ui, false);
    }
    style_title_bar(&ui, ui.global::<Theme>().get_dark());
    let ticker = slint::Timer::default();
    let w = ui.as_weak();
    ticker.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
        if let Some(ui) = w.upgrade() {
            tick(&ui);
        }
    });
    let r = slint::run_event_loop();
    let _ = ui.hide();
    // A surface test reads for hours: never leave one running without its window.
    with(|m| {
        if let Some(job) = &m.surface_job {
            surface::stop(job);
        }
        if let Some(job) = &m.recover_job {
            recover::stop(job);
        }
        if let Some(p) = &m.space_progress {
            p.cancel.store(true, Ordering::Relaxed);
        }
    });
    if r.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Developer tool: render the main screens to PNG without opening a window
/// (`cargo run -p rpm-app --features shots -- --shots <dir> [en]`). Reads the disks; changes nothing.
#[cfg(feature = "shots")]
pub fn shots(dir: &std::path::Path, english: bool) -> ExitCode {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter, WindowEvent};
    use slint::PhysicalSize;
    use std::rc::Rc;

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    const W: f32 = 1180.0;
    const H: f32 = 800.0;
    const SCALE: f32 = 1.25;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    if slint::platform::set_platform(Box::new(Offscreen(window.clone()))).is_err() {
        return ExitCode::FAILURE;
    }
    crate::lang::use_for_now(english);
    let Some(ui) = build() else { return ExitCode::FAILURE };
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: SCALE });
    let (pw, ph) = ((W * SCALE) as u32, (H * SCALE) as u32);
    ui.window().set_size(PhysicalSize::new(pw, ph));
    if ui.show().is_err() {
        return ExitCode::FAILURE;
    }
    let _ = std::fs::create_dir_all(dir);
    let (disks, elsewhere) = rpm_win::disks::read();
    with(|m| {
        m.disks = disks;
        m.elsewhere = elsewhere;
        m.loading = false;
        m.resimulate();
        m.updates.phase = Phase::Current;
        m.updates.settings.last_check = update::now() - 3600;
    });
    let settle = || {
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            slint::platform::update_timers_and_animations();
        }
    };
    let shot = |name: &str| {
        settle();
        window.request_redraw();
        let mut buf = vec![PremultipliedRgbaColor::default(); (pw * ph) as usize];
        window.draw_if_needed(|r| {
            r.render(&mut buf, pw as usize);
        });
        let rgba: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue, 255]).collect();
        let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("create png");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), pw, ph);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut w| w.write_image_data(&rgba)).expect("write png");
    };
    for dark in [false, true] {
        ui.invoke_set_dark(dark);
        let tag = if dark { "dark" } else { "light" };
        with(|m| {
            m.plan.clear();
            m.selected.clear();
            m.resimulate();
        });
        render(&ui);
        shot(&format!("01-disks-{tag}"));

        // a sample plan on the first disk with free space, or a shrink of the Windows partition
        let sample = with(|m| {
            for d in &m.view {
                for s in layout::slots(d) {
                    if let Slot::Free { offset, size } = s {
                        let letter = ops::free_letters(&m.view, &m.elsewhere).first().copied();
                        let sz = align_down(size / 2).max(MIN_PART);
                        return Some((part_key(d.number, offset), Op::Create { disk: d.number, offset, size: sz, fs: Fs::Ntfs, label: "Data".into(), letter }));
                    }
                }
            }
            let d = m.view.iter().find(|d| d.partitions.iter().any(|p| p.is_windows()))?;
            let p = d.partitions.iter().find(|p| p.is_windows())?;
            let new_size = align_down(p.size - (p.size - ops::estimated_min(p)) / 3);
            Some((part_key(d.number, p.offset), Op::Resize { at: Target { disk: d.number, offset: p.offset, size: p.size }, new_size }))
        });
        // and a rename of the first data volume that isn't Windows
        let rename = with(|m| {
            m.view.iter().find_map(|d| {
                let p = d.partitions.iter().find(|p| !p.is_windows() && p.kind == Kind::Basic && p.volume.as_ref().is_some_and(|v| v.fs_kind().is_some()))?;
                Some(Op::SetLabel { at: Target { disk: d.number, offset: p.offset, size: p.size }, label: if english { "Archive".into() } else { "الأرشيف".into() } })
            })
        });
        if let Some((key, op)) = sample {
            with(|m| {
                m.plan.extend(rename);
                m.plan.push(op);
                m.resimulate();
                m.selected = key.clone();
            });
            render(&ui);
            shot(&format!("02-plan-{tag}"));
            ui.set_show_review(true);
            shot(&format!("03-review-{tag}"));
            ui.set_show_review(false);
        }
        // a resize dialog for the Windows partition (as it is now)
        let win_key = with(|m| {
            m.plan.clear();
            m.resimulate();
            m.view.iter().find_map(|d| d.partitions.iter().find(|p| p.is_windows()).map(|p| part_key(d.number, p.offset)))
        });
        if let Some(k) = win_key {
            with(|m| m.selected = k.clone());
            render(&ui);
            open_dialog(&ui, "resize", &k);
            shot(&format!("04-resize-{tag}"));
            ui.set_dlg_mode(0);
        }
        with(|m| m.page = "about".into());
        render(&ui);
        shot(&format!("05-about-{tag}"));
        // history with a sample session: its saved table and log buttons
        with(|m| {
            m.page = "history".into();
            let entries = vec![
                apply::Entry { title: l!("نقل القسم E:", "Move E:").into(), ok: Some(true), error: String::new(), note: String::new() },
                apply::Entry { title: l!("توسيع القسم E:", "Grow E:").into(), ok: Some(false), error: "sample".into(), note: String::new() },
            ];
            m.history.insert(0, apply::Session { at: update::now(), entries, log: "apply-shot.log".into(), tables: vec!["table-20261218-120000-1-disk1.json".into()] });
        });
        render(&ui);
        shot(&format!("06-history-{tag}"));
        with(|m| {
            m.history.remove(0);
        });
        // space analysis of the data folder's drive, kept short: the user's own profile folder
        with(|m| {
            m.page = "space".into();
            if m.space.is_none() {
                let root = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into());
                m.space = Some(space::scan(std::path::Path::new(&root), &space::Progress::default()));
                m.space_root = root;
            }
            m.space_trail.clear();
        });
        render(&ui);
        shot(&format!("07-space-{tag}"));
        with(|m| {
            m.page = "tools".into();
            if m.win11.is_none() {
                m.win11 = Some(rpm_win::win11::read());
            }
            m.surface_disk = m.disks.first().map(|d| d.number);
            // a sample report: a third read, with one bad area
            m.surface = m.disks.first().map(|d| rpm_win::surface::Report {
                disk: d.number,
                total: d.size,
                done: d.size / 3,
                bad: vec![(d.size / 5, 4 * MIB)],
                bad_bytes: 4 * MIB,
                elapsed_ms: 3_600_000,
                finished: false,
                cancelled: true,
                error: None,
            });
        });
        render(&ui);
        shot(&format!("08-tools-{tag}"));
        // scrolled down to the surface test card
        settle();
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(W * 0.6, H * 0.3), delta_x: 0.0, delta_y: -2000.0 });
        shot(&format!("08b-surface-{tag}"));
        // a sample finished search: a data partition is deleted (in the plan only), and the search
        // finds it again in the space that freed
        with(|m| {
            let gone = m.view.iter().find_map(|d| {
                d.partitions.iter().find(|p| !p.is_windows() && p.kind == Kind::Basic && p.volume.is_some()).map(|p| Target { disk: d.number, offset: p.offset, size: p.size })
            });
            let Some(at) = gone else { return };
            m.plan.push(Op::Delete { at });
            m.resimulate();
            m.recover_disk = Some(at.disk);
            m.recover = Some(rpm_win::recover::Report {
                disk: at.disk,
                deep: false,
                total: at.size,
                done: at.size,
                found: vec![rpm_win::recover::Found { offset: at.offset, size: at.size, fs: Fs::Ntfs, label: "Photos".into(), from_backup: false }],
                elapsed_ms: 4_000,
                finished: true,
                cancelled: false,
                error: None,
            });
        });
        render(&ui);
        window.dispatch_event(WindowEvent::PointerScrolled { position: slint::LogicalPosition::new(W * 0.6, H * 0.3), delta_x: 0.0, delta_y: -6000.0 });
        shot(&format!("08c-recover-{tag}"));
        open_recover(&ui, 0);
        shot(&format!("13-recover-dialog-{tag}"));
        ui.set_dlg_mode(0);
        with(|m| {
            m.plan.clear();
            m.resimulate();
        });
        // a partition selected, to show all rows of actions
        with(|m| {
            m.page = "disks".into();
            m.selected = m.view.iter().find_map(|d| d.partitions.iter().find(|p| p.kind == Kind::Basic && !p.is_windows()).map(|p| part_key(d.number, p.offset))).unwrap_or_default();
        });
        render(&ui);
        shot(&format!("09-actions-{tag}"));
        // the phase-three dialogs on that partition, where the planner allows them
        let key = with(|m| m.selected.clone());
        for (action, name) in [("move", "10-move"), ("copy", "11-copy"), ("merge", "12-merge")] {
            open_dialog(&ui, action, &key);
            if ui.get_dlg_mode() != 0 {
                shot(&format!("{name}-{tag}"));
                ui.set_dlg_mode(0);
            }
        }
        if let Some(src) = with(|m| m.view.iter().map(|d| d.number).find(|n| !clone_targets(m, *n).is_empty())) {
            open_clone(&ui, src);
            shot(&format!("14-clone-{tag}"));
            ui.set_dlg_mode(0);
        }
        with(|m| {
            m.page = "health".into();
            m.health = Some(rpm_win::storage::health());
        });
        render(&ui);
        shot(&format!("06-health-{tag}"));
        with(|m| m.page = "disks".into());
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        assert_eq!(parse_key(&part_key(2, 16 * MIB)), Some((2, false, 16 * MIB)));
        assert_eq!(parse_key(&free_key(0, MIB)), Some((0, true, MIB)));
        assert_eq!(parse_key("junk"), None);
    }

    #[test]
    fn gigabytes_are_trimmed() {
        assert_eq!(gb_text(GIB), "1");
        assert_eq!(gb_text(GIB + GIB / 2), "1.5");
    }
}
