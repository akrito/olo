//! A folder's view, as Tracker shows one: its folder as icons, mini icons,
//! a list or columns, the Navigator and the count bar; selecting, the
//! keyboard, dragging out and dropping in, a name edited in place, Undo,
//! Go to, and the folders followed as they change. Tracker's folder
//! windows, and the Armada app's file manager over a host's home.
//!
//! The view never changes a file or opens a window itself: it asks the
//! app that holds it ([`Holder`], [`FolderAsk`]), which runs the job (on
//! `olo-files`' rules) and tells the view what happened. A remote host's
//! files (`rex://HOST/PATH`) are reached through the app's [`remote::Remote`].

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;
#[cfg(test)]
mod date_test;

pub mod columns;
pub mod folder;
pub mod fs;
pub mod goto;
mod holder;
pub mod items;
pub mod launchers;
pub mod model;
pub mod remote;
mod shared;
pub mod sorts;
pub mod thumbs;
pub mod watch;
pub mod widths;

pub(crate) use holder::{appimages, archives, backups};
pub use holder::{FolderAsk, Holder, IncomingFiles, JobKind, ask, holder, set_holder};
pub use shared::*;

pub use fs::Entry;
/// How a window shows its folder; new windows follow Preferences ▸ Tracker.
pub use olo_protocol::FolderView as ViewMode;
