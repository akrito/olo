//! The freedesktop Trash (`$XDG_DATA_HOME/Trash`): a place reserved for an
//! item, with its .trashinfo, that no other move can take; where one came
//! from; and putting one back. Shared by Tracker, DiskUsage, To-Do and Agent
//! Screens; moving across volumes is the caller's (Tracker's, with progress).

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    os::unix::{
        ffi::{OsStrExt as _, OsStringExt as _},
        fs::{MetadataExt as _, OpenOptionsExt as _},
    },
    path::{Path, PathBuf},
};

use crate::file::rename_new;

/// The longest a file name may be, in bytes.
const NAME_MAX: usize = 255;

/// The longest a record can be: a path's most (4096 bytes) with every byte
/// escaped (three), and the two lines around it.
const RECORD_MAX: u64 = 16 * 1024;

pub fn trash_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join(".local/share")).join("Trash")
}

pub fn trash_files() -> PathBuf {
    trash_dir().join("files")
}

pub fn trash_is_empty() -> bool {
    fs::read_dir(trash_files()).map(|mut d| d.next().is_none()).unwrap_or(true)
}

/// A name for something called `name` in `dir` that is free now: `name`, or
/// `name 2`, `name 3`, … where one is there. A name to try, not a
/// reservation: make it with something that itself refuses a name that is
/// there (`fs::create_dir`, `OpenOptions::new().create_new(true)`,
/// [`rename_new`]), and take the next if it is taken meanwhile.
pub fn unique(dir: &Path, name: impl AsRef<OsStr>) -> PathBuf {
    let name = name.as_ref();
    let p = dir.join(name);
    if !p.exists() && fs::symlink_metadata(&p).is_err() {
        return p;
    }
    let (stem, ext) = split(name.as_bytes());
    // Numbering starts at 2: "New Folder", "New Folder 2", …
    for i in 2.. {
        let p = dir.join(OsString::from_vec([stem, format!(" {i}").as_bytes(), ext].concat()));
        if fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
    unreachable!()
}

/// A name in two, its ending kept: "notes.txt" → ("notes", ".txt");
/// "Makefile" and ".bashrc" have no ending. By its bytes, as they are: a
/// name that isn't UTF-8 keeps every one of them (told as text it came back
/// with U+FFFD in it, at another path: BUG-26).
fn split(name: &[u8]) -> (&[u8], &[u8]) {
    match name.iter().rposition(|&b| b == b'.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, &[]),
    }
}

/// What a path is called: its file name, or "" (a path with none).
fn leaf(p: &Path) -> &OsStr {
    p.file_name().unwrap_or_default()
}

/// `s` cut to `most` bytes at most, on a character's edge where it is
/// UTF-8 (never in the middle of one; bytes that aren't are cut where they
/// stand).
fn clamp_on_char(s: &[u8], most: usize) -> &[u8] {
    if s.len() <= most {
        return s;
    }
    let mut end = most;
    // (A UTF-8 character's later bytes are 10xxxxxx, three of them at most.)
    while end > 0 && most - end < 3 && s[end] & 0xC0 == 0x80 {
        end -= 1;
    }
    &s[..end]
}

/// `name` with ` n` after its stem where `n` is more than 1, its stem cut
/// short on a character's edge so that the whole is `most` bytes at most, its
/// ending kept where it fits (a name whose ending alone is too long is cut
/// whole, the ending being part of the name then).
fn numbered(name: &OsStr, n: u32, most: usize) -> OsString {
    let name = name.as_bytes();
    let suffix = if n == 1 { String::new() } else { format!(" {n}") };
    let room = most.saturating_sub(suffix.len());
    let (stem, ext) = split(name);
    // (Its ending kept only where the stem, cut to what is left, keeps a
    // character: a name that would be all ending — or a stem too narrow for its
    // first one, "é." — is cut whole, and never starts with the dot of a hidden
    // one.)
    let stem_room = room.saturating_sub(ext.len());
    let (stem, kept): (&[u8], &[u8]) = if ext.len() < room && !clamp_on_char(stem, stem_room).is_empty() { (stem, ext) } else { (name, &[]) };
    OsString::from_vec([clamp_on_char(stem, room - kept.len()), suffix.as_bytes(), kept].concat())
}

/// `name` as one file name, or an error: what the Trash's helpers take is a
/// name, not a path (a "/" or ".." in it would put the item somewhere else).
pub fn check_name<N: AsRef<OsStr> + ?Sized>(name: &N) -> io::Result<&OsStr> {
    let name = name.as_ref();
    let bytes = name.as_bytes();
    let one = !bytes.is_empty() && bytes != b"." && bytes != b".." && !bytes.contains(&b'/') && !bytes.contains(&0);
    if one { Ok(name) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, format!("“{}” isn't a name an item can have", name.to_string_lossy()))) }
}

/// What a move into the Trash did, when it couldn't do all of it.
pub enum Moved {
    /// It is in the Trash, and this is what failed after that — the source a
    /// copy came from couldn't all be let go of, and is still (partly) there.
    /// Its record stays: without it nothing could put the item back.
    There(io::Error),
    /// It is where it was, and this is why.
    Nowhere(io::Error),
}

impl From<io::Error> for Moved {
    fn from(e: io::Error) -> Moved {
        Moved::Nowhere(e)
    }
}

impl From<Moved> for io::Error {
    fn from(m: Moved) -> io::Error {
        match m {
            Moved::There(e) | Moved::Nowhere(e) => e,
        }
    }
}

/// A place in the Trash for one item: where it is there, the record of where
/// it came from — still open, so the file this call made can't be taken for
/// another's — and that record as this call made it.
struct Slot {
    target: PathBuf,
    info: PathBuf,
    record: File,
    made: (u64, u64),
    said: String,
}

/// Whether a slot's record is still the one it made.
enum Hold {
    /// The record this call wrote, where it wrote it.
    Ours,
    /// No record: the Trash was emptied as the item moved.
    Emptied,
    /// Another one, put there since.
    Taken,
    /// It couldn't be read (permissions, I/O): not one to say either way.
    Unreadable(io::Error),
}

impl Slot {
    fn hold(&self) -> Hold {
        match fs::symlink_metadata(&self.info) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Hold::Emptied,
            Err(e) => Hold::Unreadable(e),
            Ok(md) if (md.dev(), md.ino()) != self.made => Hold::Taken,
            // (The file itself, still open: what this call wrote in it, or
            // what another writer has since — one writing over it, as older
            // builds do, is the same file.)
            Ok(_) => match read_at(&self.record, self.said.len() + 1) {
                Ok(text) if text == self.said.as_bytes() => Hold::Ours,
                Ok(_) => Hold::Taken,
                Err(e) => Hold::Unreadable(e),
            },
        }
    }

    /// Let go of the place: its record removed if it is still this call's
    /// (another writer's is never touched).
    fn release(self) {
        if let Hold::Ours = self.hold() {
            let _ = fs::remove_file(&self.info);
        }
    }
}

/// Up to `most` bytes from the start of `f`, which can't block or be a
/// pipe: it is the file this call made.
fn read_at(f: &File, most: usize) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::FileExt as _;
    let mut b = vec![0; most];
    let mut n = 0;
    while n < most {
        match f.read_at(&mut b[n..], n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    b.truncate(n);
    Ok(b)
}

/// A place in `trash` for something called `name`, taken from `origin`: the
/// record made new (`O_EXCL`, as the Trash's specification asks), a name
/// taken passed over, and a name too long for its record cut short on a
/// character's edge. `next` is where the names tried go on from (1 at first),
/// so a move whose place is taken goes on rather than round again. `check` is
/// asked before each name, so a job stopped while names are passed over is
/// stopped here too, however many of them the Trash holds.
fn reserve(trash: &Path, name: &OsStr, origin: &Path, next: &mut u32, check: &mut impl FnMut() -> io::Result<()>) -> io::Result<Slot> {
    let files = trash.join("files");
    let info = trash.join("info");
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&info)?;
    let said = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", percent_encode(&std::path::absolute(origin)?), format_iso_now());
    // (A record its own reader would refuse is never written: the writer must
    // not make what may not be read back.)
    if said.len() as u64 > RECORD_MAX {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the record of where “{}” came from would be longer than one can be", leaf(origin).to_string_lossy())));
    }
    loop {
        check()?;
        let n = *next;
        *next = n.checked_add(1).ok_or_else(|| io::Error::other("no free place in the Trash"))?;
        // (Its name in the Trash is cut short so that the record's own name,
        // ".trashinfo" and all, is a file name's most.)
        let tname = numbered(name, n, NAME_MAX - ".trashinfo".len());
        let target = files.join(&tname);
        if fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        let mut record_name = tname.clone();
        record_name.push(".trashinfo");
        let record_path = info.join(record_name);
        // (Read as well as written: what is in it is checked before it is
        // ever let go of.)
        let mut record = match OpenOptions::new().read(true).write(true).create_new(true).open(&record_path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let md = record.metadata()?;
        let made = (md.dev(), md.ino());
        // (Written through before anything moves: after a power cut the item
        // in the Trash has the record that says where it came from, never an
        // empty one — BUG-25.)
        if let Err(e) = record.write_all(said.as_bytes()).and_then(|()| record.sync_data()) {
            // (Only its own name is let go of — the file this call made, where
            // it still is; the descriptor keeps that inode from being
            // another's.)
            if fs::symlink_metadata(&record_path).is_ok_and(|m| (m.dev(), m.ino()) == made) {
                let _ = fs::remove_file(&record_path);
            }
            return Err(e);
        }
        let slot = Slot { target, info: record_path, record, made, said: said.clone() };
        // (Its place taken without a record meanwhile: let go of, and on to
        // the next.)
        if fs::symlink_metadata(&slot.target).is_ok() {
            slot.release();
            continue;
        }
        return Ok(slot);
    }
}

/// Where an item in the Trash came from, by its .trashinfo (beside
/// Trash/files, in Trash/info), and that info file.
pub fn trash_origin(item: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
    use std::os::unix::ffi::OsStringExt;
    let name = item.file_name().ok_or_else(|| std::io::Error::other("not in the Trash"))?;
    let trash = item.parent().and_then(Path::parent).ok_or_else(|| std::io::Error::other("not in the Trash"))?;
    let mut info_name = name.to_os_string();
    info_name.push(".trashinfo");
    let info = trash.join("info").join(info_name);
    let text = record_text(&info).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => std::io::Error::other(format!("there’s no record of where “{}” came from", name.to_string_lossy())),
        _ => std::io::Error::other(format!("the record of where “{}” came from can’t be read: {e}", name.to_string_lossy())),
    })?;
    let path = text.lines().find_map(|l| l.strip_prefix("Path=")).ok_or_else(|| std::io::Error::other(format!("the record of where “{}” came from is damaged", name.to_string_lossy())))?;
    let path = PathBuf::from(std::ffi::OsString::from_vec(percent_decode(path)));
    // Relative paths are relative to the Trash's top directory (the
    // file system's, for a $topdir/.Trash-uid); ours is the home one.
    let path = if path.is_absolute() { path } else { trash.parent().and_then(Path::parent).unwrap_or(Path::new("/")).join(path) };
    Ok((path, info))
}

/// What a record says: read once, without following a link, never waiting on
/// anything (a pipe put there instead), and never more than a record can be.
fn record_text(p: &Path) -> io::Result<String> {
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("not a record"));
    }
    let mut b = Vec::new();
    (&f).take(RECORD_MAX + 1).read_to_end(&mut b)?;
    if b.len() as u64 > RECORD_MAX {
        return Err(io::Error::other("a record longer than one can be"));
    }
    String::from_utf8(b).map_err(|_| io::Error::other("a record that isn't text"))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// URL-style escaping for .trashinfo paths, as the trash spec requires.
fn percent_encode(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::new();
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn format_iso_now() -> String {
    // SAFETY: as in format_time.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// `path` moved into the Trash: a rename, so the same volume only; where it
/// went. (Across volumes is the caller's to copy: Tracker's, with progress.)
pub fn move_to_trash(path: &Path) -> std::io::Result<PathBuf> {
    move_to_trash_in(&trash_dir(), path, leaf(path), path, || Ok(()), |from, to| rename_new(from, to).map_err(Moved::Nowhere))
}

/// [`move_to_trash`] in a Trash of one's own, `from` called `name` there and
/// taken from `origin` (what its record says), moved by `move_into` — which must
/// never replace anything, and says whether the item got there when it can't do
/// all of it. A place taken meanwhile is passed over for the next, the record is
/// let go of if nothing moved, and an item that lands where the Trash has been
/// emptied (or its record taken) as it moved stays where it landed: the error
/// says where it is, and that it can't be put back from there. `check` is asked
/// between places tried, so a job can be stopped while names are passed over.
pub fn move_to_trash_in(
    trash: &Path,
    from: &Path,
    name: impl AsRef<OsStr>,
    origin: &Path,
    check: impl FnMut() -> io::Result<()>,
    move_into: impl FnMut(&Path, &Path) -> Result<(), Moved>,
) -> io::Result<PathBuf> {
    place(trash, from, name.as_ref(), origin, check, move_into).map(|(slot, _, ())| slot.target)
}

#[derive(Clone, Debug, PartialEq)]
struct Identity {
    dev: u64,
    ino: u64,
    created: Option<std::time::SystemTime>,
    changed: (i64, i64),
}

impl Identity {
    fn of(md: &fs::Metadata) -> Self {
        Self { dev: md.dev(), ino: md.ino(), created: md.created().ok(), changed: (md.ctime(), md.ctime_nsec()) }
    }

    fn at(&self, path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(md) => Ok(*self == Self::of(&md)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// What Tracker needs to undo one move. Keeping metadata instead of open
/// files lets Empty Trash free the space even while the step is in history.
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    pub origin: PathBuf,
    pub at: PathBuf,
    info: PathBuf,
    item: Identity,
    record: Identity,
}

impl Receipt {
    /// Claim only the pair we moved. A missing or replaced entry ends
    /// this Undo step. A busy lock or an I/O error can be tried again.
    pub fn claim(&self) -> io::Result<Option<Claim>> {
        if !self.item.at(&self.at)? || !self.record.at(&self.info)? {
            return Ok(None);
        }
        let held = claim(&self.at)?;
        if held.origin().as_os_str() != self.origin.as_os_str() || Identity::of(&held.record.metadata()?) != self.record || !self.item.at(&self.at)? {
            return Ok(None);
        }
        Ok(Some(held))
    }
}

/// Like [`move_to_trash_in`], but for Undo. The mover opens the item
/// before publishing it (the staged copy on a different volume). Compare
/// it with the file that arrived while both it and the record are open.
pub fn move_to_trash_recorded(trash: &Path, from: &Path, origin: &Path, check: impl FnMut() -> io::Result<()>, move_into: impl FnMut(&Path, &Path) -> Result<File, Moved>) -> io::Result<Receipt> {
    let name = origin.file_name().unwrap_or_default();
    let origin = std::path::absolute(origin)?;
    let (slot, there, published) = place(trash, from, name, &origin, check, move_into)?;
    let item = Identity::of(&published.metadata()?);
    if item != Identity::of(&there) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the item moved to the Trash is gone"));
    }
    Ok(Receipt { origin, at: slot.target, info: slot.info, item, record: Identity::of(&slot.record.metadata()?) })
}

fn place<T>(
    trash: &Path,
    from: &Path,
    name: &OsStr,
    origin: &Path,
    mut check: impl FnMut() -> io::Result<()>,
    mut move_into: impl FnMut(&Path, &Path) -> Result<T, Moved>,
) -> io::Result<(Slot, fs::Metadata, T)> {
    let name = check_name(name)?;
    // (As a person reads it, in what is said of it.)
    let said = name.to_string_lossy();
    let mut next = 1;
    loop {
        check()?;
        let slot = reserve(trash, name, origin, &mut next, &mut check)?;
        match move_into(from, &slot.target) {
            Ok(published) => {
                // (It is there only if nothing has taken it, or its record,
                // meanwhile: nothing is ever moved back over what another
                // writer has put there.)
                // (A record gone for a moment is an emptying's two swaps
                // with this move between them: it gives the record back to
                // what landed after its first, at once. Asked again, briefly.)
                let mut hold = slot.hold();
                for _ in 0..6 {
                    if !matches!(hold, Hold::Emptied) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    hold = slot.hold();
                }
                match hold {
                    Hold::Ours => match fs::symlink_metadata(&slot.target) {
                        Ok(there) => return Ok((slot, there, published)),
                        // (Nothing there is not the same as nothing to be seen:
                        // a lookup that fails for another reason is said as it
                        // is, never taken for the item having gone.)
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            return Err(io::Error::other(format!(
                                "“{said}” was published in the Trash at “{}”, but it isn't there now: its record, “{}”, is left as it is",
                                slot.target.display(),
                                slot.info.display()
                            )));
                        }
                        Err(e) => {
                            return Err(io::Error::other(format!("“{said}” was published in the Trash at “{}”, but whether it is still there couldn't be checked: {e}", slot.target.display())));
                        }
                    },
                    Hold::Unreadable(e) => {
                        return Err(io::Error::other(format!("“{said}” was published in the Trash at “{}”, but whether its record is still its own couldn't be checked: {e}", slot.target.display())));
                    }
                    // (What is at that place now may be another's file: it is
                    // said where this call put it, and that nothing there can be
                    // verified as its own — never to take what is there.)
                    Hold::Emptied => {
                        return Err(io::Error::other(format!(
                            "“{said}” was published in the Trash at “{}”, but the Trash was emptied as it went there: what is at that place now can't be verified as its own, so it can't be put back from there",
                            slot.target.display()
                        )));
                    }
                    Hold::Taken => {
                        return Err(io::Error::other(format!(
                            "“{said}” was published in the Trash at “{}”, but another writer has its record now: what is at that place now can't be verified as its own, so it can't be put back from there",
                            slot.target.display()
                        )));
                    }
                }
            }
            // (Its place taken by something that isn't following the record's
            // rule: the next place.)
            Err(Moved::Nowhere(e)) if taken(&e) => slot.release(),
            Err(Moved::Nowhere(e)) => {
                slot.release();
                return Err(e);
            }
            // (It is there: the record stays, or nothing could put it back.)
            Err(Moved::There(e)) => return Err(e),
        }
    }
}

/// `name` as the Trash would call its `n`th of that name (itself, "name
/// 2", …), cut so that its record's own name, ".trashinfo" and all, is a
/// file name's most.
pub fn trash_name(name: &OsStr, n: u32) -> OsString {
    numbered(name, n, NAME_MAX - ".trashinfo".len())
}

/// Whether an error says the name it was going to is taken.
fn taken(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::EEXIST)
}

/// `from` moved into `dir` as `name`, or the next numbered name where one is
/// there ("name 2", …), by `move_into`; where it went. (Numbering goes on as
/// far as names go, each one budgeted whole so it is a file name's most.)
pub fn move_into_free(dir: &Path, name: impl AsRef<OsStr>, from: &Path, mut move_into: impl FnMut(&Path, &Path) -> Result<(), Moved>) -> std::io::Result<PathBuf> {
    let name = check_name(name.as_ref())?;
    let mut n = 1;
    loop {
        let to = dir.join(numbered(name, n, NAME_MAX));
        match move_into(from, &to) {
            Ok(()) => return Ok(to),
            Err(Moved::Nowhere(e)) if taken(&e) => {}
            Err(m) => return Err(m.into()),
        }
        n = n.checked_add(1).ok_or_else(|| io::Error::other("no free name beside it"))?;
    }
}

/// Something new called `name` in `dir`, or the next numbered name where
/// one is there ("name 2", …), made by `make`, which must itself refuse a
/// name that is there (an exclusive create, [`rename_new`]): where it was
/// made, and what `make` gave. A name is never chosen by looking and then
/// written over: what took it meanwhile (another window, another program,
/// a sync) was replaced, and gone (BUG-16).
fn made_free<T>(dir: &Path, name: &OsStr, mut make: impl FnMut(&Path) -> io::Result<T>) -> io::Result<(PathBuf, T)> {
    let name = check_name(name)?;
    let mut n = 1;
    loop {
        let to = dir.join(numbered(name, n, NAME_MAX));
        match make(&to) {
            Ok(made) => return Ok((to, made)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        n = n.checked_add(1).ok_or_else(|| io::Error::other("no free name beside it"))?;
    }
}

/// `bytes` as a new file called `name` in `dir`, or the next free numbered
/// name: never over a file that is there, or comes to be as this writes.
/// Where it is. (What it couldn't finish writing is taken away again: it
/// is this call's own.)
pub fn write_new(dir: &Path, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<PathBuf> {
    use std::io::Write as _;
    let (to, mut file) = made_free(dir, name.as_ref(), |to| fs::OpenOptions::new().write(true).create_new(true).open(to))?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(&to);
        return Err(e);
    }
    Ok(to)
}

/// A copy of the file `from` as a new file called `name` in `dir`, or the
/// next free numbered name, with its permissions: never over a file that
/// is there, or comes to be as this copies. Where it is.
pub fn copy_new(from: &Path, dir: &Path, name: impl AsRef<OsStr>) -> io::Result<PathBuf> {
    let mut source = fs::File::open(from)?;
    let permissions = source.metadata()?.permissions();
    let (to, mut file) = made_free(dir, name.as_ref(), |to| fs::OpenOptions::new().write(true).create_new(true).open(to))?;
    if let Err(e) = io::copy(&mut source, &mut file).and_then(|_| file.set_permissions(permissions)) {
        drop(file);
        let _ = fs::remove_file(&to);
        return Err(e);
    }
    Ok(to)
}

/// Put `item` (in the Trash) back where it came from, by its .trashinfo: its
/// folder made again if it has gone, and a number added to its name if
/// something new has it now — never over that. Where it went.
pub fn put_back(item: &Path) -> std::io::Result<PathBuf> {
    let claim = claim(item)?;
    let origin = claim.origin().to_owned();
    let dir = origin.parent().ok_or_else(|| std::io::Error::other("no folder to put it back in"))?;
    fs::create_dir_all(dir)?;
    let target = move_into_free(dir, leaf(&origin), item, |from, to| rename_new(from, to).map_err(Moved::Nowhere))?;
    claim.done();
    Ok(target)
}

/// An item in the Trash taken for putting back, by one restorer alone: its
/// record held (an exclusive lock on the record's own file, let go when
/// this is dropped, or when its process ends) and read. While it is held
/// the item at that place is the record's own: no other restorer has it,
/// and nothing new can be given its name. Without it two restorers of one
/// item both read its record; the first moved it and removed the record,
/// something newly deleted took the place, and the second moved *that* to
/// the first one's origin and removed its record. (BUG-24.)
pub struct Claim {
    info: PathBuf,
    record: File,
    origin: PathBuf,
}

/// [`Claim`] `item` (a path in a Trash's `files`): an error where it isn't
/// there, has no record, or another restorer has it.
pub fn claim(item: &Path) -> io::Result<Claim> {
    use std::os::fd::AsRawFd as _;
    let said = item.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let gone = || io::Error::other(format!("“{said}” isn't in the Trash any more"));
    if fs::symlink_metadata(item).is_err() {
        return Err(gone());
    }
    // (Its record's words, and where the record is: read once for its
    // place, and again below once it is held.)
    let (_, info) = trash_origin(item)?;
    let record = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&info).map_err(|_| gone())?;
    // SAFETY: `record` is open for as long as the call.
    if unsafe { libc::flock(record.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return Err(if e.kind() == io::ErrorKind::WouldBlock { io::Error::other(format!("“{said}” is being put back already")) } else { e });
    }
    let held = Claim { info, record, origin: PathBuf::new() };
    // (The record that is there now, and the item still under it: one that
    // was put back between the look and the lock is another's, or gone.)
    if !held.is_there() || fs::symlink_metadata(item).is_err() {
        return Err(gone());
    }
    let (origin, _) = trash_origin(item)?;
    if !held.is_there() {
        return Err(gone());
    }
    Ok(Claim { origin, ..held })
}

impl Claim {
    /// Where the item came from, by its record.
    pub fn origin(&self) -> &Path {
        &self.origin
    }

    /// Whether the record held is still the one at its place.
    fn is_there(&self) -> bool {
        match (self.record.metadata(), fs::symlink_metadata(&self.info)) {
            (Ok(held), Ok(there)) => (held.dev(), held.ino()) == (there.dev(), there.ino()),
            _ => false,
        }
    }

    /// The item has been put back: its record goes (only this one: never
    /// one that has its place since).
    pub fn done(self) {
        if self.is_there() {
            let _ = fs::remove_file(&self.info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};

    /// Several writers of one name at one moment each keep their own file:
    /// none is written over another's (a name found free and then written
    /// replaced what took it between: two drops of "notes.txt" at once, a
    /// download and a paste, left one file where there were two). And a
    /// copy keeps its permissions. (BUG-16.)
    #[test]
    fn writers_of_one_name_at_once_each_keep_their_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = crate::test_dir::new("new-");
        let dir = scratch.path();
        let source = dir.join("source.bin");
        fs::write(&source, b"copied").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
        let into = dir.join("into");
        fs::create_dir(&into).unwrap();
        let (writers, each) = (4, 40);
        let made: Vec<PathBuf> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..writers)
                .map(|w| {
                    let (into, source) = (&into, &source);
                    s.spawn(move || {
                        (0..each)
                            .map(|i| if i % 2 == 0 { write_new(into, "notes.txt", format!("{w}:{i}").as_bytes()).unwrap() } else { copy_new(source, into, "notes.txt").unwrap() })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
        });
        let names: std::collections::HashSet<&PathBuf> = made.iter().collect();
        assert_eq!(names.len(), writers * each, "each has a name of its own");
        assert_eq!(fs::read_dir(&into).unwrap().count(), writers * each);
        let (mut written, mut copied) = (std::collections::HashSet::new(), 0);
        for p in &made {
            match fs::read(p).unwrap().as_slice() {
                b"copied" => {
                    copied += 1;
                    assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o640, "a copy keeps its permissions");
                }
                other => assert!(written.insert(other.to_vec()), "one writer's file, whole, once"),
            }
        }
        assert_eq!((written.len(), copied), (writers * each / 2, writers * each / 2));
    }

    /// How many rounds two Deletes starting at once are tried.
    const ROUNDS: u32 = 200;

    struct Scratch(tempfile::TempDir);

    impl Scratch {
        fn new(what: &str) -> Scratch {
            Scratch(crate::test_dir::new(what))
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }

        fn trash(&self) -> PathBuf {
            self.0.path().join("Trash")
        }

        /// `from` moved into this Trash, as a caller does: a rename only.
        fn trash_it(&self, from: &Path) -> io::Result<PathBuf> {
            move_to_trash_in(&self.trash(), from, leaf(from), from, || Ok(()), |f, t| rename_new(f, t).map_err(Moved::Nowhere))
        }

        /// What is in one of the Trash's folders, sorted (nothing where the
        /// folder isn't there; a folder that can't be read is a failure, not
        /// an empty one).
        fn names(&self, folder: &str) -> Vec<String> {
            let path = self.trash().join(folder);
            let mut v: Vec<String> = match fs::read_dir(&path) {
                // (An entry that can't be read is a failure, never an empty
                // folder: an assertion must not pass on an error.)
                Ok(d) => d.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned())).collect::<io::Result<Vec<_>>>().unwrap_or_else(|e| panic!("{}: {e}", path.display())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => panic!("{}: {e}", path.display()),
            };
            v.sort();
            v
        }
    }

    /// A folder of a test's own on /dev/shm (another file system here), made
    /// new; None where it is missing or is this one, said.
    fn on_another_volume(prefix: &str, here: &Path) -> Option<tempfile::TempDir> {
        use std::os::unix::fs::MetadataExt as _;
        let shm = Path::new("/dev/shm");
        match (fs::metadata(shm), fs::metadata(here)) {
            (Ok(a), Ok(b)) if a.dev() != b.dev() => {}
            _ => {
                eprintln!("{prefix}: skipped, /dev/shm is not another file system here");
                return None;
            }
        }
        Some(crate::test_dir::create(shm, prefix, 6))
    }

    /// How long a test waits for a thread to reach its mark before saying so.
    const WAIT: Duration = Duration::from_secs(20);

    /// Two Deletes of files of one name at once, every round for many rounds —
    /// and of folders, as To-Do and Agent Screens delete them: both are kept,
    /// each record names its own origin, and both go back to their own folder
    /// with their own contents. (The fault: one move takes the other's place
    /// and record, so a file is lost for good.) A race by repetition, so it
    /// runs when it is asked for (`tools/dev/race-tests`); what it leaves is
    /// had deterministically by `a_held_delete_leaves_the_next_its_own_place`,
    /// which stays in the default run.
    #[ignore = "race: two Deletes of one name at once, by repetition"]
    #[test]
    fn two_deletes_of_one_name_at_once_keep_both() {
        for folder in [false, true] {
            let s = Arc::new(Scratch::new(if folder { "race-folder" } else { "race-file" }));
            let (one, two) = (s.path("one/shots"), s.path("two/shots"));
            for round in 0..ROUNDS {
                for (dir, what) in [(&one, "one"), (&two, "two")] {
                    fs::create_dir_all(dir.parent().unwrap()).unwrap();
                    if folder {
                        fs::create_dir_all(dir).unwrap();
                        fs::write(dir.join("inside.txt"), what).unwrap();
                    } else {
                        fs::write(dir, what).unwrap();
                    }
                }
                // (Two threads, each saying it is ready and waiting for the
                // go — a deadline on every wait, so a test that can't start or
                // finish says so instead of waiting for ever.)
                let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let mut gos = Vec::new();
                for dir in [one.clone(), two.clone()] {
                    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
                    gos.push(go_tx);
                    let (s, ready_tx, done_tx) = (Arc::clone(&s), ready_tx.clone(), done_tx.clone());
                    std::thread::spawn(move || {
                        ready_tx.send(()).unwrap();
                        go_rx.recv_timeout(WAIT).expect("the go to start a Delete");
                        let r = s.trash_it(&dir);
                        done_tx.send(r).unwrap();
                    });
                }
                for _ in 0..2 {
                    ready_rx.recv_timeout(WAIT).unwrap_or_else(|_| panic!("round {round}: waiting for both Deletes to be ready"));
                }
                for go in gos {
                    go.send(()).unwrap();
                }
                let mut at = Vec::new();
                for _ in 0..2 {
                    match done_rx.recv_timeout(WAIT) {
                        Ok(r) => at.push(r.unwrap_or_else(|e| panic!("round {round}: {e}"))),
                        Err(_) => panic!("round {round}: waiting for both Deletes to finish"),
                    }
                }
                let names = s.names("files");
                assert_eq!(names.len(), 2, "round {round}: {names:?}");
                assert_ne!(names[0], names[1], "round {round}: {names:?}");
                for at in &at {
                    let (origin, _) = trash_origin(at).unwrap();
                    let what = if origin == one {
                        "one"
                    } else if origin == two {
                        "two"
                    } else {
                        panic!("round {round}: its record says {origin:?}")
                    };
                    let held = if folder { fs::read(at.join("inside.txt")).unwrap() } else { fs::read(at).unwrap() };
                    assert_eq!(held, what.as_bytes(), "round {round}: its own contents");
                    // Both back where they were, with what they held.
                    assert_eq!(put_back(at).unwrap(), origin, "round {round}");
                    let back = if folder { fs::read(origin.join("inside.txt")).unwrap() } else { fs::read(&origin).unwrap() };
                    assert_eq!(back, what.as_bytes(), "round {round}");
                }
                assert_eq!(s.names("files"), Vec::<String>::new(), "round {round}");
                assert_eq!(s.names("info"), Vec::<String>::new(), "round {round}");
            }
        }
    }

    /// A Delete held inside its move while another of the same name finishes:
    /// the second takes a place of its own (the first's record is there, its
    /// file not yet), and both are kept, each with its own record and bytes.
    /// (The fault: the second taking the first's place and record, one file
    /// lost for good.)
    #[test]
    fn a_held_delete_leaves_the_next_its_own_place() {
        use std::sync::mpsc;
        let s = Arc::new(Scratch::new("held"));
        let (one, two) = (s.path("one/shots"), s.path("two/shots"));
        for (dir, what) in [(&one, "one"), (&two, "two")] {
            fs::create_dir_all(dir.parent().unwrap()).unwrap();
            fs::write(dir, what).unwrap();
        }
        let (in_it, in_it_rx) = mpsc::channel();
        let (go, go_rx) = mpsc::channel::<()>();
        let (done, done_rx) = mpsc::channel();
        let (s1, one1) = (Arc::clone(&s), one.clone());
        std::thread::spawn(move || {
            let r = move_to_trash_in(
                &s1.trash(),
                &one1,
                "shots",
                &one1,
                || Ok(()),
                |from: &Path, to: &Path| {
                    in_it.send(()).unwrap();
                    go_rx.recv_timeout(WAIT).expect("the go on to its move");
                    rename_new(from, to).map_err(Moved::Nowhere)
                },
            );
            done.send(r).unwrap();
        });
        in_it_rx.recv_timeout(WAIT).expect("the first Delete in its move");
        // (Its record is there; its file is not.)
        assert_eq!(s.names("files"), Vec::<String>::new());
        // (The second Delete on a worker of its own, its answer timed.)
        let (second_tx, second_rx) = mpsc::channel();
        let (s2, two2) = (Arc::clone(&s), two.clone());
        std::thread::spawn(move || {
            let _ = second_tx.send(s2.trash_it(&two2));
        });
        let second = second_rx.recv_timeout(WAIT).expect("the second Delete to finish").expect("the second Delete");
        assert_eq!(second.file_name().unwrap(), "shots 2", "a place of its own");
        go.send(()).unwrap();
        let first = done_rx.recv_timeout(WAIT).expect("the first Delete to finish").expect("the first Delete");
        assert_eq!(first.file_name().unwrap(), "shots");
        for (at, dir) in [(&first, &one), (&second, &two)] {
            assert_eq!(trash_origin(at).unwrap().0, *dir, "its own record");
            assert_eq!(fs::read(at).unwrap(), if dir == &one { b"one" } else { b"two" });
        }
        for (at, dir) in [(&first, &one), (&second, &two)] {
            assert_eq!(put_back(at).unwrap(), *dir);
        }
        assert_eq!(s.names("files"), Vec::<String>::new());
        assert_eq!(s.names("info"), Vec::<String>::new());
    }

    /// One restorer has an item at a time, and none ever takes what has its
    /// place since: while one holds it a second is refused and moves
    /// nothing; and a restorer whose item went and whose place was taken by
    /// something newly deleted leaves that item, and its record, alone.
    /// (Two restorers both read the record; the second moved the newly
    /// deleted item to the first one's origin and removed its record:
    /// BUG-24.)
    #[test]
    fn one_restorer_has_an_item_and_none_takes_its_successor() {
        let s = Scratch::new("claim");
        fs::create_dir_all(s.path("docs")).unwrap();
        let origin = s.path("docs/notes.txt");
        fs::write(&origin, b"first").unwrap();
        let at = s.trash_it(&origin).unwrap();

        let held = claim(&at).unwrap();
        assert_eq!(held.origin(), origin);
        let second = put_back(&at).unwrap_err().to_string();
        assert!(second.contains("is being put back already"), "{second}");
        assert!(at.exists() && !origin.exists(), "the second moved nothing");

        // (The first puts it back by hand, and before it lets go, another
        // "notes.txt" from elsewhere is deleted and takes the place.)
        fs::rename(&at, &origin).unwrap();
        fs::remove_file(s.trash().join("info/notes.txt.trashinfo")).unwrap();
        fs::create_dir_all(s.path("other")).unwrap();
        let newer = s.path("other/notes.txt");
        fs::write(&newer, b"newer").unwrap();
        assert_eq!(s.trash_it(&newer).unwrap(), at, "the place is taken again");
        held.done();
        assert_eq!(s.names("info"), ["notes.txt.trashinfo"], "the newer one's record is its own still");
        assert_eq!(trash_origin(&at).unwrap().0, newer);
        assert_eq!(put_back(&at).unwrap(), newer, "and it goes back where it came from");
        assert_eq!((fs::read(&origin).unwrap(), fs::read(&newer).unwrap()), (b"first".to_vec(), b"newer".to_vec()));
    }

    /// A file made at the origin while an item goes back keeps its name, and
    /// the item gets the next: both are there, and the record is gone. (The
    /// fault: the file the person just made is silently replaced by the Put
    /// Back.)
    #[test]
    fn put_back_never_replaces_what_came_since() {
        let s = Scratch::new("put-back");
        fs::create_dir_all(s.path("docs")).unwrap();
        let origin = s.path("docs/notes.txt");
        fs::write(&origin, b"old").unwrap();
        let at = s.trash_it(&origin).unwrap();
        // (Something new at the origin meanwhile.)
        fs::write(&origin, b"new").unwrap();
        let back = put_back(&at).unwrap();
        assert_eq!(back, s.path("docs/notes 2.txt"));
        assert_eq!(fs::read(&origin).unwrap(), b"new");
        assert_eq!(fs::read(&back).unwrap(), b"old");
        assert_eq!(s.names("info"), Vec::<String>::new(), "its record is gone");
        // A name taken as it moves: the move itself takes the next.
        let from = s.path("from.txt");
        fs::write(&from, b"mine").unwrap();
        let taken = s.path("taken.txt");
        let mut first = true;
        let moved = move_into_free(s.0.path(), "taken.txt", &from, |f: &Path, t: &Path| {
            if first {
                first = false;
                fs::write(&taken, b"theirs").unwrap();
            }
            rename_new(f, t).map_err(Moved::Nowhere)
        })
        .unwrap();
        assert_eq!(moved, s.path("taken 2.txt"));
        assert_eq!(fs::read(&taken).unwrap(), b"theirs");
        assert_eq!(fs::read(&moved).unwrap(), b"mine");
    }

    /// A file that is in the way of a move — put there by something that
    /// doesn't write the record, an older build or another program — is left
    /// alone: the move takes the next name, and the record it reserved in
    /// passing is let go of. (The fault: that file is replaced by the move,
    /// and lost.)
    #[test]
    fn a_place_taken_as_it_moves_goes_to_the_next() {
        let s = Scratch::new("taken");
        let from = s.path("shot.png");
        fs::write(&from, b"mine").unwrap();
        let files = s.trash().join("files");
        fs::create_dir_all(&files).unwrap();
        let mut first = true;
        let at = move_to_trash_in(
            &s.trash(),
            &from,
            "shot.png",
            &from,
            || Ok(()),
            |f: &Path, t: &Path| {
                if first {
                    first = false;
                    fs::write(t, b"theirs").unwrap();
                }
                rename_new(f, t).map_err(Moved::Nowhere)
            },
        )
        .unwrap();
        assert_eq!(at.file_name().unwrap(), "shot 2.png");
        assert_eq!(fs::read(files.join("shot.png")).unwrap(), b"theirs");
        assert_eq!(fs::read(&at).unwrap(), b"mine");
        assert_eq!(s.names("info"), ["shot 2.png.trashinfo"], "the place passed over left no record");
        assert_eq!(s.names("files"), ["shot 2.png", "shot.png"]);
    }

    /// A record another writer has put in our place is never removed: a move
    /// that fails lets go of only the record it made — the same file, with
    /// what it wrote in it, so one of the same length and other bytes is
    /// another's too. (The fault: another entry's record deleted, so that
    /// file can never be restored — Tracker says "there’s no record of where
    /// … came from".)
    #[test]
    fn a_record_replaced_by_another_writer_is_never_removed() {
        let s = Scratch::new("record");
        let from = s.path("notes.txt");
        fs::write(&from, b"mine").unwrap();
        let record = s.trash().join("info/notes.txt.trashinfo");
        let mut first = true;
        let mut theirs = Vec::new();
        let e = move_to_trash_in(
            &s.trash(),
            &from,
            "notes.txt",
            &from,
            || Ok(()),
            |f: &Path, t: &Path| {
                if first {
                    first = false;
                    // (Another writer takes the place: its record over ours, of
                    // the same length, other bytes — so only its text can tell
                    // that it isn't this call's.)
                    let ours = fs::read(&record).unwrap();
                    theirs = ours.clone();
                    let i = theirs.iter().position(|b| *b == b'/').unwrap();
                    theirs[i + 1] = if theirs[i + 1] == b'x' { b'y' } else { b'x' };
                    fs::write(&record, &theirs).unwrap();
                    return Err(Moved::Nowhere(io::Error::other("the disk went away")));
                }
                rename_new(f, t).map_err(Moved::Nowhere)
            },
        )
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Other);
        assert_eq!(fs::read(&record).unwrap(), theirs, "its record is left as it is");
        assert_eq!(fs::read(&from).unwrap(), b"mine", "the file stays where it was");
    }

    /// A Delete that lands while its record goes, or is taken, keeps the item
    /// where it landed and says where: never a reverse move over what another
    /// writer has put at the origin. (The faults: a rollback moving another
    /// writer's payload, and one over a file made at the origin while the item
    /// was away.)
    #[test]
    fn a_delete_that_loses_its_record_keeps_the_item_where_it_is() {
        for taken in [false, true] {
            let s = Scratch::new(if taken { "kept-taken" } else { "kept-emptied" });
            fs::create_dir_all(s.path("docs")).unwrap();
            let from = s.path("docs/notes.txt");
            fs::write(&from, b"mine").unwrap();
            let record = s.trash().join("info/notes.txt.trashinfo");
            let mut first = true;
            let e = move_to_trash_in(
                &s.trash(),
                &from,
                "notes.txt",
                &from,
                || Ok(()),
                |f: &Path, t: &Path| {
                    if first {
                        first = false;
                        if taken {
                            // (Another writer's record, of the same length and other
                            // bytes, put where this call's was.)
                            let mut theirs = fs::read(&record).unwrap();
                            let i = theirs.iter().position(|b| *b == b'/').unwrap();
                            theirs[i + 1] = if theirs[i + 1] == b'x' { b'y' } else { b'x' };
                            fs::write(&record, &theirs).unwrap();
                        } else {
                            // (An Empty Trash: the records swapped away as it moves.)
                            let info = t.parent().and_then(Path::parent).unwrap().join("info");
                            fs::remove_dir_all(&info).unwrap();
                            fs::create_dir_all(&info).unwrap();
                        }
                        let moved = rename_new(f, t).map_err(Moved::Nowhere);
                        // (Something new takes the name it came from.)
                        fs::write(&from, b"new").unwrap();
                        return moved;
                    }
                    rename_new(f, t).map_err(Moved::Nowhere)
                },
            )
            .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Other, "taken: {taken}: {e}");
            // (It is in the Trash, whole, and the error says where.)
            let at = s.trash().join("files/notes.txt");
            assert_eq!(fs::read(&at).unwrap(), b"mine", "taken: {taken}");
            assert!(e.to_string().contains(&at.display().to_string()), "taken: {taken}: {e}");
            assert!(e.to_string().contains("can't be put back from there"), "taken: {taken}: {e}");
            // (Nothing moved back over what came since.)
            assert_eq!(fs::read(&from).unwrap(), b"new", "taken: {taken}");
            assert!(!s.path("docs/notes 2.txt").exists(), "taken: {taken}: no reverse move");
            if taken {
                assert!(record.exists(), "taken: {taken}: another writer's record is left as it is");
            }
        }
    }

    /// Stop is asked inside the place's own search: a Trash whose first names
    /// are taken is stopped before the whole of it is walked. (The fault: with
    /// thousands of occupied names one Delete walks them all before the worker
    /// is asked anything.)
    #[test]
    fn a_stop_is_asked_between_every_place_tried() {
        let s = Scratch::new("stop-in-reserve");
        fs::create_dir_all(s.path("docs")).unwrap();
        let from = s.path("docs/notes.txt");
        fs::write(&from, b"mine").unwrap();
        // (Its name taken in both folders: the search has to go on.)
        fs::create_dir_all(s.trash().join("files")).unwrap();
        fs::write(s.trash().join("files/notes.txt"), b"theirs").unwrap();
        fs::create_dir_all(s.trash().join("info")).unwrap();
        fs::write(s.trash().join("info/notes.txt.trashinfo"), b"[Trash Info]").unwrap();
        let asked = std::cell::Cell::new(0);
        let e = move_to_trash_in(
            &s.trash(),
            &from,
            "notes.txt",
            &from,
            || {
                asked.set(asked.get() + 1);
                if asked.get() >= 2 { Err(io::Error::other("stopped")) } else { Ok(()) }
            },
            |f: &Path, t: &Path| rename_new(f, t).map_err(Moved::Nowhere),
        )
        .unwrap_err();
        assert_eq!(e.to_string(), "stopped");
        assert_eq!(asked.get(), 2, "asked again inside the search, not only once a place");
        assert_eq!(fs::read(&from).unwrap(), b"mine", "nothing moved");
        assert_eq!(s.names("files"), ["notes.txt"], "the Trash as it was");
        assert_eq!(s.names("info"), ["notes.txt.trashinfo"]);
    }

    /// A name too long to fit beside its record (255 bytes is a file name's
    /// most) can be trashed — cut short on a character's edge there — and Put
    /// Back gives it back its own name; and one whose ending alone is too long
    /// for its record is cut whole. (The fault: today such files can't be
    /// trashed at all — writing `NAME.trashinfo` fails with ENAMETOOLONG — and
    /// a shortened name in the Trash must never change the name it goes back
    /// to.)
    #[test]
    fn a_name_too_long_to_trash_today() {
        let s = Scratch::new("long");
        fs::create_dir_all(s.path("docs")).unwrap();
        let most = NAME_MAX - ".trashinfo".len();
        // (255 bytes, the most a name may be, cut where a character is two.)
        let name = format!("a{}.png", "é".repeat(125));
        assert_eq!(name.len(), 255);
        let origin = s.path("docs").join(&name);
        fs::write(&origin, b"long").unwrap();
        let at = s.trash_it(&origin).unwrap();
        let there = at.file_name().unwrap().to_string_lossy().into_owned();
        assert!(there.len() <= most && there.ends_with(".png"), "{there}");
        assert!(there.len() < name.len(), "cut short to fit its record: {there}");
        assert_eq!(s.names("info"), [format!("{there}.trashinfo")]);
        assert_eq!(put_back(&at).unwrap(), origin, "back under its own name");
        assert_eq!(fs::read(&origin).unwrap(), b"long");
        // (An ending alone too long for its record: the name is cut whole.)
        let odd = format!("a.{}", "b".repeat(253));
        assert_eq!(odd.len(), 255);
        let odd_origin = s.path("docs").join(&odd);
        fs::write(&odd_origin, b"odd").unwrap();
        let at = s.trash_it(&odd_origin).unwrap();
        let there = at.file_name().unwrap().to_string_lossy().into_owned();
        assert!(there.len() <= most, "{there}");
        assert_eq!(s.names("info"), [format!("{there}.trashinfo")], "a record of its own");
        assert_eq!(put_back(&at).unwrap(), odd_origin, "back under its own name");
        assert_eq!(fs::read(&odd_origin).unwrap(), b"odd");
        // (An ending that fits, but a stem with no room for its first
        // character: cut whole, and never a name starting with a dot.)
        let accented = format!("é.{}", "b".repeat(243));
        assert_eq!(accented.len(), 246);
        let accented_origin = s.path("docs").join(&accented);
        fs::write(&accented_origin, b"accented").unwrap();
        let at = s.trash_it(&accented_origin).unwrap();
        let there = at.file_name().unwrap().to_string_lossy().into_owned();
        assert!(there.len() <= most, "{there}");
        assert!(!there.starts_with('.'), "a name a person can see: {there}");
        assert_eq!(s.names("info"), [format!("{there}.trashinfo")], "a record of its own");
        assert_eq!(put_back(&at).unwrap(), accented_origin, "back under its own name");
        assert_eq!(fs::read(&accented_origin).unwrap(), b"accented");
        // (Back beside its own name taken: a number that is still a name.)
        let at = s.trash_it(&odd_origin).unwrap();
        fs::write(&odd_origin, b"new").unwrap();
        let back = put_back(&at).unwrap();
        assert_ne!(back, odd_origin);
        assert!(back.file_name().unwrap().to_string_lossy().len() <= NAME_MAX, "{}", back.display());
        assert_eq!(fs::read(&odd_origin).unwrap(), b"new", "what came since is left alone");
        assert_eq!(fs::read(&back).unwrap(), b"odd");
    }

    /// Across file systems: a Trash on this one refuses a file on another —
    /// a rename is the same volume only, as Disk Usage says — the source
    /// where it was and nothing left in the Trash. (The fault: Disk Usage's
    /// refusal turning into a move, or a record left behind.) A caller that
    /// copies across is Tracker's, with progress: its own test.
    #[test]
    fn across_file_systems() {
        let s = Scratch::new("exdev");
        let Some(other) = on_another_volume("trash-", s.0.path()) else { return };
        let from = other.path().join("across.txt");
        fs::write(&from, b"across").unwrap();
        let e = s.trash_it(&from).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EXDEV), "{e}");
        assert_eq!(fs::read(&from).unwrap(), b"across");
        assert_eq!(s.names("files"), Vec::<String>::new());
        assert_eq!(s.names("info"), Vec::<String>::new(), "no record left behind");
    }

    /// A name is a name, not a path: one with a "/" in it (or none at all) is
    /// refused before anything is made anywhere. (The fault: a place made
    /// outside the Trash, the item moved out of it.)
    #[test]
    fn a_name_is_not_a_path() {
        let s = Scratch::new("component");
        let from = s.path("notes.txt");
        fs::write(&from, b"x").unwrap();
        for name in ["../outside", "a/b", "", ".", ".."] {
            let e = move_to_trash_in(&s.trash(), &from, name, &from, || Ok(()), |f: &Path, t: &Path| rename_new(f, t).map_err(Moved::Nowhere)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{name}: {e}");
        }
        assert_eq!(fs::read(&from).unwrap(), b"x", "the file is where it was");
        assert!(!s.trash().join("outside").exists() && !s.trash().join("a").exists(), "nothing made outside the Trash's folders");
    }

    /// A record that isn't one is refused at once, never waited on (a pipe put
    /// in its place waits for a writer for ever) and never read past what one
    /// can be. (The fault: a Delete or a Restore hanging on a pipe where the
    /// record should be, with Stop unable to wake it.)
    #[test]
    fn a_record_that_is_not_one_is_refused() {
        use std::os::unix::ffi::OsStrExt as _;
        let s = Scratch::new("record-edge");
        let (files, info) = (s.trash().join("files"), s.trash().join("info"));
        fs::create_dir_all(&files).unwrap();
        fs::create_dir_all(&info).unwrap();
        let item = files.join("notes.txt");
        fs::write(&item, b"x").unwrap();
        // (A pipe where the record should be.)
        let fifo = info.join("notes.txt.trashinfo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "a pipe made");
        let (tx, rx) = std::sync::mpsc::channel();
        let (moved, fifo_path) = (item.clone(), fifo.clone());
        std::thread::spawn(move || {
            let _ = tx.send(trash_origin(&moved).is_err());
        });
        match rx.recv_timeout(WAIT) {
            Ok(refused) => assert!(refused, "a pipe is not a record"),
            Err(_) => panic!("reading a pipe's record didn't come back within {WAIT:?}"),
        }
        // (A record padded just under the limit is read; over it, it is refused
        // for its size — it is otherwise a record, with its Path= where it goes.)
        fs::remove_file(&fifo_path).unwrap();
        let record = |n: usize| format!("[Trash Info]\nPath=/{}\nDeletionDate=2026-11-30T10:00:00\n", "x".repeat(n));
        fs::write(&fifo_path, record(RECORD_MAX as usize - 100)).unwrap();
        assert!(trash_origin(&item).is_ok(), "a record just under the limit is read");
        fs::write(&fifo_path, record(RECORD_MAX as usize)).unwrap();
        assert!(trash_origin(&item).is_err(), "a record over the limit is refused");
    }

    #[test]
    fn trashinfo_paths_are_escaped() {
        assert_eq!(percent_encode(Path::new("/home/a b&c.txt")), "/home/a%20b%26c.txt");
        assert_eq!(percent_encode(Path::new("/tmp/é")), "/tmp/%C3%A9");
        assert_eq!(percent_decode("/home/a%20b%26c.txt"), b"/home/a b&c.txt");
        assert_eq!(percent_decode("/tmp/%C3%A9%"), "/tmp/é%".as_bytes());
    }
}
