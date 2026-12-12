//! The home of the host's account, for a person's file manager ([`olo_armada_proto::folders`]):
//! a stream a connection of the app's, each folder listed, an item looked at, the folders
//! shown followed as they change; and a file of home read on a file's stream of its own
//! ([`get`]).
//!
//! **Scoped to home, checked at each act.** Every path is found from home's descriptor, a
//! part at a time, each part opened by its name alone in the folder held before it with
//! `O_NOFOLLOW` ([`Home::find`]): a folder swapped for a link once it was found changes
//! nothing, the act is on what was opened. A link is read and followed by its words, against
//! home: one leading to a full path inside home, or by a relative path that stays inside, is
//! followed as the person's own `ls` would; one leading out of home (a full path elsewhere,
//! or `..` above home) is shown as a link, its target said, and never followed. `..` is
//! taken by the parts found, never by asking the kernel, so it never leaves home either.
//!
//! **Nothing at rest.** A stream's thread waits on the app's next line; what it follows is
//! olo-watch's (the kernel's events, one thread a process); listings run on threads of
//! their own, four at most a stream, and end with it. Nothing is started before a person's
//! app opens a stream, and nothing of it stays once the stream closes.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use olo_armada_proto::Principal;
use olo_armada_proto::files::FileAnswer;
use olo_armada_proto::folders::{self as fo, FolderAsk, FolderHeader, FolderItem, FolderSaid, ItemKind};
use olo_sync::{Condvar, Mutex};
use sha2::Digest as _;

use super::ArmadaEngine;

#[path = "home_upload.rs"]
pub(crate) mod upload;

/// How many links one path may be led through before it is taken for a loop (as Linux's
/// own `ELOOP`).
const MAX_LINKS: usize = 40;
/// How long a line to the app may wait to be taken before the stream is given up (an app
/// that stopped reading).
const STALL: Duration = Duration::from_secs(60);
/// The most asks a stream may have waiting or running at once; one more is refused.
const MAX_WAITING: usize = 64;

/// Why a path wasn't found in home, as the person is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unfound {
    /// It leads out of home: by `..` above it, or through a link to `target` elsewhere.
    Out { target: Option<String> },
    Missing,
    /// A part on the way is a file, not a folder.
    NotFolder,
    Denied,
    Loop,
    TooLong { what: &'static str, bytes: usize, most: usize },
    Other(String),
}

impl Unfound {
    fn of(e: std::io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::ENOENT) => Unfound::Missing,
            Some(libc::ENOTDIR) => Unfound::NotFolder,
            Some(libc::EACCES | libc::EPERM) => Unfound::Denied,
            Some(libc::ELOOP) => Unfound::Loop,
            Some(libc::ENAMETOOLONG) => Unfound::TooLong { what: "name", bytes: 0, most: fo::MAX_NAME },
            _ => Unfound::Other(e.to_string()),
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Unfound::Out { .. } => "outside_home",
            Unfound::Missing => "not_found",
            Unfound::NotFolder => "not_a_folder",
            Unfound::Denied => "denied",
            Unfound::Loop => "loop",
            Unfound::TooLong { .. } => "too_long",
            Unfound::Other(_) => "failed",
        }
    }

    /// In words, of `path` (as the app named it).
    fn said(&self, path: &str) -> String {
        let shown = if path.is_empty() { "~".to_owned() } else { format!("~/{path}") };
        match self {
            Unfound::Out { target: Some(target) } => format!("{shown} leads out of your home, to {target}: only your home on this host is shown here"),
            Unfound::Out { target: None } => "Only your home on this host can be shown here".into(),
            Unfound::Missing => format!("There’s nothing at {shown}"),
            Unfound::NotFolder => format!("{shown} isn’t in a folder: part of the way there is a file"),
            Unfound::Denied => format!("You don’t have permission to open {shown}"),
            Unfound::Loop => format!("{shown} leads through links that go round in a loop"),
            Unfound::TooLong { what, bytes, most } => format!("That {what} is too long: {} bytes, at most {}", thousands(*bytes), thousands(*most)),
            Unfound::Other(why) => format!("{shown} couldn’t be read: {why}"),
        }
    }
}

/// `n` with its thousands set apart ("65,536").
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What was found at a path in home.
pub(crate) struct Found {
    /// Its parts from home, as found (links inside home followed where asked).
    pub(crate) parts: Vec<OsString>,
    /// What is there, held (`O_PATH`): the link itself where its last part is one not
    /// followed.
    pub(crate) fd: OwnedFd,
    /// The folder it is in, held, and its name there (none for home itself).
    pub(crate) parent: Option<(Arc<OwnedFd>, OsString)>,
    pub(crate) st: libc::stat,
}

impl Found {
    /// Its path from home, as the stream says it.
    pub(crate) fn said(&self) -> String {
        self.parts.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/")
    }

    fn is_folder(&self) -> bool {
        self.st.st_mode & libc::S_IFMT == libc::S_IFDIR
    }
}

/// The home of the host's account, held.
pub(crate) struct Home {
    fd: Arc<OwnedFd>,
    /// Its path as the account has it, and as it really is where that differs (a home
    /// reached through a link, `/home` → `/var/home`): a link's full target is read against
    /// both.
    path: PathBuf,
    real: Option<PathBuf>,
}

fn stat_of(fd: libc::c_int) -> std::io::Result<libc::stat> {
    // SAFETY: a stat filled by the kernel from a descriptor we hold.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(st)
}

fn stat_at(dir: libc::c_int, name: &CStr) -> std::io::Result<libc::stat> {
    // SAFETY: as `stat_of`; one name in a folder held, never followed.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(st)
}

fn open_at(dir: libc::c_int, name: &CStr, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    // SAFETY: one name in a folder held; the descriptor returned is ours alone.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: just opened, owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn read_link_at(dir: libc::c_int, name: &CStr) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; fo::MAX_PATH + 1];
    // SAFETY: the buffer is ours and its length said.
    let n = unsafe { libc::readlinkat(dir, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let n = n as usize;
    if n > fo::MAX_PATH {
        return Err(std::io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    buf.truncate(n);
    Ok(buf)
}

fn cname(name: &OsStr) -> Result<CString, Unfound> {
    CString::new(name.as_bytes()).map_err(|_| Unfound::Missing)
}

/// `path`'s parts, `.` and empty ones left out.
fn parts_of(path: &[u8]) -> VecDeque<OsString> {
    path.split(|b| *b == b'/').filter(|p| !p.is_empty() && *p != b".").map(|p| OsString::from_vec(p.to_vec())).collect()
}

fn kind_of(st: &libc::stat) -> ItemKind {
    match st.st_mode & libc::S_IFMT {
        libc::S_IFDIR => ItemKind::Folder,
        libc::S_IFREG => ItemKind::File,
        libc::S_IFCHR | libc::S_IFBLK => ItemKind::Device,
        libc::S_IFSOCK => ItemKind::Socket,
        libc::S_IFIFO => ItemKind::Pipe,
        _ => ItemKind::Other,
    }
}

// (Both are i64 on each host the daemon is built for, x86_64 and aarch64.)
fn modified_ms(st: &libc::stat) -> Option<i64> {
    (st.st_mtime > 0).then(|| st.st_mtime * 1000 + st.st_mtime_nsec / 1_000_000)
}

impl Home {
    pub(crate) fn open(path: &Path) -> std::io::Result<Home> {
        use std::os::unix::fs::OpenOptionsExt as _;
        // (Home itself may be reached through a link, as `/home` is on some systems: it is
        // the account's own, and taken as it is; only what is in it is held to it.)
        let fd: OwnedFd = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC).open(path)?.into();
        let real = std::fs::canonicalize(path).ok().filter(|r| r != path);
        Ok(Home { fd: Arc::new(fd), path: path.to_owned(), real })
    }

    /// `target` (a link's full target) as parts from home, where it is in home.
    fn inside(&self, target: &[u8]) -> Option<VecDeque<OsString>> {
        let target = Path::new(OsStr::from_bytes(target));
        [Some(&self.path), self.real.as_ref()].into_iter().flatten().find_map(|home| target.strip_prefix(home).ok()).map(|rest| parts_of(rest.as_os_str().as_bytes()))
    }

    /// What is at `path` (relative to home, `/`-separated), found a part at a time from
    /// home's descriptor; its last part, where a link, followed when `follow` (and only
    /// where it leads inside home), else held as the link.
    pub(crate) fn find(&self, path: &str, follow: bool) -> Result<Found, Unfound> {
        self.find_bytes(path.as_bytes(), follow)
    }

    /// [`Home::find`], of a path's own bytes (a name that isn't UTF-8 found as it is).
    fn find_bytes(&self, path: &[u8], follow: bool) -> Result<Found, Unfound> {
        if path.len() > fo::MAX_PATH {
            return Err(Unfound::TooLong { what: "path", bytes: path.len(), most: fo::MAX_PATH });
        }
        // (Every path asked is from home: a full one is the app's to make so, and one that
        // isn't is somewhere else.)
        if path.starts_with(b"/") {
            return Err(Unfound::Out { target: None });
        }
        let mut todo = parts_of(path);
        // (The folders on the way, each held, from home down; and their names.)
        let mut held: Vec<Arc<OwnedFd>> = vec![self.fd.clone()];
        let mut names: Vec<OsString> = Vec::new();
        let mut links = 0;
        let mut last: Option<(OwnedFd, libc::stat)> = None;
        while let Some(part) = todo.pop_front() {
            if part.len() > fo::MAX_NAME {
                return Err(Unfound::TooLong { what: "name", bytes: part.len(), most: fo::MAX_NAME });
            }
            // (A part after one that wasn't a folder.)
            if let Some((_, st)) = &last
                && st.st_mode & libc::S_IFMT != libc::S_IFDIR
            {
                return Err(Unfound::NotFolder);
            }
            if let Some((fd, _)) = last.take() {
                held.push(Arc::new(fd));
            }
            if part == ".." {
                if names.is_empty() {
                    return Err(Unfound::Out { target: None });
                }
                names.pop();
                held.pop();
                continue;
            }
            let dir = held.last().expect("home is held").as_raw_fd();
            let c = cname(&part)?;
            let fd = open_at(dir, &c, libc::O_PATH).map_err(Unfound::of)?;
            let st = stat_of(fd.as_raw_fd()).map_err(Unfound::of)?;
            if st.st_mode & libc::S_IFMT == libc::S_IFLNK && (follow || !todo.is_empty()) {
                links += 1;
                if links > MAX_LINKS {
                    return Err(Unfound::Loop);
                }
                let target = read_link_at(dir, &c).map_err(Unfound::of)?;
                let mut led = if target.starts_with(b"/") {
                    let Some(parts) = self.inside(&target) else {
                        return Err(Unfound::Out { target: Some(String::from_utf8_lossy(&target).into_owned()) });
                    };
                    // (From home again.)
                    held.truncate(1);
                    names.clear();
                    parts
                } else {
                    parts_of(&target)
                };
                // (A relative target leaving home by `..` is refused as its `..` is met,
                // with what the link says.)
                if !target.starts_with(b"/") {
                    let depth = names.len() as isize;
                    let mut d = depth;
                    for p in &led {
                        d += if p == ".." { -1 } else { 1 };
                        if d < 0 {
                            return Err(Unfound::Out { target: Some(String::from_utf8_lossy(&target).into_owned()) });
                        }
                    }
                }
                while let Some(p) = led.pop_back() {
                    todo.push_front(p);
                }
                continue;
            }
            names.push(part);
            last = Some((fd, st));
        }
        match last {
            Some((fd, st)) => {
                let name = names.last().cloned().expect("a part found has its name");
                let parent = held.last().expect("its folder is held").clone();
                Ok(Found { parts: names, fd, parent: Some((parent, name)), st })
            }
            // (Home itself, or a path that came back to it.)
            None => {
                let parent = (held.len() > 1).then(|| (held[held.len() - 2].clone(), names.last().cloned().unwrap_or_default()));
                let top = held.pop().expect("home is held");
                // SAFETY: a copy of a descriptor we hold, ours alone.
                let copy = unsafe { libc::fcntl(top.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
                if copy < 0 {
                    return Err(Unfound::of(std::io::Error::last_os_error()));
                }
                let fd = unsafe { OwnedFd::from_raw_fd(copy) };
                let st = stat_of(fd.as_raw_fd()).map_err(Unfound::of)?;
                Ok(Found { parts: names, fd, parent, st })
            }
        }
    }

    /// Item `name` of folder `dir` (found), as the file manager shows it: a link inside
    /// home as what it leads to, one out of home or to nothing said so. None where it
    /// has gone.
    pub(crate) fn item(&self, dir: &Found, name: &OsStr) -> Option<FolderItem> {
        let c = CString::new(name.as_bytes()).ok()?;
        let lst = stat_at(dir.fd.as_raw_fd(), &c).ok()?;
        let shown = name.to_string_lossy().into_owned();
        let raw = (shown.as_bytes() != name.as_bytes()).then(|| name.as_bytes().to_vec());
        let mut item = FolderItem { name: shown, raw, kind: kind_of(&lst), size: lst.st_size as u64, modified_ms: modified_ms(&lst), mode: lst.st_mode, link: None };
        if lst.st_mode & libc::S_IFMT == libc::S_IFLNK {
            let target = read_link_at(dir.fd.as_raw_fd(), &c).ok().map(|t| String::from_utf8_lossy(&t).into_owned());
            let mut path = dir.parts.clone();
            path.push(name.to_owned());
            let joined = path.iter().map(|p| p.as_bytes()).collect::<Vec<_>>().join(&b'/');
            match self.find_bytes(&joined, true) {
                Ok(found) => {
                    item.kind = kind_of(&found.st);
                    item.size = if item.kind == ItemKind::Folder { 0 } else { found.st.st_size as u64 };
                    item.modified_ms = modified_ms(&found.st);
                    item.mode = found.st.st_mode;
                }
                Err(Unfound::Out { .. }) => item.kind = ItemKind::Out,
                _ => item.kind = ItemKind::Broken,
            }
            item.link = target;
        } else if item.kind == ItemKind::Folder {
            item.size = 0;
        }
        Some(item)
    }

    /// The items of folder `path` (its links inside home followed), in pages given to
    /// `page` (which says false to stop), till all are or `cancel` is set: the folder as
    /// found, its file system's room left, and how many there were.
    pub(crate) fn list(&self, path: &str, hidden: bool, cancel: &AtomicBool, mut page: impl FnMut(Vec<FolderItem>) -> bool) -> Result<(String, Option<u64>, u64), Unfound> {
        let found = self.find(path, true)?;
        if !found.is_folder() {
            return Err(Unfound::NotFolder);
        }
        // (Read through the folder found, never opened again by a path.)
        let dir = open_at(found.fd.as_raw_fd(), c".", libc::O_RDONLY | libc::O_DIRECTORY).map_err(Unfound::of)?;
        let free = {
            // SAFETY: filled by the kernel from a descriptor we hold.
            let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
            (unsafe { libc::fstatvfs(dir.as_raw_fd(), &mut vfs) } == 0).then(|| vfs.f_bavail as u64 * vfs.f_frsize as u64)
        };
        // SAFETY: a descriptor of ours, of a folder, given to the stream, which closes it.
        let stream = unsafe { libc::fdopendir(std::os::fd::IntoRawFd::into_raw_fd(dir)) };
        if stream.is_null() {
            return Err(Unfound::of(std::io::Error::last_os_error()));
        }
        struct Closes(*mut libc::DIR);
        impl Drop for Closes {
            fn drop(&mut self) {
                // SAFETY: a stream of ours, closed once.
                unsafe { libc::closedir(self.0) };
            }
        }
        let stream = Closes(stream);
        let (mut items, mut bytes, mut count) = (Vec::new(), 0usize, 0u64);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Unfound::Other("stopped".into()));
            }
            // (Its end and its failure are both a null: told apart by errno, cleared before
            // each read, as what was read in between may have set it. Taken for the end, a
            // folder whose disk failed midway was said listed, short.)
            // SAFETY: this thread's errno, set to nothing.
            unsafe { *libc::__errno_location() = 0 };
            // SAFETY: the stream is open; the entry is read before the next call.
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let failed = std::io::Error::last_os_error();
                if failed.raw_os_error().is_some_and(|e| e != 0) {
                    return Err(Unfound::Other(format!("{failed}, partway through")));
                }
                break;
            }
            // SAFETY: a name the kernel ended with a nul, in the entry just read.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let name = OsStr::from_bytes(name.to_bytes());
            if name == "." || name == ".." || upload::staging_name(name.as_bytes()) || (!hidden && name.as_bytes().starts_with(b".")) {
                continue;
            }
            let Some(item) = self.item(&found, name) else { continue };
            bytes += item.name.len() + item.link.as_ref().map_or(0, String::len) + item.raw.as_ref().map_or(0, |r| 4 * r.len()) + 96;
            items.push(item);
            count += 1;
            if items.len() >= fo::PAGE || bytes >= fo::PAGE_BYTES {
                bytes = 0;
                if !page(std::mem::take(&mut items)) {
                    return Err(Unfound::Other("stopped".into()));
                }
            }
        }
        if !items.is_empty() && !page(items) {
            return Err(Unfound::Other("stopped".into()));
        }
        Ok((found.said(), free, count))
    }

    /// What is at `path`, as listed (the path as found, its last link followed where it
    /// leads inside home); none where nothing is.
    pub(crate) fn stat(&self, path: &str) -> Result<(String, Option<FolderItem>), Unfound> {
        // (The path as asked, within its bounds and from home, before any part of it is.)
        if path.len() > fo::MAX_PATH {
            return Err(Unfound::TooLong { what: "path", bytes: path.len(), most: fo::MAX_PATH });
        }
        if path.starts_with('/') {
            return Err(Unfound::Out { target: None });
        }
        let mut parts = parts_of(path.as_bytes());
        let Some(name) = parts.back().filter(|n| *n != "..").cloned() else {
            // (Home, or a path ending in `..`: a folder, found as it is.)
            let found = self.find(path, true)?;
            let name = found.parts.last().cloned().unwrap_or_else(|| self.path.file_name().map(OsStr::to_owned).unwrap_or_default());
            let item = FolderItem { name: name.to_string_lossy().into_owned(), kind: kind_of(&found.st), modified_ms: modified_ms(&found.st), mode: found.st.st_mode, ..FolderItem::default() };
            return Ok((found.said(), Some(item)));
        };
        // (Its folder, of its own parts: `a/b/` is `b` in `a`, as `a/./b` is.)
        parts.pop_back();
        let parent = parts.iter().map(|p| p.as_bytes()).collect::<Vec<_>>().join(&b'/');
        let dir = self.find_bytes(&parent, true)?;
        if !dir.is_folder() {
            return Err(Unfound::NotFolder);
        }
        // (Where it leads, found first: a link out, a loop or a name past its bound is said
        // so, and never looked at; only where nothing is there, a broken link or no item at
        // all, is the folder's own item of it given.)
        let at = match self.find(path, true) {
            Ok(found) => found.said(),
            Err(Unfound::Missing) => {
                let mut parts = dir.parts.clone();
                parts.push(name.clone());
                parts.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/")
            }
            Err(why) => return Err(why),
        };
        Ok((at, self.item(&dir, &name)))
    }
}

/// The host's own name.
fn host_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is ours and its length said.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return String::new();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// A line the app sent, read within [`fo::MAX_ASK`].
enum Line {
    Said(Vec<u8>),
    /// Longer than allowed: how long it was (all of it read and let go).
    TooLong(usize),
    End,
}

fn read_line(reader: &mut BufReader<UnixStream>) -> Line {
    let (mut line, mut length) = (Vec::new(), 0usize);
    loop {
        let buf = match reader.fill_buf() {
            Ok([]) => return Line::End,
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Line::End,
        };
        let (take, ended) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        let body = if ended { &buf[..take - 1] } else { buf };
        length += body.len();
        if length <= fo::MAX_ASK {
            line.extend_from_slice(body);
        } else {
            line.clear();
        }
        reader.consume(take);
        if ended {
            return if length > fo::MAX_ASK { Line::TooLong(length) } else { Line::Said(line) };
        }
    }
}

/// The stream's end the daemon writes to: each line whole, whichever thread says it.
#[derive(Clone)]
struct Out(Arc<Mutex<UnixStream>>);

impl Out {
    fn say(&self, said: &FolderSaid) -> bool {
        let Ok(mut json) = serde_json::to_vec(said) else { return false };
        json.push(b'\n');
        self.0.lock().unwrap_or_else(|e| e.into_inner()).write_all(&json).is_ok()
    }

    fn refuse(&self, id: Option<u64>, code: &str, words: String) -> bool {
        self.say(&FolderSaid::Refused { id, code: code.into(), words })
    }
}

/// The asks running or waiting on a stream, and the gate that lets [`fo::MAX_AT_ONCE`] of
/// them run at once.
#[derive(Default)]
struct Asks {
    state: Mutex<AsksState>,
    turn: Condvar,
}

#[derive(Default)]
struct AsksState {
    running: usize,
    stops: HashMap<u64, Arc<AtomicBool>>,
}

impl Asks {
    /// `id` taken on, with its stop; none where too many are waiting already.
    fn take(&self, id: u64) -> Option<Arc<AtomicBool>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.stops.len() >= MAX_WAITING {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        st.stops.insert(id, stop.clone());
        Some(stop)
    }

    /// Waits for a turn to run (false: stopped meanwhile).
    fn wait_turn(&self, stop: &AtomicBool) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while st.running >= fo::MAX_AT_ONCE && !stop.load(Ordering::Relaxed) {
            st = self.turn.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        st.running += 1;
        true
    }

    fn done(&self, id: u64, ran: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stops.remove(&id);
        if ran {
            st.running -= 1;
        }
        drop(st);
        self.turn.notify_all();
    }

    fn stop(&self, id: u64) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stop) = st.stops.get(&id) {
            stop.store(true, Ordering::Relaxed);
        }
        drop(st);
        self.turn.notify_all();
    }

    fn stop_all(&self) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for stop in st.stops.values() {
            stop.store(true, Ordering::Relaxed);
        }
        drop(st);
        self.turn.notify_all();
    }
}

/// The folders a stream follows: each by the path olo-watch follows, to the paths the app
/// asked it by (a folder and a link to it, both shown).
type Followed = Arc<Mutex<HashMap<PathBuf, Vec<String>>>>;

/// Serves a connection turned to a folders stream (`said`: its header, after
/// [`fo::FOLDERS_HEADER`]): `principal`'s, on the daemon's own socket where `people`.
pub fn serve(engine: &ArmadaEngine, said: &str, reader: BufReader<UnixStream>, out: UnixStream, principal: &Principal, people: bool) {
    let _ = out.set_write_timeout(Some(STALL));
    let out = Out(Arc::new(Mutex::new(out)));
    if let Err((code, why)) = super::access::may_use_home_files(engine, principal, people) {
        out.refuse(None, &code, why);
        return;
    }
    if said.len() > fo::MAX_ASK {
        out.refuse(None, "too_long", Unfound::TooLong { what: "header", bytes: said.len(), most: fo::MAX_ASK }.said(""));
        return;
    }
    if let Err(e) = serde_json::from_str::<FolderHeader>(said) {
        out.refuse(None, "bad_header", format!("not a folders stream’s header: {e}"));
        return;
    }
    let home = match Home::open(&engine.home_dir) {
        Ok(home) => Arc::new(home),
        Err(e) => {
            out.refuse(None, "no_home", format!("This host’s home ({}) can’t be opened: {e}", engine.home_dir.display()));
            return;
        }
    };
    tracing::info!("a person's file manager opened on the host's home");
    if !out.say(&FolderSaid::Hello { home: engine.home_dir.to_string_lossy().into_owned(), host: host_name() }) {
        return;
    }
    session(home, reader, out);
    tracing::info!("a person's file manager closed");
}

/// A stream's asks taken till it ends; all of it let go then: its listings stopped, what
/// it followed no longer followed.
fn session(home: Arc<Home>, mut reader: BufReader<UnixStream>, out: Out) {
    let asks = Arc::new(Asks::default());
    let followed: Followed = Arc::default();
    let mut watch: Option<olo_watch::Watch> = None;
    loop {
        let line = match read_line(&mut reader) {
            Line::End => break,
            Line::TooLong(n) => {
                if !out.refuse(None, "too_long", format!("That ask is too long: {} bytes, at most {}", thousands(n), thousands(fo::MAX_ASK))) {
                    break;
                }
                continue;
            }
            Line::Said(line) => line,
        };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let ask = match serde_json::from_slice::<FolderAsk>(&line) {
            Ok(ask) => ask,
            Err(e) => {
                if !out.refuse(None, "bad_ask", format!("not an ask this host knows: {e}")) {
                    break;
                }
                continue;
            }
        };
        match ask {
            FolderAsk::List { id, dir, hidden } => run(&asks, &out, id, {
                let (home, out) = (home.clone(), out.clone());
                move |stop: &AtomicBool| {
                    let listed = home.list(&dir, hidden, stop, |items| !stop.load(Ordering::Relaxed) && out.say(&FolderSaid::Items { id, items }));
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    match listed {
                        Ok((dir, free_bytes, count)) => out.say(&FolderSaid::Listed { id, dir, free_bytes, count }),
                        Err(why) => out.refuse(Some(id), why.code(), why.said(&dir)),
                    };
                }
            }),
            FolderAsk::Stat { id, path } => run(&asks, &out, id, {
                let (home, out) = (home.clone(), out.clone());
                move |stop: &AtomicBool| {
                    let found = home.stat(&path);
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    match found {
                        Ok((path, item)) => out.say(&FolderSaid::Info { id, path, item }),
                        Err(Unfound::Missing) => out.say(&FolderSaid::Info { id, path, item: None }),
                        Err(why) => out.refuse(Some(id), why.code(), why.said(&path)),
                    };
                }
            }),
            FolderAsk::Cancel { id } => asks.stop(id),
            FolderAsk::Follow { dirs } => {
                if dirs.len() > fo::MAX_FOLLOWED {
                    if !out.refuse(None, "too_many", format!("That’s {} folders to follow at once: at most {}", thousands(dirs.len()), fo::MAX_FOLLOWED)) {
                        break;
                    }
                    continue;
                }
                let mut paths = HashMap::new();
                for dir in dirs {
                    // (Followed only where it is a folder in home now; one that isn't is
                    // told when it is listed.)
                    if let Ok(found) = home.find(&dir, true)
                        && found.is_folder()
                    {
                        let mut path = home.path.clone();
                        path.extend(&found.parts);
                        paths.entry(path).or_insert_with(Vec::new).push(dir);
                    }
                }
                let want: Vec<PathBuf> = paths.keys().cloned().collect();
                *followed.lock().unwrap_or_else(|e| e.into_inner()) = paths;
                match &watch {
                    Some(w) => w.set(want),
                    None if !want.is_empty() => watch = follow(home.clone(), out.clone(), followed.clone(), want),
                    None => {}
                }
            }
        }
    }
    asks.stop_all();
    drop(watch);
}

/// Ask `id` run on a thread of its own, when its turn comes.
fn run(asks: &Arc<Asks>, out: &Out, id: u64, work: impl FnOnce(&AtomicBool) + Send + 'static) {
    let Some(stop) = asks.take(id) else {
        out.refuse(Some(id), "busy", format!("{MAX_WAITING} asks are waiting already: ask again once some are answered"));
        return;
    };
    let asks2 = asks.clone();
    let started = std::thread::Builder::new().name("home-files".into()).spawn(move || {
        let ran = asks2.wait_turn(&stop);
        if ran {
            work(&stop);
        }
        asks2.done(id, ran);
    });
    if started.is_err() {
        asks.done(id, false);
        out.refuse(Some(id), "failed", "the host couldn’t start reading it".into());
    }
}

/// `paths` followed, what changes in them said on `out` as [`FolderSaid::Changed`], each
/// item looked at again beneath home before it is said.
fn follow(home: Arc<Home>, out: Out, followed: Followed, paths: Vec<PathBuf>) -> Option<olo_watch::Watch> {
    let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
    let watch = olo_watch::watch(paths, move |changed| {
        let _ = tx.send(changed.to_vec());
    })?;
    let started = std::thread::Builder::new().name("home-follow".into()).spawn(move || {
        while let Ok(changed) = rx.recv() {
            let dirs = followed.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if !said_changes(&home, &out, &dirs, &changed) {
                break;
            }
        }
    });
    started.ok().map(|_| watch)
}

/// What olo-watch saw (`changed`: folders followed, each then the items of it that
/// changed), said of each folder.
fn said_changes(home: &Home, out: &Out, dirs: &HashMap<PathBuf, Vec<String>>, changed: &[PathBuf]) -> bool {
    // (Each folder touched, with the names in it that changed, in the order seen.)
    let mut touched: Vec<(&PathBuf, Vec<OsString>)> = Vec::new();
    for path in changed {
        if let Some((dir, _)) = dirs.get_key_value(path) {
            if !touched.iter().any(|(d, _)| *d == dir) {
                touched.push((dir, Vec::new()));
            }
        } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
            && let Some((dir, _)) = dirs.get_key_value(parent)
            && !upload::staging_name(name.as_bytes())
        {
            match touched.iter_mut().find(|(d, _)| *d == dir) {
                Some((_, names)) if !names.iter().any(|n| n == name) => names.push(name.to_owned()),
                Some(_) => {}
                None => touched.push((dir, vec![name.to_owned()])),
            }
        }
    }
    for (path, names) in touched {
        let Some(dir) = dirs[path].first() else { continue };
        let said = match home.find(dir, true) {
            // (The folder itself changed, or too much to say: list it again.)
            Ok(found) if found.is_folder() && !names.is_empty() => {
                let (mut items, mut gone) = (Vec::new(), Vec::new());
                for name in names {
                    match home.item(&found, &name) {
                        Some(item) => items.push(item),
                        None => gone.push(name.to_string_lossy().into_owned()),
                    }
                }
                FolderSaid::Changed { dir: dir.clone(), items, gone, relist: false }
            }
            _ => FolderSaid::Changed { dir: dir.clone(), items: Vec::new(), gone: Vec::new(), relist: true },
        };
        // (Said of each name the folder was asked by.)
        for asked in &dirs[path] {
            let said = match &said {
                FolderSaid::Changed { items, gone, relist, .. } => FolderSaid::Changed { dir: asked.clone(), items: items.clone(), gone: gone.clone(), relist: *relist },
                other => other.clone(),
            };
            if !out.say(&said) {
                return false;
            }
        }
    }
    true
}

/// A file of home read for a person ([`olo_armada_proto::files::FileAsk::HomeGet`]): its
/// size said, its bytes, then their SHA-256; or why not. Only a regular file in home is
/// read (a device, socket or pipe is refused before a byte is); one that changed while it
/// was read is refused at its end, so nothing half old and half new is taken for it.
pub(crate) fn get(engine: &ArmadaEngine, path: &str, out: &mut UnixStream) -> Option<FileAnswer> {
    let home = match Home::open(&engine.home_dir) {
        Ok(home) => home,
        Err(e) => return Some(FileAnswer::refused("no_home", format!("This host’s home can’t be opened: {e}"))),
    };
    let found = match home.find(path, true) {
        Ok(found) => found,
        Err(why) => return Some(FileAnswer::refused(why.code(), why.said(path))),
    };
    let shown = if path.is_empty() { "~".to_owned() } else { format!("~/{path}") };
    if found.st.st_mode & libc::S_IFMT != libc::S_IFREG {
        let what = match kind_of(&found.st) {
            ItemKind::Folder => "a folder",
            ItemKind::Device => "a device",
            ItemKind::Socket => "a socket",
            ItemKind::Pipe => "a pipe",
            _ => "not a file",
        };
        return Some(FileAnswer::refused("not_a_file", format!("{shown} is {what}: only a file is read")));
    }
    let Some((parent, name)) = &found.parent else {
        return Some(FileAnswer::refused("not_a_file", format!("{shown} is a folder: only a file is read")));
    };
    let Ok(c) = CString::new(name.as_bytes()) else {
        return Some(FileAnswer::refused("not_found", Unfound::Missing.said(path)));
    };
    // (Opened by its name in the folder found, not following a link, and never waiting:
    // what is opened is checked to be what was found, a regular file, before a byte is read.)
    let file = match open_at(parent.as_raw_fd(), &c, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY) {
        Ok(fd) => std::fs::File::from(fd),
        Err(e) => {
            let why = Unfound::of(e);
            return Some(FileAnswer::refused(why.code(), why.said(path)));
        }
    };
    let Ok(before) = stat_of(file.as_raw_fd()) else {
        return Some(FileAnswer::refused("failed", format!("{shown} couldn’t be read")));
    };
    if before.st_mode & libc::S_IFMT != libc::S_IFREG || before.st_dev != found.st.st_dev || before.st_ino != found.st.st_ino {
        return Some(FileAnswer::refused("changed", format!("{shown} changed while it was opened: open it again")));
    }
    let size = before.st_size as u64;
    let first = FileAnswer { ok: true, size, ..FileAnswer::default() };
    if !say_file(out, &first) {
        return None;
    }
    let mut digest = sha2::Sha256::new();
    let (mut left, mut buf, mut file) = (size, vec![0u8; 256 * 1024], file);
    while left > 0 {
        let want = buf.len().min(left as usize);
        match file.read(&mut buf[..want]) {
            // (Shorter than it was: the stream ends here, short, and the app takes nothing.)
            Ok(0) => return None,
            Ok(n) => {
                digest.update(&buf[..n]);
                if out.write_all(&buf[..n]).is_err() {
                    return None;
                }
                left -= n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let after = stat_of(file.as_raw_fd()).ok();
    let same = after.is_some_and(|a| a.st_size == before.st_size && a.st_mtime == before.st_mtime && a.st_mtime_nsec == before.st_mtime_nsec && a.st_ctime == before.st_ctime && a.st_ctime_nsec == before.st_ctime_nsec);
    if !same {
        return Some(FileAnswer::refused("changed", format!("{shown} changed while it was read: open it again")));
    }
    let hex = digest.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>();
    Some(FileAnswer { ok: true, size, sha256: Some(hex), ..FileAnswer::default() })
}

fn say_file(out: &mut UnixStream, answer: &FileAnswer) -> bool {
    let Ok(mut json) = serde_json::to_vec(answer) else { return false };
    json.push(b'\n');
    out.write_all(&json).is_ok()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use olo_armada_proto::files::{FILES_HEADER, FileAnswer, FileAsk, FileHeader};
    use olo_armada_proto::folders::{self as fo, FolderAsk, FolderHeader, FolderItem, FolderSaid, ItemKind};
    use olo_armada_proto::{AgentManifest, CallerContext, CliKind, Principal, Request, RpcEnvelope};

    use super::ArmadaEngine;

    const REPLY_HANG_GUARD: Duration = Duration::from_secs(75);

    /// A daemon whose account's home is a made-up one, and a folder beside it (outside it),
    /// both in the engine's own test folder (gone as the test ends, passed or not).
    fn test_engine() -> (Arc<ArmadaEngine>, super::super::tests::TestDir) {
        let (eng, dir) = super::super::tests::test_engine();
        for d in ["home", "outside/secrets"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("outside/secrets/key"), "not yours").unwrap();
        (eng, dir)
    }

    /// A folders stream on the daemon's socket (or an agent's, by its `principal`).
    struct Stream {
        to: UnixStream,
        from: BufReader<UnixStream>,
    }

    impl Stream {
        fn open(eng: &Arc<ArmadaEngine>, principal: Principal) -> Stream {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let people = principal == Principal::Operator;
            let serving = eng.clone();
            std::thread::spawn(move || crate::endpoints::serve_rpc(&serving, theirs, principal, people));
            let mut to = ours.try_clone().unwrap();
            ours.set_read_timeout(Some(REPLY_HANG_GUARD)).unwrap();
            to.write_all(format!("{} {}\n", fo::FOLDERS_HEADER, serde_json::to_string(&FolderHeader::default()).unwrap()).as_bytes()).unwrap();
            Stream { to, from: BufReader::new(ours) }
        }

        /// A person's stream, past its hello.
        fn person(eng: &Arc<ArmadaEngine>) -> Stream {
            let mut s = Stream::open(eng, Principal::Operator);
            assert!(matches!(s.next(), Some(FolderSaid::Hello { .. })));
            s
        }

        fn ask(&mut self, ask: &FolderAsk) {
            self.to.write_all(format!("{}\n", serde_json::to_string(ask).unwrap()).as_bytes()).unwrap();
        }

        /// The next line said, or none by the read's time.
        fn next(&mut self) -> Option<FolderSaid> {
            let mut line = String::new();
            match self.from.read_line(&mut line) {
                Ok(n) if n > 0 => Some(serde_json::from_str(&line).unwrap_or_else(|e| panic!("not said ({e}): {line:?}"))),
                _ => None,
            }
        }

        /// Folder `dir` listed: its items and how it ended (`Listed`, or `Refused`), and how
        /// many lines of items it came in.
        fn list(&mut self, id: u64, dir: &str, hidden: bool) -> (Vec<FolderItem>, FolderSaid, usize) {
            self.ask(&FolderAsk::List { id, dir: dir.into(), hidden });
            let (mut items, mut lines) = (Vec::new(), 0);
            loop {
                match self.next().expect("the listing ends") {
                    FolderSaid::Items { id: i, items: more } if i == id => {
                        assert!(more.len() <= fo::PAGE, "a line of {} items", more.len());
                        lines += 1;
                        items.extend(more);
                    }
                    end @ (FolderSaid::Listed { .. } | FolderSaid::Refused { .. }) => return (items, end, lines),
                    other => panic!("{other:?}"),
                }
            }
        }

        fn stat(&mut self, id: u64, path: &str) -> FolderSaid {
            self.ask(&FolderAsk::Stat { id, path: path.into() });
            self.next().expect("an answer")
        }
    }

    /// A file of home asked for on a file's stream: the first answer, the bytes, the last.
    fn home_get(eng: &Arc<ArmadaEngine>, principal: Principal, path: &str) -> (FileAnswer, Vec<u8>, Option<FileAnswer>) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let people = principal == Principal::Operator;
        let serving = eng.clone();
        std::thread::spawn(move || crate::endpoints::serve_rpc(&serving, theirs, principal, people));
        ours.set_read_timeout(Some(REPLY_HANG_GUARD)).unwrap();
        let mut to = ours.try_clone().unwrap();
        let header = serde_json::to_string(&FileHeader { ask: FileAsk::HomeGet { path: path.into() }, user: None }).unwrap();
        to.write_all(format!("{FILES_HEADER} {header}\n").as_bytes()).unwrap();
        let mut from = BufReader::new(ours);
        let mut line = String::new();
        from.read_line(&mut line).unwrap();
        let first: FileAnswer = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
        if !first.ok {
            return (first, Vec::new(), None);
        }
        let mut bytes = vec![0u8; first.size as usize];
        from.read_exact(&mut bytes).unwrap();
        line.clear();
        from.read_line(&mut line).unwrap();
        (first, bytes, Some(serde_json::from_str(&line).unwrap()))
    }

    fn refused(said: &FolderSaid) -> (&str, &str) {
        match said {
            FolderSaid::Refused { code, words, .. } => (code, words),
            other => panic!("not refused: {other:?}"),
        }
    }

    fn link(target: impl AsRef<Path>, at: impl AsRef<Path>) {
        std::os::unix::fs::symlink(target, at).unwrap();
    }

    /// A folder of 10,000 items comes whole, in lines of a page at most, whatever its size
    /// (a listing cut at 4,000 showed a folder short with nothing said).
    #[test]
    fn a_big_folder_is_listed_whole_in_pages() {
        let (eng, dir) = test_engine();
        let big = dir.join("home/big");
        std::fs::create_dir(&big).unwrap();
        for i in 0..10_000 {
            std::fs::write(big.join(format!("f{i:05}")), b"").unwrap();
        }
        std::fs::write(big.join(".hidden"), b"").unwrap();
        let mut s = Stream::person(&eng);
        let (items, end, lines) = s.list(1, "big", false);
        assert_eq!((items.len(), lines >= 5), (10_000, true));
        assert!(matches!(end, FolderSaid::Listed { count: 10_000, ref dir, .. } if dir == "big"), "{end:?}");
        let (items, _, _) = s.list(2, "big", true);
        assert_eq!(items.len(), 10_001, "hidden files shown when asked");
    }

    /// Nothing outside home is listed, looked at or read, by any road: `..` above home, a
    /// full path, a part on the way that is a link out, a link out itself.
    #[test]
    fn nothing_outside_home_is_reached() {
        let (eng, dir) = test_engine();
        let home = dir.join("home");
        let outside = dir.join("outside");
        std::fs::create_dir(home.join("src")).unwrap();
        link(&outside, home.join("away"));
        link("../../outside/secrets", home.join("src/up"));
        link(outside.join("secrets/key"), home.join("key"));
        let mut s = Stream::person(&eng);
        for (i, path) in ["..", "../outside", "src/../..", "/etc", &outside.join("secrets").to_string_lossy(), "away", "away/secrets", "src/up", "src/up/key"].into_iter().enumerate() {
            let (items, end, _) = s.list(i as u64, path, true);
            assert!(items.is_empty(), "{path}: {items:?}");
            assert_eq!(refused(&end).0, "outside_home", "{path}: {end:?}");
        }
        for path in ["away/secrets/key", "../outside/secrets/key", "key", "src/up/key"] {
            let said = s.stat(50, path);
            assert_eq!(refused(&said).0, "outside_home", "{path}: {said:?}");
            let (first, bytes, _) = home_get(&eng, Principal::Operator, path);
            assert_eq!((first.ok, first.code.as_deref(), bytes.len()), (false, Some("outside_home"), 0), "{path}: {first:?}");
        }
        // (Said so, with where it leads.)
        let (_, end, _) = s.list(60, "away", false);
        assert!(refused(&end).1.contains("leads out of your home"), "{end:?}");
    }

    /// A link is shown as what it is: one leading inside home (by a full path, or a relative
    /// one that stays inside) is followed, listed and read as its target; one leading out, or
    /// to nothing, is shown as a link with its target said, never followed.
    #[test]
    fn links_inside_home_are_followed_and_links_out_are_shown_not_followed() {
        let (eng, dir) = test_engine();
        let home = dir.join("home");
        std::fs::create_dir_all(home.join("src/olo")).unwrap();
        std::fs::write(home.join("src/olo/README"), b"hello").unwrap();
        link(home.join("src/olo"), home.join("olo-full"));
        link("src/olo/README", home.join("readme"));
        link(dir.join("outside/secrets"), home.join("secrets"));
        link("../outside", home.join("up"));
        link("gone", home.join("broken"));
        let mut s = Stream::person(&eng);
        let (items, _, _) = s.list(1, "", false);
        let of = |name: &str| items.iter().find(|i| i.name == name).unwrap_or_else(|| panic!("{name} listed: {items:?}")).clone();
        assert_eq!((of("olo-full").kind, of("olo-full").link.as_deref()), (ItemKind::Folder, Some(home.join("src/olo").to_str().unwrap())));
        assert_eq!((of("readme").kind, of("readme").size), (ItemKind::File, 5));
        assert_eq!((of("secrets").kind, of("secrets").link.as_deref()), (ItemKind::Out, Some(dir.join("outside/secrets").to_str().unwrap())));
        assert_eq!((of("up").kind, of("up").link.as_deref()), (ItemKind::Out, Some("../outside")));
        assert_eq!(of("broken").kind, ItemKind::Broken);
        let (inside, end, _) = s.list(2, "olo-full", false);
        assert_eq!(inside.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["README"]);
        assert!(matches!(end, FolderSaid::Listed { ref dir, .. } if dir == "src/olo"), "found as where it leads: {end:?}");
        // (A folder looked at by a path ending in `/` is that folder, not one inside it.)
        let said = s.stat(3, "src/olo/");
        assert!(matches!(&said, FolderSaid::Info { path, item: Some(i), .. } if path == "src/olo" && i.name == "olo" && i.kind == ItemKind::Folder), "{said:?}");
        let (first, bytes, last) = home_get(&eng, Principal::Operator, "readme");
        assert_eq!((first.ok, bytes.as_slice()), (true, b"hello".as_slice()));
        assert_eq!(last.and_then(|l| l.sha256), Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into()));
    }

    /// A folder swapped for a link out after it was listed: what is asked of it next
    /// reaches nothing outside (the swap leads nowhere, each act finds the path again).
    #[test]
    fn a_folder_swapped_for_a_link_out_leads_nowhere() {
        let (eng, dir) = test_engine();
        let home = dir.join("home");
        std::fs::create_dir(home.join("work")).unwrap();
        std::fs::write(home.join("work/key"), b"mine").unwrap();
        let mut s = Stream::person(&eng);
        let (items, _, _) = s.list(1, "work", false);
        assert_eq!(items.len(), 1);
        std::fs::rename(home.join("work"), home.join("work-old")).unwrap();
        link(dir.join("outside/secrets"), home.join("work"));
        let (items, end, _) = s.list(2, "work", false);
        assert_eq!((items.len(), refused(&end).0), (0, "outside_home"));
        let (first, _, _) = home_get(&eng, Principal::Operator, "work/key");
        assert_eq!(first.code.as_deref(), Some("outside_home"), "{first:?}");
    }

    /// An agent's socket is refused the stream and a file of home, in words that say why.
    #[test]
    fn an_agent_is_refused_a_hosts_files() {
        let (eng, dir) = test_engine();
        std::fs::write(dir.join("home/notes"), b"a person's").unwrap();
        let m = AgentManifest::minimal("t", "b", CliKind::Claude, "/srv/t");
        assert!(eng.handle(RpcEnvelope { id: 1, caller: CallerContext::operator(), request: Request::AgentUpsert { manifest: m, start_now: false } }).ok);
        let id = eng.db.get_agent("t", "b").unwrap().agent_id;
        let principal = eng.endpoints.open(&eng, "t", "b", &id, false).unwrap().principal();
        let mut s = Stream::open(&eng, principal.clone());
        let said = s.next().expect("an answer");
        let (code, words) = refused(&said);
        assert_eq!(code, "forbidden");
        assert!(words.contains("`b` is an agent") && words.contains("its own tools"), "{words}");
        assert!(s.next().is_none(), "nothing more");
        let (first, bytes, _) = home_get(&eng, principal, "notes");
        assert_eq!((first.ok, first.code.as_deref(), bytes.len()), (false, Some("forbidden"), 0));
    }

    /// A folder followed says what changed in it, once, as it changes, and nothing while
    /// nothing does; a folder no longer followed says nothing more.
    #[test]
    fn a_folder_followed_says_each_change_once_and_nothing_at_rest() {
        let (eng, dir) = test_engine();
        let home = dir.join("home");
        std::fs::create_dir(home.join("notes")).unwrap();
        let mut s = Stream::person(&eng);
        s.ask(&FolderAsk::Follow { dirs: vec!["notes".into()] });
        // (Following begins before the next ask is read: that ask answered, it has begun,
        // however slow the computer.)
        s.list(90, "notes", false);
        std::fs::write(home.join("notes/hi.txt"), b"hi").unwrap();
        let said = s.next().expect("the change said");
        let FolderSaid::Changed { dir: d, items, gone, relist } = said else { panic!("{said:?}") };
        assert_eq!((d.as_str(), items.iter().map(|i| (i.name.as_str(), i.size)).collect::<Vec<_>>(), gone.len(), relist), ("notes", vec![("hi.txt", 2)], 0, false));
        // (At rest: nothing, for longer than a burst is gathered.)
        s.from.get_ref().set_read_timeout(Some(Duration::from_millis(600))).unwrap();
        assert!(s.next().is_none(), "said at rest");
        std::fs::remove_file(home.join("notes/hi.txt")).unwrap();
        s.from.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let said = s.next().expect("the change said");
        assert!(matches!(&said, FolderSaid::Changed { gone, .. } if gone == &["hi.txt"]), "{said:?}");
        s.ask(&FolderAsk::Follow { dirs: Vec::new() });
        s.list(91, "notes", false);
        std::fs::write(home.join("notes/later.txt"), b"").unwrap();
        s.from.get_ref().set_read_timeout(Some(Duration::from_millis(600))).unwrap();
        assert!(s.next().is_none(), "a folder no longer followed said something");

        // A stream let go with a folder followed: the daemon watches it no more (the
        // kernel's own list of this process's watches says so).
        s.ask(&FolderAsk::Follow { dirs: vec!["notes".into()] });
        s.list(92, "notes", false);
        let ino = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(home.join("notes")).unwrap());
        assert!(watched(ino), "the folder followed isn't watched");
        drop(s);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while watched(ino) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!watched(ino), "a stream let go left its folder watched");
    }

    /// Whether this process watches the file of inode `ino` (its inotify watches, as the
    /// kernel lists them).
    fn watched(ino: u64) -> bool {
        let wanted = format!(" ino:{ino:x} ");
        std::fs::read_dir("/proc/self/fd").unwrap().flatten().any(|fd| {
            std::fs::read_link(fd.path()).is_ok_and(|to| to.as_os_str() == "anon_inode:inotify")
                && std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.file_name().to_string_lossy())).is_ok_and(|info| info.lines().any(|l| l.starts_with("inotify ") && l.contains(&wanted)))
        })
    }

    /// Listing and requesting a pipe and a socket must leave the pipe's bytes
    /// for its reader and the socket's listener without a connection.
    #[test]
    fn a_pipe_or_a_socket_is_listed_and_never_read() {
        use std::os::unix::fs::OpenOptionsExt as _;

        let (eng, dir) = test_engine();
        let home = dir.join("home");
        let path = home.join("pipe");
        let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: fifo holds a NUL-terminated path in the test's home.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // Keep the reader open and close the writer before asking. A blocking
        // open would wait for another writer, and none will come.
        let reader = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path).unwrap();
        std::fs::write(&path, "for the reader").unwrap();
        let sock = std::os::unix::net::UnixListener::bind(home.join("sock")).unwrap();
        sock.set_nonblocking(true).unwrap();
        let mut s = Stream::person(&eng);
        let (items, _, _) = s.list(1, "", false);
        let kinds: Vec<_> = items.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert!(kinds.contains(&("pipe", ItemKind::Pipe)) && kinds.contains(&("sock", ItemKind::Socket)), "{kinds:?}");
        for path in ["pipe", "sock"] {
            let (first, _, _) = home_get(&eng, Principal::Operator, path);
            assert_eq!((first.ok, first.code.as_deref()), (false, Some("not_a_file")), "{first:?}");
        }
        assert_eq!(std::io::read_to_string(reader).unwrap(), "for the reader");
        assert_eq!(sock.accept().expect_err("a client connected to the listed socket").kind(), std::io::ErrorKind::WouldBlock);
    }

    /// Every line is read within its bound: one at the bound is taken, one past it is
    /// answered in words and the stream goes on; a name or a path too long, the same.
    #[test]
    fn an_ask_past_its_bound_is_said_and_the_stream_goes_on() {
        let (eng, _dir) = test_engine();
        let mut s = Stream::person(&eng);
        // (An ask of exactly MAX_ASK bytes, its newline after: padded by a field it ignores.)
        let bare = serde_json::to_string(&FolderAsk::Stat { id: 1, path: String::new() }).unwrap();
        let pad = fo::MAX_ASK - bare.len() - r#","pad":"""#.len();
        let at_bound = format!("{},\"pad\":\"{}\"}}", &bare[..bare.len() - 1], "x".repeat(pad));
        assert_eq!(at_bound.len(), fo::MAX_ASK);
        s.to.write_all(format!("{at_bound}\n").as_bytes()).unwrap();
        assert!(matches!(s.next(), Some(FolderSaid::Info { id: 1, .. })));
        let past = format!("{},\"pad\":\"{}\"}}", &bare[..bare.len() - 1], "x".repeat(pad + 1));
        s.to.write_all(format!("{past}\n").as_bytes()).unwrap();
        let said = s.next().expect("said");
        assert_eq!(refused(&said), ("too_long", "That ask is too long: 65,537 bytes, at most 65,536"));
        let said = s.stat(2, &"n".repeat(256));
        assert_eq!(refused(&said), ("too_long", "That name is too long: 256 bytes, at most 255"));
        let said = s.stat(3, &"a/".repeat(2049));
        assert_eq!(refused(&said), ("too_long", "That path is too long: 4,098 bytes, at most 4,096"));
        assert!(matches!(s.stat(4, ""), FolderSaid::Info { id: 4, .. }), "the stream goes on");
    }
}
