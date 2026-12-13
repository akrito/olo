//! Shared DiskBackup UI components, status copy, and Restore view.
//!
//! Used seamlessly by both the standalone Olo DiskBackup desktop app
//! (`apps/diskbackup`) and Olo Rex's per-host Backups tab and Restore window
//! in Preferences (`crates/rex-panels`, `apps/preferences`).

pub mod model;
pub mod restore;
pub mod ui;
pub mod words;

#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;

pub use model::{BackupAct, BackupMode, DriveChoices, RestoreEntry, RestoreProgress, Where, apply_settings_act};
