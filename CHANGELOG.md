# Changelog

All notable changes to Rust Partition Manager. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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

[Unreleased]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.4...HEAD
[0.2.4]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/Q8Xbox/Rust-Partition-Manager/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/Q8Xbox/Rust-Partition-Manager/releases/tag/v0.2.2
