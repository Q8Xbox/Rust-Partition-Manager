//! Rust Partition Manager: what it needs from Windows.
//!
//! - `disks`   read partition tables, devices and volumes (no administrator rights needed)
//! - `raw`     the disk engine: move, copy, clone, recover, convert keeping data (administrator)
//! - `log`     the apply log: commands, times and errors, for support
//! - `net`     a network folder, connected with a user name and password while it is used
//! - `notify`  a notification in the taskbar's corner (a backup that failed)
//! - `recover` find partitions whose table entry was lost (administrator)
//! - `storage` run Storage-module scripts: changes, supported sizes, disk health
//! - `system`  elevation, accent colour, icon font, title bar, browser
//! - `surface` read every sector of a disk to find unreadable ones (administrator)
//! - `update`  HTTPS download (WinHTTP), SHA-256 and RSA signature checks (CNG)
//! - `win11`   what Windows 11 asks of this PC (firmware, Secure Boot, TPM, processor)

pub mod disks;
pub mod log;
pub mod net;
pub mod notify;
pub mod raw;
pub mod recover;
pub mod storage;
pub mod surface;
pub mod system;
pub mod update;
pub mod win11;
