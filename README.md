<div align="center">

<img src="crates/rpm-app/assets/app-256.png" width="96" alt="Rust Partition Manager icon">

# Rust Partition Manager

**A disk and partition manager for Windows, written in Rust.**
Plan every change, review it, then apply it in one step.

[![CI](https://github.com/Q8Xbox/Rust-Partition-Manager/actions/workflows/ci.yml/badge.svg)](https://github.com/Q8Xbox/Rust-Partition-Manager/actions/workflows/ci.yml)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-0078D4)
![Language](https://img.shields.io/badge/made%20with-Rust-B7410E)
![UI](https://img.shields.io/badge/UI-Slint-2379F4)
[![Release](https://img.shields.io/github/v/release/Q8Xbox/Rust-Partition-Manager?color=2E7D32)](https://github.com/Q8Xbox/Rust-Partition-Manager/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-yellow)](LICENSE)

**[Download the latest version](https://github.com/Q8Xbox/Rust-Partition-Manager/releases/latest/download/RustPartitionManager.exe)** · single signed `.exe`, about 12 MB, no installer · [all releases](https://github.com/Q8Xbox/Rust-Partition-Manager/releases)

English · [العربية](#نبذة-بالعربية)

<br>

<img src="docs/screenshots/disks.png" width="860" alt="The disks and partitions map">

</div>

---

## Overview

Rust Partition Manager shows every disk and partition on a clear map and lets you change them
safely. Nothing happens straight away: each change goes into a **plan**. The whole plan is
simulated before anything touches a disk, checked again against the disks as they are at the
moment you apply it, and then run in a single elevated step.

Most operations go through Windows' own Storage API, so Windows validates them. The few
operations Windows does not offer (moving, copying, cloning and recovering partitions) are done by
a built-in raw copy engine. It works through the disk devices Windows already exposes to
administrators, so **no kernel driver is installed**.

The interface is in English by default, with a complete right-to-left Arabic interface one click
away. Light and dark themes follow the system.

## Screenshots

| Review the plan before anything is written | Find and bring back deleted partitions |
|---|---|
| <img src="docs/screenshots/review-plan.png" alt="Reviewing the planned changes"> | <img src="docs/screenshots/lost-partitions.png" alt="Lost partition search"> |
| **Clone a whole disk** | **Full right-to-left Arabic interface** |
| <img src="docs/screenshots/clone-disk.png" alt="Cloning a disk"> | <img src="docs/screenshots/arabic.png" alt="The Arabic interface"> |

## Features

### Partitions
- Create, delete, format, resize (shrink or extend), split
- Change the drive letter or label, hide and show
- **Move** a partition along its disk, **copy** it to unallocated space on any disk, **merge** two neighbouring partitions. Logical partitions inside an MBR extended partition move, copy and come back too, and their chain of tables is rewritten for them
- Every copy is **read back and compared** before it counts as done
- **BitLocker** data volumes move, grow, shrink and copy: protection is suspended for the change and turned back on after it, and a copy stays encrypted with the same password or recovery key
- **SSD alignment check:** a partition that does not start on a 4 KiB boundary is marked *Not aligned*, and one click moves it onto one
- Check and repair (`Repair-Volume`), convert FAT32 to NTFS without data loss, wipe free space

### Disks
- Initialize an empty disk
- **Clone** a whole disk onto another, **even a smaller or larger one**: the largest partition (Windows' own, when it is there) is resized to fit, the partitions after it move with it, and a copy of the Windows disk keeps its identity and its recovery environment, so it starts like the original. Moving Windows to a smaller SSD takes one step
- Convert between **MBR and GPT without erasing files** (the system disk through Windows' `mbr2gpt`)
- **Find and bring back deleted partitions**: quick or deep search for NTFS, exFAT and FAT32 boot sectors in unallocated space
- Repair the Windows boot files (`bcdboot`)
- **Erase a whole disk**: zeros written over every sector, or on an SSD the drive's own secure erase (it falls back to zeros when the drive cannot). The disk Windows runs from is refused
- **A USB drive to install Windows** from a Windows ISO: it boots on UEFI and older BIOS PCs, and an `install.wim` over 4 GB is split to fit FAT32

### Backups and recovery
- **Save a disk or a partition to a VHDX image**, and restore it onto a disk. Images grow only as
  far as what is written (on NTFS, only the space in use), and Windows opens one as a disk when
  you double-click it, so single files can be taken out too
- **Partition tables are saved before every apply**; History offers **Restore table** for each
  disk a session changed
- A **detailed log of every apply** (commands run, their output, times, errors, the disks before
  and after), one file per apply, opened from History, to attach when asking for support
- **Scheduled backups**: a disk or a partition saved to a VHDX image every day or every week, at
  the hour you choose, keeping the last 2 to 10 images. They run as a Windows scheduled task
  without anyone signed in, and their settings live in `Program Files`, where only an
  administrator can change them
  - **Only the changes:** after a full image, the next six runs save only what changed (a
    differencing VHDX over the image before it), then a full image starts again. Old images go
    a whole row at a time, so none loses the image it builds on
  - **Network folders:** images can go to `\\server\share`, with a user name and password for the
    NAS. The password is encrypted for this PC (DPAPI), in a file only SYSTEM and administrators
    can read
  - **A notification when a run fails**, shown to whoever is signed in (and at the next sign-in)
  - **Open files** in any backup image to copy single files out, without restoring it: the image
    opens read-only through a temporary file, so the backup itself is never written

### Insight
- Disk health as Windows reports it: status, temperature, wear, power-on hours, errors
- **Health alerts** at start: a disk that reports a problem, runs hot, is nearly worn out, or has
  new read or write errors since the last check is marked in the menu and on the Disks page
- Space analysis: the largest folders and files on a drive
- Surface test: reads every sector and maps any unreadable areas
- Windows 11 readiness check (TPM, Secure Boot, CPU, memory)
- A history of everything applied, with its result

### Accessibility
- Every control is reachable with **Tab** and works with **Enter** or **Space**, with a visible focus ring. In a dialog, Tab stays inside it, and the focused control scrolls into view
- Named for Narrator and other screen readers: partitions read as list items with their size, the selected one says so, and the status of an apply is announced as it changes
- **High contrast:** with a Windows contrast theme on, every colour comes from that theme, and outlines replace tints. It follows the setting while the app is open
- At **150% and 200% display scaling** on a 1920×1080 screen the window still fits: the menu turns to icons
- With Windows' **Animation effects** turned off, nothing in the app moves

## Safety model

| Safeguard | What it means |
|---|---|
| **Plan, then apply** | Changes wait in a tray. Review them, remove any, or discard them all. |
| **Full simulation** | Every operation is checked against the disks as the plan has left them, before anything is written. |
| **Re-checked at apply time** | Disks are re-read just before the plan runs. If anything changed since a step was added, the whole plan is refused before a byte is written. |
| **Least privilege** | Reading needs no administrator rights. Windows asks once, when you apply, for a short-lived helper process. |
| **Protected partitions** | The running Windows volume, EFI, MSR and dynamic (LDM) disks are guarded. Shrinking never goes below the space in use plus a margin, and also respects the limit Windows reports. |
| **Raw engine discipline** | Data is copied first and the partition table is written last; if writing the table fails, the old one is restored. Volumes being changed are locked and dismounted, and volumes in use are read from a VSS snapshot. On NTFS only used clusters are copied. A move whose old and new places overlap is copied in the safe direction. |
| **Copies are verified** | Every piece written by a move, copy or clone is read back and compared with a checksum of the original before the operation counts as done. |
| **Moves survive a power cut** | A move keeps a progress journal, saved only at points from which copying again is safe, and the partition carries a type Windows leaves alone until the move ends. After a power cut or an error the app offers to finish the move from where it stopped. |
| **Tables saved first** | Before any change, the partition table of every disk the plan touches is saved; one click puts it back. |
| **BitLocker** | Encrypted volumes are recognised without administrator rights, and again from the boot sector at apply time. A data volume moves with its protection suspended and its disk set offline, so BitLocker cannot write over the bytes being moved, and protection is turned back on when it ends. Copies and images are the encrypted bytes, never decrypted. The running Windows volume, encrypted, is never copied, and an encrypted volume on the Windows disk is resized but not moved. |

> **Tested on real disks:** `tools/test-vhdx.ps1` attaches two VHDX files as disks and runs the
> app's own code on them (create, move, a move cut part-way and finished, a table restored after
> a delete, copy, clone, images saved and restored, GPT/MBR conversion, a lost partition
> recovered, a misaligned partition aligned, logical partitions moved, a disk erased, clones onto
> smaller and larger disks, a BitLocker volume moved, grown and copied, images of changes, files
> taken from an image, images on a network share), checking every file byte by byte after each
> step. It asks once for administrator permission and touches no other disk. Keep backups of
> important data all the same.

### Not supported, by design
- Moving the running Windows partition (it needs Windows stopped, e.g. WinPE)
- Resizing FAT, exFAT or Ext file systems (Windows cannot, and doing it by hand risks data)
- Building WinPE boot media (needs the Windows ADK)

## Requirements

- Windows 10 or 11, 64-bit
- Administrator approval when applying changes (reading needs none)

## Install and update

Download **[RustPartitionManager.exe](https://github.com/Q8Xbox/Rust-Partition-Manager/releases/latest/download/RustPartitionManager.exe)** from the
[latest release](https://github.com/Q8Xbox/Rust-Partition-Manager/releases/latest) and run it: it
is a single self-contained file. This link always serves the newest version.

The app checks for updates once a day; this can be turned off in **About**, and you can also check
there yourself. Updates are verified before they are installed:

- `latest.json` must carry a valid RSA-SHA256 signature from the developer's certificate, whose
  public half is built into the app (`crates/rpm-app/assets/codesign.cer`). A compromised server
  alone cannot push a fake release.
- The downloaded file must match the size and SHA-256 listed in that manifest.
- Nothing else is sent: no telemetry, no crash reports.

If the app ever closes unexpectedly, a short report (version, Windows version, what broke and
where) is saved on your PC only. The next time you open the app it offers the report, with
**Copy the report** to paste into a [bug report](https://github.com/Q8Xbox/Rust-Partition-Manager/issues/new/choose).
Nothing is sent automatically.

Settings and history live in `%LOCALAPPDATA%\RustPartitionManager`.

## Build from source

Requires the Rust toolchain (stable, MSVC target) on Windows.

```powershell
git clone https://github.com/Q8Xbox/Rust-Partition-Manager.git
cd Rust-Partition-Manager
cargo test --workspace
cargo build --release -p rpm-app        # target\release\rpm.exe
```

The C runtime is linked statically (`.cargo/config.toml`), so the binary runs on a clean Windows
installation.

### Command line

```text
rpm list                    disks and partitions as JSON
rpm plan <file.json>        validate a plan without running it
rpm update verify <dir>     check a release folder exactly as the app does before installing
rpm version
```

The app starts its elevated helpers itself; each reports progress in a JSON file the window reads:

```text
rpm --apply <encoded plan> <result.json>         apply a plan (progress in result.progress.json)
rpm --surface <disk> <report.json>               surface test
rpm --recover <disk> quick|deep <report.json>    search for lost partitions
```

Data folder (`%LOCALAPPDATA%\RustPartitionManager`): `logs\` holds one log per apply, `tables\`
the partition tables saved before each apply, `journal\` the progress of a move under way, and
`crashes\` the crash reports.

Interface screenshots without opening a window:
`cargo build -p rpm-app --features shots`, then `rpm --shots <folder> [en]`.

### Checks

| Check | How | What it covers |
|---|---|---|
| Build, Clippy and unit tests | [GitHub Actions](.github/workflows/ci.yml), on every push and pull request | the planner, scripts, tables, journals, crash reports |
| Screen check | `tools\check-screens.ps1` (also run by the release script) | 110 screens drawn with sample disks: English and Arabic, light, dark and high contrast, 150% and 200% scaling. Each is compared with its approved image in `crates/rpm-app/tests/screens`; changes are marked in red under `target\screens`. Approve an intended change with `-Accept`. |
| Real disks | `tools\test-vhdx.ps1` (administrator) | every raw operation on two VHDX disks, files checked byte by byte |

## Project layout

| Crate | Role |
|---|---|
| [`crates/rpm-core`](crates/rpm-core) | The model (disk, partition, volume), free-space layout, operation rules and simulation (`ops.rs`), PowerShell scripts, partition-type tables, boot-sector parsing, update manifest. No Windows calls; fully tested on in-memory disks. |
| [`crates/rpm-win`](crates/rpm-win) | Windows side: reading disks via IOCTL without elevation, running PowerShell, health, elevation, the raw copy engine (`raw.rs`), lost-partition search (`recover.rs`), surface test, signed downloads (WinHTTP and CNG). |
| [`crates/rpm-app`](crates/rpm-app) | The Slint interface (`ui/app.slint`), the plan, the elevated helpers, history, updates and the command line. |

Adding a feature usually touches three places:
1. the rule in `rpm-core/src/ops.rs`;
2. how it runs, in `rpm-core/src/script.rs` (Windows commands) or `rpm-win/src/raw.rs` (raw writes);
3. its dialog in `rpm-app`.

Every user-facing string is written in both languages where it is used, with `l!("عربي", "English")`.

## Releasing

1. Bump `version` in `Cargo.toml` (`[workspace.package]`).
2. Write the notes in `tools/release/notes.txt` (Arabic) and `notes-en.txt` (English).
3. Run `powershell -ExecutionPolicy Bypass -File tools\release\publish.ps1`. It runs the screen check, builds, Authenticode-signs and timestamps the exe, writes and signs `latest.json`, and checks the result with the app itself.
4. Add `-Upload -Server <user@host> -Key <ssh key> -RemoteDir <server folder>` to publish it to the update server, then attach the exe to a GitHub release as `RustPartitionManager.exe`.

The signing key stays non-exportable in the Windows certificate store and never enters the
repository.

## Reporting problems

- **A bug or an idea:** [open an issue](https://github.com/Q8Xbox/Rust-Partition-Manager/issues/new/choose). The bug form asks for the app's crash report and apply log, which never leave your PC unless you paste them.
- **A security problem:** report it privately, as [SECURITY.md](SECURITY.md) explains.
- **What changed in each version:** [CHANGELOG.md](CHANGELOG.md).

## Author

Developed by **Fahad Saad Aldhafeeri** (أ. فهد سعد الظفيري)
Instagram: [@fahadsaldaferi](https://www.instagram.com/fahadsaldaferi/)

## License

Released under the [MIT License](LICENSE). Copyright © 2026 Fahad Saad Aldhafeeri.

The bundled IBM Plex Sans Arabic fonts are licensed under the SIL Open Font License 1.1
([`OFL.txt`](crates/rpm-app/ui/fonts/OFL.txt)).

---

<div dir="rtl">

## نبذة بالعربية

**مدير الأقسام** برنامج لإدارة أقراص Windows وأقسامها، مكتوب بلغة Rust بواجهة Slint. واجهته إنجليزية افتراضيًا، ويمكن تحويلها إلى العربية الكاملة من اليمين إلى اليسار بزر واحد، ويُحفظ الاختيار.

- **إدارة الأقسام:**
  - إنشاء الأقسام وحذفها وتنسيقها وتغيير حجمها وتقسيمها.
  - نقلها ونسخها ودمجها، ومنها الأقسام المنطقية داخل القسم الممتد في MBR.
  - كل نسخة تُقرأ بعد كتابتها وتُقارَن بالأصل قبل أن تُعد منتهية.
  - أقسام البيانات المشفّرة بـ BitLocker تُنقل ويُغيَّر حجمها وتُنسخ: تُوقَف الحماية مؤقتًا ثم تعود، وتبقى النسخة مشفّرة بكلمة المرور نفسها.
  - فحص محاذاة أقراص SSD: القسم الذي لا يبدأ على حد 4 كيلوبايت يُعلَّم «غير محاذى»، ويُنقل إلى موضع صحيح بنقرة.
  - تغيير الحرف والاسم، والإخفاء والإظهار.
- **الأقراص:**
  - استنساخ قرص كامل، ولو إلى قرص أصغر أو أكبر: يُصغَّر أكبر قسم (قسم Windows إن وُجد) أو يُكبَّر ليناسب القرص الجديد، وتنتقل الأقسام التي بعده معه، وتقلع نسخة قرص Windows كالأصل. نقل Windows إلى SSD أصغر خطوة واحدة.
  - التحويل بين MBR و GPT دون مسح الملفات.
  - البحث عن الأقسام المحذوفة واستعادتها.
  - إصلاح ملفات الإقلاع.
  - مسح قرص كامل بالأصفار، أو بالمسح الآمن الذي تنفذه أقراص SSD بنفسها، مع رفض قرص Windows الحالي.
  - إنشاء قرص USB لتثبيت Windows من ملف ISO، يقلع على UEFI وعلى BIOS القديم.
- **النسخ الاحتياطي:**
  - حفظ قرص أو قسم في ملف صورة VHDX واستعادته.
  - حفظ جدول الأقسام تلقائيًا قبل كل تطبيق، مع زر «استعادة الجدول» في السجل.
  - سجل تفصيلي لكل عملية تطبيق (الأوامر والأوقات والأخطاء) يُرفق عند طلب الدعم.
  - نسخ احتياطي مجدول إلى صور VHDX يوميًا أو أسبوعيًا، مع الاحتفاظ بآخر عدد تختاره من النسخ.
  - نسخ تزايدي: بعد صورة كاملة تحفظ التشغيلات التالية التغييرات فقط.
  - الحفظ في مجلد شبكة (NAS) باسم مستخدم وكلمة مرور تُحفظ مشفّرة على الجهاز.
  - إشعار عند فشل نسخة مجدولة.
  - فتح ملفات أي صورة لنسخ ملف واحد منها دون استعادتها، ودون أن تتغير الصورة.
- **الفحص والمعلومات:**
  - صحة الأقراص، وتحليل المساحة، وفحص سطح القرص.
  - تنبيهات صحة الأقراص عند التشغيل: مشكلة يبلغ عنها القرص، أو حرارة عالية، أو اهتراء، أو أخطاء قراءة وكتابة جديدة.
  - فحص التوافق مع Windows 11.
- **الأمان:**
  - كل تغيير يدخل خطة تُراجع وتُحاكى قبل التنفيذ، ويُعاد التحقق منها لحظة التطبيق.
  - إذن المسؤول يُطلب مرة واحدة عند التطبيق فقط.
  - النقل يكمل من حيث توقف بعد انقطاع الكهرباء، بسجل تقدّم يُحفظ على القرص.
  - قسم BitLocker يُنقل والقرص موقوف عن Windows، فلا يكتب BitLocker فوق ما يُنقل، وتعود الحماية بعده. قسم Windows المشفّر لا يُنسخ.
  - لا يُثبَّت أي برنامج تشغيل نواة.
- **سهولة الوصول:**
  - كل عنصر يُبلغ بمفتاح Tab ويعمل بـ Enter أو المسافة، مع إطار يبيّن موضع التركيز. داخل النوافذ الحوارية يبقى التنقل فيها.
  - يقرأ الراوي (Narrator) أسماء العناصر وحالة التطبيق أولًا بأول.
  - يتبع وضع التباين العالي في Windows، ويتسع للشاشة عند تكبيرها 150% و200%.
- **تقارير الأعطال:** إن أُغلق البرنامج بشكل غير متوقع يُحفظ تقرير في جهازك فقط، مع زر «انسخ التقرير» للصقه في بلاغ على GitHub. لا يُرسل شيء تلقائيًا.
- **التحديث:** موقّع، ويرفض البرنامج أي إصدار لا يحمل توقيع المطوّر.

**التحميل:** [RustPartitionManager.exe](https://github.com/Q8Xbox/Rust-Partition-Manager/releases/latest/download/RustPartitionManager.exe) من [صفحة الإصدارات](https://github.com/Q8Xbox/Rust-Partition-Manager/releases). ملف واحد بلا تثبيت، والرابط يعطي أحدث إصدار دائمًا.

تطوير **أ. فهد سعد الظفيري** · إنستغرام [@fahadsaldaferi](https://www.instagram.com/fahadsaldaferi/) · الترخيص: [MIT](LICENSE)

</div>
