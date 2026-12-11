//! FUSE subsystem: a writable mount that exposes a backing filesystem plus
//! the generated virtual files `key` and `pub`.
//!
//! Layers:
//!
//! * [`backing`] provides a CryFS `rustfs` device for a plain directory or for
//!   an encrypted CryFS vault.
//! * [`overlay`] decorates such a device with the HDMaster virtual files.
//! * [`cli`] selects the backing and runs the mount.

pub mod backing;
pub mod cli;
pub mod generator;
pub mod overlay;
pub mod policy;
pub mod virtual_file;

pub use backing::{BackingStore, CryfsVault, PlainDevice};
pub use cli::{run_fuse, BackingArg, FuseArgs};
pub use generator::{FillerGenerator, Generator};
pub use overlay::HdMasterDevice;
pub use policy::{AlwaysExposePolicy, VirtualFilePolicy};
pub use virtual_file::VirtualFile;

use std::path::Path;

use cryfs_rustfs::object_based_api::{Config, MountOption, SessionACL};
use cryfs_rustfs::FsError;

/// Mount options shared by every backing.
pub(crate) fn mount_config(source: &Path) -> Config {
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(format!("hdmaster@{}", source.display())),
        MountOption::Subtype("hdmaster".to_owned()),
        // Let the kernel enforce the permission bits instead of calling back
        // into the filesystem for every access.
        MountOption::DefaultPermissions,
        MountOption::NoAtime,
    ];
    // Never widen access beyond the mounting user.
    config.acl = SessionACL::Owner;
    config
}

/// Error for mutating the generated virtual files.
///
/// The backing is writable, but `key` and `pub` are generated output. They are
/// read-only so a write can never be mistaken for a change to the generated
/// content.
pub(crate) fn read_only_error() -> FsError {
    FsError::Custom {
        error_code: libc::EROFS,
    }
}
