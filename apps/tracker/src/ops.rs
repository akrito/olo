//! File operations — copy, move, duplicate, move to Trash, restore from
//! the Trash, empty Trash, compress, extract —
//! on worker threads, with live progress and cancellation, so Tracker never
//! blocks however big the job (see "The responsiveness rule").
//!
//! Each reports what it did (`Outcome`: what it made, what it moved from
//! where to where), which is what Edit ▸ Undo takes back (`undo.rs`);
//! `Kind::PutBack` takes items back to exactly where they were.
//!
//! Copies use `copy_file_range` in chunks: zero-copy in the kernel (and
//! reflinks on btrfs) while still reporting progress and checking for Stop
//! between chunks. Moves on one file system are no-replace renames; across
//! file systems they copy into a stage of their own on the destination's
//! volume, publish it whole, and only then let go of the source — leaf by
//! leaf, each verified, so nothing new or changed in it is ever removed. A
//! crash can leave an abandoned stage (before the publish) or the whole copy
//! at its name with some or all of the source (after it).

use std::{
    ffi::{OsStr, OsString},
    fs::{self as sfs, File},
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use crate::fs;
use olo_files::trash::Receipt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
    Duplicate,
    Trash,
    RequestedTrash,
    /// Put items in the Trash back where they came from.
    Restore,
    EmptyTrash,
    /// Permanently delete remote items on a Rex host (confirmed first).
    Delete,
    /// Each source back to exactly its target (`start_to`): a move
    /// undone. Not over anything now there, nor of anything gone.
    PutBack,
    /// The sources into a new archive of this format, beside them
    /// (`olo_archive`).
    Compress(olo_archive::Format),
    /// Each archive's contents out beside it (or into `dest`).
    Extract,
}

pub use olo_files::progress::{CancelWake, Progress};

impl From<olo_folder_view::JobKind> for Kind {
    fn from(kind: olo_folder_view::JobKind) -> Kind {
        use olo_folder_view::JobKind as J;
        match kind {
            J::Copy => Kind::Copy,
            J::Move => Kind::Move,
            J::Duplicate => Kind::Duplicate,
            J::Trash => Kind::Trash,
            J::Restore => Kind::Restore,
            J::EmptyTrash => Kind::EmptyTrash,
            J::Delete => Kind::Delete,
        }
    }
}

pub struct Job {
    pub id: u64,
    pub kind: Kind,
    /// "Copying 3 items to “Documents”".
    pub title: String,
    /// "Finished copying 3 items to “Documents”", for a notification.
    pub finished: String,
    /// Where the items went, if anywhere.
    pub dest: Option<PathBuf>,
    /// What it was started on (to run it again with a password).
    pub sources: Vec<PathBuf>,
    pub progress: Arc<Progress>,
    pub cancel: Arc<AtomicBool>,
    pub cancel_wake: Arc<CancelWake>,
    pub started: Instant,
}

impl Job {
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.cancel_wake.wake();
    }
}

/// An Undo of a Trash move needs the original pair, even when its
/// slot has the same name as the item there today.
#[derive(Debug, PartialEq)]
pub enum Targets {
    Paths(Vec<PathBuf>),
    Trashed(Vec<Receipt>),
}

impl From<Vec<PathBuf>> for Targets {
    fn from(paths: Vec<PathBuf>) -> Self {
        Self::Paths(paths)
    }
}

/// What a finished job did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// New items (copies, moved items at their new paths).
    pub created: Vec<PathBuf>,
    /// What was moved (moved, put back, trashed, restored): from, to.
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub trashed: Vec<Receipt>,
    /// Drop this entry from Undo even if something else occupies its slot.
    pub stale_trash: bool,
    pub error: Option<String>,
    pub cancelled: bool,
    /// An archive wants a password: none was given (false), or the one
    /// given was wrong (true).
    pub needs_password: Option<bool>,
    /// What an emptying couldn't remove, and why, for a warning alert: the
    /// rest went, and this is no failure.
    pub stayed: Option<Leftovers>,
}

pub use olo_folder_view::Leftovers;

fn title(kind: Kind, sources: &[PathBuf], dest: Option<&Path>) -> String {
    let what = match sources {
        [one] => format!("“{}”", fs::leaf_name(one)),
        many => format!("{} items", many.len()),
    };
    let to = dest.map(|d| format!(" to “{}”", fs::display_name(d))).unwrap_or_default();
    match kind {
        Kind::Copy => format!("Copying {what}{to}"),
        Kind::Move => format!("Moving {what}{to}"),
        Kind::Duplicate => format!("Duplicating {what}"),
        Kind::Trash | Kind::RequestedTrash => olo_kit::tr!("Moving {} to the Trash", what),
        Kind::Restore => format!("Restoring {what}"),
        Kind::EmptyTrash => olo_kit::words::tr("Emptying the Trash").into(),
        Kind::Delete => olo_kit::tr!("Deleting {}", what),
        Kind::PutBack => olo_kit::tr!("Putting {} back", what),
        Kind::Compress(f) => format!("Compressing {what} ({})", f.label()),
        Kind::Extract => format!("Extracting {what}"),
    }
}

/// The job's title once it is done: "Finished copying …".
fn finished(kind: Kind, sources: &[PathBuf], dest: Option<&Path>) -> String {
    let t = title(kind, sources, dest);
    let mut lower = t.chars();
    let first = lower.next().map(|c| c.to_lowercase().collect::<String>()).unwrap_or_default();
    format!("Finished {first}{}", lower.as_str())
}

/// Start a job on a worker thread. Targets hold paths for Put Back or
/// receipts for Undo. The worker calls `done` when the job ends.
#[cfg(test)]
pub fn start(id: u64, kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, targets: impl Into<Targets>, done: impl FnOnce(Outcome) + Send + 'static) -> Job {
    start_with(id, kind, sources, dest, targets, None, done)
}

/// `start`, with an archive's password (Compress, Extract).
pub fn start_with(id: u64, kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, targets: impl Into<Targets>, password: Option<String>, done: impl FnOnce(Outcome) + Send + 'static) -> Job {
    let targets = targets.into();
    let job = Job {
        id,
        kind,
        title: title(kind, &sources, dest.as_deref()),
        finished: finished(kind, &sources, dest.as_deref()),
        dest: dest.clone(),
        sources: sources.clone(),
        progress: Arc::new(Progress { counting: AtomicBool::new(true), ..Default::default() }),
        cancel: Arc::new(AtomicBool::new(false)),
        cancel_wake: Arc::new(CancelWake::new()),
        started: Instant::now(),
    };
    let (progress, cancel, cancel_wake) = (job.progress.clone(), job.cancel.clone(), job.cancel_wake.clone());
    std::thread::Builder::new()
        .name("tracker-op".into())
        .spawn(move || {
            let w = Worker { p: &progress, cancel: &cancel, cancel_wake: &cancel_wake };
            let mut out = Outcome::default();
            let (targets, receipts) = match targets {
                Targets::Paths(paths) => (paths, None),
                Targets::Trashed(items) => (Vec::new(), Some(items)),
            };
            let r = match kind {
                Kind::Compress(_) | Kind::Extract => w.archive(kind, &sources, dest.as_deref(), targets.first().map(PathBuf::as_path), password.as_deref(), &mut out),
                _ => w.run(kind, &sources, dest.as_deref(), &targets, receipts.as_deref(), &mut out),
            };
            match r {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => out.cancelled = true,
                Err(e) => out.error = Some(e.to_string()),
            }
            done(out);
        })
        .expect("thread");
    job
}

/// Keep the checked directory open until the last move finishes. The
/// Trash record needs the actual file name, never a temporary fd path.
struct CheckedSource {
    _parent: File,
    at: PathBuf,
    origin: PathBuf,
}

fn trash_sources(sources: &[PathBuf], trash: &Path, home: &Path) -> io::Result<Vec<CheckedSource>> {
    use std::os::unix::fs::OpenOptionsExt;

    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, olo_kit::words::tr("Choose separate items outside the Trash. Leave your home folder and folders that contain the Trash in place."));
    let disjoint = |a: &Path, b: &Path| !a.starts_with(b) && !b.starts_with(a);
    let check = |p: &Path, trash: &Path, home: &Path| {
        if p.to_str().is_none() || !p.is_absolute() || p.components().any(|c| c == std::path::Component::ParentDir) || !disjoint(p, trash) || home.starts_with(p) {
            return Err(invalid());
        }
        Ok(())
    };
    for p in sources {
        check(p, trash, home)?;
    }
    // Check both spellings. A parent can be an alias for the Trash.
    sfs::create_dir_all(trash)?;
    real_folders(&trash.join("files"), &trash.join("info")).map_err(|_| invalid())?;
    let real_trash = trash.canonicalize()?;
    let real_home = home.canonicalize()?;
    let mut checked = Vec::with_capacity(sources.len());
    for p in sources {
        let leaf = p.file_name().ok_or_else(invalid)?;
        let parent = sfs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY).open(p.parent().ok_or_else(invalid)?)?;
        let handle = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
        let resolved = sfs::read_link(&handle)?;
        let actual = parent.metadata()?;
        let named = sfs::metadata(&resolved)?;
        if (actual.dev(), actual.ino()) != (named.dev(), named.ino()) {
            return Err(invalid());
        }
        let origin = resolved.join(leaf);
        check(&origin, &real_trash, &real_home)?;
        let at = handle.join(leaf);
        sfs::symlink_metadata(&at)?;
        checked.push(CheckedSource { _parent: parent, at, origin });
    }
    for mut names in [sources.iter().collect::<Vec<_>>(), checked.iter().map(|item| &item.origin).collect()] {
        names.sort_unstable();
        if names.windows(2).any(|pair| !disjoint(pair[0], pair[1])) {
            return Err(invalid());
        }
    }
    Ok(checked)
}

struct Worker<'a> {
    p: &'a Progress,
    cancel: &'a AtomicBool,
    cancel_wake: &'a CancelWake,
}

use olo_files::progress::cancelled;

/// Attach the item's name to an error, for the alert.
fn context(e: io::Error, p: &Path) -> io::Error {
    if e.kind() == io::ErrorKind::Interrupted {
        return e;
    }
    io::Error::new(e.kind(), format!("“{}”: {e}", fs::leaf_name(p)))
}

impl Worker<'_> {
    /// Compress or extract (`olo_archive`), its progress as bytes of the
    /// whole; what it made in `out.created`.
    fn archive(&self, kind: Kind, sources: &[PathBuf], dest: Option<&Path>, named: Option<&Path>, password: Option<&str>, out: &mut Outcome) -> io::Result<()> {
        let p = self.p;
        let mut progress = |pr: &olo_archive::Progress| {
            p.total_bytes.store(pr.total, Ordering::Relaxed);
            p.done_bytes.store(pr.done, Ordering::Relaxed);
            if pr.total > 0 {
                p.counting.store(false, Ordering::Relaxed);
            }
            if let Ok(mut c) = p.current.lock() {
                *c = pr.item.rsplit('/').next().unwrap_or(&pr.item).to_owned();
            }
        };
        let ctl = olo_archive::Control::new(self.cancel, &mut progress);
        let result = match kind {
            Kind::Compress(format) => {
                let dir = match dest {
                    Some(d) => d.to_owned(),
                    None => sources.first().and_then(|s| s.parent()).unwrap_or(Path::new("/")).to_owned(),
                };
                // (Named by Compress As…, or after what's in it.)
                let to = olo_archive::unique(&named.map(Path::to_owned).unwrap_or_else(|| dir.join(olo_archive::archive_name(sources, format))));
                olo_archive::compress(sources, format, &to, password, &ctl).map(|()| out.created.push(to))
            }
            _ => sources.iter().try_for_each(|s| {
                let into = dest.map(Path::to_owned).unwrap_or_else(|| s.parent().unwrap_or(Path::new("/")).to_owned());
                olo_archive::extract(s, &into, password, &ctl).map(|made| out.created.extend(made))
            }),
        };
        match result {
            Ok(()) => Ok(()),
            Err(olo_archive::Error::Cancelled) => Err(cancelled()),
            Err(olo_archive::Error::Password(wrong)) => {
                out.needs_password = Some(wrong);
                Ok(())
            }
            Err(e) => Err(io::Error::other(e.to_string())),
        }
    }

    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(cancelled()) } else { Ok(()) }
    }

    fn run(&self, kind: Kind, sources: &[PathBuf], dest: Option<&Path>, targets: &[PathBuf], receipts: Option<&[Receipt]>, out: &mut Outcome) -> io::Result<()> {
        let created = &mut out.created;
        let moved = &mut out.moved;
        let any_remote = sources.iter().any(|s| fs::is_remote(s)) || dest.is_some_and(fs::is_remote) || targets.iter().any(|t| fs::is_remote(t));
        if any_remote || kind == Kind::Delete {
            return self.run_remote(kind, sources, dest, targets, out);
        }
        match kind {
            Kind::Copy | Kind::Duplicate => {
                for s in sources {
                    self.measure(s)?;
                }
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    let dir = match dest {
                        Some(d) => d.to_owned(),
                        None => s.parent().unwrap_or(Path::new("/")).to_owned(),
                    };
                    let target = fs::copy_target(s, &dir);
                    created.push(target.clone());
                    if let Err(e) = self.copy(s, &target) {
                        created.pop();
                        return Err(e);
                    }
                }
            }
            Kind::Move => {
                let dir = dest.ok_or_else(|| io::Error::other("no destination"))?;
                self.measure_moves(sources.iter().map(|s| (s.as_path(), dir.to_path_buf())))?;
                for s in sources {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    // (Into the folder it is in already — Cut, then Paste
                    // where it was: nothing to do, and no step for Undo. Its
                    // own name counted as taken, so it was renamed "shots 2"
                    // with no word: QA 025.)
                    if s.parent().is_some_and(|here| same_folder(here, dir)) {
                        self.p.done_items.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let mut mover = Moving::new(self, s, dir);
                    let went = fs::move_into_free(dir, s.file_name().unwrap_or_default(), s, |_, to| mover.to(to)).map_err(|e| context(e, s));
                    let target = moved_or(went, &mut mover, s, &mut out.stayed)?;
                    moved.push((s.clone(), target.clone()));
                    created.push(target);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::PutBack => {
                self.measure_moves(sources.iter().zip(targets).map(|(s, target)| (s.as_path(), standing(target.parent().unwrap_or(Path::new("/"))))))?;
                for (s, target) in sources.iter().zip(targets) {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    if sfs::symlink_metadata(s).is_err() {
                        return Err(io::Error::other(olo_kit::tr!("“{}” isn't there any more", name(s))));
                    }
                    if sfs::symlink_metadata(target).is_ok() {
                        return Err(io::Error::other(olo_kit::tr!("something else is called “{}” there now", name(target))));
                    }
                    // Its folder may have gone meanwhile: made again.
                    let dir = target.parent().unwrap_or(Path::new("/"));
                    sfs::create_dir_all(dir).map_err(|e| context(e, dir))?;
                    let mut mover = Moving::new(self, s, dir);
                    let went = mover.to(target).map(|()| target.clone()).map_err(|m| match m {
                        fs::Moved::Nowhere(e) if e.raw_os_error() == Some(libc::EEXIST) => io::Error::other(olo_kit::tr!("something else is called “{}” there now", name(target))),
                        fs::Moved::Nowhere(e) | fs::Moved::There(e) => context(e, s),
                    });
                    moved_or(went, &mut mover, s, &mut out.stayed)?;
                    moved.push((s.clone(), target.clone()));
                    created.push(target.clone());
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Trash | Kind::RequestedTrash => {
                let trash = fs::trash_dir();
                let checked = (kind == Kind::RequestedTrash).then(|| trash_sources(sources, &trash, &fs::home())).transpose()?;
                let items = sources.iter().enumerate().map(|(i, p)| checked.as_ref().map_or((p, p), |items| (&items[i].at, &items[i].origin)));
                let into = standing(&trash);
                self.measure_moves(items.clone().map(|(s, _)| (s.as_path(), into.clone())))?;
                for (s, origin) in items {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(origin));
                    // (A copy across volumes is staged in the Trash's own folder,
                    // out of `files` and `info`, so an Empty Trash can't retire
                    // the copy; its record is in `info`, which one running
                    // alongside can still retire — BUG-22.)
                    let mut mover = Moving::new(self, s, &trash);
                    let receipt = olo_files::trash::move_to_trash_recorded(&trash, s, origin, || self.check(), |_, to| mover.publish_to_trash(to)).map_err(|e| context(e, origin))?;
                    let target = moved_or(Ok(receipt.at.clone()), &mut mover, origin, &mut out.stayed)?;
                    moved.push((origin.clone(), target));
                    out.trashed.push(receipt);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Restore => {
                if let Some(items) = receipts {
                    if items.iter().map(|r| &r.at).ne(sources) {
                        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Undo needs one receipt per Trash item"));
                    }
                    self.measure_moves(items.iter().map(|r| (r.at.as_path(), r.origin.parent().map(standing).unwrap_or_else(|| r.at.clone()))))?;
                } else {
                    self.measure_moves(sources.iter().map(|s| (s.as_path(), fs::trash_origin(s).ok().and_then(|(origin, _)| origin.parent().map(standing)).unwrap_or_else(|| s.to_path_buf()))))?;
                }
                for (i, s) in sources.iter().enumerate() {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    // Hold the claim through publication and removal of the record.
                    // No destination folder is made for a stale Undo.
                    let claim = if let Some(items) = receipts {
                        let Some(claim) = items[i].claim()? else {
                            out.stale_trash = true;
                            return Err(io::Error::other(olo_kit::tr!("“{}” isn't in the Trash any more", fs::leaf_name(&items[i].origin))));
                        };
                        claim
                    } else {
                        if sfs::symlink_metadata(s).is_err() {
                            return Err(io::Error::other(olo_kit::tr!("“{}” isn't in the Trash any more", s.file_name().unwrap_or_default().to_string_lossy())));
                        }
                        fs::claim(s)?
                    };
                    let origin = claim.origin().to_owned();
                    let dir = origin.parent().ok_or_else(|| io::Error::other("no folder to restore into"))?;
                    // Its folder may have gone too; something new in its
                    // place keeps its name and this one gets a number.
                    sfs::create_dir_all(dir).map_err(|e| context(e, dir))?;
                    let mut mover = Moving::new(self, s, dir);
                    let went = fs::move_into_free(dir, origin.file_name().unwrap_or_default(), s, |_, to| mover.to(to)).map_err(|e| context(e, s));
                    let target = moved_or(went, &mut mover, s, &mut out.stayed)?;
                    claim.done();
                    moved.push((s.clone(), target.clone()));
                    created.push(target);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            // (Run by `archive` or `run_remote`.)
            Kind::Compress(_) | Kind::Extract | Kind::Delete => {}
            Kind::EmptyTrash => out.stayed = self.empty_trash_at(&fs::trash_dir())?,
        }
        Ok(())
    }

    /// Add `p`'s bytes and items to the totals.
    fn measure(&self, p: &Path) -> io::Result<()> {
        self.check()?;
        let md = sfs::symlink_metadata(p).map_err(|e| context(e, p))?;
        self.p.total_items.fetch_add(1, Ordering::Relaxed);
        if md.is_dir() {
            for e in sfs::read_dir(p).map_err(|e| context(e, p))?.flatten() {
                self.measure(&e.path())?;
            }
        } else if md.is_file() {
            self.p.total_bytes.fetch_add(md.len(), Ordering::Relaxed);
        }
        Ok(())
    }

    /// The bytes a move of `p` will copy, added to the job's total before
    /// anything moves (a Stop ends it; what can't be read is met by the
    /// copy itself). Its items aren't counted: a move counts what was
    /// chosen.
    fn measure_bytes(&self, p: &Path) -> io::Result<()> {
        self.check()?;
        let Ok(md) = sfs::symlink_metadata(p) else { return Ok(()) };
        if md.is_dir() {
            if let Ok(entries) = sfs::read_dir(p) {
                for e in entries.flatten() {
                    self.measure_bytes(&e.path())?;
                }
            }
        } else if md.is_file() {
            self.p.total_bytes.fetch_add(md.len(), Ordering::Relaxed);
        }
        Ok(())
    }

    /// A move's totals, known before it starts: the items as chosen, and
    /// the bytes of each one that goes to another file system (`moves`:
    /// each source and the folder it goes into), measured once here. (Each
    /// was measured as its own copy began, and counted every file in it as
    /// an item: "Moving 2 items" read "3 of 4 items", and the bar filled,
    /// then fell back as the next one's bytes arrived — QA 019.)
    fn measure_moves<'m>(&self, moves: impl Iterator<Item = (&'m Path, PathBuf)>) -> io::Result<()> {
        let mut items = 0;
        for (from, into) in moves {
            items += 1;
            if crosses(from, &into) {
                self.measure_bytes(from)?;
            }
        }
        self.p.total_items.store(items, Ordering::Relaxed);
        self.p.counting.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn count_items(&self, p: &Path) -> io::Result<()> {
        self.check()?;
        self.p.total_items.fetch_add(1, Ordering::Relaxed);
        if sfs::symlink_metadata(p)?.is_dir() {
            // (A folder that can't be read is an error, not an empty one.)
            for e in sfs::read_dir(p)? {
                self.count_items(&e?.path())?;
            }
        }
        Ok(())
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.copy_as(from, to, true)
    }

    /// [`Self::copy`], each entry counted as an item done or not (`items`:
    /// a copy's own count is of entries; a move's is of what was chosen,
    /// counted by the move).
    fn copy_as(&self, from: &Path, to: &Path, items: bool) -> io::Result<()> {
        self.check()?;
        self.p.set_current(fs::leaf_name(from));
        let md = sfs::symlink_metadata(from).map_err(|e| context(e, from))?;
        let r = if md.file_type().is_symlink() {
            std::os::unix::fs::symlink(sfs::read_link(from)?, to)
        } else if md.is_dir() {
            sfs::create_dir(to).map_err(|e| context(e, to))?;
            for entry in sfs::read_dir(from).map_err(|e| context(e, from))? {
                let e = entry.map_err(|err| context(err, from))?;
                self.copy_as(&e.path(), &to.join(e.file_name()), items)?;
            }
            sfs::set_permissions(to, md.permissions())
        } else if md.is_file() {
            self.copy_file(from, to, &md)
        } else if std::os::unix::fs::FileTypeExt::is_fifo(&md.file_type()) {
            // (A named pipe is made again, never opened: opened for
            // reading it waits for a writer that may never come, and no
            // Stop could wake the copy — BUG-23.)
            use std::os::unix::{ffi::OsStrExt as _, fs::PermissionsExt as _};
            let name = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name that can’t be given to the kernel"))?;
            // SAFETY: `name` is NUL-terminated and outlives the call.
            if unsafe { libc::mkfifo(name.as_ptr(), md.permissions().mode() & 0o7777) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        } else {
            // (A socket or a device: nothing a copy can make again, and
            // nothing to open.)
            Err(io::Error::other(olo_kit::tr!("it is a socket or a device, which can’t be copied")))
        };
        if items {
            self.p.done_items.fetch_add(1, Ordering::Relaxed);
        }
        r.map_err(|e| context(e, from))
    }

    fn copy_file(&self, from: &Path, to: &Path, md: &sfs::Metadata) -> io::Result<()> {
        olo_files::copy::copy_file(from, to, md, self.p, self.cancel)
    }

    /// Delete `p` (recursively), counting items as it goes.
    /// `p` removed (a folder through the permission-aware walk, which makes
    /// the person's own folders writable as it goes, as Finder and Files do,
    /// and never follows a link). `gone` counts the entries removed, so an
    /// item that stopped part way is known to have lost some of what was in
    /// it.
    fn remove(&self, p: &Path, gone: &mut u64) -> io::Result<()> {
        self.check()?;
        self.p.set_current(fs::leaf_name(p));
        let md = sfs::symlink_metadata(p)?;
        if md.is_dir() {
            self.p.done_items.fetch_add(1, Ordering::Relaxed);
            // (What it removed, on the way out as on the way through: a
            // folder that fails part way still says what went. And each
            // folder's own mode, kept in its stage before the walk changes
            // it: a walk that never finishes — Tracker killed, the power
            // gone — leaves what puts it back, `restore_modes`.)
            let journal = mode_journal(p);
            remove_tree_noting(
                p,
                &mut |q| {
                    self.p.set_current(fs::leaf_name(q));
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
                &mut || self.check(),
                gone,
                &mut |folder, mode| {
                    if let Some((journal, root)) = &journal {
                        note_mode(journal, root, folder, mode);
                    }
                },
            )
        } else {
            sfs::remove_file(p)?;
            *gone += 1;
            self.p.done_items.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    /// Empty the Trash at `trash` (the person's own, or a test's): at once,
    /// as far as anyone looking can tell, its files and info are swapped for
    /// empty folders (one atomic rename each), so its icon and any Trash
    /// window change now; what was in them is deleted where it went, with
    /// progress. Cancelled or failed, what's left goes back. What can't be
    /// removed stays in the Trash with its record, and is said (returned
    /// here, for an alert); what can't even be put back stays in the stage
    /// it was moved to, named with where it is.
    fn empty_trash_at(&self, trash: &Path) -> io::Result<Option<Leftovers>> {
        self.empty_trash_at_with(trash, &mut |p, gone| self.remove(p, gone))
    }

    /// `empty_trash_at`, its removal given (`remove` is the Worker's in
    /// life, and a test's to fail one item where it wants to): how many
    /// entries it removed, so an item that stopped part way is said so.
    fn empty_trash_at_with(&self, trash: &Path, remove: &mut dyn FnMut(&Path, &mut u64) -> io::Result<()>) -> io::Result<Option<Leftovers>> {
        self.empty_trash_swapping(trash, remove, &mut exchange)
    }

    /// `empty_trash_at_with`, the swap of two folders given too (`exchange`
    /// in life; a test's, for a file system that can't, or with something
    /// happening between the two).
    fn empty_trash_swapping(&self, trash: &Path, remove: &mut dyn FnMut(&Path, &mut u64) -> io::Result<()>, swap: &mut dyn FnMut(&Path, &Path) -> io::Result<()>) -> io::Result<Option<Leftovers>> {
        let (files, info) = (trash.join("files"), trash.join("info"));
        real_folders(&files, &info)?;
        sfs::create_dir_all(&files)?;
        sfs::create_dir_all(&info)?;
        // (One emptying of a Trash at a time: a second waits its turn, and a
        // stage nobody holds the turn over is one cut short, `recover_trash`.)
        let _turn = trash_turn(trash, &mut || self.check())?;
        let stage = fs::unique(trash, EMPTYING);
        let (old_files, old_info) = (stage.join("files"), stage.join("info"));
        sfs::create_dir_all(&old_files)?;
        sfs::create_dir_all(&old_info)?;
        let began = std::time::SystemTime::now();
        // Both swapped, or neither: with one of them alone the items and
        // their records would be of different emptyings.
        let swapped = match swap(&files, &old_files) {
            Ok(()) => match swap(&info, &old_info) {
                Ok(()) => true,
                // (Swapped back; where even that fails nothing is emptied:
                // the stage is left as an emptying cut short, and what is
                // in it comes back to its records, `recover_trash`.)
                Err(e) => {
                    swap(&files, &old_files).map_err(|_| e)?;
                    false
                }
            },
            Err(_) => false,
        };
        if swapped {
            // (What was put in the Trash between the two swaps has its item
            // in the Trash and its record in the stage: given back now.)
            return_records(&old_files, &old_info, &files, &info, began);
        } else {
            // A file system that can't swap two folders: each item moved
            // into the stage with its record, one by one, and emptied there
            // as any other. (Emptied where they stood, an item restored
            // meanwhile went on being emptied at home: the walk holds its
            // folder, wherever it is moved to.)
            move_each(&files, &info, &old_files, &old_info);
        }
        // (What an emptying cut short left — a Stop, a crash, an item that
        // couldn't go back — is only ever put back into the Trash, never
        // emptied: this emptying deletes what it swapped out itself, what
        // the person saw when they confirmed, and nothing else. What still
        // can't be put back stays in its stage, untouched.)
        let mut stages: Vec<PathBuf> = Vec::new();
        for e in sfs::read_dir(trash)? {
            let e = e?;
            if is_stage(&e.file_name()) && e.path() != stage {
                stages.push(e.path());
            }
        }
        // (What couldn't be put back, by name, and the folder it is in.)
        let mut unrecovered: Vec<(OsString, PathBuf)> = Vec::new();
        for e in &stages {
            unrecovered.extend(put_back_stage(e, &files, &info).1);
        }
        // (This emptying's own stage: emptied, and what stayed goes back
        // with its record.)
        let mut stayed: Vec<Stayed> = Vec::new();
        let emptied = self.empty_in(&old_files, &old_info, remove, &mut stayed);
        let (back, kept) = put_back(&old_files, &old_info, &files, &info);
        return_records(&old_files, &old_info, &files, &info, began);
        sweep_orphan_records(&old_files, &old_info);
        // (What stayed is said under the name it has in the Trash now; what
        // isn't in the Trash — it couldn't be put back — isn't counted as
        // there, and is named with where it is.)
        stayed.retain_mut(|s| match back.iter().find(|(was, _)| was == &s.name) {
            Some((_, now)) => {
                s.name = now.clone();
                true
            }
            None => false,
        });
        unrecovered.extend(kept.into_iter().map(|(name, _)| (name, old_files.clone())));
        close_stage(&stage);
        if let Err(err) = emptied {
            return Err(err);
        }
        Ok(leftovers(&stayed, &unrecovered))
    }

    /// Delete everything in a Trash's `files`, and the `info` records of what
    /// went; what can't be removed is left, with why, and said (`remove` is
    /// the removal: the Worker's, which makes the person's own folders
    /// writable, or a test's; what it removed says whether some of an item
    /// went before it stopped).
    fn empty_in(&self, files: &Path, info: &Path, remove: &mut dyn FnMut(&Path, &mut u64) -> io::Result<()>, stayed: &mut Vec<Stayed>) -> io::Result<()> {
        let mut items: Vec<PathBuf> = Vec::new();
        for e in sfs::read_dir(files)? {
            items.push(e?.path());
        }
        for i in &items {
            // (Its count is the progress's, not a reason to stop — but a
            // Stop is, and so is a folder that can't be read.)
            match self.count_items(i) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(_) => {
                    self.p.total_items.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.p.counting.store(false, Ordering::Relaxed);
        for i in &items {
            let mut gone = 0;
            match remove(i, &mut gone) {
                Ok(()) => {
                    if let Some(name) = i.file_name() {
                        let mut record = name.to_os_string();
                        record.push(".trashinfo");
                        // (A record that can't go with its item is left: the
                        // stage is kept, and the next emptying takes it up.)
                        let _ = sfs::remove_file(info.join(record));
                    }
                }
                Err(e) => {
                    // (A Stop ends the emptying, and what's left goes back;
                    // an item that can't go is left in the Trash, and said
                    // once — with whether some of it went first.)
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err(e);
                    }
                    stayed.push(Stayed { name: i.file_name().unwrap_or_default().to_os_string(), why: Why::of(&e), partial: gone > 0 });
                }
            }
        }
        Ok(())
    }

    /// Operations where any source or destination is a `rex://HOST/PATH` URI
    /// (same-host rename/copy/delete via `olo-rex-link fs`, cross-host and
    /// desktop↔host transfers via `olo-rex-sync` with progress and Stop).
    fn run_remote(&self, kind: Kind, sources: &[PathBuf], dest: Option<&Path>, targets: &[PathBuf], out: &mut Outcome) -> io::Result<()> {
        let created = &mut out.created;
        let moved = &mut out.moved;
        match kind {
            Kind::Delete => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    let rp = fs::rex_path(s).ok_or_else(|| io::Error::other("not a remote path"))?;
                    crate::rex::remove(&rp).map_err(|e| context(io::Error::other(e), s))?;
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::PutBack => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for (s, target) in sources.iter().zip(targets) {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    let (Some(sr), Some(tr)) = (fs::rex_path(s), fs::rex_path(target)) else {
                        return Err(io::Error::other("can’t undo across local and remote paths"));
                    };
                    let st = crate::rex::stat(&sr).map_err(|e| context(io::Error::other(e), s))?;
                    if !st.exists {
                        return Err(io::Error::other(olo_kit::tr!("“{}” isn't there any more", fs::leaf_name(s))));
                    }
                    let dst_st = crate::rex::stat(&tr).map_err(|e| context(io::Error::other(e), target))?;
                    if dst_st.exists {
                        return Err(io::Error::other(olo_kit::tr!("something else is called “{}” there now", fs::leaf_name(target))));
                    }
                    let back = crate::rex::rename(&sr, &tr, false).map_err(|e| context(io::Error::other(e), s))?;
                    let back_pb = back.to_path_buf();
                    moved.push((s.clone(), back_pb.clone()));
                    created.push(back_pb);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Copy | Kind::Duplicate => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                for s in sources {
                    if !fs::is_remote(s) {
                        let _ = self.measure(s);
                    } else if let Some(rp) = fs::rex_path(s)
                        && let Ok(st) = crate::rex::stat(&rp)
                        && let Some(e) = st.entry
                    {
                        self.p.total_bytes.fetch_add(e.size, Ordering::Relaxed);
                    }
                }
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    let dir = match dest {
                        Some(d) => d.to_owned(),
                        None => fs::parent_of(s).ok_or_else(|| io::Error::other("no destination folder"))?,
                    };
                    let made = self.copy_any(s, &dir).map_err(|e| context(e, s))?;
                    created.push(made);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Move => {
                let dir = dest.ok_or_else(|| io::Error::other("no destination"))?;
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                for s in sources {
                    if !fs::is_remote(s) {
                        let _ = self.measure(s);
                    } else if let Some(rp) = fs::rex_path(s)
                        && let Ok(st) = crate::rex::stat(&rp)
                        && let Some(e) = st.entry
                    {
                        self.p.total_bytes.fetch_add(e.size, Ordering::Relaxed);
                    }
                }
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(fs::leaf_name(s));
                    match (fs::rex_path(s), fs::rex_path(dir)) {
                        (Some(sr), Some(dr)) if sr.host.eq_ignore_ascii_case(&dr.host) => {
                            let target = dr.join(sr.file_name());
                            let moved_to = crate::rex::rename(&sr, &target, true).map_err(|e| context(io::Error::other(e), s))?;
                            let pb = moved_to.to_path_buf();
                            moved.push((s.clone(), pb.clone()));
                            created.push(pb);
                        }
                        (None, None) => {
                            // Local item inside a mixed local/remote selection: the
                            // same move as everywhere else — a no-replace rename, or
                            // a staged copy published whole, its source let go of
                            // only once that is done and verified.
                            let mut mover = Moving::new(self, s, dir);
                            let target = fs::move_into_free(dir, s.file_name().unwrap_or_default(), s, |_, to| mover.to(to)).map_err(|e| context(e, s))?;
                            moved.push((s.clone(), target.clone()));
                            created.push(target);
                        }
                        _ => {
                            let copied = self.copy_any_checked(s, dir, true).map_err(|e| context(e, s))?;
                            // Only remove source when the transfer explicitly confirmed
                            // completeness AND source identity/endpoint matches what was copied.
                            if !copied.complete {
                                return Err(context(io::Error::other("Transfer did not confirm completeness (update Rex); leaving original in place."), s));
                            }
                            if let Some((sr, is_remote_dir, expect_res)) = copied.remote_source {
                                if is_remote_dir {
                                    // Never recursively `remove_dir_all` a remote source
                                    // folder from root-only metadata: keep the source intact
                                    // so modified or newly added descendants cannot be lost.
                                    created.push(copied.made);
                                    return Err(context(
                                        io::Error::other("Copied folder safely, but kept the original remote folder because per-entry verified remote removal is not yet available."),
                                        s,
                                    ));
                                }
                                let expect = expect_res.map_err(|e| context(io::Error::other(e), s))?;
                                crate::rex::remove_verified(&sr, &expect).map_err(|e| context(io::Error::other(e), s))?;
                            } else if let Some(local_manifest) = copied.local_source {
                                local_manifest.remove_verified().map_err(|e| context(e, s))?;
                            } else {
                                return Err(context(io::Error::other("Missing verified source identity; leaving original in place."), s));
                            }
                            created.push(copied.made);
                        }
                    }
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            _ => return Err(io::Error::other("This operation isn’t available for remote folders.")),
        }
        Ok(())
    }

    /// Copy one source (`s`, local or `rex://`) into folder `dir` (local or `rex://`).
    fn copy_any(&self, s: &Path, dir: &Path) -> io::Result<PathBuf> {
        self.copy_any_checked(s, dir, false).map(|c| c.made)
    }

    fn copy_any_checked(&self, s: &Path, dir: &Path, for_move: bool) -> io::Result<CopiedItem> {
        let leaf = fs::leaf_name(s);
        let same_parent = fs::parent_of(s).as_deref() == Some(dir);
        let wanted_name = if same_parent { fs::copy_name(&leaf) } else { leaf };
        match (fs::rex_path(s), fs::rex_path(dir)) {
            // Same remote host: native copy on the host (cancellable via Stop).
            (Some(sr), Some(dr)) if sr.host.eq_ignore_ascii_case(&dr.host) => {
                let target = dr.join(&wanted_name);
                let made = crate::rex::copy_remote(&sr, &target, self.cancel, Some(self.cancel_wake))?;
                Ok(CopiedItem { made: made.to_path_buf(), complete: true, remote_source: None, local_source: None })
            }
            // Remote -> Local: olo-rex-sync download with progress & Stop.
            (Some(sr), None) => {
                let st = crate::rex::stat(&sr).map_err(io::Error::other)?;
                if !st.exists {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("“{}” doesn’t exist on {}.", sr.file_name(), sr.host)));
                }
                // Treat symlinks-to-directories as symlinks, never as real directories!
                let is_dir = st.entry.as_ref().is_some_and(|e| e.is_dir && !e.is_link);
                let expect_res = crate::rex::RemoveExpect::from_stat(&st);
                let target = fs::unique(dir, &wanted_name);
                let local_name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(wanted_name);
                let res = crate::rex::download_checked(&sr, dir, &local_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                let expect_res = expect_res.and_then(|exp| {
                    if let Some(dl_ep) = &res.endpoint_id
                        && exp.endpoint_id != *dl_ep
                    {
                        return Err("Remote host endpoint changed between stat and download.".into());
                    }
                    Ok(exp)
                });
                Ok(CopiedItem { made: res.path, complete: res.complete, remote_source: Some((sr, is_dir, expect_res)), local_source: None })
            }
            // Local -> Remote: olo-rex-sync upload with progress & Stop.
            (None, Some(dr)) => {
                let (is_dir, manifest) = if for_move {
                    let m = LocalSourceManifest::capture(s)?;
                    (m.is_dir, Some(m))
                } else {
                    (sfs::symlink_metadata(s)?.is_dir(), None)
                };
                let res = crate::rex::upload_checked(s, &dr, &wanted_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                Ok(CopiedItem { made: res.path.to_path_buf(), complete: res.complete, remote_source: None, local_source: manifest })
            }
            // Remote host A -> Remote host B: exclusive 0700 stage on disk in /var/tmp per hop.
            (Some(sr), Some(dr)) => {
                let st = crate::rex::stat(&sr).map_err(io::Error::other)?;
                if !st.exists {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("“{}” doesn’t exist on {}.", sr.file_name(), sr.host)));
                }
                let is_dir = st.entry.as_ref().is_some_and(|e| e.is_dir && !e.is_link);
                let expect_res = crate::rex::RemoveExpect::from_stat(&st);
                let stage_guard = StageDir::claim(Path::new("/var/tmp"))?;
                let dl = crate::rex::download_checked(&sr, &stage_guard.0, &wanted_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                let expect_res = expect_res.and_then(|exp| {
                    if let Some(dl_ep) = &dl.endpoint_id
                        && exp.endpoint_id != *dl_ep
                    {
                        return Err("Source host endpoint changed between stat and download.".into());
                    }
                    Ok(exp)
                });
                let up = crate::rex::upload_checked(&dl.path, &dr, &wanted_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                Ok(CopiedItem { made: up.path.to_path_buf(), complete: dl.complete && up.complete, remote_source: Some((sr, is_dir, expect_res)), local_source: None })
            }
            (None, None) => {
                let target = fs::copy_target(s, dir);
                self.copy(s, &target)?;
                Ok(CopiedItem { made: target, complete: true, remote_source: None, local_source: None })
            }
        }
    }
}

/// One item's way to a name: a no-replace rename where the volumes allow it, or
/// (across volumes) a copy into a stage of its own claimed on the destination's
/// volume, published with a no-replace rename, the source let go of only once it
/// is published and verified.
///
/// One of these is kept for an item's whole numbering: a name taken costs one
/// more publish, never another copy, and once a stage exists only the stage goes
/// to a name — the source is never renamed again. Stop is asked before each name
/// and before each publish; letting go of the source after a publish runs to its
/// end whatever Stop says, since stopping half-way would leave both copies
/// partial (the item is there, and it is said that what it came from is not).
struct Moving<'a, 'w> {
    w: &'a Worker<'w>,
    from: &'a Path,
    /// Where a stage is claimed: the destination's folder, or the Trash's own
    /// folder for the Trash (never its `files`, which an emptying swaps).
    stage_in: &'a Path,
    manifest: Option<LocalSourceManifest>,
    staged: Option<Staged>,
    /// Published at this path, with part of its source not let go of, and
    /// why (`to` said `There`).
    left: Option<(PathBuf, Why)>,
}

/// The copy, in a directory of this move's own, and that directory's descriptor:
/// publishing by it, a rename of the directory's own name can't send another
/// file to the target.
struct Staged {
    dir: StageDir,
    fd: File,
    child: OsString,
}

fn sync_volume(dir: &File) {
    // SAFETY: the directory stays open for the call.
    let _result = unsafe { libc::syncfs(dir.as_raw_fd()) };
    #[cfg(test)]
    if _result == 0 {
        tests::SYNCED_DEVICE.set(Some(dir.metadata().unwrap().dev()));
    }
}

impl<'a, 'w> Moving<'a, 'w> {
    fn new(w: &'a Worker<'w>, from: &'a Path, stage_in: &'a Path) -> Self {
        Self { w, from, stage_in, manifest: None, staged: None, left: None }
    }

    /// `from` moved to `to`, never over anything there: `EEXIST` where the name
    /// is taken (the stage kept for the next name), the item where it was on any
    /// other failure, `There` where it is published and only part of the source
    /// could not be let go of.
    fn to(&mut self, to: &Path) -> Result<(), fs::Moved> {
        self.publish(to, |_| Ok(()))
    }

    fn publish_to_trash(&mut self, to: &Path) -> Result<File, fs::Moved> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut held = None;
        let from = self.from;
        let result = self.publish(to, |stage| {
            let child;
            let at = match stage {
                None => from,
                Some(stage) => {
                    child = PathBuf::from(format!("/proc/self/fd/{}", stage.fd.as_raw_fd())).join(&stage.child);
                    &child
                }
            };
            held = Some(sfs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_NOFOLLOW).open(at)?);
            Ok(())
        });
        // A whole copy reached the Trash even if part of the source
        // stayed behind. Keep its receipt and report the leftovers.
        match result {
            Ok(()) | Err(fs::Moved::There(_)) => Ok(held.expect("opened before publication")),
            Err(e) => Err(e),
        }
    }

    fn publish(&mut self, to: &Path, mut before: impl FnMut(Option<&Staged>) -> io::Result<()>) -> Result<(), fs::Moved> {
        // (Stop between names, before anything is committed.)
        self.w.check().map_err(fs::Moved::Nowhere)?;
        if self.staged.is_none() {
            before(None)?;
            match fs::rename_new(self.from, to) {
                Ok(()) => return Ok(()),
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                Err(e) => return Err(fs::Moved::Nowhere(e)),
            }
            // (Its own stage on the destination's volume, made once: a copy,
            // whole or not at all, that any number of taken names can be
            // published from.)
            // (Its bytes are in the job's total already where it was seen
            // to go to another file system, `measure_moves`; one that only
            // turns out to — a bind mount of the same one — is measured now.)
            if !crosses(self.from, self.stage_in) {
                self.w.measure_bytes(self.from).map_err(fs::Moved::Nowhere)?;
            }
            let manifest = LocalSourceManifest::capture(self.from).map_err(|e| fs::Moved::Nowhere(context(e, self.from)))?;
            let dir = StageDir::claim(self.stage_in).map_err(|e| fs::Moved::Nowhere(context(e, self.stage_in)))?;
            let child = self.from.file_name().map(OsStr::to_os_string).ok_or_else(|| fs::Moved::Nowhere(io::Error::other("nothing to move: a path with no name")))?;
            let child_path = dir.0.join(&child);
            let fd = open_dir(&dir.0).map_err(|e| fs::Moved::Nowhere(context(e, &dir.0)))?;
            if let Err(e) = self.w.copy_as(self.from, &child_path, false) {
                // (What the copy made goes with the stage; the name it was going
                // to has never been touched.)
                return Err(fs::Moved::Nowhere(context(e, self.from)));
            }
            self.manifest = Some(manifest);
            self.staged = Some(Staged { dir, fd, child });
        }
        // (The copy is done: Stop is asked once more before anything is
        // published, and before every publish after a name taken.)
        self.w.check().map_err(fs::Moved::Nowhere)?;
        let staged = self.staged.as_ref().expect("a stage");
        before(Some(staged))?;
        match fs::rename_new_from(&staged.fd, &staged.child, to) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return Err(fs::Moved::Nowhere(io::Error::from_raw_os_error(libc::EEXIST))),
            Err(e) => {
                // (The stage goes, and where it was left is said.)
                let left = staged.dir.0.display().to_string();
                let said = self.clean();
                return Err(fs::Moved::Nowhere(match said {
                    Some(ce) => io::Error::other(olo_kit::tr!("“{}” couldn’t be put in place: {} Its copy is at “{}”, and couldn’t be removed: {}", to.display(), e, left, ce)),
                    None => context(e, to),
                }));
            }
        }
        // (Published: it is there, and the move has happened. Letting go of the
        // source is all that is left — only what was copied and still matches
        // goes — and a failure there is said as such, never taken for a move
        // that didn't happen.)
        let manifest = self.manifest.take().expect("a manifest");
        // (And on the disk, before any of the source goes: after a power cut
        // there is the copy or the source, never neither — BUG-25. One call
        // for the destination's file system, where the copy just went.)
        sync_volume(&staged.fd);
        self.finish();
        manifest.remove_verified().map_err(|e| {
            // (Where it is now, and why its source stayed: the move
            // happened, and is counted, undone and said as one that did.)
            self.left = Some((to.to_path_buf(), Why::of(&e)));
            fs::Moved::There(io::Error::other(olo_kit::tr!(
                "“{}” was copied to “{}”, but what it came from, “{}”, couldn’t all be removed: {}",
                fs::leaf_name(self.from),
                to.display(),
                self.from.display(),
                e
            )))
        })
    }

    /// The stage, removed: what this move claimed, and a failure said with where
    /// it was left.
    fn clean(&mut self) -> Option<io::Error> {
        match self.staged.take() {
            Some(staged) => staged.dir.remove().err(),
            None => None,
        }
    }

    /// The stage of a published copy: empty, so it goes quietly.
    fn finish(&mut self) {
        let _ = self.staged.take();
    }
}

/// A move's result, where the item did move and only letting go of what
/// it came from failed (`Moving::left`): it is where it went — counted,
/// selected and undone like any other move — and what stayed behind is said
/// in a warning alert, in plain words, never as "An error occurred while
/// moving" (it moved: QA 021). Any other failure is the caller's.
fn moved_or(result: io::Result<PathBuf>, mover: &mut Moving, from: &Path, stayed: &mut Option<Leftovers>) -> io::Result<PathBuf> {
    match (result, mover.left.take()) {
        (_, Some((at, why))) => {
            stayed.get_or_insert_with(|| Leftovers {
                title: "Tracker",
                message: format!(
                    "{}\n\n{} {}",
                    olo_kit::tr!("{} was moved, but part of the original stayed behind.", olo_kit::tr!("“{}”", fs::leaf_name(&at))),
                    why.sentence(),
                    olo_kit::tr!("The copy is whole. What stayed is in “{}”.", fs::display_path(from))
                ),
                show: Some(from.to_path_buf()),
            });
            Ok(at)
        }
        (result, _) => result,
    }
}

/// Whether moving `from` into `into` is a copy: they are on different
/// file systems (a rename between them is refused).
fn crosses(from: &Path, into: &Path) -> bool {
    matches!((sfs::symlink_metadata(from), sfs::metadata(into)), (Ok(a), Ok(b)) if a.dev() != b.dev())
}

/// `dir`, or the nearest folder above it that is there (one a move makes
/// again as it goes isn't yet).
fn standing(dir: &Path) -> PathBuf {
    dir.ancestors().find(|a| sfs::metadata(a).is_ok()).unwrap_or(Path::new("/")).to_path_buf()
}

/// Whether `a` and `b` are one folder (the same inode: a link to it too).
fn same_folder(a: &Path, b: &Path) -> bool {
    matches!((sfs::metadata(a), sfs::metadata(b)), (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
}

/// A directory's descriptor, never following a link: what a staged copy is
/// published by.
fn open_dir(p: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    sfs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(p)
}

struct CopiedItem {
    made: PathBuf,
    complete: bool,
    remote_source: Option<(olo_kit_base::tracker::RexPath, bool, Result<crate::rex::RemoveExpect, String>)>,
    local_source: Option<LocalSourceManifest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalLeafSnap {
    path: PathBuf,
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl LocalLeafSnap {
    fn from_meta(path: PathBuf, md: &sfs::Metadata) -> Self {
        Self { path, dev: md.dev(), ino: md.ino(), size: md.len(), mtime: md.mtime(), mtime_nsec: md.mtime_nsec(), ctime: md.ctime(), ctime_nsec: md.ctime_nsec() }
    }
}

/// Complete pre-transfer manifest of a local source (single file/symlink or
/// directory tree). On post-transfer deletion, every leaf is verified against
/// its pre-transfer `lstat` identity before unlinking, and directories are
/// removed bottom-up with non-recursive `rmdir` so modified or newly added
/// descendants are NEVER deleted.
struct LocalSourceManifest {
    is_dir: bool,
    leaves: Vec<LocalLeafSnap>,
    /// Directories in bottom-up (post-order) removal order.
    dirs_bottom_up: Vec<PathBuf>,
}

impl LocalSourceManifest {
    fn capture(root: &Path) -> io::Result<Self> {
        let md = sfs::symlink_metadata(root)?;
        if !md.is_dir() {
            return Ok(Self { is_dir: false, leaves: vec![LocalLeafSnap::from_meta(root.to_path_buf(), &md)], dirs_bottom_up: Vec::new() });
        }
        let mut leaves = Vec::new();
        let mut dirs_bottom_up = Vec::new();
        fn walk(dir: &Path, leaves: &mut Vec<LocalLeafSnap>, dirs_bottom_up: &mut Vec<PathBuf>) -> io::Result<()> {
            for entry in sfs::read_dir(dir)? {
                let entry = entry?;
                let p = entry.path();
                let emd = sfs::symlink_metadata(&p)?;
                if emd.is_dir() {
                    walk(&p, leaves, dirs_bottom_up)?;
                } else {
                    leaves.push(LocalLeafSnap::from_meta(p, &emd));
                }
            }
            dirs_bottom_up.push(dir.to_path_buf());
            Ok(())
        }
        walk(root, &mut leaves, &mut dirs_bottom_up)?;
        Ok(Self { is_dir: true, leaves, dirs_bottom_up })
    }

    /// The source let go of, leaf by leaf, each verified. Its folders that
    /// aren't writable to their owner (a `0555` tree: nothing in it could
    /// be unlinked, so the move ended with the copy made and all of the
    /// source left) are made so for this, the one safe way in
    /// (`fs::OwnFolder`), and have their own mode again where they stay.
    fn remove_verified(&self) -> io::Result<()> {
        // (From the top down: a folder is reached through the ones above it.)
        let own: Vec<fs::OwnFolder> = self.dirs_bottom_up.iter().rev().filter_map(|d| fs::OwnFolder::open(d).ok().filter(|own| own.allow(0o300).is_ok())).collect();
        let removed = self.remove_each();
        if removed.is_err() {
            for folder in &own {
                folder.restore();
            }
        }
        removed
    }

    fn remove_each(&self) -> io::Result<()> {
        // (The files this has unlinked a name of: unlinking one name of a
        // file with several — hard links — changes the change time its
        // other names show, which is this worker's doing, not a change by
        // someone else. For those the rest of what identifies it is still
        // checked. The move said the source "couldn't all be removed"
        // though every byte was safe: BUG-28.)
        let mut ours: std::collections::HashSet<(u64, u64)> = std::collections::HashSet::new();
        for leaf in &self.leaves {
            let md = sfs::symlink_metadata(&leaf.path).map_err(|_| io::Error::other("Source changed during transfer; leaving remaining original files in place."))?;
            let mut now = LocalLeafSnap::from_meta(leaf.path.clone(), &md);
            if ours.contains(&(leaf.dev, leaf.ino)) {
                (now.ctime, now.ctime_nsec) = (leaf.ctime, leaf.ctime_nsec);
            }
            if md.is_dir() || now != *leaf {
                return Err(io::Error::other("Source changed during transfer; leaving modified file in place."));
            }
            sfs::remove_file(&leaf.path)?;
            ours.insert((leaf.dev, leaf.ino));
        }
        for dir in &self.dirs_bottom_up {
            // Non-recursive `rmdir` fails with ENOTEMPTY if any new file appeared
            // inside the folder during transfer, preserving the new file safely!
            sfs::remove_dir(dir).map_err(|e| {
                if e.raw_os_error() == Some(libc::ENOTEMPTY) || e.kind() == io::ErrorKind::DirectoryNotEmpty {
                    io::Error::other("New files appeared in the source folder during transfer; leaving remaining folder in place.")
                } else {
                    e
                }
            })?;
        }
        Ok(())
    }
}

/// A directory of one move's own, claimed exclusively (mode `0700`) in the
/// folder the item is going to, holding the copy until it is published. What
/// it removes is what it claimed, and only that (including `0555` read-only
/// subdirectories); a name that is taken is passed over, never removed.
struct StageDir(PathBuf);

impl StageDir {
    /// A new directory of its own in `parent`: a unique name, made
    /// exclusively, so a claim can never take another job's.
    fn claim(parent: &Path) -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        for _ in 0..128 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let dir = parent.join(format!(".olo-stage-{pid}-{seq}-{nanos}"));
            match sfs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not claim a staging directory"))
    }

    /// It, and what a copy left inside it, removed (through the
    /// permission-aware walk; a stage already gone is not an error).
    fn remove(&self) -> io::Result<()> {
        remove_tree(&self.0, &mut |_| Ok(()), &mut || Ok(()), &mut 0)
    }
}

struct StageDirGuard(*mut libc::DIR);
impl Drop for StageDirGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` came from `libc::fdopendir` and is closed once here.
            unsafe { libc::closedir(self.0) };
        }
    }
}

/// Remove `dir` and what is in it: the stages' and Empty Trash's removal,
/// one walk. Its entries are unlinked (a symlink goes as a link: nothing it
/// names is opened), and its folders are entered the one safe way
/// (`fs::OwnFolder`): by a descriptor that needs no permission on them and
/// never goes through a link, only where they are the person's own (another
/// user's is refused, and stays), the owner's bits added on that inode —
/// read too, so one with no permissions at all is emptied like any other —
/// so nothing outside the tree is ever reached. `at` is told each path as
/// it is reached (progress, and a Stop) and may fail the walk. A `dir`
/// already gone is not an error.
fn remove_tree(dir: &Path, at: &mut dyn FnMut(&Path) -> io::Result<()>, check: &mut dyn FnMut() -> io::Result<()>, gone: &mut u64) -> io::Result<()> {
    remove_tree_noting(dir, at, check, gone, &mut |_, _| {})
}

/// [`remove_tree`], `changing` told each folder whose mode the walk is
/// about to change, and the mode it has (Empty Trash keeps them).
fn remove_tree_noting(dir: &Path, at: &mut dyn FnMut(&Path) -> io::Result<()>, check: &mut dyn FnMut() -> io::Result<()>, gone: &mut u64, changing: &mut dyn FnMut(&Path, u32)) -> io::Result<()> {
    let own = match fs::OwnFolder::open(dir) {
        Ok(own) => own,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let survivor = emptied(own, dir, at, check, gone, changing)?;
    // (An empty folder can still be a Stop's: what is left of a whole chain
    // of them stays, rather than all of it going unasked — and with its own
    // mode.)
    let removed = check().and_then(|()| match sfs::remove_dir(dir) {
        Ok(()) => {
            *gone += 1;
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    });
    if removed.is_err() {
        survivor.restore();
    }
    removed
}

/// `own` emptied: the owner's bits added, what is in it walked, and the
/// folder itself handed back for its caller to remove — or, where that
/// fails or a Stop comes first, to give its own mode back
/// (`OwnFolder::restore`). One that survives a failure in here has its own
/// mode again already.
fn emptied(
    own: fs::OwnFolder,
    base: &Path,
    at: &mut dyn FnMut(&Path) -> io::Result<()>,
    check: &mut dyn FnMut() -> io::Result<()>,
    gone: &mut u64,
    changing: &mut dyn FnMut(&Path, u32),
) -> io::Result<fs::OwnFolder> {
    if own.mode() & 0o700 != 0o700 {
        changing(base, own.mode());
    }
    let walked = own.allow(0o700).and_then(|()| own.list()).and_then(|list| walk(list, base, at, check, gone, changing));
    match walked {
        Ok(()) => Ok(own),
        Err(e) => {
            own.restore();
            Err(e)
        }
    }
}

/// What is in `fd`, a folder made writable where it is the person's own: its
/// entries unlinked (a link as a link), its folders walked by descriptor.
fn walk(fd: OwnedFd, base: &Path, at: &mut dyn FnMut(&Path) -> io::Result<()>, check: &mut dyn FnMut() -> io::Result<()>, gone: &mut u64, changing: &mut dyn FnMut(&Path, u32)) -> io::Result<()> {
    use std::os::fd::IntoRawFd as _;
    let raw = fd.into_raw_fd();
    let dirp = unsafe { libc::fdopendir(raw) };
    if dirp.is_null() {
        let err = io::Error::last_os_error();
        let _ = unsafe { OwnedFd::from_raw_fd(raw) };
        return Err(err);
    }
    let guard = StageDirGuard(dirp);
    let dir_fd = unsafe { libc::dirfd(guard.0) };
    let mut names: Vec<std::ffi::CString> = Vec::new();
    let mut listed = 0usize;
    loop {
        // (A Stop while a wide folder is listed: not after all of it.)
        if listed % 64 == 0 {
            check()?;
        }
        unsafe { *libc::__errno_location() = 0 };
        let ent = unsafe { libc::readdir(guard.0) };
        if ent.is_null() {
            let err_no = unsafe { *libc::__errno_location() };
            if err_no != 0 {
                return Err(io::Error::from_raw_os_error(err_no));
            }
            break;
        }
        let cname = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = cname.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        listed += 1;
        names.push(cname.to_owned());
    }
    check()?;
    for name in names {
        // (Its path, for the progress and the Stop; the bytes as they are,
        // so a name that isn't UTF-8 is still told right.)
        let leaf: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(name.to_bytes());
        let path = base.join(leaf);
        at(&path)?;
        if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } == 0 {
            *gone += 1;
            continue;
        }
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::EISDIR | libc::EPERM)) {
            let child = match fs::OwnFolder::open_at(dir_fd, &name) {
                Ok(child) => child,
                // (An immutable file: `unlinkat` says EPERM and it is no
                // folder to enter, ENOTDIR — the error to say is the
                // unlink's own, "Operation not permitted".)
                Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => return Err(err),
                Err(e) => return Err(e),
            };
            // (Another volume mounted here is never removed by walking into
            // it: it is in use, as removing its folder would say.)
            if child.is_mount_root() {
                return Err(io::Error::from_raw_os_error(libc::EBUSY));
            }
            let survivor = emptied(child, &path, at, check, gone, changing)?;
            // (A Stop before what is left of it goes: the folder stays, with
            // its own mode, and so does the chain above it.)
            let removed = check().and_then(|()| {
                if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) } == 0 {
                    *gone += 1;
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
            if let Err(e) = removed {
                survivor.restore();
                return Err(e);
            }
        } else if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    Ok(())
}

/// One item an emptying couldn't remove: the name it has in the Trash now
/// (its own, or the number it was put back under), why, and whether some of
/// what was in it went before it stopped.
struct Stayed {
    name: OsString,
    why: Why,
    partial: bool,
}

/// Why something couldn't be removed, as a person would say it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    /// Another user's (`fs::NotYours`: the walk never changes or enters it).
    NotYours,
    /// Marked so nothing can change it (immutable, append-only: `EPERM`).
    Locked,
    /// Busy (a mount point, a program running from it: `EBUSY`, `ETXTBSY`).
    InUse,
    /// On a disk that takes no changes (`EROFS`).
    ReadOnlyDisk,
    /// Anything else, in the system's own words (without its number).
    Other(String),
}

impl Why {
    fn of(e: &io::Error) -> Why {
        if e.get_ref().is_some_and(|inner| inner.is::<fs::NotYours>()) {
            return Why::NotYours;
        }
        match e.raw_os_error() {
            Some(libc::EPERM) => Why::Locked,
            Some(libc::EBUSY | libc::ETXTBSY) => Why::InUse,
            Some(libc::EROFS) => Why::ReadOnlyDisk,
            _ => {
                let said = e.to_string();
                Why::Other(said.split(" (os error ").next().unwrap_or(&said).trim_end_matches('.').to_owned())
            }
        }
    }

    /// A whole sentence, true of one item or of several.
    fn sentence(&self) -> String {
        match self {
            Why::NotYours => olo_kit::tr!("What belongs to another user can’t be removed.").to_string(),
            Why::Locked => olo_kit::tr!("What is locked against changes can’t be removed.").to_string(),
            Why::InUse => olo_kit::tr!("What is in use can’t be removed yet.").to_string(),
            Why::ReadOnlyDisk => olo_kit::tr!("Nothing can be removed from a read-only disk.").to_string(),
            Why::Other(said) => olo_kit::tr!("The system’s reason: {}.", said).to_string(),
        }
    }
}

/// How many names an alert gives before "and N more".
const NAMED: usize = 3;

/// `names` as an alert lists them: each in quotes, the first few
/// (`NAMED`), and how many more there are (0: none).
fn named(names: &[String]) -> (String, usize) {
    // (In the language's own quotation marks.)
    let shown: Vec<String> = names.iter().take(NAMED).map(|n| olo_kit::tr!("“{}”", n).to_string()).collect();
    (shown.join(", "), names.len().saturating_sub(NAMED))
}

/// What an emptying left, for a warning alert, if it left anything: what
/// stayed in the Trash (by the names it has there, counted as what is
/// there), why in plain words (each reason once), whether some of what was
/// inside went, and what couldn't be put back, with the folder it is in.
fn leftovers(stayed: &[Stayed], unrecovered: &[(OsString, PathBuf)]) -> Option<Leftovers> {
    if stayed.is_empty() && unrecovered.is_empty() {
        return None;
    }
    let lossy = |n: &OsString| n.to_string_lossy().into_owned();
    let title = match named(&stayed.iter().map(|s| lossy(&s.name)).collect::<Vec<_>>()) {
        (names, _) if names.is_empty() => olo_kit::tr!("Not everything could be put back in the Trash.").to_string(),
        (names, 0) => olo_kit::tr!("{} stayed in the Trash.", names).to_string(),
        (names, more) => olo_kit::tr!("{} and {} more stayed in the Trash.", names, more).to_string(),
    };
    let mut rest: Vec<String> = Vec::new();
    for s in stayed {
        let sentence = s.why.sentence();
        if !rest.contains(&sentence) {
            rest.push(sentence);
        }
    }
    if stayed.iter().any(|s| s.partial) {
        rest.push(olo_kit::tr!("Some of what was inside was removed.").to_string());
    }
    // (Why, as one paragraph; what couldn't be put back, as its own under
    // it: two things to know, not one run of sentences.)
    let mut paragraphs: Vec<String> = Vec::new();
    if !rest.is_empty() {
        paragraphs.push(rest.join(" "));
    }
    let show = unrecovered.first().map(|(_, dir)| dir.clone());
    if let Some(dir) = &show {
        let place = fs::display_path(dir);
        paragraphs.push(match named(&unrecovered.iter().map(|(n, _)| lossy(n)).collect::<Vec<_>>()) {
            (names, 0) => olo_kit::tr!("{} couldn’t be put back in the Trash. Look in “{}”.", names, place).to_string(),
            (names, more) => olo_kit::tr!("{} and {} more couldn’t be put back in the Trash. Look in “{}”.", names, more, place).to_string(),
        });
    }
    Some(Leftovers { title: "Empty Trash", message: format!("{title}\n\n{}", paragraphs.join("\n\n")), show })
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = remove_tree(&self.0, &mut |_| Ok(()), &mut || Ok(()), &mut 0);
    }
}

/// What an emptying's folder in the Trash is called (".emptying 2", …).
const EMPTYING: &str = ".emptying";

/// Whether `name` is an emptying's folder: ".emptying", or ".emptying N".
/// Nothing else that begins so is one (a folder of someone's called
/// ".emptying-notes" had what was in its `files` put into the Trash).
fn is_stage(name: &OsStr) -> bool {
    match name.to_str().and_then(|n| n.strip_prefix(EMPTYING)) {
        Some("") => true,
        Some(rest) => rest.strip_prefix(' ').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

/// The Trash's `files` and `info` are folders of its own, where they are
/// there: a link in place of one is refused, and nothing it leads to is
/// touched (swapped into a stage and emptied there, a `files` that was a
/// link had the folder it led to emptied).
fn real_folders(files: &Path, info: &Path) -> io::Result<()> {
    for dir in [files, info] {
        if sfs::symlink_metadata(dir).is_ok_and(|m| !m.is_dir()) {
            return Err(io::Error::other(format!("“{}” isn’t a folder of the Trash’s own (a link, or a file): nothing was emptied", dir.display())));
        }
    }
    Ok(())
}

/// Each item in `files`, and its record in `info`, moved into a stage's
/// (`old_files`, `old_info`): what an emptying does where the two folders
/// can't be swapped. An item whose record can't go with it goes back: it
/// stays in the Trash, whole and with its record, rather than be emptied
/// apart from it.
fn move_each(files: &Path, info: &Path, old_files: &Path, old_info: &Path) {
    let Ok(entries) = sfs::read_dir(files) else { return };
    for name in entries.flatten().map(|e| e.file_name()) {
        let (from, to) = (files.join(&name), old_files.join(&name));
        if fs::rename_new(&from, &to).is_err() {
            continue;
        }
        let (record, old_record) = (info.join(record_name(&name)), old_info.join(record_name(&name)));
        if sfs::symlink_metadata(&record).is_ok() && fs::rename_new(&record, &old_record).is_err() {
            let _ = fs::rename_new(&to, &from);
        }
    }
}

/// Records in a stage's `old_info` given back to the Trash's `info`, where
/// they are of something put in the Trash as it was being swapped out: no
/// item of that name in the stage, one in the Trash with no record, and the
/// record written since just before the emptying began (`since`). A Delete
/// between an emptying's two swaps lands in the new `files` with its record
/// in the old `info`: the record was deleted with the stage, and the item
/// left in the Trash with nowhere to be put back to.
fn return_records(old_files: &Path, old_info: &Path, files: &Path, info: &Path, since: std::time::SystemTime) {
    let Ok(entries) = sfs::read_dir(old_info) else { return };
    let since = since.checked_sub(std::time::Duration::from_secs(10)).unwrap_or(since);
    for e in entries.flatten() {
        let record = e.file_name();
        let Some(item) = Path::new(&record).file_stem().filter(|_| Path::new(&record).extension().is_some_and(|x| x == "trashinfo")) else { continue };
        if sfs::symlink_metadata(old_files.join(item)).is_ok() || sfs::symlink_metadata(files.join(item)).is_err() {
            continue;
        }
        if !e.metadata().and_then(|m| m.modified()).is_ok_and(|at| at >= since) {
            continue;
        }
        // (Never over a record that is there: `rename_new`.)
        let _ = fs::rename_new(&e.path(), &info.join(&record));
    }
}

/// Swap two paths, atomically (both stay there throughout).
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let (ca, cb) = (std::ffi::CString::new(a.as_os_str().as_bytes())?, std::ffi::CString::new(b.as_os_str().as_bytes())?);
    // SAFETY: two NUL-terminated paths, relative to nothing.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, ca.as_ptr(), libc::AT_FDCWD, cb.as_ptr(), libc::RENAME_EXCHANGE) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// An emptying cut short: what is left in `old_files` (and its records in
/// `old_info`) back in the Trash, under names free there.
fn put_back(old_files: &Path, old_info: &Path, files: &Path, info: &Path) -> (Vec<(std::ffi::OsString, std::ffi::OsString)>, Vec<(std::ffi::OsString, String)>) {
    let mut back: Vec<(std::ffi::OsString, std::ffi::OsString)> = Vec::new();
    let mut kept: Vec<(std::ffi::OsString, String)> = Vec::new();
    let mut names: Vec<std::ffi::OsString> = Vec::new();
    match sfs::read_dir(old_files) {
        Ok(left) => {
            for e in left {
                match e {
                    Ok(e) => names.push(e.file_name()),
                    Err(e) => kept.push((std::ffi::OsString::new(), e.to_string())),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (back, kept),
        Err(e) => {
            kept.push((std::ffi::OsString::new(), e.to_string()));
            return (back, kept);
        }
    }
    names.sort();
    for name in names {
        let from = old_files.join(&name);
        let from_record = old_info.join(record_name(&name));
        let has_record = sfs::symlink_metadata(&from_record).is_ok();
        let mut trouble = None;
        let mut done = false;
        // Its record still in the Trash's own `info`, and nothing there under
        // its name: an emptying cut short between its two swaps (the items
        // swapped out, their records not yet). It goes back under its own
        // name, to its record. (Taken for a name in use, it came back as
        // "name 2" with no record, and its record was left for nothing.)
        if !has_record && sfs::symlink_metadata(info.join(record_name(&name))).is_ok() && sfs::symlink_metadata(files.join(&name)).is_err() {
            match fs::rename_new(&from, &files.join(&name)) {
                Ok(()) => {
                    back.push((name.clone(), name));
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    kept.push((name, e.to_string()));
                    continue;
                }
            }
        }
        // (Its own name first, then 2, 3, …: a name is taken only where both
        // it and its record are free, and moved without replacing anything.
        // Each cut so that its record's name is a file name's most.)
        for attempt in 0..1000u32 {
            let target = fs::trash_name(&name, attempt + 1);
            let (to, to_record) = (files.join(&target), info.join(record_name(&target)));
            if sfs::symlink_metadata(&to).is_ok() || sfs::symlink_metadata(&to_record).is_ok() {
                continue;
            }
            match fs::rename_new(&from, &to) {
                Ok(()) => {
                    if has_record {
                        match fs::rename_new(&from_record, &to_record) {
                            Ok(()) => {}
                            Err(e) => {
                                // (The pair stays together in the stage.)
                                let _ = sfs::rename(&to, &from);
                                trouble = Some(e.to_string());
                                break;
                            }
                        }
                    }
                    back.push((name.clone(), target));
                    done = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    trouble = Some(e.to_string());
                    break;
                }
            }
        }
        if !done {
            kept.push((name, trouble.unwrap_or_else(|| "no free name".into())));
        }
    }
    (back, kept)
}

/// An item's record's name: its own and ".trashinfo".
fn record_name(name: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut record = name.to_os_string();
    record.push(".trashinfo");
    record
}

/// A stage's folders removed — `files`, `info`, then the stage — each only
/// when empty: what couldn't be put back stays there, for the next emptying.
/// Records in a stage's `info` whose item isn't in its `files`: the item
/// went, its record couldn't, so the record goes now (and the stage can
/// close). A record that names something still there is left alone.
fn sweep_orphan_records(files: &Path, info: &Path) {
    // (Not read: nothing swept — the stage simply doesn't close, and the
    // next emptying takes it up.)
    let Ok(entries) = sfs::read_dir(info) else { return };
    for e in entries {
        let Ok(e) = e else { return };
        let name = e.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".trashinfo")) else { continue };
        if sfs::symlink_metadata(files.join(stem)).is_err() {
            let _ = sfs::remove_file(e.path());
        }
    }
}

fn close_stage(stage: &Path) {
    let _ = sfs::remove_dir(stage.join("files"));
    let _ = sfs::remove_dir(stage.join("info"));
    // (Its kept modes are of what was in `files`: gone with it.)
    if sfs::symlink_metadata(stage.join("files")).is_err() {
        let _ = sfs::remove_file(stage.join(MODES));
    }
    let _ = sfs::remove_dir(stage);
}

/// One emptying of a Trash at a time, in whatever process: the turn is an
/// exclusive lock on the Trash's own folder, let go when it is dropped — or
/// when its process ends, however it ends, which is how a stage left by one
/// that died is known (`recover_trash`). `wait` is asked while another
/// holds it (a Stop ends the wait; an error is returned as it is).
fn trash_turn(trash: &Path, wait: &mut dyn FnMut() -> io::Result<()>) -> io::Result<File> {
    let dir = File::open(trash)?;
    loop {
        // SAFETY: `dir` is open for as long as the call.
        if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(dir);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::WouldBlock {
            return Err(e);
        }
        wait()?;
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// What an emptying that never finished left in the Trash's hidden stages
/// — Tracker killed, the power gone, a logout — put back where the person
/// sees it: each item with its record, each folder with its own mode. Done
/// as Tracker starts (and by every emptying, for the stages before its
/// own), never while an emptying runs: its stage is its own. How many
/// items came back. (They stayed hidden — "0 items", Empty Trash greyed
/// out — until something else was emptied: QA 032.)
pub fn recover_trash(trash: &Path) -> usize {
    let Ok(_turn) = trash_turn(trash, &mut || Err(io::ErrorKind::WouldBlock.into())) else { return 0 };
    let Ok(entries) = sfs::read_dir(trash) else { return 0 };
    let stages: Vec<PathBuf> = entries.flatten().filter(|e| is_stage(&e.file_name())).map(|e| e.path()).collect();
    if stages.is_empty() {
        return 0;
    }
    let (files, info) = (trash.join("files"), trash.join("info"));
    if real_folders(&files, &info).is_err() {
        return 0;
    }
    let _ = sfs::create_dir_all(&files);
    let _ = sfs::create_dir_all(&info);
    stages.iter().map(|stage| put_back_stage(stage, &files, &info).0).sum()
}

/// A stage nobody is emptying, put back into the Trash: its folders' own
/// modes first (`restore_modes`), then each item and its record together,
/// without replacing anything; a record whose item went before it could
/// goes too, and the stage closes where it is empty. How many came back,
/// and what couldn't, by name, with the folder it is in.
fn put_back_stage(stage: &Path, files: &Path, info: &Path) -> (usize, Vec<(OsString, PathBuf)>) {
    let (old_files, old_info) = (stage.join("files"), stage.join("info"));
    restore_modes(stage);
    let (back, kept) = put_back(&old_files, &old_info, files, info);
    sweep_orphan_records(&old_files, &old_info);
    close_stage(stage);
    (back.len(), kept.into_iter().map(|(name, _)| (name, old_files.clone())).collect())
}

/// The file in a stage that keeps its folders' own modes.
const MODES: &str = "modes";

/// Where the modes of what is under `item` are kept, and the folder its
/// paths are told from: its stage's, where it is in one (`STAGE/files/…`).
fn mode_journal(item: &Path) -> Option<(PathBuf, PathBuf)> {
    let root = item.parent()?;
    let stage = root.parent()?;
    (root.file_name()? == "files" && is_stage(stage.file_name()?)).then(|| (stage.join(MODES), root.to_path_buf()))
}

/// `folder`'s own `mode` kept in `journal` before the walk changes it: a
/// line, its mode in octal, a tab, and its path under `root` (a `%`, a
/// line feed or a carriage return in it as `%25`, `%0A`, `%0D`), written
/// through before anything is changed. Best effort: a journal that can't be
/// written costs a mode after a crash, never the emptying.
fn note_mode(journal: &Path, root: &Path, folder: &Path, mode: u32) {
    use std::os::unix::{ffi::OsStrExt as _, fs::OpenOptionsExt as _};
    let Ok(rel) = folder.strip_prefix(root) else { return };
    let mut line = format!("{mode:o}\t").into_bytes();
    for &b in rel.as_os_str().as_bytes() {
        match b {
            b'%' | b'\n' | b'\r' => line.extend(format!("%{b:02X}").bytes()),
            _ => line.push(b),
        }
    }
    line.push(b'\n');
    if let Ok(mut f) = sfs::OpenOptions::new().append(true).create(true).mode(0o600).open(journal) {
        let _ = f.write_all(&line).and_then(|()| f.sync_data());
    }
}

/// The modes a stage keeps (`note_mode`) given back to its folders, the
/// deepest first — each is reached through the ones above it, which still
/// have the bits the walk gave them. One that is gone, or isn't the
/// person's own folder any more, is passed over.
fn restore_modes(stage: &Path) {
    use std::os::unix::ffi::OsStringExt as _;
    let Ok(text) = sfs::read(stage.join(MODES)) else { return };
    let root = stage.join("files");
    for line in text.split(|&b| b == b'\n').rev() {
        let Some(tab) = line.iter().position(|&b| b == b'\t') else { continue };
        let Some(mode) = std::str::from_utf8(&line[..tab]).ok().and_then(|m| u32::from_str_radix(m, 8).ok()) else { continue };
        let (mut rel, mut rest) = (Vec::with_capacity(line.len()), &line[tab + 1..]);
        while let Some((&b, after)) = rest.split_first() {
            match (b, after.get(..2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())) {
                (b'%', Some(byte)) => {
                    rel.push(byte);
                    rest = &after[2..];
                }
                _ => {
                    rel.push(b);
                    rest = after;
                }
            }
        }
        let rel = PathBuf::from(OsString::from_vec(rel));
        // (Only what is under the stage's own files: never a path that
        // climbs out of it.)
        if rel.as_os_str().is_empty() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            continue;
        }
        if let Ok(own) = fs::OwnFolder::open(&root.join(rel)) {
            let _ = own.set_mode(mode);
        }
    }
}

/// The status bar's trailing text: "12.3 of 45 MB" (or items).
pub fn amount(job: &Job) -> String {
    let p = &job.progress;
    let (tb, db) = (p.total_bytes.load(Ordering::Relaxed), p.done_bytes.load(Ordering::Relaxed));
    let (ti, di) = (p.total_items.load(Ordering::Relaxed), p.done_items.load(Ordering::Relaxed));
    if p.counting.load(Ordering::Relaxed) {
        "Preparing…".into()
    } else if tb > 0 {
        format!("{} of {}", fs::format_size(db.min(tb)), fs::format_size(tb))
    } else {
        format!("{} of {}", count(di.min(ti)), plural(ti, "item"))
    }
}

/// The line under the bar: the current item (cut short to fit, as it
/// changes), and how many items and the time left (shown whole).
pub fn detail(job: &Job) -> (String, String) {
    let p = &job.progress;
    let current = p.current.lock().map(|c| c.clone()).unwrap_or_default();
    let (tb, ti, di) = (p.total_bytes.load(Ordering::Relaxed), p.total_items.load(Ordering::Relaxed), p.done_items.load(Ordering::Relaxed));
    let mut parts = Vec::new();
    if p.counting.load(Ordering::Relaxed) {
        parts.push(olo_kit::words::count(ti, "1 item found so far", "{n} items found so far"));
    } else {
        if tb > 0 && ti > 1 {
            parts.push(format!("{} of {}", count(di.min(ti)), plural(ti, "item")));
        }
        // Estimate once there is enough to go on.
        let f = p.fraction() as f64;
        let elapsed = job.started.elapsed().as_secs_f64();
        if f > 0.02 && elapsed > 2.0 {
            let left = elapsed * (1.0 - f) / f;
            parts.push(if left < 60.0 { olo_kit::tr!("about {} s left", left.ceil().max(1.0)) } else { olo_kit::tr!("about {} min left", (left / 60.0).ceil()) });
        }
    }
    (current, parts.join(" · "))
}

/// 12,345
fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn plural(n: u64, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{} {what}s", count(n)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    // Each job has its own worker. Its completion callback reads the
    // device that worker flushed, even when other moves run in parallel.
    thread_local! {
        pub(super) static SYNCED_DEVICE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    fn wait_for_worker<T>(kind: Kind, rx: mpsc::Receiver<T>) -> T {
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);
        rx.recv_timeout(HANG_GUARD).unwrap_or_else(|e| panic!("{kind:?} worker: {e}"))
    }

    fn run(kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>) -> Outcome {
        let (tx, rx) = mpsc::channel();
        start(1, kind, sources, dest, Vec::new(), move |o| tx.send(o).unwrap());
        wait_for_worker(kind, rx)
    }

    #[test]
    fn a_parent_alias_cannot_redirect_a_checked_move() {
        use std::os::unix::fs::symlink;

        let scratch = crate::test_dir::new("alias");
        let home = scratch.path();
        let (folder, other, alias) = (home.join("first"), home.join("second"), home.join("current"));
        for dir in [&folder, &other] {
            sfs::create_dir(dir).unwrap();
            sfs::write(dir.join("notes"), dir.file_name().unwrap().as_encoded_bytes()).unwrap();
        }
        symlink(&folder, &alias).unwrap();
        let trash = home.join("Trash");
        let requested = alias.join("notes");
        sfs::create_dir(&trash).unwrap();
        symlink(&other, trash.join("files")).unwrap();
        assert!(trash_sources(std::slice::from_ref(&requested), &trash, home).is_err());
        sfs::remove_file(trash.join("files")).unwrap();
        assert!(trash_sources(&[folder.clone(), requested.clone()], &trash, home).is_err());
        let sources = trash_sources(&[requested], &trash, home).unwrap();
        sfs::remove_file(&alias).unwrap();
        symlink(&other, &alias).unwrap();
        let item = &sources[0];
        let moved = fs::move_to_trash_in(&trash, &item.at, "notes", &item.origin, || Ok(()), |from, to| fs::rename_new(from, to).map_err(fs::Moved::Nowhere)).unwrap();
        assert_eq!(sfs::read(moved).unwrap(), b"first");
        assert!(!folder.join("notes").exists());
        assert_eq!(sfs::read(other.join("notes")).unwrap(), b"second");
    }

    #[test]
    fn an_emptying_swaps_and_puts_back_what_is_left() {
        let scratch = crate::test_dir::new("empty-");
        let dir = scratch.path();
        let (files, info, old_files, old_info) = (dir.join("files"), dir.join("info"), dir.join("s/files"), dir.join("s/info"));
        for d in [&files, &info, &old_files, &old_info] {
            sfs::create_dir_all(d).unwrap();
        }
        // Swapped at once: the Trash's folder is empty, what was in it aside.
        sfs::write(files.join("a.txt"), "a").unwrap();
        exchange(&files, &old_files).unwrap();
        assert!(sfs::read_dir(&files).unwrap().next().is_none());
        assert!(old_files.join("a.txt").exists());
        // Cancelled: it goes back, beside one trashed meanwhile.
        sfs::write(old_info.join("a.txt.trashinfo"), "[Trash Info]").unwrap();
        sfs::write(files.join("a.txt"), "new").unwrap();
        put_back(&old_files, &old_info, &files, &info);
        assert_eq!(sfs::read_to_string(files.join("a 2.txt")).unwrap(), "a");
        assert!(info.join("a 2.txt.trashinfo").exists() && sfs::read_dir(&old_files).unwrap().next().is_none());
    }

    /// A Trash holding a folder with a read-only part, as a stick or share
    /// brings in (BUG-11 keeps a folder's permissions), and plain files
    /// beside it: Empty Trash empties it. (Before, the first folder that
    /// couldn't be emptied failed the whole emptying, and `put_back` put
    /// everything back: the person's Trash couldn't be emptied at all —
    /// QA 026, BUG-36.)
    #[test]
    fn emptying_removes_a_read_only_folder_and_the_files_beside_it() {
        let scratch = crate::test_dir::new("empty-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(files.join("Reports/locked")).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::write(files.join("Reports/locked/b.txt"), "b").unwrap();
        sfs::write(files.join("Reports/locked/c.txt"), "c").unwrap();
        sfs::write(files.join("Reports/top.txt"), "t").unwrap();
        sfs::write(files.join("screenshot1.png"), "1").unwrap();
        sfs::write(files.join("screenshot1 2.png"), "2").unwrap();
        sfs::set_permissions(files.join("Reports/locked"), sfs::Permissions::from_mode(0o555)).unwrap();
        for name in ["Reports", "screenshot1.png", "screenshot1 2.png"] {
            sfs::write(info.join(format!("{name}.trashinfo")), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        }
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let stayed = w.empty_trash_at(trash).expect("the Trash is emptied");
        assert_eq!(stayed, None, "nothing stayed");
        assert!(sfs::read_dir(&files).unwrap().next().is_none(), "the Trash's files are gone");
        assert!(sfs::read_dir(&info).unwrap().next().is_none(), "and their records");
        // (No stage of its own left behind: what is there is the Trash's own
        // two folders, in whatever order the folder lists them.)
        let mut left: Vec<_> = sfs::read_dir(trash).unwrap().flatten().map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, ["files", "info"], "no .emptying left");
    }

    /// One item that can't go doesn't stop the rest: it goes back into the
    /// Trash with its record, the others are removed, and what stayed and
    /// why is said for an alert. (The failure is the removal's own, given
    /// here, as a file another user owns or an immutable one would fail.)
    #[test]
    fn an_item_that_cant_go_stays_with_its_record_and_the_rest_go() {
        let scratch = crate::test_dir::new("stay-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(files.join("Reports")).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::write(files.join("Reports/top.txt"), "t").unwrap();
        sfs::write(files.join("screenshot1.png"), "1").unwrap();
        sfs::write(files.join("screenshot1 2.png"), "2").unwrap();
        for name in ["Reports", "screenshot1.png", "screenshot1 2.png"] {
            sfs::write(info.join(format!("{name}.trashinfo")), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        }
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let stayed = w
            .empty_trash_at_with(trash, &mut |q, gone| {
                if q.file_name().is_some_and(|n| n == "Reports") { Err(io::Error::new(io::ErrorKind::PermissionDenied, "Permission denied (os error 13)")) } else { w.remove(q, gone) }
            })
            .expect("the emptying goes on");
        let said = Leftovers { title: "Empty Trash", message: "“Reports” stayed in the Trash.\n\nThe system’s reason: Permission denied.".into(), show: None };
        assert_eq!(stayed, Some(said), "what stayed, and why in plain words");
        assert_eq!(sfs::read_to_string(files.join("Reports/top.txt")).unwrap(), "t", "it is back in the Trash, whole");
        assert!(info.join("Reports.trashinfo").exists(), "with its record");
        assert!(!files.join("screenshot1.png").exists() && !files.join("screenshot1 2.png").exists(), "the rest went");
        assert!(!info.join("screenshot1.png.trashinfo").exists());
    }

    /// What can't be put back is not deleted with the stage: it stays there,
    /// with its record, and is named with where it is. An earlier stage is never
    /// emptied — the next emptying puts it back once it can — so nothing of
    /// it is ever deleted unseen. (A stage an emptying left behind, whose
    /// folder can't be written to: its item can neither be removed nor
    /// renamed out of it.)
    #[test]
    fn what_cant_be_put_back_stays_in_its_stage_and_is_said_there() {
        let scratch = crate::test_dir::new("kept-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        let stage = trash.join(format!("{EMPTYING} 2"));
        sfs::create_dir_all(stage.join("files")).unwrap();
        sfs::create_dir_all(stage.join("info")).unwrap();
        sfs::write(stage.join("files/Reports.txt"), "r").unwrap();
        sfs::write(stage.join("info/Reports.txt.trashinfo"), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        sfs::set_permissions(stage.join("files"), sfs::Permissions::from_mode(0o555)).unwrap();
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let left = w.empty_trash_at(trash).expect("the emptying goes on").expect("it is said");
        // (Named, counted as what it is — not in the Trash — with where it
        // is, and that folder to show.)
        let place = fs::display_path(&stage.join("files"));
        assert_eq!(left.message, format!("Not everything could be put back in the Trash.\n\n“Reports.txt” couldn’t be put back in the Trash. Look in “{place}”."));
        assert_eq!(left.show, Some(stage.join("files")));
        assert_eq!(sfs::read_to_string(stage.join("files/Reports.txt")).unwrap(), "r", "the item is there, not deleted");
        assert!(stage.join("info/Reports.txt.trashinfo").exists(), "with its record");
        // (Its folder writable again: the next emptying puts it back.)
        sfs::set_permissions(stage.join("files"), sfs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(w.empty_trash_at(trash).expect("the next emptying"), None);
        assert_eq!(sfs::read_to_string(files.join("Reports.txt")).unwrap(), "r", "back in the Trash");
        assert!(info.join("Reports.txt.trashinfo").exists(), "with its record");
        assert!(sfs::read_dir(trash).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(EMPTYING)), "and no stage is left");
    }

    /// A folder that survives a failure or a Stop has its own mode again, not
    /// the one the walk gave it to get in (a `0555` folder went back as
    /// `0755` before).
    #[test]
    fn a_folder_that_survives_a_stop_has_its_own_mode_again() {
        let scratch = crate::test_dir::new("mode-");
        let dir = scratch.path();
        sfs::create_dir_all(dir.join("box")).unwrap();
        sfs::write(dir.join("box/a.txt"), "a").unwrap();
        sfs::write(dir.join("box/b.txt"), "b").unwrap();
        sfs::set_permissions(dir.join("box"), sfs::Permissions::from_mode(0o555)).unwrap();
        // (A Stop after the first entry: the folder stays, part of it gone.)
        let told = std::cell::Cell::new(0u32);
        let e = remove_tree(
            &dir.join("box"),
            &mut |_| {
                told.set(told.get() + 1);
                Ok(())
            },
            // (The Stop comes once an entry has gone: the folder is then part
            // emptied, and must still be the folder it was.)
            &mut || if told.get() >= 1 { Err(cancelled()) } else { Ok(()) },
            &mut 0,
        )
        .expect_err("a Stop ends it");
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        assert!(told.get() >= 1, "an entry was reached");
        assert_eq!(sfs::metadata(dir.join("box")).unwrap().permissions().mode() & 0o777, 0o555, "its own mode again");
        assert!(dir.join("box").exists(), "the folder survives");
        sfs::set_permissions(dir.join("box"), sfs::Permissions::from_mode(0o755)).unwrap();
    }

    /// An item that stopped part way — some of what was in it gone — is said
    /// so, not left looking whole.
    #[test]
    fn a_walk_that_stops_part_way_says_what_it_removed() {
        let scratch = crate::test_dir::new("walk-");
        let dir = scratch.path();
        sfs::create_dir_all(dir.join("box")).unwrap();
        sfs::write(dir.join("box/a.txt"), "a").unwrap();
        sfs::write(dir.join("box/b.txt"), "b").unwrap();
        sfs::set_permissions(dir.join("box"), sfs::Permissions::from_mode(0o555)).unwrap();
        // (A folder that fails part way — not a Stop: the second entry's
        // failure, after the first went — tells its caller exactly what it
        // removed, so the item is known to have lost some of its contents.)
        let mut gone = 0u64;
        let mut told = 0u32;
        let e = remove_tree(
            &dir.join("box"),
            &mut |_: &Path| {
                told += 1;
                if told >= 2 { Err(io::Error::new(io::ErrorKind::PermissionDenied, "Permission denied (os error 13)")) } else { Ok(()) }
            },
            &mut || Ok(()),
            &mut gone,
        )
        .expect_err("it fails part way");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(gone, 1, "exactly what it removed");
        assert_eq!(sfs::metadata(dir.join("box")).unwrap().permissions().mode() & 0o777, 0o555, "its own mode again");
        assert!(dir.join("box").exists(), "the folder survives");
        sfs::set_permissions(dir.join("box"), sfs::Permissions::from_mode(0o755)).unwrap();
    }

    /// An emptying deletes what it swapped out itself and nothing else: an
    /// earlier emptying's stage (a Stop's, a crash's) is put back into the
    /// Trash, its item and record, never emptied — the person sees it again.
    #[test]
    fn an_earlier_stages_item_comes_back_instead_of_being_deleted() {
        let scratch = crate::test_dir::new("earlier-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        // (What a Stop left: an item and its record in an earlier stage.)
        let earlier = trash.join(".emptying 3");
        sfs::create_dir_all(earlier.join("files")).unwrap();
        sfs::create_dir_all(earlier.join("info")).unwrap();
        sfs::write(earlier.join("files/kept.txt"), "k").unwrap();
        sfs::write(earlier.join("info/kept.txt.trashinfo"), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        // (And what the person just emptied.)
        sfs::write(files.join("gone.txt"), "g").unwrap();
        sfs::write(info.join("gone.txt.trashinfo"), "[Trash Info]\nPath=/var/tmp/y\n").unwrap();
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        assert_eq!(w.empty_trash_at(trash).expect("the Trash is emptied"), None);
        assert!(!files.join("gone.txt").exists(), "what the person emptied went");
        assert_eq!(sfs::read_to_string(files.join("kept.txt")).unwrap(), "k", "the earlier stage's item is back");
        assert!(info.join("kept.txt.trashinfo").exists(), "with its record");
        assert!(!earlier.exists(), "and its stage is closed");
    }

    /// What an emptying that never finished left — Tracker killed as it
    /// ran — comes back into the Trash when Tracker next starts: the items
    /// with their records, and a folder the walk had made writable with
    /// its own mode again; while an emptying has its turn, nothing is
    /// touched. (It all stayed hidden, the Trash saying "0 items" with
    /// Empty Trash greyed out, until something else was emptied; and the
    /// folder kept the mode the walk gave it. QA 032.)
    #[test]
    fn what_a_dead_emptying_left_comes_back_when_tracker_starts() {
        let scratch = crate::test_dir::new("dead-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        let stage = trash.join(EMPTYING);
        for d in [&files, &info, &stage.join("files/Big/in%side"), &stage.join("info")] {
            sfs::create_dir_all(d).unwrap();
        }
        sfs::write(stage.join("files/Big/in%side/a.txt"), "a").unwrap();
        sfs::write(stage.join("files/plain.txt"), "p").unwrap();
        for name in ["Big", "plain.txt"] {
            sfs::write(stage.join("info").join(format!("{name}.trashinfo")), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        }
        // (As the walk left them when it died: both folders `0555` of their
        // own, kept in the stage, and made writable to be emptied.)
        let (journal, root) = mode_journal(&stage.join("files/Big")).expect("an item in a stage has a journal");
        note_mode(&journal, &root, &stage.join("files/Big"), 0o555);
        note_mode(&journal, &root, &stage.join("files/Big/in%side"), 0o555);
        // (An emptying still running: its stage is its own.)
        let turn = trash_turn(trash, &mut || Ok(())).unwrap();
        assert_eq!(recover_trash(trash), 0, "nothing while an emptying has its turn");
        assert!(stage.join("files/plain.txt").exists());
        drop(turn);
        assert_eq!(recover_trash(trash), 2, "both items came back");
        let mode = |p: &Path| sfs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let (big, inside, record) = (mode(&files.join("Big")), mode(&files.join("Big/in%side")), info.join("Big.trashinfo").exists() && info.join("plain.txt.trashinfo").exists());
        let (whole, left) = (sfs::read_to_string(files.join("Big/in%side/a.txt")).ok(), entries(trash));
        let _ = std::process::Command::new("chmod").args(["-R", "u+rwx"]).arg(trash).status();
        assert_eq!((big, inside), (0o555, 0o555), "each folder has its own mode again");
        assert!(record, "with their records");
        assert_eq!(whole.as_deref(), Some("a"), "and what was in them");
        assert_eq!(left, ["files", "info"], "no stage is left");
    }

    /// What an emptying must never touch, and what it must not lose
    /// (BUG-22, each one a way something of the person's went):
    /// a link in place of the Trash's `files` (the folder it led to was
    /// emptied); a folder of someone's whose name only begins like a
    /// stage's (what was in its `files` was put into the Trash); an
    /// emptying cut short between its two swaps (each item came back as
    /// "name 2" with no record); and a long name whose own place is taken
    /// (its record's name was too long, so it never came back).
    #[test]
    fn an_emptying_touches_only_the_trashs_own_and_puts_back_whole() {
        let names = |dir: &Path| entries(dir).into_iter().map(|n| n.to_string_lossy().into_owned()).collect::<Vec<String>>();
        let scratch = crate::test_dir::new("bug22-");
        let root = scratch.path();
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };

        // A link for `files`: refused, and where it leads is as it was.
        let (trash, elsewhere) = (root.join("linked"), root.join("documents"));
        sfs::create_dir_all(trash.join("info")).unwrap();
        sfs::create_dir_all(&elsewhere).unwrap();
        sfs::write(elsewhere.join("thesis.txt"), "years").unwrap();
        std::os::unix::fs::symlink(&elsewhere, trash.join("files")).unwrap();
        assert!(w.empty_trash_at(&trash).is_err(), "a link for `files` is refused");
        assert_eq!(sfs::read_to_string(elsewhere.join("thesis.txt")).unwrap(), "years");
        assert_eq!(recover_trash(&trash), 0);

        // A folder that only begins like a stage: left alone, by an emptying and at start.
        let trash = root.join("foreign");
        let notes = trash.join(".emptying-notes");
        sfs::create_dir_all(notes.join("files")).unwrap();
        sfs::create_dir_all(notes.join("info")).unwrap();
        sfs::write(notes.join("files/keep.txt"), "kept").unwrap();
        sfs::create_dir_all(trash.join("files")).unwrap();
        sfs::write(trash.join("files/old.txt"), "old").unwrap();
        assert_eq!(recover_trash(&trash), 0);
        assert_eq!(w.empty_trash_at(&trash).unwrap(), None);
        assert_eq!(sfs::read_to_string(notes.join("files/keep.txt")).unwrap(), "kept");
        assert_eq!(names(&trash.join("files")), Vec::<String>::new(), "and nothing of it is in the Trash");

        // Cut short between its swaps: the items in the stage, their records still in the Trash's `info`.
        let trash = root.join("between");
        let stage = trash.join(".emptying");
        sfs::create_dir_all(stage.join("files")).unwrap();
        sfs::create_dir_all(stage.join("info")).unwrap();
        sfs::create_dir_all(trash.join("files")).unwrap();
        sfs::create_dir_all(trash.join("info")).unwrap();
        sfs::write(stage.join("files/report.txt"), "mine").unwrap();
        sfs::write(trash.join("info/report.txt.trashinfo"), "[Trash Info]\nPath=/home/me/report.txt\n").unwrap();
        assert_eq!(recover_trash(&trash), 1);
        assert_eq!((names(&trash.join("files")), names(&trash.join("info"))), (vec!["report.txt".to_owned()], vec!["report.txt.trashinfo".to_owned()]), "under its own name, with its record");

        // A long name whose own place is taken: back under a numbered one, record and all.
        let trash = root.join("long");
        let stage = trash.join(".emptying 2");
        let long = format!("{}.txt", "n".repeat(241));
        for at in [&stage, &trash] {
            sfs::create_dir_all(at.join("files")).unwrap();
            sfs::create_dir_all(at.join("info")).unwrap();
            sfs::write(at.join("files").join(&long), if at == &stage { "staged" } else { "newer" }).unwrap();
            sfs::write(at.join("info").join(format!("{long}.trashinfo")), "[Trash Info]\nPath=/home/me/long\n").unwrap();
        }
        assert_eq!(recover_trash(&trash), 1);
        let back: Vec<String> = names(&trash.join("files")).into_iter().filter(|n| n != &long).collect();
        assert_eq!(back.len(), 1, "it came back beside the newer one");
        assert!(back[0].len() + ".trashinfo".len() <= 255 && back[0].ends_with(" 2.txt"), "{}", back[0]);
        assert_eq!(sfs::read_to_string(trash.join("files").join(&back[0])).unwrap(), "staged");
        assert!(trash.join("info").join(format!("{}.trashinfo", back[0])).exists(), "with its record");
        assert_eq!(names(&trash), ["files", "info"], "and its stage closed");
    }

    /// Where the file system can't swap two folders, an emptying still
    /// goes through a stage: what it removes goes, and what it can't
    /// remove is back in the Trash with its record. And something put in
    /// the Trash between an emptying's two swaps keeps its record: it
    /// landed in the new `files` with its record in the old `info`, which
    /// went with the stage. (BUG-22.)
    #[test]
    fn an_emptying_without_a_swap_and_a_delete_between_two() {
        let names = |dir: &Path| entries(dir).into_iter().map(|n| n.to_string_lossy().into_owned()).collect::<Vec<String>>();
        let scratch = crate::test_dir::new("bug22-swap-");
        let root = scratch.path();
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let fill = |trash: &Path, names: &[&str]| {
            for at in ["files", "info"] {
                sfs::create_dir_all(trash.join(at)).unwrap();
            }
            for name in names {
                sfs::write(trash.join("files").join(name), "x").unwrap();
                sfs::write(trash.join("info").join(format!("{name}.trashinfo")), "[Trash Info]\nPath=/home/me/x\n").unwrap();
            }
        };

        // No swap: "busy.txt" can't be removed, the other goes.
        let trash = root.join("noswap");
        fill(&trash, &["busy.txt", "goes.txt"]);
        let left = w
            .empty_trash_swapping(
                &trash,
                &mut |p, gone| if p.file_name().is_some_and(|n| n == "busy.txt") { Err(io::Error::from_raw_os_error(libc::EBUSY)) } else { w.remove(p, gone) },
                &mut |_, _| Err(io::Error::from_raw_os_error(libc::EINVAL)),
            )
            .unwrap();
        assert!(left.is_some_and(|l| l.message.starts_with("“busy.txt” stayed in the Trash.")));
        assert_eq!((names(&trash.join("files")), names(&trash.join("info"))), (vec!["busy.txt".to_owned()], vec!["busy.txt.trashinfo".to_owned()]));
        assert_eq!(names(&trash), ["files", "info"], "no stage is left");

        // A Delete between the two swaps: its record written where `info` was, its item put where `files` is now.
        let trash = root.join("between");
        fill(&trash, &["old.txt"]);
        let mut swaps = 0;
        let left = w
            .empty_trash_swapping(&trash, &mut |p, gone| w.remove(p, gone), &mut |a, b| {
                exchange(a, b)?;
                swaps += 1;
                if swaps == 1 {
                    sfs::write(trash.join("info/new.txt.trashinfo"), "[Trash Info]\nPath=/home/me/new.txt\n").unwrap();
                    sfs::write(trash.join("files/new.txt"), "just deleted").unwrap();
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(left, None);
        assert_eq!((names(&trash.join("files")), names(&trash.join("info"))), (vec!["new.txt".to_owned()], vec!["new.txt.trashinfo".to_owned()]), "what was just deleted is there with its record");
        assert_eq!(names(&trash), ["files", "info"]);
    }

    /// A read-only folder of the person's own that an emptying didn't
    /// remove comes back into the Trash, where they see it: the one an
    /// earlier emptying left in its stage (a Stop's), and the one this
    /// emptying couldn't remove — each with its record and its own mode,
    /// and no stage left. (Renamed to another parent it was refused, so it
    /// stayed hidden in `.emptying`: QA 029 and 030.)
    #[test]
    fn a_read_only_folder_that_stays_comes_back_into_the_trash() {
        let scratch = crate::test_dir::new("earlier-ro-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(&info).unwrap();
        let earlier = trash.join(".emptying 4");
        sfs::create_dir_all(earlier.join("info")).unwrap();
        for (at, name) in [(earlier.join("files"), "Reports"), (files.clone(), "Mine")] {
            sfs::create_dir_all(at.join(name)).unwrap();
            sfs::write(at.join(name).join("a.txt"), "a").unwrap();
            sfs::set_permissions(at.join(name), sfs::Permissions::from_mode(0o555)).unwrap();
            sfs::write(at.parent().unwrap().join("info").join(format!("{name}.trashinfo")), "[Trash Info]\nPath=/var/tmp/z\n").unwrap();
        }
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        // (This emptying's own item is one it can't remove.)
        let left = w.empty_trash_at_with(trash, &mut |_, _| Err(io::Error::from_raw_os_error(libc::EBUSY))).expect("the emptying goes on");
        assert_eq!(left, Some(Leftovers { title: "Empty Trash", message: "“Mine” stayed in the Trash.\n\nWhat is in use can’t be removed yet.".into(), show: None }));
        for name in ["Reports", "Mine"] {
            assert_eq!(sfs::read_to_string(files.join(name).join("a.txt")).unwrap(), "a", "{name} is back in the Trash, whole");
            assert_eq!(sfs::metadata(files.join(name)).unwrap().permissions().mode() & 0o7777, 0o555, "{name}: its own mode");
            assert!(info.join(format!("{name}.trashinfo")).exists(), "{name}: with its record");
            sfs::set_permissions(files.join(name), sfs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(entries(trash), ["files", "info"], "no stage is left");
    }

    /// Empty Trash empties folders of the person's own that their mode
    /// keeps even them out of: one with no permissions at all inside an
    /// item, one that can't be listed, and an item that is itself one —
    /// with the plain files beside them, and nothing left in a stage. (They
    /// were opened for reading before their mode was changed, so each
    /// stayed, with everything beside it: QA 029.)
    #[test]
    fn emptying_removes_folders_their_owner_cant_read() {
        let scratch = crate::test_dir::new("noread-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(&info).unwrap();
        for (item, shut, bits) in [("Deep", "Deep/none", 0o000), ("WriteOnly", "WriteOnly/wx", 0o300), ("Top0000", "Top0000", 0o000)] {
            sfs::create_dir_all(files.join(shut).join("in")).unwrap();
            sfs::write(files.join(shut).join("in/q.txt"), "q").unwrap();
            sfs::write(files.join(item).join("beside.txt"), "b").unwrap();
            sfs::write(info.join(format!("{item}.trashinfo")), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
            sfs::set_permissions(files.join(shut), sfs::Permissions::from_mode(bits)).unwrap();
        }
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let left = w.empty_trash_at(trash).expect("the Trash is emptied");
        let there = |dir: &Path| sfs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>()).unwrap_or_default();
        // (Whatever is left, its modes are opened up again before the test
        // folder goes: a failure here shouldn't leave a tree nobody can remove.)
        let (in_files, in_info, in_trash) = (there(&files), there(&info), entries(trash));
        let _ = std::process::Command::new("chmod").args(["-R", "u+rwx"]).arg(trash).status();
        assert_eq!(left, None, "nothing stayed");
        assert!(in_files.is_empty() && in_info.is_empty(), "all of it went, with its records: {in_files:?} {in_info:?}");
        assert_eq!(in_trash, ["files", "info"], "no stage is left");
    }

    /// A read-only folder of the person's own (holding another) goes to the
    /// Trash, comes back with Restore, and moves into a folder beside it —
    /// each time whole, with both modes as they were. ("Permission denied
    /// (os error 13)" was all Move to Trash and Move said: the kernel won't
    /// move a folder it can't write `..` in. QA 027.)
    #[test]
    fn a_read_only_folder_is_trashed_restored_and_moved_with_its_modes() {
        let scratch = crate::test_dir::new("own-ro-");
        let dir = scratch.path();
        let (work, trash) = (dir.join("Work"), dir.join("Trash"));
        let from = work.join("HomeRO");
        sfs::create_dir_all(from.join("sub")).unwrap();
        sfs::create_dir_all(work.join("A")).unwrap();
        sfs::create_dir_all(&trash).unwrap();
        sfs::write(from.join("sub/i.txt"), "i").unwrap();
        for d in [from.join("sub"), from.clone()] {
            sfs::set_permissions(d, sfs::Permissions::from_mode(0o555)).unwrap();
        }
        let whole = |at: &Path, said: &str| {
            assert_eq!(sfs::read_to_string(at.join("sub/i.txt")).unwrap(), "i", "{said}: whole");
            for d in [at.to_path_buf(), at.join("sub")] {
                assert_eq!(sfs::metadata(&d).unwrap().permissions().mode() & 0o7777, 0o555, "{said}: {} has its own mode", d.display());
            }
        };
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let mut mover = Moving::new(&w, &from, &trash);
        let trashed = fs::move_to_trash_in(&trash, &from, "HomeRO", &from, || Ok(()), |_, to| mover.to(to)).expect("it goes to the Trash");
        assert!(!from.exists(), "gone from where it was");
        whole(&trashed, "in the Trash");
        let o = run(Kind::Restore, vec![trashed], None);
        assert!(o.error.is_none(), "{o:?}");
        whole(&from, "restored");
        let o = run(Kind::Move, vec![from.clone()], Some(work.join("A")));
        assert!(o.error.is_none(), "{o:?}");
        whole(&work.join("A/HomeRO"), "moved");
        let _ = std::process::Command::new("chmod").args(["-R", "u+rwx"]).arg(dir).status();
    }

    /// A read-only folder of the person's own moved to another disk leaves
    /// nothing where it was. (Its files couldn't be unlinked, so the move
    /// ended with the copy made and all of the source left behind.)
    #[test]
    fn a_read_only_folder_moved_to_another_disk_leaves_nothing_behind() {
        let Some((disk, shm)) = move_folders("ro-exdev-") else { return };
        let (other, dir) = (disk.path(), shm.path().to_owned());
        let from = other.join("box");
        sfs::create_dir_all(from.join("ro")).unwrap();
        sfs::write(from.join("ro/mine.txt"), b"mine").unwrap();
        for d in [from.join("ro"), from.clone()] {
            sfs::set_permissions(d, sfs::Permissions::from_mode(0o555)).unwrap();
        }
        let o = run(Kind::Move, vec![from.clone()], Some(dir.clone()));
        let (error, left, copied) = (o.error.clone(), from.exists(), sfs::read(dir.join("box/ro/mine.txt")).ok());
        let _ = std::process::Command::new("chmod").args(["-R", "u+rwx"]).arg(other).arg(&dir).status();
        assert!(error.is_none(), "{error:?}");
        assert_eq!(copied.as_deref(), Some(&b"mine"[..]), "the copy is whole");
        assert!(!left, "and nothing is left where it was");
    }

    /// A Stop leaves the Trash as it was: the earlier emptying's stage is put
    /// back (never emptied), and this emptying's own items — nothing removed
    /// yet — are all back with their records, and no stage is left.
    #[test]
    fn a_stop_leaves_the_trash_as_it_was() {
        let scratch = crate::test_dir::new("stop-");
        let trash = scratch.path();
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        // (An emptying cut short before: a stage holding one item.)
        let earlier = trash.join(".emptying 7");
        sfs::create_dir_all(earlier.join("files")).unwrap();
        sfs::create_dir_all(earlier.join("info")).unwrap();
        sfs::write(earlier.join("files/earlier.txt"), "e").unwrap();
        sfs::write(earlier.join("info/earlier.txt.trashinfo"), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        // (And what the person just emptied: two items with their records.)
        for n in ["a.txt", "b.txt"] {
            sfs::write(files.join(n), n).unwrap();
            sfs::write(info.join(format!("{n}.trashinfo")), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        }
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let e = w
            .empty_trash_at_with(trash, &mut |_q, _gone| {
                // (Before anything of this emptying's own has gone.)
                cancel.store(true, Ordering::Relaxed);
                Err(cancelled())
            })
            .expect_err("a Stop ends the emptying");
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        for n in ["a.txt", "b.txt", "earlier.txt"] {
            assert!(files.join(n).exists(), "{n} is in the Trash");
            assert!(info.join(format!("{n}.trashinfo")).exists(), "{n}'s record is too");
        }
        let stages: Vec<String> = sfs::read_dir(trash).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(".emptying")).collect();
        assert!(stages.is_empty(), "no stage is left: {stages:?}");
    }

    /// A link in the Trash is removed as a link: what it names, a read-only
    /// folder outside it, is neither opened nor made writable nor touched.
    #[test]
    fn a_link_in_the_trash_goes_and_what_it_names_is_untouched() {
        let scratch = crate::test_dir::new("link-");
        let base = scratch.path();
        let (trash, outside) = (base.join("Trash"), base.join("outside"));
        let (files, info) = (trash.join("files"), trash.join("info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::create_dir_all(&outside).unwrap();
        sfs::write(outside.join("mine.txt"), "mine").unwrap();
        sfs::set_permissions(&outside, sfs::Permissions::from_mode(0o555)).unwrap();
        std::os::unix::fs::symlink(&outside, files.join("a link")).unwrap();
        sfs::write(info.join("a link.trashinfo"), "[Trash Info]\nPath=/var/tmp/x\n").unwrap();
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        assert_eq!(w.empty_trash_at(&trash).expect("the Trash is emptied"), None);
        assert!(!files.join("a link").exists(), "the link went");
        assert_eq!(sfs::read_to_string(outside.join("mine.txt")).unwrap(), "mine", "what it named is there");
        assert_eq!(sfs::metadata(&outside).unwrap().permissions().mode() & 0o777, 0o555, "and its mode is as it was");
        sfs::set_permissions(&outside, sfs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run_pw(kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, password: Option<&str>) -> Outcome {
        let (tx, rx) = mpsc::channel();
        start_with(1, kind, sources, dest, Vec::new(), password.map(str::to_owned), move |o| tx.send(o).unwrap());
        wait_for_worker(kind, rx)
    }

    /// Compress beside, extract beside (into a folder named for it when
    /// it holds several things), a password asked for and checked.
    #[test]
    fn compress_and_extract() {
        let scratch = crate::test_dir::new("arch-ops-");
        let dir = scratch.path();
        sfs::create_dir_all(dir.join("photos/sub")).unwrap();
        sfs::write(dir.join("photos/sub/a.txt"), "a").unwrap();
        sfs::write(dir.join("notes.txt"), "n").unwrap();
        let o = run(Kind::Compress(olo_archive::Format::Zip), vec![dir.join("photos"), dir.join("notes.txt")], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("Archive.zip")]);
        let o = run(Kind::Extract, vec![dir.join("Archive.zip")], None);
        assert_eq!(o.created, [dir.join("Archive")]);
        assert_eq!(sfs::read_to_string(dir.join("Archive/photos/sub/a.txt")).unwrap(), "a");
        // Undo puts what they made in the Trash: it's what they made.
        assert!(matches!(crate::undo::Change::of(Kind::Extract, &o), Some(crate::undo::Change::Made(_))));

        let o = run_pw(Kind::Compress(olo_archive::Format::SevenZip), vec![dir.join("notes.txt")], None, Some("pw"));
        assert_eq!(o.created, [dir.join("notes.txt.7z")]);
        let o = run(Kind::Extract, vec![dir.join("notes.txt.7z")], Some(dir.join("photos")));
        assert_eq!(o.needs_password, Some(false), "{o:?}");
        let o = run_pw(Kind::Extract, vec![dir.join("notes.txt.7z")], Some(dir.join("photos")), Some("no"));
        assert!(o.needs_password == Some(true) || o.error.is_some(), "{o:?}");
        let o = run_pw(Kind::Extract, vec![dir.join("notes.txt.7z")], Some(dir.join("photos")), Some("pw"));
        assert_eq!(o.created, [dir.join("photos/notes.txt")], "{o:?}");
    }

    #[test]
    fn copy_move_duplicate() {
        let scratch = crate::test_dir::new("tracker-");
        let dir = scratch.path();
        sfs::create_dir_all(dir.join("a/sub")).unwrap();
        sfs::create_dir_all(dir.join("b")).unwrap();
        sfs::write(dir.join("a/sub/big.bin"), vec![7u8; 3 << 20]).unwrap();
        sfs::write(dir.join("a/x.txt"), "x").unwrap();
        std::os::unix::fs::symlink("x.txt", dir.join("a/link")).unwrap();

        let o = run(Kind::Copy, vec![dir.join("a")], Some(dir.join("b")));
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("b/a")]);
        assert_eq!(sfs::read(dir.join("b/a/sub/big.bin")).unwrap().len(), 3 << 20);
        assert_eq!(sfs::read_link(dir.join("b/a/link")).unwrap(), Path::new("x.txt"));

        let o = run(Kind::Duplicate, vec![dir.join("a/x.txt")], None);
        assert_eq!(o.created, [dir.join("a/x copy.txt")]);

        let o = run(Kind::Move, vec![dir.join("a/x copy.txt")], Some(dir.join("b")));
        assert_eq!(o.created, [dir.join("b/x copy.txt")]);
        assert!(!dir.join("a/x copy.txt").exists());
    }

    /// A name that isn't UTF-8 keeps its bytes through the Trash and back:
    /// trashed, then restored, it is at the path it came from. (Told as
    /// text on the way, a byte that isn't UTF-8 came back as U+FFFD: another
    /// name, at another path.)
    #[test]
    fn a_name_that_isnt_utf8_comes_back_from_the_trash_as_it_was() {
        use std::os::unix::ffi::OsStrExt as _;
        let scratch = crate::test_dir::new("bytes-");
        let dir = scratch.path();
        let (work, trash) = (dir.join("work"), dir.join("Trash"));
        sfs::create_dir_all(&work).unwrap();
        sfs::create_dir_all(&trash).unwrap();
        let from = work.join(OsStr::from_bytes(b"caf\xe9 notes.txt"));
        sfs::write(&from, "n").unwrap();
        let (p, cancel, wake) = (Progress::default(), AtomicBool::new(false), CancelWake::new());
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let mut mover = Moving::new(&w, &from, &trash);
        let trashed = fs::move_to_trash_in(&trash, &from, from.file_name().unwrap(), &from, || Ok(()), |_, to| mover.to(to)).expect("it goes to the Trash");
        assert_eq!(trashed.file_name(), from.file_name(), "its own name in the Trash, byte for byte");
        let o = run(Kind::Restore, vec![trashed], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(entries(&work), [from.file_name().unwrap().to_os_string()], "back at the path it came from");
    }

    /// An item moved into the folder it is already in — Cut, then Paste
    /// where it was — stays as it is, name and all, and leaves nothing for
    /// Undo. (It was renamed "shots 2", its own name counted as taken.)
    #[test]
    fn a_move_into_its_own_folder_does_nothing() {
        let scratch = crate::test_dir::new("same-folder-");
        let dir = scratch.path().to_owned();
        sfs::write(dir.join("shots"), "s").unwrap();
        let o = run(Kind::Move, vec![dir.join("shots")], Some(dir.clone()));
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(entries(&dir), ["shots"], "as it was");
        assert!(o.moved.is_empty() && o.created.is_empty(), "and nothing to undo: {o:?}");
    }

    /// Items go back where their .trashinfo says, into folders made again
    /// if need be, never over something that has taken their place.
    #[test]
    fn restore_from_the_trash() {
        let scratch = crate::test_dir::new("restore-");
        let dir = scratch.path();
        let (files, info) = (dir.join("Trash/files"), dir.join("Trash/info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::create_dir_all(dir.join("docs")).unwrap();
        let trashed = |name: &str, from: &str| {
            sfs::write(files.join(name), name).unwrap();
            let path = dir.join(from).display().to_string().replace(' ', "%20");
            sfs::write(info.join(format!("{name}.trashinfo")), format!("[Trash Info]\nPath={path}\nDeletionDate=2026-10-26T22:00:00\n")).unwrap();
            files.join(name)
        };
        let a = trashed("a b.txt", "docs/a b.txt");
        let gone = trashed("deep.txt", "gone/away/deep.txt");
        let clash = trashed("taken.txt", "docs/taken.txt");
        sfs::write(dir.join("docs/taken.txt"), "new").unwrap();
        let o = run(Kind::Restore, vec![a, gone, clash], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("docs/a b.txt"), dir.join("gone/away/deep.txt"), dir.join("docs/taken 2.txt")]);
        assert_eq!(sfs::read_to_string(dir.join("docs/taken.txt")).unwrap(), "new");
        assert_eq!(sfs::read_to_string(dir.join("docs/taken 2.txt")).unwrap(), "taken.txt");
        assert_eq!(sfs::read_dir(&files).unwrap().count() + sfs::read_dir(&info).unwrap().count(), 0, "nothing left in the Trash");
        // No record: an error, and it stays put.
        sfs::write(files.join("orphan"), "").unwrap();
        let o = run(Kind::Restore, vec![files.join("orphan")], None);
        assert!(o.error.is_some_and(|e| e.contains("no record")));
        assert!(files.join("orphan").exists());
    }

    /// What is in a folder, sorted (an entry that can't be read is a failure,
    /// never an empty folder).
    fn entries(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut v: Vec<std::ffi::OsString> = sfs::read_dir(dir)
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        v.sort();
        v
    }

    /// Move from disk to tmpfs. Tracker calls syncfs on the destination
    /// before removing the source. In the other direction even a four-byte
    /// move waits for unrelated writes on the build disk.
    fn move_folders(prefix: &str) -> Option<(tempfile::TempDir, tempfile::TempDir)> {
        let disk = crate::test_dir::new(prefix);
        let shm = Path::new("/dev/shm");
        match (sfs::metadata(shm), sfs::metadata(disk.path())) {
            (Ok(a), Ok(b)) if a.dev() != b.dev() => {}
            _ => {
                eprintln!("{prefix}: skipped, /dev/shm is not another file system here");
                return None;
            }
        }
        Some((disk, crate::test_dir::create(shm, prefix, 6)))
    }

    /// A move across file systems counts what was chosen, and knows its
    /// bytes before it starts: two folders moved are 2 of 2 items, and all
    /// of their bytes of all of them. (Every file in them was counted as
    /// one more item, each folder's as its own copy began: "Moving 2 items"
    /// read "3 of 4 items" and the bar went backwards. QA 019.)
    #[test]
    fn a_move_across_file_systems_counts_what_was_chosen() {
        let Some((disk, shm)) = move_folders("counts-") else { return };
        let (other, dir) = (disk.path(), shm.path().to_owned());
        for (name, bytes) in [("clip", 3000), ("shots", 5000)] {
            sfs::create_dir_all(other.join(name).join("in")).unwrap();
            sfs::write(other.join(name).join("in/a.bin"), vec![1u8; bytes]).unwrap();
            sfs::write(other.join(name).join("b.bin"), vec![2u8; bytes]).unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let job = start(1, Kind::Move, vec![other.join("clip"), other.join("shots")], Some(dir.clone()), Vec::new(), move |o| tx.send(o).unwrap());
        let o = wait_for_worker(Kind::Move, rx);
        let p = &job.progress;
        let read = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let counts = ((read(&p.done_items), read(&p.total_items)), (read(&p.done_bytes), read(&p.total_bytes)));
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(counts, ((2, 2), (16_000, 16_000)), "(items done, of), (bytes done, of)");
    }

    /// A folder holding two names of one file (hard links), moved to
    /// another disk, is moved like any other: nothing is left where it was
    /// and nothing is said. (Removing the first name changed the change
    /// time the second shows, which read as someone else's change: the
    /// person was told the source "couldn't all be removed".)
    #[test]
    fn hard_links_moved_to_another_disk_leave_nothing_and_say_nothing() {
        let Some((disk, shm)) = move_folders("links-") else { return };
        let (other, dir) = (disk.path(), shm.path().to_owned());
        let from = other.join("pair");
        sfs::create_dir_all(&from).unwrap();
        sfs::write(from.join("a.bin"), b"same").unwrap();
        sfs::hard_link(from.join("a.bin"), from.join("b.bin")).unwrap();
        let o = run(Kind::Move, vec![from.clone()], Some(dir.clone()));
        let (left, a, b) = (from.exists(), sfs::read(dir.join("pair/a.bin")).ok(), sfs::read(dir.join("pair/b.bin")).ok());
        assert!(o.error.is_none() && o.stayed.is_none(), "{o:?}");
        assert!(!left, "nothing is left where it was");
        assert_eq!((a.as_deref(), b.as_deref()), (Some(&b"same"[..]), Some(&b"same"[..])), "both names came");
    }

    /// A folder holding a named pipe is copied, the pipe made again in
    /// the copy. (The copy opened it to read, and waited for ever for a
    /// writer: Stop couldn't end it.)
    #[test]
    fn a_named_pipe_in_a_folder_is_copied_without_waiting_on_it() {
        use std::os::unix::{ffi::OsStrExt as _, fs::FileTypeExt as _};
        let scratch = crate::test_dir::new("fifo-");
        let dir = scratch.path();
        sfs::create_dir_all(dir.join("box")).unwrap();
        sfs::create_dir_all(dir.join("into")).unwrap();
        sfs::write(dir.join("box/a.txt"), "a").unwrap();
        let pipe = std::ffi::CString::new(dir.join("box/pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let _job = start(1, Kind::Copy, vec![dir.join("box")], Some(dir.join("into")), Vec::new(), move |o| tx.send(o).unwrap());
        let o = wait_for_worker(Kind::Copy, rx);
        assert!(o.error.is_none(), "{o:?}");
        assert!(sfs::symlink_metadata(dir.join("into/box/pipe")).unwrap().file_type().is_fifo(), "the pipe is in the copy");
        assert_eq!(sfs::read_to_string(dir.join("into/box/a.txt")).unwrap(), "a");
    }

    /// A Move across file systems into a name that is taken keeps both — what
    /// was there and what came, the moved one numbered — and lets go of the
    /// source; and a Restore across file systems into a taken name likewise.
    /// (The fault: the copy's cleanup removing the file that was there, folder
    /// and all, while the move was said to have failed.)
    #[test]
    fn across_file_systems_into_a_taken_name_keeps_both() {
        let Some((disk, shm)) = move_folders("exdev-") else { return };
        let (other, dir) = (disk.path(), shm.path());
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        sfs::create_dir_all(other.join("photos")).unwrap();
        sfs::write(other.join("photos/ours.txt"), "ours").unwrap();
        sfs::create_dir_all(dest.join("photos")).unwrap();
        sfs::write(dest.join("photos/theirs.txt"), "theirs").unwrap();
        let o = run(Kind::Move, vec![other.join("photos")], Some(dest.clone()));
        // (What was there first: the fault this is for removes it.)
        let there = entries(&dest.join("photos"));
        assert_eq!(there, ["theirs.txt"], "what was there is untouched");
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.moved, [(other.join("photos"), dest.join("photos 2"))]);
        assert_eq!(sfs::read_to_string(dest.join("photos/theirs.txt")).unwrap(), "theirs");
        assert_eq!(sfs::read_to_string(dest.join("photos 2/ours.txt")).unwrap(), "ours");
        assert!(!other.join("photos").exists(), "the source went with its copy");
        assert_eq!(entries(&dest).len(), 2, "and nothing of the copy is left beside it");
        // Restore from the disk into a taken name on tmpfs too.
        let (files, info) = (other.join("Trash/files"), other.join("Trash/info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::write(files.join("kept.txt"), "kept").unwrap();
        let origin = dir.join("kept.txt");
        sfs::write(&origin, "new").unwrap();
        sfs::write(info.join("kept.txt.trashinfo"), format!("[Trash Info]\nPath={}\nDeletionDate=2026-11-30T10:00:00\n", origin.display())).unwrap();
        let o = run(Kind::Restore, vec![files.join("kept.txt")], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("kept 2.txt")]);
        assert_eq!(sfs::read_to_string(&origin).unwrap(), "new", "what came since is untouched");
        assert_eq!(sfs::read_to_string(dir.join("kept 2.txt")).unwrap(), "kept");
        assert!(!files.join("kept.txt").exists(), "the Trash's copy is gone");
        assert_eq!(entries(&info).len(), 0, "and its record");
    }

    /// A copy that can't be finished leaves no stage of its own behind, leaves a
    /// lookalike stage that isn't its own alone, and leaves the destination
    /// untouched. (The faults: a cleanup removing a directory it never claimed,
    /// and a retry loop leaving a partial tree for every collision inside the
    /// copy.)
    #[test]
    fn a_copy_that_fails_leaves_no_stage_of_its_own() {
        let Some((disk, shm)) = move_folders("stage-") else { return };
        // The copy fails before publication. Keep the socket path short.
        let (other, dir) = (shm.path(), disk.path());
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        // (A lookalike stage, which isn't this move's: it and its file stay.)
        let decoy = dest.join(format!(".olo-stage-{}-0", std::process::id()));
        sfs::create_dir(&decoy).unwrap();
        sfs::write(decoy.join("theirs"), b"theirs").unwrap();
        // (A folder whose child is a socket: a copy makes the folder and the
        // file before it, then can't copy the socket — root or not.)
        let folder = other.join("box");
        sfs::create_dir(&folder).unwrap();
        sfs::write(folder.join("a.txt"), b"a").unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(folder.join("a socket")).unwrap();
        let o = run(Kind::Move, vec![folder.clone()], Some(dest.clone()));
        assert!(o.error.is_some(), "{o:?}");
        assert_eq!(sfs::read(decoy.join("theirs")).unwrap(), b"theirs", "a lookalike stage isn't ours to remove");
        assert_eq!(entries(&dest), [decoy.file_name().unwrap()], "no stage of its own, nothing published");
        assert_eq!(sfs::read(folder.join("a.txt")).unwrap(), b"a", "the source is untouched");
    }

    /// Once a copy is staged, a name taken costs another publish and nothing
    /// else: the source is never renamed again. (The fault: a retry renamed the
    /// source path again, so a folder swapped for a link to one on the
    /// destination's volume moved a different file there, dropped the copy and
    /// reported it as a source that had changed.)
    #[test]
    fn a_retry_publishes_the_stage_never_the_source_again() {
        let Some((disk, shm)) = move_folders("retry-") else { return };
        let (other, dir) = (disk.path(), shm.path());
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        // (Two names taken where it is going.)
        for name in ["box", "box 2"] {
            sfs::write(dest.join(name), b"taken").unwrap();
        }
        // (Its own folder, and a decoy of the same name on this volume.)
        sfs::create_dir_all(other.join("x/box")).unwrap();
        sfs::write(other.join("x/box/ours.txt"), b"ours").unwrap();
        let decoy = dir.join("decoy");
        sfs::create_dir_all(decoy.join("box")).unwrap();
        sfs::write(decoy.join("box/theirs.txt"), b"theirs").unwrap();
        let from = other.join("x/box");
        let p = Progress::default();
        let cancel = AtomicBool::new(false);
        let wake = CancelWake::new();
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let mut mover = Moving::new(&w, &from, &dest);
        for name in ["box", "box 2"] {
            match mover.to(&dest.join(name)) {
                Err(fs::Moved::Nowhere(e)) => assert_eq!(e.raw_os_error(), Some(libc::EEXIST), "{name}: {e}"),
                _ => panic!("{name}: not a name taken"),
            }
        }
        // (A synchroniser swaps the source's folder for a link to one here,
        // holding a folder of the same name.)
        sfs::rename(other.join("x"), other.join("x-moved")).unwrap();
        std::os::unix::fs::symlink(&decoy, other.join("x")).unwrap();
        let out = mover.to(&dest.join("box 3"));
        // (What is published is the copy that was staged, never the file the
        // link points at.)
        assert_eq!(sfs::read(dest.join("box 3/ours.txt")).unwrap(), b"ours");
        assert_eq!(sfs::read(decoy.join("box/theirs.txt")).unwrap(), b"theirs", "the file the link pointed at is untouched");
        assert_eq!(sfs::read(other.join("x-moved/box/ours.txt")).unwrap(), b"ours", "the source is still there");
        match out {
            Err(fs::Moved::There(e)) => assert!(e.to_string().contains("couldn’t all be removed"), "{e}"),
            _ => panic!("not a copy published with its source left"),
        }
        assert_eq!(entries(&dest).len(), 3, "two taken names and the published copy, nothing else");
    }

    /// A name taken costs one more publish, never another copy: three taken
    /// names, one copy — what the status bar counts. (The fault: a 4 GiB move
    /// beside ten taken names copying the whole thing eleven times.)
    #[test]
    fn one_copy_for_three_taken_names() {
        let Some((disk, shm)) = move_folders("copy-once-") else { return };
        let (other, dir) = (disk.path(), shm.path());
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        for name in ["big", "big 2", "big 3"] {
            sfs::write(dest.join(name), b"taken").unwrap();
        }
        let size = 1 << 20;
        sfs::write(other.join("big"), vec![7u8; size]).unwrap();
        let (tx, rx) = mpsc::channel();
        let job = start(1, Kind::Move, vec![other.join("big")], Some(dest.clone()), Vec::new(), move |o| tx.send((o, SYNCED_DEVICE.take())).unwrap());
        let (o, synced) = wait_for_worker(Kind::Move, rx);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(synced, Some(sfs::metadata(&dest).unwrap().dev()), "the move must flush the destination");
        assert_eq!(o.moved, [(other.join("big"), dest.join("big 4"))]);
        let (done, total) = (job.progress.done_bytes.load(Ordering::Relaxed), job.progress.total_bytes.load(Ordering::Relaxed));
        assert_eq!((done, total), (size as u64, size as u64), "one copy of it, counted once");
        assert_eq!(sfs::read(dest.join("big 4")).unwrap().len(), size);
    }

    /// A Trash move across volumes whose source can't all be let go of keeps its
    /// record, leaves the copy whole at its published path, and says both paths.
    /// (The faults: a record released once the item is in the Trash, so nothing
    /// can put it back — and an error that said "notes is notes".)
    #[test]
    fn a_trash_whose_source_cannot_all_be_removed_keeps_its_record() {
        // (As root a read-only child is removable too, so there is no failure
        // to be had here: said, and passed over.)
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("olo-tracker: root removes from a read-only folder too; this case needs a plain user");
            return;
        }
        let Some((disk, shm)) = move_folders("there-") else { return };
        let (other, dir) = (disk.path(), shm.path());
        let trash = dir.join("Trash");
        sfs::create_dir_all(&trash).unwrap();
        // (A folder in one that can't be written to: it copies, and what is
        // in it can be let go of, but its own name can't be taken out of the
        // folder it is in — which is no part of what is moved, so nothing is
        // changed on it — and the source can't all be let go of.)
        let from = other.join("held/box");
        sfs::create_dir_all(from.join("ro")).unwrap();
        sfs::write(from.join("ro/mine.txt"), b"mine").unwrap();
        sfs::set_permissions(other.join("held"), sfs::Permissions::from_mode(0o555)).unwrap();
        let p = Progress::default();
        let cancel = AtomicBool::new(false);
        let wake = CancelWake::new();
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let mut mover = Moving::new(&w, &from, &trash);
        let e = fs::move_to_trash_in(&trash, &from, "box", &from, || Ok(()), |_, to| mover.to(to)).unwrap_err();
        let at = trash.join("files/box");
        assert_eq!(sfs::read(at.join("ro/mine.txt")).unwrap(), b"mine", "the copy is whole at its published path");
        let (origin, record) = fs::trash_origin(&at).unwrap();
        assert_eq!(origin, from, "its record says where it came from");
        assert!(record.exists(), "the record stays");
        let said = e.to_string();
        assert!(said.contains(&at.display().to_string()), "the published path: {said}");
        assert!(said.contains(&from.display().to_string()), "the source's path: {said}");
        assert!(from.exists(), "what couldn't be let go of is still there");
        assert_eq!(entries(&trash), ["files", "info"], "no stage of its own is left");
        // (Write access back, and the fixtures go.)
        sfs::set_permissions(other.join("held"), sfs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn hop_stage_dirs_are_exclusive_0700_and_clean_up_readonly_subdirs() {
        let scratch = crate::test_dir::new("hop-");
        let h1 = StageDir::claim(scratch.path()).unwrap();
        let h2 = StageDir::claim(scratch.path()).unwrap();
        assert_ne!(h1.0, h2.0, "concurrent host-to-host hops must never share an outer stage");
        assert_eq!(sfs::metadata(&h1.0).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(sfs::metadata(&h2.0).unwrap().permissions().mode() & 0o777, 0o700);
        let ro = h1.0.join("sub");
        sfs::create_dir(&ro).unwrap();
        sfs::write(ro.join("f.txt"), b"x").unwrap();
        sfs::set_permissions(&ro, sfs::Permissions::from_mode(0o555)).unwrap();
        let p1 = h1.0.clone();
        let p2 = h2.0.clone();
        drop(h1);
        drop(h2);
        assert!(!p1.exists(), "hop stage with 0555 subdir must clean up on drop");
        assert!(!p2.exists());
    }

    #[test]
    fn verify_local_source_manifest_protects_replaced_modified_and_new_descendants() {
        let scratch = crate::test_dir::new("snap-");
        let dir = scratch.path();

        // 1. Single file replaced atomically with same length: manifest refuses deletion.
        let src = dir.join("doc.txt");
        sfs::write(&src, b"v1").unwrap();
        let manifest_file = LocalSourceManifest::capture(&src).unwrap();
        let tmp = dir.join("doc.tmp");
        sfs::write(&tmp, b"v2").unwrap();
        sfs::rename(&tmp, &src).unwrap();
        assert!(manifest_file.remove_verified().is_err(), "replaced single file must not be deleted");
        assert_eq!(sfs::read(&src).unwrap(), b"v2");

        // 2. Directory with a modified descendant: refuses deleting the modified file and keeps dir.
        let folder = dir.join("folder");
        sfs::create_dir_all(folder.join("sub")).unwrap();
        sfs::write(folder.join("sub/a.txt"), b"orig").unwrap();
        let m_mod = LocalSourceManifest::capture(&folder).unwrap();
        sfs::write(folder.join("sub/a.txt"), b"edited-during-transfer").unwrap();
        assert!(m_mod.remove_verified().is_err(), "modified descendant must not be deleted");
        assert_eq!(sfs::read(folder.join("sub/a.txt")).unwrap(), b"edited-during-transfer");

        // 3. Directory with a newly added descendant after manifest capture: non-recursive
        //    rmdir refuses ENOTEMPTY and leaves the new file completely intact!
        let folder2 = dir.join("folder2");
        sfs::create_dir_all(folder2.join("sub")).unwrap();
        sfs::write(folder2.join("sub/old.txt"), b"old").unwrap();
        let m_new = LocalSourceManifest::capture(&folder2).unwrap();
        sfs::write(folder2.join("sub/brand-new.txt"), b"precious-new").unwrap();
        let err = m_new.remove_verified().unwrap_err();
        assert!(err.to_string().contains("New files appeared"), "{err}");
        assert_eq!(sfs::read(folder2.join("sub/brand-new.txt")).unwrap(), b"precious-new");

        // 4. Unchanged directory removes cleanly leaf-by-leaf + bottom-up rmdir.
        let folder3 = dir.join("folder3");
        sfs::create_dir_all(folder3.join("sub")).unwrap();
        sfs::write(folder3.join("sub/ok.txt"), b"ok").unwrap();
        let m_ok = LocalSourceManifest::capture(&folder3).unwrap();
        m_ok.remove_verified().unwrap();
        assert!(!folder3.exists());

        // 5. Same-fs no-replace rename refuses clobbering an existing file or broken symlink.
        let s1 = dir.join("m1.txt");
        let d1 = dir.join("m2.txt");
        sfs::write(&s1, b"src").unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), &d1).unwrap();
        assert_eq!(fs::rename_new(&s1, &d1).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(s1.exists());
    }
}
