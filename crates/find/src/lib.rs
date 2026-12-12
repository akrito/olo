//! Find walks folders in parallel with the file index's ignore rules
//! (skipping hidden and .gitignored files unless asked not to) and
//! `grep-searcher` reads file contents, skipping binary files. Matching
//! follows ripgrep's defaults: a literal string, smart case (case-blind
//! unless the query has a capital letter).
//!
//! Tracker's Find window's engine, and the one the Armada daemon answers a
//! file manager's Find with: each makes its own item of a path found
//! (`make`: Tracker an `Entry`, the daemon what it sends), and the rest
//! is this, once.

use olo_sync::Mutex;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use olo_file_index::SearchRules;
use olo_files::mounts::{MOUNTINFO, Mounts};
use rayon::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Names,
    Contents,
    Either,
}

impl Mode {
    pub const LABELS: [&'static str; 3] = ["Name", "Contents", "Name or contents"];

    pub fn from_index(i: usize) -> Mode {
        match i {
            1 => Mode::Contents,
            2 => Mode::Either,
            _ => Mode::Names,
        }
    }
}

/// A result: the item (as the caller's `make` made it of its path), and
/// for a contents match the first matching line.
#[derive(Debug, Clone)]
pub struct Hit<T> {
    pub entry: T,
    pub line: Option<(u64, String)>,
}

/// Live progress, read by the window while the search runs.
#[derive(Debug, Default)]
pub struct Progress {
    pub scanned: AtomicU64,
    /// The folder most recently entered.
    pub folder: Mutex<PathBuf>,
}

pub struct Query {
    pub root: PathBuf,
    pub text: String,
    pub mode: Mode,
    /// Also look in hidden files and ones .gitignore (etc.) excludes.
    pub everything: bool,
}

/// Files larger than this are found by name but their contents aren't read.
const MAX_CONTENT_SIZE: u64 = 64 * 1024 * 1024;
/// Longest snippet of a matching line shown in the results.
const SNIPPET: usize = 160;

fn matcher(text: &str) -> Option<RegexMatcher> {
    RegexMatcherBuilder::new().fixed_strings(true).case_smart(true).build(text).ok()
}

/// Run `q` on worker threads until done or `cancel` is set. `make` makes
/// the caller's item of each path found (None: it went meanwhile, and isn't
/// a hit); `send` gets batches of hits (at most every 150 ms) and is called
/// a last time with `done = true`.
pub fn spawn<T: Send + 'static>(
    q: Query,
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    make: impl Fn(&Path) -> Option<T> + Send + Sync + 'static,
    send: impl Fn(Vec<Hit<T>>, bool) + Send + 'static,
) {
    spawn_with_table(q, cancel, progress, make, send, MOUNTINFO.into())
}

fn spawn_with_table<T: Send + 'static>(
    q: Query,
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    make: impl Fn(&Path) -> Option<T> + Send + Sync + 'static,
    send: impl Fn(Vec<Hit<T>>, bool) + Send + 'static,
    table: PathBuf,
) {
    std::thread::spawn(move || {
        let Some(m) = matcher(q.text.trim()) else {
            send(Vec::new(), true);
            return;
        };
        let (tx, rx) = mpsc::channel::<Hit<T>>();
        let walker = {
            let cancel = cancel.clone();
            let root = q.root.clone();
            let mode = q.mode;
            let everything = q.everything;
            std::thread::spawn(move || walk(&root, mode, everything, &m, &cancel, &progress, &make, tx, &table))
        };
        // Batch results so the window redraws a few times a second, not
        // once per hit.
        let mut batch = Vec::new();
        let mut last = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(hit) => batch.push(hit),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if !batch.is_empty() && last.elapsed() > Duration::from_millis(150) {
                send(std::mem::take(&mut batch), false);
                last = Instant::now();
            }
        }
        let _ = walker.join();
        if !cancel.load(Ordering::Relaxed) {
            send(batch, true);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn walk<T: Send>(
    root: &Path,
    mode: Mode,
    everything: bool,
    m: &RegexMatcher,
    cancel: &AtomicBool,
    progress: &Progress,
    make: &(impl Fn(&Path) -> Option<T> + Sync),
    tx: mpsc::Sender<Hit<T>>,
    table: &Path,
) {
    let Ok(mounts) = Mounts::read_with(table, virtual_fs) else { return };
    let out = mounts.below(root);
    let boundary = if cfg!(test) { table.parent() } else { None };
    let parents = (!everything).then(|| SearchRules::parents(root, &mounts, boundary));
    let root = Entry { path: root.to_owned(), kind: None, rules: parents.map(Arc::new) };
    let children = |dir: &Entry| {
        if cancel.load(Ordering::Relaxed) || dir.kind.is_some_and(|kind| !kind.is_dir()) {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(&dir.path) else { return Vec::new() };
        let rules = dir.rules.as_ref().map(|r| Arc::new(r.child(&dir.path, &out)));
        let mut children = Vec::new();
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let path = entry.path();
            // Even file_type can stat a mount if readdir returned DT_UNKNOWN.
            if out.contains(&path) {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if rules.as_ref().is_some_and(|r| !r.visible(&path, kind.is_dir())) {
                continue;
            }
            children.push(Entry { path, kind: Some(kind), rules: if kind.is_dir() { rules.clone() } else { None } });
        }
        children
    };
    // Keep the same upper bound as ignore's parallel walker. Each worker
    // reuses its search buffer, and folders can be listed in parallel.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(12);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("Find worker threads");
    pool.install(|| {
        rayon::iter::walk_tree_prefix(root, children).for_each_init(
            || SearcherBuilder::new().binary_detection(BinaryDetection::quit(0)).line_number(true).build(),
            |searcher, entry| {
                let Some(kind) = entry.kind else { return };
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let path = &entry.path;
                progress.scanned.fetch_add(1, Ordering::Relaxed);
                if kind.is_dir()
                    && let Ok(mut f) = progress.folder.try_lock()
                {
                    *f = path.to_owned();
                }
                let name = path.file_name().unwrap().to_string_lossy();
                let by_name = mode != Mode::Contents && m.is_match(name.as_bytes()).unwrap_or(false);
                let line = if !by_name && mode != Mode::Names && kind.is_file() { first_match(searcher, m, path) } else { None };
                if (by_name || line.is_some())
                    && let Some(entry) = make(path)
                {
                    let _ = tx.send(Hit { entry, line });
                }
            },
        );
    });
}

struct Entry {
    path: PathBuf,
    kind: Option<std::fs::FileType>,
    rules: Option<Arc<SearchRules>>,
}

/// In addition to the mounts the index skips, leave out kernel files
/// and runtime state. Keep real disks under /run/media.
fn virtual_fs(dir: &Path, kind: &[u8]) -> bool {
    matches!(
        kind,
        b"proc"
            | b"sysfs"
            | b"devtmpfs"
            | b"devpts"
            | b"cgroup"
            | b"cgroup2"
            | b"securityfs"
            | b"debugfs"
            | b"tracefs"
            | b"fusectl"
            | b"configfs"
            | b"bpf"
            | b"pstore"
            | b"efivarfs"
            | b"mqueue"
            | b"hugetlbfs"
            | b"binfmt_misc"
            | b"rpc_pipefs"
    ) || kind == b"tmpfs" && (dir.starts_with("/run") && !dir.starts_with("/run/media") || dir.starts_with("/dev"))
}

/// The first line of `path` that matches, with its number.
fn first_match(searcher: &mut Searcher, m: &RegexMatcher, path: &Path) -> Option<(u64, String)> {
    if std::fs::metadata(path).map(|md| md.len() > MAX_CONTENT_SIZE).unwrap_or(true) {
        return None;
    }
    let mut found = None;
    let _ = searcher.search_path(m, path, First(&mut found));
    found
}

/// A sink that keeps the first match and stops.
struct First<'a>(&'a mut Option<(u64, String)>);

impl Sink for First<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let text = String::from_utf8_lossy(mat.bytes());
        let text = text.trim();
        let snippet: String = if text.chars().count() > SNIPPET { text.chars().take(SNIPPET).chain(['…']).collect() } else { text.to_owned() };
        *self.0 = Some((mat.line_number().unwrap_or(0), snippet));
        Ok(false)
    }
}

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
#[cfg(test)]
#[path = "../../../tools/dev/test_mounts.rs"]
mod test_mounts;

#[cfg(test)]
mod tests {
    use super::*;

    /// Each hit made as its path (the name and the path are what's asked).
    fn search(root: &Path, text: &str, mode: Mode, everything: bool, table: &Path) -> Vec<Hit<PathBuf>> {
        let (tx, rx) = mpsc::channel();
        let make = |p: &Path| Some(p.to_owned());
        spawn_with_table(
            Query { root: root.into(), text: text.into(), mode, everything },
            Arc::new(AtomicBool::new(false)),
            Arc::default(),
            make,
            move |hits, done| {
                let _ = tx.send((hits, done));
            },
            table.to_owned(),
        );
        let mut all = Vec::new();
        const HANG_GUARD: Duration = Duration::from_secs(75);
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            let (hits, done) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("Find did not finish");
            all.extend(hits);
            if done {
                break;
            }
        }
        all.sort_by(|a, b| a.entry.cmp(&b.entry));
        all
    }

    #[test]
    fn names_contents_and_filters() {
        let scratch = test_dir::new("olo-find-");
        let dir = scratch.path().join("root");
        let table = scratch.path().join("mountinfo");
        test_mounts::write(&table, &[]);
        let run = |root: &Path, text: &str, mode, all| search(root, text, mode, all, &table);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join(".hidden")).unwrap();
        std::fs::write(dir.join("Report.txt"), "nothing here\n").unwrap();
        std::fs::write(dir.join("sub/notes.md"), "line one\nthe quarterly REPORT is due\n").unwrap();
        std::fs::write(dir.join("sub/blob.bin"), b"report\0\x01\x02").unwrap();
        std::fs::write(dir.join(".hidden/report-old.txt"), "x").unwrap();
        // .gitignore applies only inside a git repo unless require_git is off.
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        std::fs::create_dir_all(dir.join("ignored")).unwrap();
        std::fs::write(dir.join("ignored/report.log"), "report").unwrap();

        let names = |hits: &[Hit<PathBuf>]| hits.iter().map(|h| h.entry.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();

        // Smart case: lower-case query is case-blind.
        assert_eq!(names(&run(&dir, "report", Mode::Names, false)), ["Report.txt"]);
        // A capital makes it case-sensitive.
        assert!(run(&dir, "REPORT", Mode::Names, false).is_empty());
        // Contents: first matching line with its number; binaries skipped.
        let c = run(&dir, "report", Mode::Contents, false);
        assert_eq!(names(&c), ["notes.md"]);
        assert_eq!(c[0].line, Some((2, "the quarterly REPORT is due".into())));
        // Hidden and ignored files only when asked.
        let all = names(&run(&dir, "report", Mode::Names, true));
        assert!(all.contains(&"report-old.txt".to_owned()) && all.contains(&"report.log".to_owned()));
    }

    #[test]
    fn only_an_explicit_search_enters_a_cloud_drive() {
        use std::fs;
        let scratch = test_dir::new("find-mounts-");
        let home = scratch.path().join("home");
        let table = scratch.path().join("mountinfo");
        let drive = home.join("Cloud \t\n\\");
        let disk = home.join("Disk");
        let git = home.join("Git/.git");
        let ignore = home.join("Ignore/.ignore");
        let patterns = home.join("Patterns/.gitignore");
        let exclude = home.join("Exclude/.git/info/exclude");
        fs::create_dir_all(home.join("Patterns/.git")).unwrap();
        let mounts = [&drive, &git, &ignore, &patterns, &exclude];
        for dir in mounts.into_iter().chain([&disk]) {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("needle"), "find me").unwrap();
        }
        test_mounts::write(&table, &mounts.map(|p| (p.as_path(), "fuse.rclone")));
        let opened = test_mounts::watch(&[&drive, &disk, &git, &ignore, &patterns, &exclude]);
        for everything in [true, false] {
            let hits = search(&home, "needle", Mode::Either, everything, &table);
            assert_eq!(opened(), [disk.as_path()]);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].entry, disk.join("needle"));
        }
        // A link chosen as the root also names the drive. It gives no
        // permission to open a second mount inside it.
        let alias = scratch.path().join("link");
        std::os::unix::fs::symlink(&drive, &alias).unwrap();
        let nested = drive.join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("other"), "find me").unwrap();
        test_mounts::write(&table, &[(&drive, "fuse.rclone"), (&nested, "nfs")]);
        let selected = test_mounts::watch(&[&drive, &nested]);
        for root in [&drive, &alias] {
            let hits = search(root, "find me", Mode::Contents, false, &table);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].entry, root.join("needle"));
            assert_eq!(selected(), [drive.as_path()]);
        }
    }

    #[test]
    fn searching_through_a_link_skips_the_same_mounted_parent_rules() {
        use std::{fs, os::unix::fs::symlink};
        let scratch = test_dir::new("find-link-");
        let parent = scratch.path().join("parent");
        let alias = scratch.path().join("alias");
        let table = scratch.path().join("mountinfo");
        let sub = parent.join("sub");
        let remote = parent.join(".ignore");
        let local = sub.join(".ignore");
        let wanted = sub.join("wanted");
        let skipped = sub.join("skipped");
        fs::create_dir_all(&sub).unwrap();
        symlink(&parent, &alias).unwrap();
        fs::write(&remote, "wanted\n").unwrap();
        fs::write(&local, "skipped\n").unwrap();
        fs::write(&wanted, "needle").unwrap();
        fs::write(&skipped, "needle").unwrap();
        test_mounts::write(&table, &[(&remote, "fuse.rclone")]);
        let opened = test_mounts::watch(&[&remote, &local, &wanted, &skipped]);
        for dir in [parent, alias] {
            let root = dir.join("sub");
            let hits = search(&root, "needle", Mode::Contents, false, &table);
            assert_eq!(opened(), [local.as_path(), wanted.as_path()], "through {}", dir.display());
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].entry, root.join("wanted"));
        }
    }
}
