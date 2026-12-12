//! Mounts where even a metadata lookup can wait for a server.

use std::{
    collections::HashSet,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub const MOUNTINFO: &str = "/proc/self/mountinfo";

/// Network filesystems and triggers that can mount one on lookup.
const REMOTE_OR_TRIGGER: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "afs", "ceph", "glusterfs", "lustre", "davfs", "ncpfs", "coda", "autofs", "orangefs"];

/// One snapshot for a walk. The paths in mountinfo use the kernel's
/// spelling, even when the selected folder is a symbolic link.
#[derive(Default)]
pub struct Mounts(HashSet<PathBuf>);

impl Mounts {
    pub fn read(table: &Path) -> io::Result<Self> {
        let info = std::fs::read(table)?;
        let out = info
            .split(|&b| b == b'\n')
            .filter_map(|line| {
                // "ID PARENT MAJ:MIN ROOT POINT OPTIONS [TAGS…] - TYPE SOURCE OPTIONS"
                let dash = line.windows(3).position(|w| w == b" - ")?;
                let point = unescape(line[..dash].split(|&b| b == b' ').nth(4)?);
                let kind = line[dash + 3..].split(|&b| b == b' ').next()?;
                let far = kind == b"fuse" || kind == b"fuseblk" || kind.starts_with(b"fuse.") || kind.starts_with(b"fuseblk.") || REMOTE_OR_TRIGGER.iter().any(|n| n.as_bytes() == kind);
                far.then_some(point)
            })
            .collect();
        Ok(Self(out))
    }

    /// Keep the selected root itself, and return the mounts below it in
    /// the spelling the caller will get from read_dir.
    pub fn below(&self, root: &Path) -> HashSet<PathBuf> {
        let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        self.0
            .iter()
            .filter_map(|p| {
                let inside = p.strip_prefix(&real).ok().filter(|r| !r.as_os_str().is_empty())?;
                Some(root.join(inside))
            })
            .collect()
    }
}

/// A path as mountinfo writes it, with a space, tab, newline or backslash
/// as three octal digits ("Google\040Drive").
fn unescape(field: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field.get(i + 1..i + 4).filter(|d| field[i] == b'\\' && (b'0'..=b'3').contains(&d[0]) && d[1..].iter().all(|b| (b'0'..=b'7').contains(b)));
        if let Some(d) = octal {
            out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    PathBuf::from(std::ffi::OsStr::from_bytes(&out))
}
