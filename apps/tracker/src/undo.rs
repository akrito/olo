//! Edit ▸ Undo and Redo for what Tracker did to files (Ben, 2026-11-07:
//! "tracker needs to support undo for file/folder renames/moves/etc").
//!
//! Each step is what was done, as it was done: items moved (renamed, moved,
//! put back) from where to where, put in the Trash (from where, to where in
//! it), restored from it, or made (copied, duplicated, a new folder, links,
//! what was pasted). Undoing a step runs what takes it back as a job like
//! any other (on a worker, with progress, stoppable): moved items go back,
//! trashed ones are restored, restored ones go back in the Trash, made ones
//! go in the Trash. What that job did is then the step Redo takes back, and
//! the other way round, so both lists hold what was done and a step can go
//! back and forth as often as wanted, many files as one. When it can't any
//! more (an item since moved, renamed or gone, the Trash emptied, something
//! new where it would go back to), the job says so, plainly, and the step
//! goes.
//!
//! The history is the app's (`olo_kit::undo::History`, as every app's), for
//! every window (as Finder's): a rename in one window undoes from another.

use std::path::PathBuf;

use crate::ops::{Kind, Outcome, Targets};

/// What a step did.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Moved (renamed, moved, put back): from, to.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// The item and record as they arrived in the Trash.
    Trashed(Vec<olo_files::trash::Receipt>),
    /// Taken out of the Trash: where in the Trash, to.
    Restored(Vec<(PathBuf, PathBuf)>),
    /// Made: copies, a new folder, links, what was pasted.
    Made(Vec<PathBuf>),
    /// Desktop icons placed (dragged, cleaned up): no job, put back as
    /// they were at once (`desktop::Placed`).
    Placed(crate::desktop::Placed),
}

impl Change {
    pub fn is_empty(&self) -> bool {
        match self {
            Change::Moved(v) | Change::Restored(v) => v.is_empty(),
            Change::Trashed(v) => v.is_empty(),
            Change::Made(v) => v.is_empty(),
            Change::Placed(v) => v.is_empty(),
        }
    }

    /// The job that takes this step back. Placing icons needs no job.
    pub fn inverse(&self) -> Option<(Kind, Vec<PathBuf>, Targets)> {
        Some(match self {
            Change::Moved(pairs) => (Kind::PutBack, pairs.iter().map(|(_, to)| to.clone()).collect(), Targets::Paths(pairs.iter().map(|(from, _)| from.clone()).collect())),
            Change::Trashed(items) => (Kind::Restore, items.iter().map(|r| r.at.clone()).collect(), Targets::Trashed(items.clone())),
            Change::Restored(pairs) => (Kind::Trash, pairs.iter().map(|(_, to)| to.clone()).collect(), Targets::Paths(Vec::new())),
            Change::Made(paths) => (Kind::Trash, paths.clone(), Targets::Paths(Vec::new())),
            Change::Placed(_) => return None,
        })
    }

    /// What of this step is still to take back, after its inverse `did`
    /// what it did (a job's `Outcome::moved`: from, to): the items it
    /// didn't move that are still where the step left them. A step that
    /// was refused (something else has the name now) is whole again, to be
    /// tried once the name is free; an item that is gone — moved away,
    /// emptied from the Trash — is no longer part of it.
    pub fn left_after(&self, outcome: &Outcome) -> Change {
        let did = &outcome.moved;
        let waits = |at: &PathBuf| !did.iter().any(|(from, _)| from == at) && (crate::fs::is_remote(at) || std::fs::symlink_metadata(at).is_ok());
        match self {
            Change::Moved(pairs) => Change::Moved(pairs.iter().filter(|(_, to)| waits(to)).cloned().collect()),
            // The worker restores in order and stops at the first failure.
            // A busy item can be retried. A stale one cannot.
            Change::Trashed(items) => Change::Trashed(items[did.len() + usize::from(outcome.stale_trash)..].to_vec()),
            Change::Restored(pairs) => Change::Restored(pairs.iter().filter(|(_, to)| waits(to)).cloned().collect()),
            Change::Made(paths) => Change::Made(paths.iter().filter(|p| waits(p)).cloned().collect()),
            Change::Placed(_) => Change::Placed(Default::default()),
        }
    }

    /// Whether a step that put things in the Trash can still bring any of
    /// them back (the Trash was emptied: one that can't is no step any
    /// more). Every other kind of step: yes.
    pub fn still_in_the_trash(&self) -> bool {
        match self {
            Change::Trashed(items) => items.iter().take(8).any(|r| std::fs::symlink_metadata(&r.at).is_ok()),
            _ => true,
        }
    }

    /// What Edit ▸ Undo says after the step's name, so the person sees
    /// which one it takes back: the item's name, or how many items
    /// ("Undo Move “notes 3.txt”", "Undo Move (20 items)").
    pub fn what(&self) -> String {
        let leaf = |p: &PathBuf| olo_kit::tr!("“{}”", crate::fs::leaf_name(p)).to_string();
        let many = |n: usize| format!("({})", olo_kit::words::count(n as u64, "1 item", "{n} items"));
        match self {
            Change::Moved(pairs) | Change::Restored(pairs) => match pairs.as_slice() {
                [(_, to)] => leaf(to),
                more => many(more.len()),
            },
            Change::Trashed(items) => match items.as_slice() {
                [one] => leaf(&one.origin),
                more => many(more.len()),
            },
            Change::Made(paths) => match paths.as_slice() {
                [one] => leaf(one),
                more => many(more.len()),
            },
            Change::Placed(_) => String::new(),
        }
    }

    /// Icons' places the other way round: what putting them back did.
    pub fn swapped(moved: &crate::desktop::Placed) -> Change {
        Change::Placed(moved.iter().map(|(k, before, after)| (k.clone(), *after, *before)).collect())
    }

    /// What a finished job of `kind` did, from its outcome (some of it, if
    /// it stopped part way: what was done can still be undone).
    pub fn of(kind: Kind, outcome: &Outcome) -> Option<Change> {
        let c = match kind {
            Kind::Move | Kind::PutBack => Change::Moved(outcome.moved.clone()),
            Kind::Trash | Kind::RequestedTrash => Change::Trashed(outcome.trashed.clone()),
            Kind::Restore => Change::Restored(outcome.moved.clone()),
            Kind::Copy | Kind::Duplicate | Kind::Compress(_) | Kind::Extract => Change::Made(outcome.created.clone()),
            Kind::EmptyTrash | Kind::Delete => return None,
        };
        (!c.is_empty()).then_some(c)
    }
}

pub use olo_kit::undo::{History, Purpose};

/// What a job of `kind` is called as a step.
pub fn name_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Copy => "Copy",
        Kind::Move => "Move",
        Kind::Duplicate => "Duplicate",
        Kind::Trash | Kind::RequestedTrash => "Move to Trash",
        Kind::Restore => "Restore",
        Kind::EmptyTrash => "Empty Trash",
        Kind::Delete => "Delete",
        Kind::PutBack => "Move",
        Kind::Compress(_) => "Compress",
        Kind::Extract => "Extract",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops;
    use std::{fs as sfs, path::Path, sync::mpsc};

    fn run(kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, targets: impl Into<Targets>) -> Outcome {
        let (tx, rx) = mpsc::channel();
        ops::start(1, kind, sources, dest, targets, move |o| tx.send(o).unwrap());
        rx.recv_timeout(std::time::Duration::from_secs(75)).expect("Tracker's file job did not finish")
    }

    /// Undo or redo the top step as the app does: its inverse run, what
    /// that did recorded for the other list.
    fn turn(h: &mut History<Change>, redo: bool) -> Outcome {
        let step = if redo { h.take_redo() } else { h.take_undo() }.expect("a step");
        let (kind, sources, targets) = step.change.inverse().expect("a job");
        let o = run(kind, sources, None, targets);
        let purpose = if redo { Purpose::Redo } else { Purpose::Undo };
        let left = step.change.left_after(&o);
        if !left.is_empty() {
            h.put_back(purpose, step.name.clone(), left);
        }
        if let Some(change) = Change::of(kind, &o) {
            h.record(purpose, step.name, change);
        }
        o
    }

    /// An Undo that is refused — something else has the item's old name
    /// now — keeps its step: once the name is free the same Undo puts the
    /// item back, and an older step is never taken back in its place. (The
    /// refused step went without a word, and the next ⌘Z moved twenty files
    /// of an older move instead: QA 020.)
    #[test]
    fn a_refused_undo_keeps_its_step() {
        let scratch = crate::test_dir::new("refused-");
        let d = scratch.path();
        for sub in ["a", "b"] {
            sfs::create_dir_all(d.join(sub)).unwrap();
        }
        sfs::write(d.join("a/old.txt"), "old").unwrap();
        sfs::write(d.join("a/notes.txt"), "notes").unwrap();
        let mut h = History::default();
        for name in ["old.txt", "notes.txt"] {
            let o = run(Kind::Move, vec![d.join("a").join(name)], Some(d.join("b")), Vec::new());
            h.done(name_of(Kind::Move), Change::of(Kind::Move, &o).unwrap());
        }
        // (Something new where notes.txt was: its Undo is refused.)
        sfs::write(d.join("a/notes.txt"), "newer").unwrap();

        assert!(turn(&mut h, false).error.is_some(), "refused: nothing is replaced");
        assert_eq!(h.next_undo().map(|s| s.change.what()).as_deref(), Some("“notes.txt”"), "the same step is still the next, and named");
        assert!(d.join("b/old.txt").exists(), "the older move is untouched");
        // (The name freed: the same Undo puts it back.)
        sfs::remove_file(d.join("a/notes.txt")).unwrap();
        assert!(turn(&mut h, false).error.is_none());
        assert_eq!(sfs::read_to_string(d.join("a/notes.txt")).unwrap(), "notes");
        assert_eq!(h.next_undo().map(|s| s.change.what()).as_deref(), Some("“old.txt”"), "then the older one");
    }

    /// A move of many files undone puts each back where it was, and redone
    /// moves them again, as often as wanted; the menu names it.
    #[test]
    fn a_move_goes_back_and_forth() {
        let scratch = crate::test_dir::new("move-");
        let d = scratch.path();
        sfs::create_dir_all(d.join("a")).unwrap();
        sfs::create_dir_all(d.join("b")).unwrap();
        for n in ["x.txt", "y.txt"] {
            sfs::write(d.join("a").join(n), n).unwrap();
        }
        let mut h = History::default();
        assert_eq!((h.undo_label(), h.can_undo()), ("Undo".into(), false));
        let o = run(Kind::Move, vec![d.join("a/x.txt"), d.join("a/y.txt")], Some(d.join("b")), Vec::new());
        h.done(name_of(Kind::Move), Change::of(Kind::Move, &o).unwrap());
        assert_eq!(h.undo_label(), "Undo Move");
        for _ in 0..2 {
            let o = turn(&mut h, false);
            assert!(o.error.is_none(), "{o:?}");
            assert!(d.join("a/x.txt").exists() && d.join("a/y.txt").exists() && !d.join("b/x.txt").exists());
            assert_eq!(h.redo_label(), "Redo Move");
            assert!(!h.can_undo());
            let o = turn(&mut h, true);
            assert!(o.error.is_none(), "{o:?}");
            assert!(d.join("b/x.txt").exists() && d.join("b/y.txt").exists() && !d.join("a/x.txt").exists());
        }
    }

    /// A rename undone is the old name back; not over something that has
    /// taken it meanwhile, and not of something gone: said, and nothing
    /// touched.
    #[test]
    fn a_rename_undone_or_said_why_not() {
        let scratch = crate::test_dir::new("rename-");
        let d = scratch.path();
        sfs::write(d.join("new.txt"), "it").unwrap();
        let mut h = History::default();
        h.done("Rename", Change::Moved(vec![(d.join("old.txt"), d.join("new.txt"))]));
        let o = turn(&mut h, false);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(sfs::read_to_string(d.join("old.txt")).unwrap(), "it");
        // Redone, then something else takes the old name: Undo says so.
        turn(&mut h, true);
        sfs::write(d.join("old.txt"), "another").unwrap();
        let o = turn(&mut h, false);
        assert!(o.error.as_deref().is_some_and(|e| e.contains("something else is called “old.txt”")), "{o:?}");
        assert_eq!(sfs::read_to_string(d.join("old.txt")).unwrap(), "another");
        assert_eq!(sfs::read_to_string(d.join("new.txt")).unwrap(), "it");
        // Gone: said too.
        h.done("Rename", Change::Moved(vec![(d.join("a"), d.join("gone"))]));
        let o = turn(&mut h, false);
        assert!(o.error.as_deref().is_some_and(|e| e.contains("isn't there any more")), "{o:?}");
    }

    // Run each case in its own process so no other worker shares its Trash.
    fn private_trash(test: impl FnOnce(&Path)) {
        if let Some(home) = std::env::var_os("TRACKER_UNDO_HOME") {
            let root = Path::new(&home);
            assert_eq!(crate::fs::trash_dir(), root.join("data/Trash"));
            sfs::create_dir(root.join("data")).unwrap();
            return test(root);
        }
        let home = crate::test_dir::new("undo-trash-");
        let thread = std::thread::current();
        let name = thread.name().unwrap();
        let log = home.path().join("test.log");
        let output = sfs::File::create(&log).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("HOME", home.path())
            .env("TRACKER_UNDO_HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("OLO_LANGUAGE", "en")
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .unwrap();
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() >= HANG_GUARD {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{name} did not finish within {HANG_GUARD:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let report = sfs::read_to_string(log).unwrap();
        assert!(status.success() && report.contains("test result: ok. 1 passed;") && home.path().join("data").is_dir(), "{name} ({status})\n{report}");
    }

    fn trash_notes(root: &Path, replace: impl FnOnce(&Path, &Path, &Path)) {
        let original = root.join("notes");
        sfs::write(&original, "first").unwrap();
        let mut history = History::default();
        let o = run(Kind::Trash, vec![original.clone()], None, vec![]);
        assert!(o.error.is_none(), "{o:?}");
        history.done(name_of(Kind::Trash), Change::of(Kind::Trash, &o).unwrap());
        let slot = &o.moved[0].1;
        let (_, record) = crate::fs::trash_origin(slot).unwrap();
        replace(&original, slot, &record);
        let before = (sfs::read(slot).unwrap(), sfs::read(&record).unwrap());
        let o = turn(&mut history, false);
        assert!(o.error.as_deref().is_some_and(|e| e.contains("isn't in the Trash any more")), "Undo took a replacement: {o:?}");
        assert!(!original.exists() && !history.can_redo() && !history.can_undo());
        assert_eq!((sfs::read(slot).unwrap(), sfs::read(record).unwrap()), before);
    }

    #[test]
    fn trash_undo_leaves_a_later_file_of_the_same_name() {
        private_trash(|root| {
            trash_notes(root, |original, slot, _| {
                assert_eq!(olo_files::trash::put_back(slot).unwrap(), original);
                sfs::rename(original, root.join("saved")).unwrap();
                sfs::write(original, "second").unwrap();
                assert_eq!(olo_files::trash::move_to_trash(original).unwrap(), slot);
            });
            assert_eq!(sfs::read(root.join("saved")).unwrap(), b"first");
        });
    }

    #[test]
    fn trash_undo_refuses_a_new_record_even_with_the_same_words() {
        private_trash(|root| {
            trash_notes(root, |_, _, record| {
                let replacement = root.join("new.trashinfo");
                sfs::copy(record, &replacement).unwrap();
                sfs::rename(replacement, record).unwrap();
            });
        });
    }

    #[test]
    fn trash_undo_refuses_a_new_file_under_the_old_record() {
        private_trash(|root| {
            trash_notes(root, |_, slot, _| {
                let replacement = root.join("new");
                sfs::write(&replacement, "other").unwrap();
                sfs::rename(replacement, slot).unwrap();
            });
        });
    }

    #[test]
    fn trash_undo_never_creates_a_folder_named_by_an_edited_record() {
        private_trash(|root| {
            trash_notes(root, |_, _, record| {
                sfs::write(record, format!("[Trash Info]\nPath={}/elsewhere/notes\n", root.display())).unwrap();
            });
            assert!(!root.join("elsewhere").exists());
        });
    }

    #[test]
    fn trash_undo_keeps_an_untried_link_and_redo_remembers_its_new_slot() {
        private_trash(|root| {
            let (file, link) = (root.join("notes"), root.join("link"));
            sfs::write(&file, "first").unwrap();
            std::os::unix::fs::symlink("notes", &link).unwrap();
            let mut h = History::default();
            let o = run(Kind::RequestedTrash, vec![file.clone(), link.clone()], None, vec![]);
            assert!(o.error.is_none(), "{o:?}");
            h.done(name_of(Kind::RequestedTrash), Change::of(Kind::RequestedTrash, &o).unwrap());
            let (slot, link_slot) = (&o.moved[0].1, &o.moved[1].1);
            olo_files::trash::put_back(slot).unwrap();
            assert!(turn(&mut h, false).error.is_some());
            assert_eq!(h.next_undo().unwrap().change.what(), "“link”");
            let claim = crate::fs::claim(link_slot).unwrap();
            assert!(turn(&mut h, false).error.is_some());
            drop(claim);
            assert!(turn(&mut h, false).error.is_none());
            assert_eq!(sfs::read_link(&link).unwrap(), Path::new("notes"));
            sfs::write(link_slot, "taken").unwrap();
            assert!(turn(&mut h, true).error.is_none());
            assert!(turn(&mut h, false).error.is_none());
            assert_eq!(sfs::read_link(link).unwrap(), Path::new("notes"));
            assert_eq!(sfs::read(link_slot).unwrap(), b"taken");
        });
    }

    /// Icons put back where they were: what that did is the same places
    /// the other way round, so Redo puts them where they were dragged.
    #[test]
    fn icons_back_and_forth() {
        let moved = vec![("a.txt".to_owned(), Some([10.0, 20.0]), Some([300.0, 40.0])), ("b".to_owned(), None, Some([5.0, 5.0]))];
        let Change::Placed(back) = Change::swapped(&moved) else { panic!() };
        assert_eq!(back, vec![("a.txt".to_owned(), Some([300.0, 40.0]), Some([10.0, 20.0])), ("b".to_owned(), Some([5.0, 5.0]), None)]);
        assert!(Change::Placed(moved).inverse().is_none());
    }

    /// The inverse of each kind of step: moves back, the Trash's restores,
    /// what was made to the Trash.
    #[test]
    fn inverses() {
        let (a, b) = (Path::new("/a").to_path_buf(), Path::new("/t/a").to_path_buf());
        assert_eq!(Change::Moved(vec![(a.clone(), b.clone())]).inverse().unwrap(), (Kind::PutBack, vec![b.clone()], Targets::Paths(vec![a.clone()])));
        assert_eq!(Change::Restored(vec![(b.clone(), a.clone())]).inverse().unwrap(), (Kind::Trash, vec![a.clone()], Targets::Paths(vec![])));
        assert_eq!(Change::Made(vec![a.clone()]).inverse().unwrap(), (Kind::Trash, vec![a], Targets::Paths(vec![])));
    }
}
