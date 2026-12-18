//! Rust Partition Manager: the parts that need no Windows calls.
//!
//! - `model`    what a disk, partition and volume are
//! - `table`    partition type codes in GPT and MBR
//! - `bootsect` recognising a volume from its first sector
//! - `layout`   partitions and free gaps in disk order (the disk map)
//! - `ops`      pending operations, the rules that protect a disk, and the simulation
//! - `script`   each operation as a PowerShell Storage-module script
//! - `update`   the signed release feed

pub mod bootsect;
pub mod layout;
pub mod model;
pub mod ops;
pub mod script;
pub mod table;
pub mod update;
