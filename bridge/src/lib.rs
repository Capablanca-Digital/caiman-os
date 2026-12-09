//! Caimanos Bridge: import and migration from foreign hypervisors.

#[cfg(feature = "ssh")]
pub mod acquire;
pub mod disk;
pub mod qcow2;

#[cfg(feature = "ssh")]
pub use acquire::{acquire_disk, AcquireError, SshAuth, SshTarget};
pub use disk::{import_disk, inspect, DiskFormat, DiskInfo};
pub use qcow2::{ConvertStats, Qcow2Error, Qcow2Reader};
