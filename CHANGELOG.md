# Changelog

All notable changes to Rust Partition Manager. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.2.6] - 2026-12-18

### Added
- **Clone onto a smaller or larger disk:** the largest partition (Windows' own, when there) is
  shrunk or grown to fit, and the partitions after it move with it. Shrinking goes through
  Windows on the source first and gives the source its size back after. A copy of the Windows
  disk keeps its identity and turns its recovery environment back on at its first start.
- **BitLocker data volumes move, resize and copy** instead of being refused: protection is
  suspended for the change and turned back on after it. A move sets the disk offline while the
  bytes move; copies and images stay encrypted.
- **Incremental backups:** a scheduled backup can save only what changed since the image before
  it (a differencing VHDX), six times after each full image. Old images are deleted a whole row
  at a time.
- **Network folders for backups** (`\\server\share`), with an optional user name and a password
  kept encrypted for this PC in a file only SYSTEM and administrators can read.
- **A notification when a scheduled backup fails**, for whoever is signed in, and at the next
  sign-in for a failure not yet seen.
- **Open files** in a backup image to copy single files out, without restoring it and without
  writing to it.

### Changed
- An encrypted volume on the disk Windows runs from can be resized but not moved.
- The real-disk test covers clones onto smaller and larger disks, BitLocker, images of changes,
  files taken from an image and a network share; the screen check covers 116 screens.

## [0.2.5] - 2026-12-18

### Added
- **Scheduled backups:** a disk or a partition saved to a VHDX image every day or every week,
  keeping the last 2 to 10 images. They run as a Windows scheduled task, and their settings are
  kept in `Program Files`, where only an administrator can change them. Tools shows each job's
  last run, and **Run now** starts one at once.
- **A USB drive to install Windows** from a Windows ISO, bootable on UEFI and BIOS PCs. An
  `install.wim` over 4 GB is split so it fits on FAT32.
- **Erase a whole disk:** zeros over every sector, or the SSD's own secure erase with a fall-back
  to zeros. It needs a second confirmation, and the disk Windows runs from is refused.
- **Health alerts** checked at start: a disk reporting a problem, running hot, nearly worn out,
  or with new read or write errors since the last check is marked in the menu and on Disks.
- **SSD alignment check:** a partition that does not start on a 4 KiB boundary is marked
  *Not aligned*, with one click to move it onto one.
- Every move, copy and clone reads back what it wrote and compares it with the original before
  it counts as done.
- Logical partitions inside an MBR extended partition can be moved, copied, recovered, cloned
  and saved to an image; their chain of tables is rewritten for them.
- With Windows' Animation effects turned off, nothing in the app moves.

### Changed
- In a dialog, Tab stays inside the dialog, and the focused control scrolls into view.
- Disk actions always sit on their own row under the disk's name.
- The screen check now covers 110 screens.

## [0.2.4] - 2026-12-18

### Added
- **Restore table** gives the partitions back the drive letters they had when the table was
  saved, when those letters are still free.
- Crash reports, kept on your PC only. If the app closes unexpectedly, the next start offers the
  report with **Copy the report**, ready to paste into a GitHub issue. Nothing is sent
  automatically.
- Keyboard access everywhere: every control is a Tab stop, works with Enter or Space, and shows
  a focus ring.
- Narrator: partitions read as list items with their size and selection, the menu as tabs, and
  the status of an apply is announced as it changes.
- High contrast: with a Windows contrast theme on, the app takes all its colours from it, and
  follows the setting while it is open.
- A compact layout for narrow windows, so the app fits at 150% and 200% display scaling on a
  1920×1080 screen.
- The screen check (`tools/check-screens.ps1`): 66 screens are compared with approved images
  before every release.
- Continuous integration on GitHub Actions, issue forms, and a security policy.

## [0.2.3] - 2026-12-18

### Added
- Save a disk or a partition to a VHDX image file, and restore it onto a disk. On NTFS only the
  space in use is copied. Windows opens an image as a disk, so single files can be taken out.
- Partition tables are saved before every apply. History offers **Restore table** for each disk
  a session changed, and the current table is saved first, so a restore can be undone too.
- A detailed log of every apply: commands and their output, times, errors, and the disks before
  and after. Open it from History to attach when asking for support.
- A move keeps a progress journal and goes on from where it stopped after a power cut or an error
  (**Finish the move**). Until it is complete, the partition carries a type Windows leaves alone.
- An end-to-end test on real virtual disks (`tools/test-vhdx.ps1`).

### Changed
- BitLocker-encrypted partitions are recognised and never moved, copied or cloned sector by
  sector, with a message that says why.

### Fixed
- A new, blank disk now shows as not initialized and can be initialized.

## [0.2.2] - 2026-12-18

The first public release.

### Added
- Partitions: create, delete, format, resize, split, move, copy and merge. Change the letter or
  label, hide and show, check and repair, convert FAT32 to NTFS, and wipe free space.
- Disks: initialize, clone a whole disk, and convert between MBR and GPT without erasing files.
  Find and bring back deleted partitions, and repair the boot files.
- Disk health, space analysis, a surface test and a Windows 11 readiness check.
- Every change goes into a plan that is simulated in full, then checked again just before it runs
  in a single elevated step. No kernel driver is installed.
- English and a full right-to-left Arabic interface; light and dark themes follow the system.
- Signed self-update from **About → Check for updates**.

[Unreleased]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.6...HEAD
[0.2.6]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/Q8Xbox/Rust-Partition-Manager/releases/tag/v0.2.2
