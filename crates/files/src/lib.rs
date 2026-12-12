//! The rules about files that Olo's file managers share, each kept once
//! and tested here once (Tracker's, the Armada app's over a host's home
//! through its daemon): what a Trash record says and how an item is put
//! back ([`trash`]), a rename that never goes over anything ([`file`]),
//! the name a copy gets where one is there ([`names`]), what counts as
//! progress and what Stop leaves ([`progress`], [`copy`]).
//!
//! Nothing of a desktop's: no kit, no D-Bus, no Wayland, so the Armada
//! daemon (a static build) has the same rules as Tracker; and nothing of
//! a search's (Find's engine is `olo-find`, the file index
//! `olo-file-index`), since every app has this crate through olo-xdg.

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

pub mod copy;
pub mod file;
pub mod mounts;
pub mod names;
pub mod progress;
pub mod trash;
