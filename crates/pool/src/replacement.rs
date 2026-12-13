//! Check the next pool before releasing a listener or a sign-in.
//! The host and desktop use Armada's bounded reader, including on musl.
use std::{
    fs::File,
    io,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Path, PathBuf},
};

#[allow(dead_code)]
#[path = "../../armada-proto/src/handover.rs"]
mod handover;
pub use handover::{ACCOUNT_DESKTOP, ACCOUNT_HOST, report_accounts};

pub const INCOMPATIBLE: &str = "This version cannot run Account Pool. Install the matching Olo version.";

pub fn lock() -> io::Result<Option<File>> {
    handover::account_lock(&olo_xdg::config_dir())
}

pub fn required() -> bool {
    if crate::store::ownership_present(&crate::store::path()) || crate::ownership::status().is_some() {
        return true;
    }
    match std::fs::symlink_metadata(crate::clients::manifest_path()) {
        Ok(m) if m.is_file() => crate::clients::accounts_required().unwrap_or(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        _ => true,
    }
}

/// The store folder stays locked until exec or until the old pool retires.
/// A service command runs separately, so check the files even before the
/// process has opened its vault.
pub fn check(file: &File, role: &[u8]) -> io::Result<Option<File>> {
    let lock = lock()?;
    if required() && !handover::takes_accounts(file, role) {
        return Err(io::Error::other(INCOMPATIBLE));
    }
    Ok(lock)
}

/// The keeper needs the same executable as the successor, but only the
/// handover needs the lock. Return them separately.
pub struct Program(File);

impl Program {
    pub fn open(path: &Path, role: &[u8]) -> io::Result<(Self, Option<File>)> {
        let file = File::options().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path)?;
        let lock = check(&file, role)?;
        Ok((Self(file), lock))
    }

    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }
}
