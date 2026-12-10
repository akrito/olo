//! Chrome launchers shared by Preferences and olo-chrome.

use std::{os::unix::fs::PermissionsExt as _, path::PathBuf};

pub const SYSTEM: &str = "/opt/google/chrome/google-chrome";

pub fn root() -> PathBuf {
    crate::data_dir().join("chrome")
}

pub fn runnable(path: PathBuf) -> Option<PathBuf> {
    if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
        return Some(path);
    }
    if path == std::path::Path::new(SYSTEM)
        && let Some(env_path) = std::env::var_os("PATH")
    {
        for name in ["google-chrome-stable", "google-chrome"] {
            for dir in std::env::split_paths(&env_path) {
                let cand = dir.join(name);
                if std::fs::metadata(&cand).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
                    return Some(cand);
                }
            }
        }
    }
    None
}
