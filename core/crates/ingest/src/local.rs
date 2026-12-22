//! Which files can stay mapped for as long as a design is open (#237).

use std::fs::File;
use std::path::Path;

/// Whether `file`, opened from `path`, is known to be on a disk of this machine.
///
/// There, a mapping outlives the replacement of the file. On a network drive it need not:
/// NFS drops a file that another machine has replaced, and the next page read from it ends
/// the process. What can't be told counts as not local.
#[cfg(target_os = "linux")]
pub fn is_local(file: &File, _path: &Path) -> bool {
    use std::os::fd::AsRawFd;

    // From statfs(2).
    const EXT: i64 = 0xEF53; // ext2, ext3 and ext4
    const XFS: i64 = 0x5846_5342;
    const BTRFS: i64 = 0x9123_683E;
    const ZFS: i64 = 0x2FC1_2FC1;
    const F2FS: i64 = 0xF2F5_2010;
    const BCACHEFS: i64 = 0xCA45_1A4E;
    const TMPFS: i64 = 0x0102_1994;
    const OVERLAY: i64 = 0x794C_7630;

    // SAFETY: `statfs` is plain integers, for which zeros are valid, and `fstatfs` gets an
    // open file and memory of the size it fills in.
    let (done, stat) = unsafe {
        let mut stat: libc::statfs = std::mem::zeroed();
        (libc::fstatfs(file.as_raw_fd(), &mut stat), stat)
    };
    #[allow(clippy::unnecessary_cast)] // the type depends on the target
    let kind = stat.f_type as i64 & 0xFFFF_FFFF; // signed, with 32 bits, on some
    done == 0
        && matches!(
            kind,
            EXT | XFS | BTRFS | ZFS | F2FS | BCACHEFS | TMPFS | OVERLAY
        )
}

#[cfg(target_os = "macos")]
pub fn is_local(file: &File, _path: &Path) -> bool {
    use std::os::fd::AsRawFd;

    // SAFETY: as for Linux.
    let (done, stat) = unsafe {
        let mut stat: libc::statfs = std::mem::zeroed();
        (libc::fstatfs(file.as_raw_fd(), &mut stat), stat)
    };
    done == 0 && stat.f_flags & libc::MNT_LOCAL as u32 != 0
}

#[cfg(windows)]
pub fn is_local(_file: &File, path: &Path) -> bool {
    use std::path::{Component, Prefix};

    // The full path of a file on a network drive names the server, whatever letter the
    // drive has.
    path.canonicalize().is_ok_and(|full| {
        matches!(full.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::VerbatimDisk(_)))
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn is_local(_file: &File, _path: &Path) -> bool {
    false
}
