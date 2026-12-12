//! Files under a home, for finding by name: the palette's index, and the
//! one the Armada daemon answers a file manager's Find with. Walked once,
//! then each folder followed ([`olo_watch`]) and only a folder that
//! changed listed again, so a new download is found at once and nothing
//! is walked on a timer ([`keep`]). FUSE and network mounts under the home
//! are left out ([`Index::walk`]).

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{
    collections::HashSet,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use olo_files::mounts::{MOUNTINFO, Mounts};
use olo_sync::{Mutex, RwLock};

/// At most this many files are indexed.
const MAX_FILES: usize = 400_000;
/// How deep under home the index goes.
const MAX_DEPTH: usize = 12;

/// Files under home, for finding by name (hidden files and what
/// .gitignore files exclude are left out): walked once, then each folder
/// is followed (`olo_watch`) and only a folder that changed is
/// listed again, so a new download is found at once and nothing is
/// walked on a timer. The kernel's watches are shared by every program:
/// past a share of them the index is walked again instead, when asked
/// and a few minutes old.
#[derive(Default)]
pub struct Index {
    pub files: std::collections::BTreeSet<PathBuf>,
    dirs: std::collections::BTreeSet<PathBuf>,
    /// Folders that came and went since `take_moved`: what the watch
    /// gains and loses (not every folder handed to it again, ~37,000 in
    /// a home of code, at each one made or removed).
    came: Vec<PathBuf>,
    went: Vec<PathBuf>,
    /// Where the mounts are listed: `/proc/self/mountinfo` unless a test
    /// gives a file of its own.
    mountinfo: Option<PathBuf>,
}

/// Both walks use the ignore crate's patterns. Its walker opens a folder
/// before applying its filter, so we list the children ourselves.
struct Rules {
    ignore: Option<Gitignore>,
    git: Option<Gitignore>,
    exclude: Option<Gitignore>,
    repo: bool,
}

impl Rules {
    fn read(dir: &Path, out: &HashSet<PathBuf>, in_repo: bool) -> Self {
        let kind = |p: &Path| {
            if out.contains(p) {
                return None;
            }
            p.symlink_metadata().ok().map(|m| m.file_type())
        };
        let load = |path: PathBuf| {
            if !kind(&path)?.is_file() {
                return None;
            }
            let mut rules = GitignoreBuilder::new(dir);
            rules.add(path);
            rules.build().ok()
        };
        let git = dir.join(".git");
        let marker = kind(&git);
        let repo = marker.is_some() || kind(&dir.join(".jj")).is_some();
        let exclude = if marker.is_some_and(|t| t.is_dir()) && kind(&git.join("info")).is_some_and(|t| t.is_dir()) { load(git.join("info/exclude")) } else { None };
        Self { ignore: load(dir.join(".ignore")), git: if repo || in_repo { load(dir.join(".gitignore")) } else { None }, exclude, repo }
    }

    fn visible(stack: &[impl std::borrow::Borrow<Self>], path: &Path, folder: bool, global: Option<&Gitignore>) -> bool {
        // Closest rule first within each class. .ignore overrides Git,
        // and Git's rules stop at the nearest repository boundary.
        let repo = stack.iter().rposition(|r| r.borrow().repo).unwrap_or(stack.len());
        let patterns = stack
            .iter()
            .rev()
            .filter_map(|r| r.borrow().ignore.as_ref())
            .chain(stack[repo..].iter().rev().filter_map(|r| r.borrow().git.as_ref()))
            .chain(stack.get(repo).and_then(|r| r.borrow().exclude.as_ref()))
            .chain(global.filter(|_| repo < stack.len()));
        for pattern in patterns {
            let matched = pattern.matched(path, folder);
            if !matched.is_none() {
                return matched.is_whitelist();
            }
        }
        !path.file_name().unwrap().as_bytes().starts_with(b".")
    }
}

/// Find can start inside a repository. It also shares a folder's rules
/// between parallel searches of its children.
#[derive(Clone, Default)]
pub struct SearchRules {
    stack: Vec<Arc<Rules>>,
    global: Option<Arc<Gitignore>>,
}

impl SearchRules {
    pub fn parents(root: &Path, mounts: &Mounts, boundary: Option<&Path>) -> Self {
        let mut rules = Self::default();
        if boundary.is_none() {
            rules.global = global_ignore(mounts).map(Arc::new);
        }
        let parents: Vec<_> = root.ancestors().skip(1).take_while(|p| boundary.is_none_or(|base| p.starts_with(base))).collect();
        for parent in parents.into_iter().rev() {
            rules.push(parent, &mounts.below(parent));
        }
        rules
    }

    fn push(&mut self, dir: &Path, out: &HashSet<PathBuf>) {
        let in_repo = self.stack.iter().any(|r| r.repo);
        self.stack.push(Arc::new(Rules::read(dir, out, in_repo)));
    }

    pub fn child(&self, dir: &Path, out: &HashSet<PathBuf>) -> Self {
        let mut next = self.clone();
        next.push(dir, out);
        next
    }

    pub fn visible(&self, path: &Path, folder: bool) -> bool {
        Rules::visible(&self.stack, path, folder, self.global.as_deref())
    }
}

/// Check the paths the ignore crate can open to find core.excludesFile,
/// then check the named file before loading it.
fn global_ignore(mounts: &Mounts) -> Option<Gitignore> {
    let home = std::env::home_dir()?;
    let xdg = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
    let configs = [
        Some(home.join(".gitconfig")),
        Some(xdg.join("git/config")),
        std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from),
        Some(std::env::var_os("GIT_CONFIG_SYSTEM").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| "/etc/gitconfig".into())),
    ];
    if configs.iter().flatten().any(|path| mounts.blocked(path, None).is_some()) {
        return None;
    }
    let file = ignore::gitignore::gitconfig_excludes_path()?;
    if mounts.blocked(&file, None).is_some() || !file.is_file() {
        return None;
    }
    let mut rules = GitignoreBuilder::new(std::env::current_dir().ok()?);
    rules.add(file);
    rules.build().ok()
}

impl Index {
    /// Read one snapshot per walk or burst. A FUSE request can wait for
    /// a server that has already frozen for suspend. Keep home itself
    /// searchable, even on NFS, and map kernel paths to the spelling
    /// used by the caller when home is a link.
    fn left_out(&mut self, home: &Path) -> HashSet<PathBuf> {
        let table = self.mountinfo.as_deref().unwrap_or(Path::new(MOUNTINFO));
        let out = Mounts::read(table).unwrap_or_default().below(home);
        // A mount can cover an indexed folder without changing its parent.
        for mount in &out {
            if self.files.contains(mount) {
                self.forget(mount);
            }
        }
        out
    }

    /// Add `root`'s items, and everything under them, leaving out FUSE and
    /// network mounts ([`Index::left_out`]).
    pub fn walk(&mut self, home: &Path, root: &Path) {
        let out = self.left_out(home);
        self.list(home, root, &out, false);
    }

    fn list(&mut self, home: &Path, dir: &Path, out: &HashSet<PathBuf>, changed: bool) {
        let Ok(relative) = dir.strip_prefix(home) else { return };
        let mut stack: Vec<Rules> = Vec::new();
        let mut parent = home.to_owned();
        // A queued change can arrive after a parent has become a link.
        // Accept the caller's spelling of home, but no links below it.
        for part in relative.components() {
            let child = parent.join(part);
            if out.contains(&child) || !child.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                self.forget(&child);
                return;
            }
            stack.push(Rules::read(&parent, out, stack.iter().any(|r| r.repo)));
            parent = child;
        }
        self.children(dir, out, &mut stack, changed);
    }

    fn children(&mut self, dir: &Path, out: &HashSet<PathBuf>, stack: &mut Vec<Rules>, changed: bool) {
        if stack.len() >= MAX_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        stack.push(Rules::read(dir, out, stack.iter().any(|r| r.repo)));
        let mut missing = HashSet::new();
        if changed {
            let descendants = self.files.range(dir.to_owned()..).take_while(|p| p.starts_with(dir));
            missing.extend(descendants.filter(|p| p.parent() == Some(dir)).cloned());
        }
        for entry in entries.flatten() {
            let path = entry.path();
            // Even file_type can stat the path when readdir gave no d_type.
            if out.contains(&path) {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let folder = kind.is_dir();
            if !Rules::visible(stack, &path, folder, None) {
                continue;
            }
            if missing.remove(&path) {
                if folder == self.dirs.contains(&path) {
                    continue;
                }
                self.forget(&path);
            }
            if self.files.len() >= MAX_FILES {
                if changed {
                    continue;
                }
                break;
            }
            if folder {
                if self.dirs.insert(path.clone()) {
                    self.came.push(path.clone());
                }
                self.files.insert(path.clone());
                self.children(&path, out, stack, false);
            } else {
                self.files.insert(path);
            }
        }
        for path in missing {
            self.forget(&path);
        }
        stack.pop();
    }

    /// Forget `p` and everything under it.
    fn forget(&mut self, p: &Path) {
        for (set, dirs) in [(&mut self.files, false), (&mut self.dirs, true)] {
            let gone: Vec<PathBuf> = set.range(p.to_owned()..).take_while(|q| q.starts_with(p)).cloned().collect();
            for g in &gone {
                set.remove(g);
            }
            if dirs {
                self.went.extend(gone);
            }
        }
    }

    /// The folders that came and went since last asked, as they are now
    /// (one that came and went is in neither).
    pub fn take_moved(&mut self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (came, went) = (std::mem::take(&mut self.came), std::mem::take(&mut self.went));
        (came.into_iter().filter(|d| self.dirs.contains(d)).collect(), went.into_iter().filter(|d| !self.dirs.contains(d)).collect())
    }

    /// Folder `dir` changed (or went): list it again, walking what is new
    /// in it.
    pub fn changed(&mut self, home: &Path, dir: &Path) {
        let out = self.left_out(home);
        self.changed_leaving(home, dir, &out);
    }

    fn changed_leaving(&mut self, home: &Path, dir: &Path, out: &HashSet<PathBuf>) {
        if dir == home || self.dirs.contains(dir) {
            self.list(home, dir, out, true);
        }
    }

    /// The folders to follow: home and every folder in the index.
    pub fn folders(&self, home: &Path) -> Vec<PathBuf> {
        std::iter::once(home.to_owned()).chain(self.dirs.iter().cloned()).collect()
    }
}

/// The most folders the index follows however many watches the kernel
/// allows: what Fedora's 524,288 gave it. Each holds a little of the
/// kernel's memory, never swapped, for as long as it is followed, and
/// where Olo sets the watches there is no limit on them in effect
/// (`olo_crash::INOTIFY_MOST`): a larger home is walked again when
/// asked, as before.
const FOLLOWED_AT_MOST: usize = 65_536;

/// How many folders the index may follow: a share of the kernel's
/// watches, and no more than [`FOLLOWED_AT_MOST`].
pub fn watch_budget() -> usize {
    let max = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok().and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(8192);
    (max / 8).min(FOLLOWED_AT_MOST)
}

/// An index kept by a thread of its own ([`keep`]).
pub struct Kept {
    pub index: Arc<RwLock<Index>>,
    /// Its folders are followed (else they were too many: walked again
    /// when asked, [`Kept::asked`]).
    following: Arc<AtomicBool>,
    rewalk: mpsc::Sender<Vec<PathBuf>>,
    walked_at: Mutex<Instant>,
}

impl Kept {
    /// Something was looked for in it: not followed (too many folders), it
    /// is walked again now and then, when asked.
    pub fn asked(&self) {
        let mut at = self.walked_at.lock().unwrap_or_else(|e| e.into_inner());
        if !self.following.load(Ordering::Relaxed) && at.elapsed() > Duration::from_secs(300) {
            *at = Instant::now();
            let _ = self.rewalk.send(Vec::new());
        }
    }
}

/// `home`'s index, walked once on a thread named `name` and then kept as
/// its folders change; `changed` is called after the walk and after each
/// change it takes in.
pub fn keep(name: &str, home: PathBuf, changed: impl Fn() + Send + 'static) -> Kept {
    let index = Arc::new(RwLock::new(Index::default()));
    let (changed_tx, changed_rx) = mpsc::channel::<Vec<PathBuf>>();
    let rewalk = changed_tx.clone();
    let following = Arc::new(AtomicBool::new(false));
    let (walk_home, walked, follows) = (home, index.clone(), following.clone());
    let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
        walked.write().unwrap_or_else(|e| e.into_inner()).walk(&walk_home, &walk_home);
        changed();
        let budget = watch_budget();
        let folders = {
            let mut ix = walked.write().unwrap_or_else(|e| e.into_inner());
            // (All of them, followed at once below.)
            let _ = ix.take_moved();
            ix.folders(&walk_home)
        };
        let follow = folders.len() <= budget;
        let watch = if follow {
            let tx = changed_tx.clone();
            olo_watch::watch_dir_entries(folders.clone(), &[".ignore", ".gitignore", ".git"], move |dirs| {
                let _ = tx.send(dirs.to_vec());
            })
        } else {
            None
        };
        follows.store(watch.is_some(), Ordering::Relaxed);
        if watch.is_none() {
            tracing::info!(folders = folders.len(), budget, "not following the file index's folders: it is walked again when asked");
        }
        while let Ok(mut dirs) = changed_rx.recv() {
            // A burst (a copy, a checkout): every folder in it at once.
            while let Ok(more) = changed_rx.try_recv() {
                dirs.extend(more);
            }
            let mut ix = walked.write().unwrap_or_else(|e| e.into_inner());
            if dirs.is_empty() {
                // Asked again, not followed: walked whole.
                *ix = Index { mountinfo: ix.mountinfo.take(), ..Index::default() };
                ix.walk(&walk_home, &walk_home);
            } else {
                dirs.sort();
                dirs.dedup();
                let out = ix.left_out(&walk_home);
                for d in &dirs {
                    ix.changed_leaving(&walk_home, d, &out);
                }
            }
            // The watch gains the folders that came, loses those that went.
            let (came, went) = ix.take_moved();
            if let Some(w) = &watch {
                if !went.is_empty() {
                    w.remove(went);
                }
                if !came.is_empty() {
                    w.add(came);
                }
            }
            drop(ix);
            changed();
        }
    });
    Kept { index, following, rewalk, walked_at: Mutex::new(Instant::now()) }
}

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_follows_folders_that_change() {
        let scratch = test_dir::new("index");
        let home = scratch.path().join("home");
        let mountinfo = scratch.path().join("mountinfo");
        std::fs::write(&mountinfo, "").unwrap();
        std::fs::create_dir_all(home.join("Documents/old")).unwrap();
        std::fs::write(home.join("Documents/old/a.txt"), "a").unwrap();
        std::fs::write(home.join("Documents/b.txt"), "b").unwrap();
        std::fs::create_dir_all(home.join(".git/info")).unwrap();
        std::fs::write(home.join(".git/info/exclude"), "local.txt").unwrap();
        std::fs::write(home.join(".gitignore"), "*.log\nhidden.txt").unwrap();
        std::fs::write(home.join(".ignore"), "!*.log").unwrap();
        for name in ["debug.log", "hidden.txt", "local.txt", ".private"] {
            std::fs::write(home.join("Documents").join(name), "").unwrap();
        }
        let mut ix = Index { mountinfo: Some(mountinfo), ..Index::default() };
        ix.walk(&home, &home);
        assert!(ix.files.contains(&home.join("Documents/old/a.txt")));
        assert!(ix.files.contains(&home.join("Documents/debug.log")));
        assert!(!ix.files.contains(&home.join("Documents/hidden.txt")));
        assert!(!ix.files.contains(&home.join("Documents/.private")));
        assert!(!ix.files.contains(&home.join("Documents/local.txt")));
        let _ = ix.take_moved();
        // A folder gone and one new (with things in it), seen as their
        // parent changing: only that one is listed again.
        std::fs::remove_dir_all(home.join("Documents/old")).unwrap();
        std::fs::create_dir_all(home.join("Documents/new/deep")).unwrap();
        std::fs::write(home.join("Documents/new/deep/c.txt"), "c").unwrap();
        ix.changed(&home, &home.join("Documents"));
        assert!(!ix.files.iter().any(|p| p.starts_with(home.join("Documents/old"))));
        assert!(!ix.files.contains(&home.join("Documents/hidden.txt")));
        assert!(ix.files.contains(&home.join("Documents/new/deep/c.txt")) && ix.files.contains(&home.join("Documents/b.txt")));
        assert!(ix.folders(&home).contains(&home.join("Documents/new/deep")));
        // What the watch gains and loses: only those folders.
        let (mut came, went) = ix.take_moved();
        came.sort();
        assert_eq!((came, went), (vec![home.join("Documents/new"), home.join("Documents/new/deep")], vec![home.join("Documents/old")]));
        assert_eq!(ix.take_moved(), (vec![], vec![]), "told once");
        // A folder that went, reported itself: forgotten with all inside.
        std::fs::remove_dir_all(home.join("Documents")).unwrap();
        ix.changed(&home, &home.join("Documents"));
        assert!(ix.files.is_empty(), "{:?}", ix.files);
        let (came, mut went) = ix.take_moved();
        went.sort();
        assert_eq!((came, went), (vec![], vec![home.join("Documents"), home.join("Documents/new"), home.join("Documents/new/deep")]));
    }

    #[test]
    fn ignore_rules_stay_with_the_folders_they_cover() {
        use std::fs;

        let scratch = test_dir::new("rules");
        let home = scratch.path().join("home");
        let mountinfo = scratch.path().join("mountinfo");
        fs::write(&mountinfo, "").unwrap();
        for dir in ["Notes", ".kept", "Work/.git", "Work/src/sub", "Work/target/debug", "Work/inner/.git", "Work/sibling"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        fs::write(home.join("Notes/.gitignore"), "*.log").unwrap();
        fs::write(home.join(".ignore"), "!.kept/").unwrap();
        fs::write(home.join("Work/.gitignore"), "target/").unwrap();
        fs::write(home.join("Work/src/.gitignore"), "*.log").unwrap();
        fs::write(home.join("Work/inner/.gitignore"), "draft").unwrap();
        for name in ["Notes/a.log", ".kept/a", "Work/src/sub/a.log", "Work/src/sub/b", "Work/target/debug/a", "Work/inner/draft", "Work/sibling/draft"] {
            fs::write(home.join(name), "").unwrap();
        }

        let mut ix = Index { mountinfo: Some(mountinfo), ..Index::default() };
        ix.walk(&home, &home);
        let check = |ix: &Index| {
            for name in ["Notes/a.log", ".kept", ".kept/a", "Work/src/sub/b", "Work/sibling/draft"] {
                assert!(ix.files.contains(&home.join(name)), "missing {name}");
            }
            for name in ["Work/src/sub/a.log", "Work/target", "Work/inner/draft"] {
                assert!(!ix.files.iter().any(|p| p.starts_with(home.join(name))), "indexed {name}");
            }
            assert!(!ix.folders(&home).iter().any(|p| p.starts_with(home.join("Work/target"))));
        };
        check(&ix);
        for dir in ["", "Notes", "Work", "Work/src/sub", "Work/inner", "Work/sibling"] {
            ix.changed(&home, &home.join(dir));
        }
        check(&ix);
    }

    #[test]
    fn the_index_leaves_out_cloud_drives_and_shares() {
        use rustix::fs::inotify::{self, CreateFlags, Reader, WatchFlags};
        use std::{fs, os::unix::fs::symlink};

        let scratch = test_dir::new("mounts");
        let home = scratch.path().join("home");
        let table = scratch.path().join("mountinfo");
        let drive = home.join(std::ffi::OsStr::from_bytes(b"Drive \t\n\\\xff"));
        let disk = home.join("Disk");
        let later = home.join("Later");
        for dir in [&drive, &disk, &later] {
            fs::create_dir_all(dir.join("Photos")).unwrap();
            fs::write(dir.join("Photos/a.jpg"), "x").unwrap();
        }
        let mut info = Vec::new();
        let line = |info: &mut Vec<u8>, path: &Path, kind: &str| {
            info.extend_from_slice(b"2 1 0:50 / ");
            for &b in path.as_os_str().as_bytes() {
                match b {
                    b' ' | b'\t' | b'\n' | b'\\' => info.extend(format!("\\{b:03o}").bytes()),
                    _ => info.push(b),
                }
            }
            info.extend(format!(" rw shared:2 - {kind} drive rw\n").bytes());
        };
        line(&mut info, &home, "nfs4");
        line(&mut info, &drive, "fuse.rclone");
        line(&mut info, &drive.join("Photos"), "ext4");
        line(&mut info, &disk, "ext4");
        for (name, kind) in [("Trigger", "autofs"), ("Share", "coda"), ("USB", "fuseblk.ntfs-3g")] {
            let mount = home.join(name);
            fs::create_dir(&mount).unwrap();
            line(&mut info, &mount, kind);
        }
        fs::write(&table, &info).unwrap();

        // Opening a drive, even without listing its contents, can stop suspend.
        // Read the queued opens synchronously. A new local folder must be among them.
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
        let watch = |p: &Path| inotify::add_watch(&fd, p, WatchFlags::OPEN).unwrap();
        let cloud = watch(&drive);
        let local = watch(&disk);
        let opened = || {
            let mut buf = [std::mem::MaybeUninit::uninit(); 4096];
            let mut reader = Reader::new(&fd, &mut buf);
            let mut seen = Vec::new();
            loop {
                match reader.next() {
                    Ok(event) => seen.push(event.wd()),
                    Err(rustix::io::Errno::AGAIN) => return seen,
                    Err(e) => panic!("{e}"),
                }
            }
        };
        let mut ix = Index { mountinfo: Some(table.clone()), ..Index::default() };
        ix.walk(&home, &home);
        let seen = opened();
        assert!(seen.contains(&local));
        assert!(!seen.contains(&cloud), "cold walk opened the drive");
        for name in ["Trigger", "Share", "USB"] {
            assert!(!ix.files.contains(&home.join(name)));
        }
        assert!(ix.files.contains(&disk.join("Photos/a.jpg")));
        assert!(ix.files.contains(&later.join("Photos/a.jpg")));
        assert!(!ix.files.iter().any(|p| p.starts_with(&drive)));
        ix.take_moved();

        let link = home.join("Link");
        symlink(&drive, &link).unwrap();
        let new = home.join("New");
        fs::create_dir(&new).unwrap();
        let added = watch(&new);
        ix.changed(&home, &home);
        let seen = opened();
        assert!(seen.contains(&added));
        assert!(!seen.contains(&cloud), "changed parent opened the drive");
        assert!(!ix.folders(&home).contains(&link));
        assert!(!ix.files.contains(&link.join("Photos")));
        ix.take_moved();

        let share = watch(&later);
        line(&mut info, &later, "nfs");
        fs::write(&table, info).unwrap();
        // Even a change elsewhere must retire the old hits and watches.
        ix.changed(&home, &disk);
        assert!(!ix.files.iter().any(|p| p.starts_with(&later)));
        let (_, went) = ix.take_moved();
        assert_eq!(went, [later.clone(), later.join("Photos")]);
        ix.changed(&home, &later);
        ix.changed(&home, &home);
        let seen = opened();
        assert!(seen.contains(&local));
        assert!(!seen.contains(&share) && !seen.contains(&cloud));
    }
}
