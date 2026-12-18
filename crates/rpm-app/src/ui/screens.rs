//! The screen check: the main screens drawn off-screen with sample disks, in both languages, both
//! themes, Windows high contrast, and the window sizes 150% and 200% display scaling leave on a
//! 1920×1080 screen. Each image is compared with the approved one in rpm-app\tests\screens, so a
//! change that breaks the layout shows up before a release.
//!
//!   tools\check-screens.ps1            draw and compare (differences go to target\screens)
//!   tools\check-screens.ps1 -Accept    approve what is drawn now
//!
//! Sample data only: nothing here reads the PC's disks, names or folders.

use super::*;
use rpm_core::model::{Bus, Partition, Volume};
use slint::PhysicalSize;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use std::path::{Path, PathBuf};
use slint::Model as _;
use std::rc::Rc;

/// Windows 11's "Aquatic" contrast theme: window, text, highlight, highlight text, disabled text,
/// link, button, button text.
const AQUATIC: [u32; 8] = [0x202020, 0xffffff, 0x8ee3f0, 0x263b50, 0xa6a6a6, 0x75e9fc, 0x202020, 0xffffff];

/// One way of looking at the app: a language, a theme, and the window's size in logical pixels at
/// a display scale.
#[derive(Clone, Copy)]
struct Look {
    name: &'static str,
    en: bool,
    dark: bool,
    hc: bool,
    w: f32,
    h: f32,
    scale: f32,
}

const LOOKS: &[Look] = &[
    Look { name: "en-light", en: true, dark: false, hc: false, w: 1180.0, h: 800.0, scale: 1.0 },
    Look { name: "en-dark", en: true, dark: true, hc: false, w: 1180.0, h: 800.0, scale: 1.0 },
    Look { name: "ar-light", en: false, dark: false, hc: false, w: 1180.0, h: 800.0, scale: 1.0 },
    Look { name: "ar-dark", en: false, dark: true, hc: false, w: 1180.0, h: 800.0, scale: 1.0 },
    Look { name: "en-contrast", en: true, dark: true, hc: true, w: 1180.0, h: 800.0, scale: 1.0 },
    Look { name: "ar-contrast", en: false, dark: true, hc: true, w: 1180.0, h: 800.0, scale: 1.0 },
    // a maximised window on a 1920×1080 screen with the taskbar: 150% and 200% scaling
    Look { name: "en-150", en: true, dark: false, hc: false, w: 1280.0, h: 688.0, scale: 1.5 },
    Look { name: "ar-150", en: false, dark: false, hc: false, w: 1280.0, h: 688.0, scale: 1.5 },
    Look { name: "en-200", en: true, dark: false, hc: false, w: 960.0, h: 516.0, scale: 2.0 },
    Look { name: "ar-200", en: false, dark: false, hc: false, w: 960.0, h: 516.0, scale: 2.0 },
];

/// The screens drawn in every look; the scaled looks draw the first few only.
/// "keys": Tab pressed until the focus is past the first screenful (the page must follow it);
/// "dialog-keys": Tab pressed many times in the review (the focus must stay in the dialog).
const ALL: &[&str] = &["disks", "alerts", "actions", "review", "resize", "align", "erase", "tools", "backup", "history", "about", "crash", "keys", "dialog-keys"];
const SCALED: &[&str] = &["disks", "alerts", "actions", "review", "resize", "about", "crash", "keys"];

/// Press and release a key in the window.
fn press(window: &MinimalSoftwareWindow, key: slint::platform::Key, times: usize) {
    for _ in 0..times {
        window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        slint::platform::update_timers_and_animations();
    }
}

fn part(number: u32, offset: u64, size: u64, kind: Kind, volume: Option<Volume>) -> Partition {
    let type_code = match kind {
        Kind::Efi => rpm_core::table::GPT_EFI,
        Kind::Msr => "E3C9E316-0B5C-4DB8-817D-F92DF00215AE",
        Kind::Recovery => "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC",
        _ => "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
    };
    Partition { number, offset, size, kind, type_code: type_code.into(), name: String::new(), active: false, logical: false, hidden: false, volume }
}

fn vol(letter: Option<char>, label: &str, fs: &str, capacity: u64, used: u64, windows: bool) -> Option<Volume> {
    Some(Volume {
        path: format!("\\\\?\\Volume{{sample-{label}}}\\"),
        letter,
        label: label.into(),
        fs: fs.into(),
        capacity,
        free: capacity - used,
        windows,
        encrypted: false,
    })
}

/// Three disks a typical PC might have: the Windows SSD, a data drive with free space, a USB stick.
fn sample_disks() -> Vec<Disk> {
    let ssd = 1_000_204_886_016u64;
    let c_off = MIB + 100 * MIB + 16 * MIB;
    let rec = 750 * MIB;
    let c_size = align_down(ssd - c_off - rec - MIB);
    let hdd = 2_000_398_934_016u64;
    let d_size = 1200 * GIB;
    let usb = 61_530_439_680u64;
    vec![
        Disk {
            number: 0,
            model: "NVMe SSD 1TB".into(),
            serial: "SAMPLE0".into(),
            bus: Bus::Nvme,
            ssd: Some(true),
            removable: false,
            size: ssd,
            style: Style::Gpt,
            usable_start: MIB,
            usable_end: ssd - MIB,
            partitions: vec![
                part(1, MIB, 100 * MIB, Kind::Efi, vol(None, "", "FAT32", 100 * MIB, 32 * MIB, false)),
                part(2, 101 * MIB, 16 * MIB, Kind::Msr, None),
                part(3, c_off, c_size, Kind::Basic, vol(Some('C'), "Windows", "NTFS", c_size, c_size / 100 * 58, true)),
                part(4, c_off + c_size, rec, Kind::Recovery, vol(None, "", "NTFS", rec, 610 * MIB, false)),
            ],
        },
        Disk {
            number: 1,
            model: "SATA HDD 2TB".into(),
            serial: "SAMPLE1".into(),
            bus: Bus::Sata,
            ssd: Some(false),
            removable: false,
            size: hdd,
            style: Style::Gpt,
            usable_start: MIB,
            usable_end: hdd - MIB,
            partitions: vec![
                part(1, MIB, 16 * MIB, Kind::Msr, None),
                part(2, 17 * MIB, d_size, Kind::Basic, vol(Some('D'), "Data", "NTFS", d_size, d_size / 100 * 46, false)),
            ],
        },
        Disk {
            number: 2,
            model: "USB Flash Drive".into(),
            serial: "SAMPLE2".into(),
            bus: Bus::Usb,
            ssd: None,
            removable: true,
            size: usb,
            style: Style::Mbr,
            // made long ago: it starts at sector 63, off the 4 KB grid, with room after it
            usable_start: 63 * 512,
            usable_end: usb,
            partitions: vec![part(1, 63 * 512, 32 * GIB, Kind::Basic, vol(Some('E'), "USB", "FAT32", 32 * GIB, 9 * GIB, false))],
        },
    ]
}

struct Offscreen(Rc<MinimalSoftwareWindow>);
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn settle() {
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(30));
        slint::platform::update_timers_and_animations();
    }
}

/// Fixed texts where the real ones change by version or by PC.
fn pin(ui: &AppWindow) {
    ui.set_app_version(lf!("الإصدار {}", "Version {}", "1.0.0").into());
    let host = rpm_core::update::FEED_URL.trim_start_matches("https://").rsplit_once('/').map_or("", |(h, _)| h).to_string();
    let lines: Vec<InfoLine> = ui
        .get_about_lines()
        .iter()
        .map(|mut l| {
            if !host.is_empty() && l.value.contains(host.as_str()) {
                l.value = "updates.example.com".into();
            }
            l
        })
        .collect();
    ui.set_about_lines(model(lines));
}

/// Put the app into the state a screen shows. The model is reset first.
fn stage(ui: &AppWindow, screen: &str, english: bool) {
    let disks = sample_disks();
    let data_key = part_key(1, 17 * MIB);
    with(|m| {
        m.disks = disks;
        m.elsewhere = BTreeSet::new();
        m.loading = false;
        m.elevated = false;
        m.plan.clear();
        m.selected.clear();
        m.page = "disks".into();
        m.result = None;
        m.history.clear();
        m.moves.clear();
        m.health_alerts.clear();
        // nothing of this PC's: no scheduled backups, no USB drive chosen
        m.backups.clear();
        m.backup_runs.clear();
        m.backup_note.clear();
        m.open_image = None;
        m.usb_iso = None;
        m.usb_disk = None;
        m.usb_armed = false;
        m.usb = None;
        m.surface_disk = None;
        m.updates.phase = Phase::Current;
        m.updates.settings.last_check = update::now() - 3600;
        m.resimulate();
    });
    ui.set_dlg_mode(0);
    ui.set_show_review(false);
    ui.set_show_crash(false);
    ui.set_show_backup(false);
    match screen {
        // the data drive, with its actions open (the page scrolls to it below)
        "actions" => with(|m| m.selected = data_key.clone()),
        "review" | "dialog-keys" => with(|m| {
            m.plan.push(Op::SetLabel { at: Target { disk: 1, offset: 17 * MIB, size: 1200 * GIB }, label: if english { "Archive".into() } else { "الأرشيف".into() } });
            m.plan.push(Op::Create { disk: 1, offset: 17 * MIB + 1200 * GIB, size: 400 * GIB, fs: Fs::Ntfs, label: "Backup".into(), letter: Some('F') });
            m.resimulate();
        }),
        "history" => with(|m| {
            m.page = "history".into();
            let entries = vec![
                apply::Entry { title: l!("نقل القسم D:", "Move D:").into(), ok: Some(true), error: String::new(), note: String::new() },
                apply::Entry { title: l!("توسيع القسم D:", "Grow D:").into(), ok: Some(false), error: "sample".into(), note: String::new() },
            ];
            m.history.push(apply::Session { at: update::now(), entries, log: String::new(), tables: vec!["table-20261218-120000-1-disk1.json".into()] });
        }),
        "about" => with(|m| m.page = "about".into()),
        "tools" => with(|m| {
            m.page = "tools".into();
            m.win11_loading = false;
            m.win11 = Some(rpm_win::win11::Win11 {
                uefi: Some(true),
                secure_boot: Some(true),
                tpm: Some(2),
                ram: 16 * GIB,
                cores: 8,
                mhz: Some(3600),
                cpu: "Sample 8-core CPU".into(),
                instructions: true,
                cpu_supported: Some(true),
                os: "Windows 11 Pro 25H2".into(),
                build: 26300,
            });
            let job = crate::backup::Job {
                id: "job-1".into(),
                model: "Sample SATA SSD".into(),
                serial: String::new(),
                size: 2 * TIB,
                part: Some((17 * MIB, 1200 * GIB)),
                what: lf!("القرص 1 · {}", "Disk 1 · {}", text::ltr("D:")),
                folder: r"E:\Backups".into(),
                name: "Disk 1 D".into(),
                every: crate::backup::Every::Week { day: 0 },
                hour: 12,
                keep: 3,
                incremental: true,
                user: String::new(),
            };
            m.backup_runs.insert(
                job.id.clone(),
                crate::backup::Run { at: update::now() - 86400 - 600, running: false, ok: true, message: String::new(), file: r"E:\Backups\Disk 1 D 2026-12-13 1200 changes.vhdx".into() },
            );
            m.backups.push(job);
            let nas = crate::backup::Job {
                id: "job-2".into(),
                part: None,
                what: lf!("القرص 0 كله · {}", "All of disk 0 · {}", "Sample NVMe SSD"),
                folder: r"\\nas\backups\pc".into(),
                name: "All of disk 0 Sample NVMe SSD".into(),
                every: crate::backup::Every::Day,
                hour: 2,
                keep: 5,
                incremental: false,
                user: r"nas\backup".into(),
                ..m.backups[0].clone()
            };
            m.backup_runs.insert(
                nas.id.clone(),
                crate::backup::Run { at: update::now() - 3 * 3600 - 600, running: false, ok: false, message: "The network path was not found.".into(), file: String::new() },
            );
            m.backups.push(nas);
            m.open_image = Some(super::OpenImage {
                name: "Disk 1 D 2026-12-13 1200 changes.vhdx".into(),
                state: Some(crate::mount::State { letters: "G".into(), error: String::new() }),
            });
            m.usb_iso = Some(r"D:\ISO\Win11_25H2_English_x64.iso".into());
            m.usb_disk = Some(2);
        }),
        "alerts" => with(|m| {
            use crate::alerts::{Alert, Kind};
            let name = "SATA HDD 2TB".to_string();
            m.health_alerts = vec![
                Alert { disk: Some(1), name: name.clone(), kind: Kind::Hot { now: 72, limit: 70 } },
                Alert { disk: Some(1), name, kind: Kind::Errors { read: 4, write: 0, since: update::now() - 7 * 86400 - 600 } },
            ];
        }),
        _ => {}
    }
    render(ui);
    pin(ui);
    match screen {
        "review" | "dialog-keys" => ui.set_show_review(true),
        "keys" => {}
        "resize" => open_dialog(ui, "resize", &data_key),
        "align" => open_dialog(ui, "align", &part_key(2, 63 * 512)),
        "erase" => open_erase(ui, 1),
        "backup" => {
            open_backup(ui);
            // a network folder, with a name to connect as (not looked for: no network here)
            ui.set_bk_source(0);
            ui.set_bk_folder(r"\\nas\backups\pc".into());
            ui.set_bk_share(true);
            ui.set_bk_user(r"nas\backup".into());
            ui.set_bk_password("sample".into());
            ui.set_bk_incremental(true);
            ui.set_bk_error(SharedString::new());
            ui.set_bk_ok(true);
        }
        "crash" => {
            ui.set_crash_report(
                "Rust Partition Manager 1.0.0\nWindows 25H2, build 26300.1000\nPart: window\nTime: 2026-12-18 14:00:00.000 (after 42 s)\nThread: main\nPanic: sample\nAt: crates\\rpm-app\\src\\ui.rs:1:1\n".into(),
            );
            ui.set_show_crash(true);
        }
        _ => {}
    }
}

/// Draw every screen in every look into `dir`; returns the file names.
fn draw_all(dir: &Path) -> Vec<String> {
    // the data folder the About page shows: a neutral one, not this PC's
    unsafe { std::env::set_var("LOCALAPPDATA", r"C:\Users\User\AppData\Local") };
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).expect("one platform per process");
    crate::lang::use_for_now(true);
    let ui = build().expect("the window builds");
    let theme = ui.global::<Theme>();
    theme.set_accent_light(slint::Color::from_rgb_u8(0x00, 0x5f, 0xb8));
    theme.set_accent_dark(slint::Color::from_rgb_u8(0x60, 0xcd, 0xff));
    ui.show().expect("the window shows");
    window.dispatch_event(WindowEvent::WindowActiveChanged(false));
    std::fs::create_dir_all(dir).unwrap();
    let mut names = Vec::new();
    for look in LOOKS {
        crate::lang::use_for_now(look.en);
        ui.global::<L>().set_en(look.en);
        ui.invoke_set_dark(look.dark);
        set_high_contrast(&ui, look.hc.then_some(AQUATIC));
        // drawn as it ends, whatever the time between steps
        theme.set_still(true);
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: look.scale });
        let (pw, ph) = ((look.w * look.scale).round() as u32, (look.h * look.scale).round() as u32);
        ui.window().set_size(PhysicalSize::new(pw, ph));
        let screens = if look.scale == 1.0 { ALL } else { SCALED };
        for screen in screens {
            stage(&ui, screen, look.en);
            settle();
            let middle = slint::LogicalPosition::new(look.w * 0.6, look.h * 0.6);
            if *screen == "actions" {
                window.dispatch_event(WindowEvent::PointerScrolled { position: middle, delta_x: 0.0, delta_y: -(look.h * 0.85) });
                window.dispatch_event(WindowEvent::PointerExited);
                settle();
            }
            // the keyboard screens are the only ones drawn with the window active, so no other
            // screen shows a focus ring
            if screen.ends_with("keys") {
                window.dispatch_event(WindowEvent::WindowActiveChanged(true));
                press(&window, slint::platform::Key::Tab, if *screen == "keys" { 24 } else { 13 });
                settle();
            }
            window.request_redraw();
            let mut buf = vec![PremultipliedRgbaColor::default(); (pw * ph) as usize];
            window.draw_if_needed(|r| {
                r.render(&mut buf, pw as usize);
            });
            let rgb: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue]).collect();
            let name = format!("{}-{}.png", look.name, screen);
            write_png(&dir.join(&name), pw, ph, &rgb);
            names.push(name);
            if screen.ends_with("keys") {
                window.dispatch_event(WindowEvent::WindowActiveChanged(false));
                // another page and back: the disks page starts again from the top, without focus
                with(|m| m.page = "about".into());
                ui.set_show_review(false);
                render(&ui);
                settle();
            }
            if *screen == "actions" || *screen == "keys" {
                window.dispatch_event(WindowEvent::PointerScrolled { position: middle, delta_x: 0.0, delta_y: 10_000.0 });
                settle();
            }
        }
    }
    names
}

fn write_png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    let file = std::fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Best);
    enc.write_header().and_then(|mut wr| wr.write_image_data(rgb)).expect("write png");
}

fn read_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?));
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgb || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some((info.width, info.height, buf))
}

/// How many pixels differ visibly, and an image that marks them in red over a faded copy.
/// Pixels that changed, and the screen with them marked in red. A pixel counts only when the
/// other image has nothing like it within one pixel either way: Slint's glyph cache can place a
/// word a pixel off from one run to the next, while anything a change moves goes further.
fn compare(w: u32, h: u32, approved: &[u8], now: &[u8]) -> (usize, Vec<u8>) {
    let (w, h) = (w as usize, h as usize);
    let px = |img: &[u8], x: usize, y: usize| -> [u8; 3] {
        let i = (y * w + x) * 3;
        [img[i], img[i + 1], img[i + 2]]
    };
    let close = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 24);
    // `img` has a pixel like `c` at (x, y) or next to it
    let near = |img: &[u8], c: [u8; 3], x: usize, y: usize| {
        (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|yy| (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|xx| close(px(img, xx, yy), c)))
    };
    let mut differ = 0;
    let mut marked = Vec::with_capacity(now.len());
    for y in 0..h {
        for x in 0..w {
            let (a, b) = (px(approved, x, y), px(now, x, y));
            if !close(a, b) && (!near(approved, b, x, y) || !near(now, a, x, y)) {
                differ += 1;
                marked.extend_from_slice(&[255, 0, 0]);
            } else {
                marked.extend(b.iter().map(|c| 255 - (255 - c) / 4));
            }
        }
    }
    (differ, marked)
}

fn approved_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("screens")
}

#[test]
fn screens_look_as_approved() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join("screens");
    let _ = std::fs::remove_dir_all(&target);
    let now_dir = target.join("now");
    let names = draw_all(&now_dir);
    let approved = approved_dir();
    if std::env::var_os("RPM_SCREENS_ACCEPT").is_some() {
        let _ = std::fs::remove_dir_all(&approved);
        std::fs::create_dir_all(&approved).unwrap();
        for n in &names {
            std::fs::copy(now_dir.join(n), approved.join(n)).unwrap();
        }
        println!("approved {} screens in {}", names.len(), approved.display());
        return;
    }
    let mut problems = Vec::new();
    for n in &names {
        let Some((w, h, want)) = read_png(&approved.join(n)) else {
            problems.push(format!("{n}: no approved image (run tools\\check-screens.ps1 -Accept once it looks right)"));
            continue;
        };
        let (nw, nh, got) = read_png(&now_dir.join(n)).expect("just drawn");
        if (w, h) != (nw, nh) {
            problems.push(format!("{n}: {nw}×{nh} now, {w}×{h} approved"));
            continue;
        }
        let (differ, marked) = compare(w, h, &want, &got);
        // a few pixels of anti-aliasing may move between font versions
        if differ * 2000 > (w * h) as usize {
            write_png(&target.join(n.replace(".png", "-diff.png")), w, h, &marked);
            problems.push(format!("{n}: {differ} pixels differ (marked in target\\screens\\{})", n.replace(".png", "-diff.png")));
        }
    }
    // approved images no screen draws any more
    for e in std::fs::read_dir(&approved).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if !names.contains(&n) {
            problems.push(format!("{n}: approved, but no longer drawn"));
        }
    }
    assert!(problems.is_empty(), "{} of {} screens changed:\n{}", problems.len(), names.len(), problems.join("\n"));
}
