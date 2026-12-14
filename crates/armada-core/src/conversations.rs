//! Which conversation is an agent's (ARMADA-HOST-17). A conversation is an agent's when its
//! run says so, never because it is the newest in the account's folder: an account's agents,
//! and the person's own sessions beside them, keep their conversations in the same folders,
//! and the newest there was another's (an Antigravity agent was recorded with the run's
//! before it, twice, 2026-12-08; resumed, it would have gone on with that one).
//!
//! Claude Code is told its id at a fresh start (`--session-id`) and says it by its hook:
//! nothing is looked for. Codex and Antigravity are told nothing, and no hook of theirs can
//! be given for one start without the account's files (Codex asks to trust hooks in its own
//! config). A conversation of theirs is the run's only when all of these hold ([`find`],
//! asked in a run's first moments and at each turn's end, until it is known):
//! - it was made since the run started: its birth, not its last change (Antigravity opens
//!   its most recent other conversation to write as it starts);
//! - its own record names the agent's folder;
//! - a process of the agent's own holds it: Antigravity's conversation lock,
//!   `presence/ID.lock`, held the whole run; Codex's rollout, which it writes to the end.
//!   (Antigravity's database being open proves nothing: it opens another's as it starts.)
//! - it is a session's own, not a thread under one (Codex: its `id` is its `session_id`);
//! - no other conversation does all of that too.
//!
//! Where these don't single one out, none is recorded and the daemon says so ([`Finding`]):
//! known, never guessed. A fresh Pi run can be given a session ID. Its header
//! proves that the exact ID belongs to its working folder.
//!
//! A conversation to be resumed is checked as the agent's own ([`owner`]): by the folder its
//! record names, and Claude Code's by the project folder it is kept under (its lines' `cwd`
//! follows the shell, not the session).
//!
//! Nothing here changes a harness's files, their times, or what is beside them: Antigravity's
//! SQLite databases are read from copies in the daemon's own folder, private to it
//! ([`read_agy_db`]), and files are opened without moving their access time where the daemon
//! may. (A folder listed has its access time moved, by any reader.)

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use olo_armada_proto::{CliKind, new_id};

/// Where an agent's harness keeps its conversations, and where the daemon reads its copies.
#[derive(Clone, Debug)]
pub struct Store {
    /// The agent's `HOME`: the account's.
    pub home: PathBuf,
    /// Codex's own home: the agent's `CODEX_HOME` where its manifest gives one, as Codex takes
    /// it (a relative one from the agent's folder), else `HOME/.codex`.
    pub codex: PathBuf,
    claude: Option<PathBuf>,
    pi: Vec<PathBuf>,
    /// A folder of the daemon's own, for the copies it reads.
    pub scratch: PathBuf,
}

impl Store {
    pub fn of(home: &Path, cwd: &str, env: &BTreeMap<String, String>, scratch: &Path) -> Store {
        let codex = match env.get("CODEX_HOME").filter(|v| !v.is_empty()) {
            Some(given) => Path::new(cwd).join(given),
            None => home.join(".codex"),
        };
        let given = |key: &str| env.get(key).filter(|value| !value.is_empty()).map(|value| Path::new(cwd).join(value));
        let pi = [
            given("PI_CODING_AGENT_SESSION_DIR"),
            given("PI_CODING_AGENT_DIR").map(|dir| dir.join("sessions")),
            Some(home.join(".pi/agent/sessions")),
            Some(home.join(".pi/sessions")),
        ]
        .into_iter().flatten().collect();
        Store { home: home.to_path_buf(), codex, claude: None, pi, scratch: scratch.to_path_buf() }
    }

    /// Use only the roots the daemon actually passed to this run. A
    /// manifest's HOME alone never changes an older transcript's path.
    pub(crate) fn managed(&mut self, cli: CliKind, root: &Path) {
        match cli {
            CliKind::Codex => self.codex = root.to_owned(),
            CliKind::Claude => self.claude = Some(root.to_owned()),
            CliKind::Antigravity => self.home = root.to_owned(),
            _ => {}
        }
    }

    pub(crate) fn claude_projects(&self) -> PathBuf {
        match &self.claude {
            Some(dir) => dir.join("projects"),
            None => self.home.join(".claude/projects"),
        }
    }

    pub(crate) fn claude_transcript(&self, cwd: &str, id: &str) -> PathBuf {
        self.claude_projects().join(crate::harness::claude_project_key(cwd)).join(format!("{id}.jsonl"))
    }

    pub fn codex_sessions(&self) -> PathBuf {
        self.codex.join("sessions")
    }

    pub fn agy(&self) -> PathBuf {
        self.home.join(".gemini/antigravity-cli")
    }

    pub fn agy_db(&self, id: &str) -> PathBuf {
        self.agy().join("conversations").join(format!("{id}.db"))
    }

    pub fn agy_log(&self, id: &str) -> PathBuf {
        self.agy().join("brain").join(id).join(".system_generated/logs/transcript.jsonl")
    }
}

/// The files a run's processes hold open, by device and inode.
#[derive(Debug, Default)]
pub struct Held(HashSet<(u64, u64)>);

impl Held {
    /// What `pids` hold open, as `/proc` says. (A process gone meanwhile holds nothing.)
    pub fn of(pids: &[u32]) -> Held {
        let mut held = HashSet::new();
        for pid in pids {
            let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
            for fd in fds.flatten() {
                // (The file it leads to, by its device and inode: the same file however
                // the process named it.)
                if let Ok(m) = fs::metadata(fd.path())
                    && m.is_file()
                {
                    held.insert((m.dev(), m.ino()));
                }
            }
        }
        Held(held)
    }

    pub fn holds(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| self.0.contains(&(m.dev(), m.ino())))
    }
}

/// What a look found of a run's conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The run's, sure: its id.
    Known(String),
    /// Nothing sure yet: none made, or none of what was made is sure. (Said once a prompted
    /// turn has ended so.)
    NotYet,
    /// More than one would do, by these ids: none is taken, and that is said.
    Several(Vec<String>),
    /// None can be told apart here, and why: the file system its harness keeps them on gives
    /// no time of making, so nothing is known to be made since the run started.
    Unknowable(String),
}

/// A conversation made since the run started, and the files whose holding says it is the run's.
struct Candidate {
    id: String,
    record: PathBuf,
    holders: Vec<PathBuf>,
}

/// The run's conversation for an agent of `cli` working in `cwd`, started at `spawned`, its
/// processes holding `held`: only what all of the module's conditions say.
pub fn find(cli: CliKind, store: &Store, cwd: &str, spawned: SystemTime, held: &Held) -> Finding {
    let candidates = match cli {
        CliKind::Codex => codex_candidates(store, spawned),
        CliKind::Antigravity => agy_candidates(store, spawned),
        // (Told: Claude Code. Not read: Pi. Nothing to find: a command.)
        CliKind::Claude | CliKind::Pi | CliKind::Command => return Finding::NotYet,
    };
    let candidates = match candidates {
        Ok(candidates) => candidates,
        Err(why) => return Finding::Unknowable(why),
    };
    let mut sure: Vec<String> = candidates
        .into_iter()
        .filter(|c| c.holders.iter().any(|p| held.holds(p)))
        .filter(|c| matches!(names(cli, store, &c.record), Names::Folders(folders) if folders.iter().any(|f| same_folder(f, Path::new(cwd)))))
        .map(|c| c.id)
        .collect();
    sure.sort();
    sure.dedup();
    match sure.len() {
        0 => Finding::NotYet,
        1 => Finding::Known(sure.remove(0)),
        _ => Finding::Several(sure),
    }
}

/// Whose a recorded conversation is, by its own record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    /// It names the agent's folder.
    Its,
    /// It names other folders, never the agent's (every one it names, in its order):
    /// another's, or the agent's before its folder was changed.
    Another { record: PathBuf, folders: Vec<PathBuf> },
    /// It couldn't be checked: why, in words (its record, where there is one).
    Unknown { record: Option<PathBuf>, why: String },
}

/// Whose `conversation_id` is, for an agent of `cli` in `cwd`, by the record its harness keeps.
pub fn owner(cli: CliKind, store: &Store, cwd: &str, conversation_id: &str) -> Owner {
    let record = match cli {
        // (Claude Code's is its folder's by where Claude Code keeps it, its folder's project,
        // whatever its lines say: each line's `cwd` follows the shell, not the session, and a
        // file begun while the shell stood elsewhere (after `/clear`, or the new file a
        // conversation carried on is given) names that folder first. Found under another
        // project alone, it is that one's.)
        CliKind::Claude => {
            let projects = store.claude_projects();
            let file = format!("{conversation_id}.jsonl");
            if projects.join(crate::harness::claude_project_key(cwd)).join(&file).is_file() {
                return Owner::Its;
            }
            let Some(other) = claude_anywhere(store, conversation_id) else {
                return Owner::Unknown { record: None, why: "its harness has no record of it here".into() };
            };
            // (That project's folder: as a line of its own names it, where one does, else
            // Claude Code's folder for it.)
            let project = other.parent().map(Path::to_path_buf).unwrap_or_default();
            let key = project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let folder = json_lines(&other, 200)
                .iter()
                .filter_map(|v| v.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from))
                .find(|f| crate::harness::claude_project_key(&f.to_string_lossy()) == key)
                .unwrap_or(project);
            return Owner::Another { record: other, folders: vec![folder] };
        }
        CliKind::Codex => crate::harness::find_file_containing(&store.codex_sessions(), conversation_id, "jsonl"),
        CliKind::Antigravity => Some(store.agy_db(conversation_id)).filter(|p| p.is_file()),
        CliKind::Pi => pi_record(store, conversation_id),
        CliKind::Command => return Owner::Its,
    };
    let Some(record) = record else {
        return Owner::Unknown { record: None, why: "its harness has no record of it here".into() };
    };
    match names(cli, store, &record) {
        Names::Folders(folders) if folders.iter().any(|f| same_folder(f, Path::new(cwd))) => Owner::Its,
        Names::Folders(folders) => Owner::Another { folders, record },
        Names::Nothing(why) => Owner::Unknown { record: Some(record), why },
    }
}

/// What a conversation's own record says of its folder.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Names {
    /// The folders it names (at least one).
    Folders(Vec<PathBuf>),
    /// None, or it couldn't be read: why, in words.
    Nothing(String),
}

fn names(cli: CliKind, store: &Store, record: &Path) -> Names {
    let folders = match cli {
        // (Its first line, `session_meta`: the session's id and folder.)
        CliKind::Codex => json_lines(record, 1)
            .first()
            .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("session_meta"))
            .and_then(|v| v.pointer("/payload/cwd").and_then(|c| c.as_str()))
            .map(PathBuf::from)
            .into_iter()
            .collect(),
        CliKind::Antigravity => match read_agy_db(record, &store.scratch, |c| c.query_row("SELECT data FROM trajectory_metadata_blob WHERE id = 'main'", [], |r| r.get::<_, Vec<u8>>(0))) {
            Ok(blob) => {
                let mut uris = Vec::new();
                file_uris(&blob, &mut uris, 0);
                // (Each once, in its order: its workspace's folders are named twice over, and
                // an agent started with `--add-dir` has its record name the added folder
                // first, its own after it. Its own among them is what counts, wherever it
                // stands.)
                let mut seen = HashSet::new();
                uris.iter().filter_map(|u| uri_path(u)).filter(|f| seen.insert(f.clone())).collect()
            }
            Err(why) => return Names::Nothing(format!("its database couldn’t be read ({why})")),
        },
        CliKind::Pi => pi_header(record).map(|(_, folder)| folder).into_iter().collect(),
        // (Claude Code's is told by where it is kept: `owner`.)
        CliKind::Claude | CliKind::Command => Vec::new(),
    };
    if folders.is_empty() { Names::Nothing("its record names no folder".into()) } else { Names::Folders(folders) }
}

/// Pi stores sessions directly in a configured directory, or under one
/// directory for each working folder. The header must give the exact ID.
pub(super) fn pi_record(store: &Store, id: &str) -> Option<PathBuf> {
    for root in &store.pi {
        let Ok(entries) = fs::read_dir(root) else { continue };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_file() && pi_filename(&entry.path(), id) {
                return Some(entry.path());
            }
            if file_type.is_dir() && let Ok(children) = fs::read_dir(entry.path()) {
                for child in children.flatten() {
                    if child.file_type().is_ok_and(|kind| kind.is_file()) && pi_filename(&child.path(), id) {
                        return Some(child.path());
                    }
                }
            }
        }
    }
    None
}

fn pi_filename(path: &Path, id: &str) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
        && path.file_stem().and_then(|name| name.to_str()).is_some_and(|name| name.rsplit_once('_').is_some_and(|(_, suffix)| suffix == id))
        && pi_header(path).is_some_and(|(actual, _)| actual == id)
}

fn pi_header(path: &Path) -> Option<(String, PathBuf)> {
    use std::io::Read as _;
    let mut header = String::new();
    BufReader::new(open_quietly(path).ok()?).take(8192).read_line(&mut header).ok()?;
    let record: serde_json::Value = serde_json::from_str(&header).ok()?;
    if record["type"].as_str()? != "session" {
        return None;
    }
    Some((record["id"].as_str()?.to_owned(), PathBuf::from(record["cwd"].as_str()?)))
}

/// The same folder: as written, or once links are followed where both are there.
fn same_folder(a: &Path, b: &Path) -> bool {
    let trim = |p: &Path| PathBuf::from(p.to_string_lossy().trim_end_matches('/'));
    trim(a) == trim(b) || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// When process `pid` began, on the wall clock: its start in `/proc/PID/stat` (ticks since
/// boot, 10 ms), on the boot's clock, which counts a sleep as the wall clock does. For a run
/// taken up from an earlier daemon, which kept its start to itself (the start a hand-over
/// carries is on the monotonic clock, which stops while the computer sleeps). None where it
/// can't be read: it has ended.
pub fn process_began(pid: u32) -> Option<SystemTime> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // (Field 22, `starttime`; the fields after the program's name begin at field 3.)
    let ticks: u64 = stat.get(stat.rfind(')')? + 2..)?.split_whitespace().nth(19)?.parse().ok()?;
    // SAFETY: sysconf asks for a number; clock_gettime writes into a timespec of ours.
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|n| *n > 0)?;
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
        return None;
    }
    let since_boot = std::time::Duration::new(u64::try_from(now.tv_sec).ok()?, u32::try_from(now.tv_nsec).ok()?);
    let began_after_boot = std::time::Duration::from_nanos(ticks.saturating_mul(1_000_000_000) / per_second);
    SystemTime::now().checked_sub(since_boot.checked_sub(began_after_boot)?)
}

/// Whether `path` was made at `since` or after: `Err` where its file system gives no time of
/// making, and nothing can be told made since anything; a file gone meanwhile wasn't made
/// since. Asked of the kernel ([`crate::temp::made_at`]): a static build's
/// `Metadata::created()` says none on every file system.
fn born_since(path: &Path, since: SystemTime, harness: &str) -> Result<bool, String> {
    match crate::temp::made_at(path) {
        Some(at) => Ok(at >= since),
        None if fs::metadata(path).is_err() => Ok(false),
        None => Err(format!("the file system {harness} keeps its conversations on gives no time a file was made")),
    }
}

/// The folders under `dir` changed at `since` or after: a file made in one changes it.
fn changed_since(dir: &Path, since: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().map(|e| e.path()).filter(|p| fs::metadata(p).is_ok_and(|m| m.is_dir() && m.modified().is_ok_and(|at| at >= since))).collect()
}

fn codex_candidates(store: &Store, spawned: SystemTime) -> Result<Vec<Candidate>, String> {
    // (Only the day folders written since the run started (`sessions/YYYY/MM/DD`, a file
    // made in one changing it): not every rollout of the account, a look at a time. Its
    // year and month folders change only when a day or month is begun, so all are listed.)
    let sessions = store.codex_sessions();
    let mut files = Vec::new();
    for year in fs::read_dir(&sessions).into_iter().flatten().flatten().map(|e| e.path()) {
        for month in fs::read_dir(&year).into_iter().flatten().flatten().map(|e| e.path()) {
            for day in changed_since(&month, spawned) {
                files.extend(fs::read_dir(&day).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|x| x.to_str()) == Some("jsonl")));
            }
        }
    }
    let mut made = Vec::new();
    for p in files {
        if born_since(&p, spawned, "Codex")? {
            made.push(p);
        }
    }
    Ok(made
        .into_iter()
        .filter_map(|p| {
            // (Its id is its record's own; the file's name ends in it. A thread under a session,
            // where Codex makes one, names the session's id beside its own: not the run's. On
            // this host's rollouts, 2026-12-08, every one a session's own, `id` = `session_id`.)
            let meta = json_lines(&p, 1).into_iter().next()?;
            let id = meta.pointer("/payload/id").and_then(|i| i.as_str())?.to_owned();
            if meta.pointer("/payload/session_id").and_then(|i| i.as_str()).is_some_and(|session| session != id) {
                return None;
            }
            Some(Candidate { id, record: p.clone(), holders: vec![p] })
        })
        .collect())
}

fn agy_candidates(store: &Store, spawned: SystemTime) -> Result<Vec<Candidate>, String> {
    let Ok(entries) = fs::read_dir(store.agy().join("conversations")) else { return Ok(Vec::new()) };
    let mut made = Vec::new();
    for p in entries.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|x| x.to_str()) == Some("db")) {
        if born_since(&p, spawned, "Antigravity")? {
            made.push(p);
        }
    }
    Ok(made
        .into_iter()
        .filter_map(|p| {
            let id = p.file_stem()?.to_str()?.to_owned();
            // (Its lock alone: its database open proves nothing, Antigravity opening another's
            // as it starts.)
            let holders = vec![store.agy().join("presence").join(format!("{id}.lock"))];
            Some(Candidate { id, record: p, holders })
        })
        .collect())
}

fn claude_anywhere(store: &Store, conversation_id: &str) -> Option<PathBuf> {
    let name = format!("{conversation_id}.jsonl");
    fs::read_dir(store.claude_projects()).ok()?.flatten().map(|d| d.path().join(&name)).find(|p| p.is_file())
}

/// A file opened to read without moving its access time where the daemon may (its own), and
/// plainly where it may not.
pub(crate) fn open_quietly(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new().read(true).custom_flags(libc::O_NOATIME).open(path).or_else(|_| fs::File::open(path))
}

/// The first `most` lines of `path` that are JSON objects.
fn json_lines(path: &Path, most: usize) -> Vec<serde_json::Value> {
    let Ok(file) = open_quietly(path) else { return Vec::new() };
    BufReader::new(file).lines().take(most).map_while(Result::ok).filter_map(|l| serde_json::from_str::<serde_json::Value>(&l).ok()).filter(|v| v.is_object()).collect()
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// A file's length, change time and inode: what says it changed.
fn stamp(path: &Path) -> Option<(u64, i64, i64, u64)> {
    fs::metadata(path).ok().map(|m| (m.len(), m.mtime(), m.mtime_nsec(), m.ino()))
}

/// What `read` says of an Antigravity database, read from a copy: the `.db` and its `-wal`
/// copied into a folder of the daemon's own under `scratch`, opened there and removed after.
/// Read where it is, a database nobody had open got a `-wal` and a `-shm` beside it, and
/// one a crash left its `-shm` moved (2026-12-08); a read-write open, as this was before,
/// wrote its `-wal` into it and moved the very time a conversation was chosen by. A copy
/// that changed as it was made isn't read: a look later reads it again.
///
/// The copies are the daemon's alone (its `reads` folder 0700, each copy 0600, as Antigravity
/// keeps its own): under a home other accounts may enter, a conversation was readable by all
/// of them while its copy stood. One an earlier daemon left, ending mid-read, goes at the next
/// read once nothing of it has changed for a minute.
pub(crate) fn read_agy_db<T>(db: &Path, scratch: &Path, read: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>) -> Result<T, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let wal = sidecar(db, "-wal");
    let before = (stamp(db).ok_or("it isn’t there")?, stamp(&wal));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(scratch).map_err(|e| e.to_string())?;
    fs::set_permissions(scratch, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    sweep_left_reads(scratch);
    let dir = scratch.join(format!("read-{}", new_id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| e.to_string())?;
    let read = || -> Result<T, String> {
        let copy = |from: &Path, to: &Path| -> Result<(), String> {
            let mut src = open_quietly(from).map_err(|e| e.to_string())?;
            let mut dst = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to).map_err(|e| e.to_string())?;
            std::io::copy(&mut src, &mut dst).map(|_| ()).map_err(|e| e.to_string())
        };
        copy(db, &dir.join("c.db"))?;
        if before.1.is_some() {
            copy(&wal, &dir.join("c.db-wal"))?;
        }
        if (stamp(db), stamp(&wal)) != (Some(before.0), before.1) {
            return Err("it changed as it was copied".into());
        }
        let conn = rusqlite::Connection::open(dir.join("c.db")).map_err(|e| e.to_string())?;
        read(&conn).map_err(|e| e.to_string())
    };
    let said = read();
    let _ = fs::remove_dir_all(&dir);
    said
}

/// The copies under `scratch` an earlier read left (a daemon that ended mid-read), removed
/// where nothing of them changed in the last minute: a read under way writes its copy.
fn sweep_left_reads(scratch: &Path) {
    let Ok(entries) = fs::read_dir(scratch) else { return };
    let stale = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= std::time::Duration::from_secs(60)));
    for dir in entries.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("read-"))) {
        let inside: Vec<PathBuf> = fs::read_dir(&dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        if stale(&dir) && inside.iter().all(|p| stale(p)) {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

/// The first `most` lines of `path`, each a JSON object, each read no further than `cap`
/// bytes (a longer one is passed over, unread past that): what a record says of itself at
/// its head, whatever its size.
pub(crate) fn head_objects(path: &Path, most: usize, cap: usize) -> Vec<serde_json::Value> {
    use std::io::Read;
    let Ok(file) = open_quietly(path) else { return Vec::new() };
    let mut reader = BufReader::new(file);
    let mut out = Vec::new();
    for _ in 0..most {
        let mut line = Vec::new();
        let read = (&mut reader).take(cap as u64).read_until(b'\n', &mut line);
        match read {
            Ok(0) | Err(_) => break,
            Ok(_) if line.last() != Some(&b'\n') && line.len() >= cap => {
                // (Too long: the rest of it passed over, in pieces, never kept.)
                let mut rest = Vec::new();
                loop {
                    rest.clear();
                    match (&mut reader).take(cap as u64).read_until(b'\n', &mut rest) {
                        Ok(0) | Err(_) => return out,
                        Ok(_) if rest.last() == Some(&b'\n') => break,
                        Ok(_) => {}
                    }
                }
            }
            Ok(_) => {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line)
                    && v.is_object()
                {
                    out.push(v);
                }
            }
        }
    }
    out
}

/// What Claude Code's record of a conversation says it was begun from: its `derived-from`
/// entry, at its head (`{"type":"derived-from","sessions":[{"id":…,"via":"clear"}]}`, as
/// 2.1.339 writes it for a `/clear` and a nested `claude`), as (the id, how). None where it
/// says none, or isn't there.
pub fn claude_derived_from(transcript: &Path) -> Option<(String, String)> {
    head_objects(transcript, 8, 64 << 10).into_iter().find(|v| v.get("type").and_then(|t| t.as_str()) == Some("derived-from")).and_then(|v| {
        let first = v.get("sessions")?.as_array()?.first()?.clone();
        Some((first.get("id")?.as_str()?.to_owned(), first.get("via").and_then(|w| w.as_str()).unwrap_or_default().to_owned()))
    })
}

/// The conversation Claude Code's record at `transcript` says it is a copy of (a `/branch`'s
/// or a `/fork`'s: each of its lines carries `forkedFrom`, 2.1.339, run 1208-190541), read at
/// its head alone.
pub fn claude_forked_from(transcript: &Path) -> Option<String> {
    head_objects(transcript, 8, 64 << 10).into_iter().find_map(|v| v.pointer("/forkedFrom/sessionId").and_then(|s| s.as_str()).map(str::to_owned))
}

/// The conversations `pids` hold open of an agent of `cli` in `cwd`, by their ids: Codex's
/// rollouts under its sessions folder that are a session's own (not a thread under one)
/// and name its folder; Antigravity's by its conversation's lock. What a run is in now, as
/// its own processes say it (Codex's `/new` opens another and keeps the one it left open
/// too: `held_at_turn_end` tells them apart). Nothing for a
/// harness with a word of its own (Claude Code) or none read (Pi).
pub fn held_now(cli: CliKind, store: &Store, cwd: &str, pids: &[u32]) -> Vec<String> {
    let mut ids = Vec::new();
    for path in held_paths(pids) {
        let id = match cli {
            CliKind::Codex if path.starts_with(store.codex_sessions()) && path.extension().is_some_and(|x| x == "jsonl") => {
                let Some(meta) = json_lines(&path, 1).into_iter().next() else { continue };
                let Some(id) = meta.pointer("/payload/id").and_then(|i| i.as_str()).map(str::to_owned) else { continue };
                if meta.pointer("/payload/session_id").and_then(|i| i.as_str()).is_some_and(|session| session != id) {
                    continue;
                }
                if !matches!(names(cli, store, &path), Names::Folders(folders) if folders.iter().any(|f| same_folder(f, Path::new(cwd)))) {
                    continue;
                }
                id
            }
            CliKind::Antigravity if path.parent() == Some(store.agy().join("presence").as_path()) && path.extension().is_some_and(|x| x == "lock") => {
                let Some(id) = path.file_stem().and_then(|n| n.to_str()).map(str::to_owned) else { continue };
                if owner(cli, store, cwd, &id) != Owner::Its {
                    continue;
                }
                id
            }
            _ => continue,
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.sort();
    ids
}

/// The files `pids` hold open, by the paths `/proc` gives them.
fn held_paths(pids: &[u32]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for pid in pids {
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            if let Ok(to) = fs::read_link(fd.path())
                && to.is_absolute()
                && !out.contains(&to)
            {
                out.push(to);
            }
        }
    }
    out
}

/// Every `file://` string in a protocol buffer's bytes, at any depth: where Antigravity's
/// conversation keeps its workspace (`trajectory_metadata_blob`, length-prefixed strings).
fn file_uris(bytes: &[u8], out: &mut Vec<String>, depth: usize) {
    let mut at = 0;
    let varint = |at: &mut usize| -> Option<u64> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *bytes.get(*at)?;
            *at += 1;
            n |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(n);
            }
        }
        None
    };
    while at < bytes.len() {
        let Some(key) = varint(&mut at) else { return };
        match key & 7 {
            0 => {
                if varint(&mut at).is_none() {
                    return;
                }
            }
            1 => at += 8,
            5 => at += 4,
            2 => {
                let Some(len) = varint(&mut at).and_then(|n| usize::try_from(n).ok()) else { return };
                let Some(value) = at.checked_add(len).and_then(|end| bytes.get(at..end)) else { return };
                at += len;
                if value.starts_with(b"file://") {
                    if let Ok(s) = std::str::from_utf8(value) {
                        out.push(s.to_owned());
                    }
                } else if depth < 8 {
                    file_uris(value, out, depth + 1);
                }
            }
            _ => return,
        }
    }
}

/// The path of a `file://` URI, its escapes undone.
fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // (No host, or this one's.)
    let path = if rest.starts_with('/') { rest } else { &rest[rest.find('/')?..] };
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = path.get(i + 1..i + 3)
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let path = PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(out));
    Some(PathBuf::from(path.to_string_lossy().trim_end_matches('/')))
}

impl Store {
    /// SessionStart can precede Claude's first transcript write. A hook
    /// supplies the ID, but only a complete row in this project proves it.
    pub(crate) fn claude_recorded(&self, cwd: &str, id: &str, reported: &str) -> bool {
        use std::io::Read as _;
        if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        let path = self.claude_transcript(cwd, id);
        if path != Path::new(reported) {
            return false;
        }
        let Ok(file) = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path) else { return false };
        let Ok(before) = file.metadata() else { return false };
        if !before.is_file() || before.len() == 0 {
            return false;
        }
        let mut found = false;
        let mut input = BufReader::new(file.take(1 << 20));
        let mut line = Vec::new();
        while let Ok(n) = input.read_until(b'\n', &mut line) {
            if n == 0 || !line.ends_with(b"\n") {
                break;
            }
            let Ok(row) = serde_json::from_slice::<serde_json::Value>(&line) else { return false };
            if let Some(session) = row.get("sessionId") {
                if session.as_str() != Some(id) {
                    return false;
                }
                found = true;
            }
            line.clear();
        }
        found && fs::symlink_metadata(path).is_ok_and(|now| {
            now.is_file() && now.dev() == before.dev() && now.ino() == before.ino() && now.len() >= before.len()
        })
    }
}

pub(crate) fn managed_record(cli: CliKind, store: &Store, cwd: &str, id: &str) -> bool {
    if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return false;
    }
    if cli == CliKind::Claude {
        return store.claude_transcript(cwd, id).to_str().is_some_and(|p| store.claude_recorded(cwd, id, p));
    }
    if cli == CliKind::Antigravity {
        return owner(cli, store, cwd, id) == Owner::Its && !json_lines(&store.agy_log(id), 1).is_empty();
    }
    if cli != CliKind::Codex {
        return false;
    }
    // Codex dates each rollout. An ID in an older filename or a second
    // copy cannot pick the conversation for a new run.
    let suffix = format!("-{id}.jsonl");
    let mut dirs = vec![store.codex_sessions()];
    let mut found = false;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else { return false };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let Ok(kind) = entry.file_type() else { return false };
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if entry.file_name().as_encoded_bytes().ends_with(suffix.as_bytes()) {
                if found || !kind.is_file() {
                    return false;
                }
                let rows = json_lines(&entry.path(), 1);
                let Some(row) = rows.first() else { return false };
                if row["type"] != "session_meta" || row["payload"]["id"] != id
                    || row.pointer("/payload/session_id").is_some_and(|other| other != id)
                    || !row.pointer("/payload/cwd").and_then(|v| v.as_str()).is_some_and(|path| same_folder(Path::new(path), Path::new(cwd)))
                {
                    return false;
                }
                found = true;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The Codex conversation a run is in is the one its processes hold open: a session's own
    /// rollout naming its folder. A thread under it (a subagent's), another folder's, and one
    /// of its folder's not held are not it, so Codex's `/new` is followed to its new
    /// conversation and never to one of those.
    #[test]
    fn a_run_is_in_the_codex_conversation_it_holds_open() {
        let base = crate::engine::tests::short_test_dir("ht");
        let cwd = base.join("work");
        fs::create_dir_all(&cwd).unwrap();
        let folder = cwd.to_string_lossy().into_owned();
        let store = Store::of(&base.join("home"), &folder, &Default::default(), &base.join("reads"));
        let day = store.codex_sessions().join("2026/12/08");
        fs::create_dir_all(&day).unwrap();
        let rollout = |id: &str, session: &str, of: &Path| {
            let path = day.join(format!("rollout-2026-12-08T18-00-00-{id}.jsonl"));
            fs::write(&path, format!("{}\n", serde_json::json!({ "type": "session_meta", "payload": { "id": id, "session_id": session, "cwd": of } }))).unwrap();
            path
        };
        let own = rollout("0a0a0a0a-0000-4000-8000-000000000001", "0a0a0a0a-0000-4000-8000-000000000001", &cwd);
        let thread = rollout("0b0b0b0b-0000-4000-8000-000000000002", "0a0a0a0a-0000-4000-8000-000000000001", &cwd);
        let other = rollout("0c0c0c0c-0000-4000-8000-000000000003", "0c0c0c0c-0000-4000-8000-000000000003", &base.join("elsewhere"));
        rollout("0d0d0d0d-0000-4000-8000-000000000004", "0d0d0d0d-0000-4000-8000-000000000004", &cwd);
        let open: Vec<fs::File> = [&own, &thread, &other].into_iter().map(|p| fs::File::open(p).unwrap()).collect();
        assert_eq!(held_now(CliKind::Codex, &store, &folder, &[std::process::id()]), ["0a0a0a0a-0000-4000-8000-000000000001"]);
        drop(open);
        assert!(held_now(CliKind::Codex, &store, &folder, &[std::process::id()]).is_empty());
    }

    /// A protocol buffer's length-delimited field, as Antigravity's metadata keeps strings
    /// and the messages around them: its length a varint, 7 bits a byte, so a path in a
    /// temporary folder of any length fits (one byte held 127, and a TMPDIR of 50 bytes
    /// made the URIs longer).
    fn field(number: u8, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![(number << 3) | 2];
        let mut len = bytes.len();
        while len >= 0x80 {
            out.push((len & 0x7f) as u8 | 0x80);
            len >>= 7;
        }
        out.push(len as u8);
        out.extend_from_slice(bytes);
        out
    }

    /// Antigravity's conversation `id` whose workspace is `folders`, made under `agy` as a
    /// harness that crashed leaves it: its pages in its `-wal` alone, never checkpointed. Its
    /// metadata as Antigravity 1.5.26 keeps it (read from a copy of a real record, started
    /// with `--add-dir`, 2026-12-08): each folder as field 1 of a field 1, then each again as
    /// a field 7, in the same order.
    fn agy_conversation(agy: &Path, id: &str, folders: &[&Path], staging: &Path) {
        fs::create_dir_all(staging).unwrap();
        let conn = rusqlite::Connection::open(staging.join("c.db")).unwrap();
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint=0; CREATE TABLE trajectory_metadata_blob(id TEXT PRIMARY KEY, data BLOB)").unwrap();
        let uris: Vec<String> = folders.iter().map(|f| format!("file://{}", f.display())).collect();
        let mut blob: Vec<u8> = uris.iter().flat_map(|u| field(1, &field(1, u.as_bytes()))).collect();
        blob.extend(uris.iter().flat_map(|u| field(7, u.as_bytes())));
        conn.execute("INSERT INTO trajectory_metadata_blob(id, data) VALUES('main', ?1)", [blob]).unwrap();
        let conversations = agy.join("conversations");
        fs::create_dir_all(&conversations).unwrap();
        fs::copy(staging.join("c.db"), conversations.join(format!("{id}.db"))).unwrap();
        fs::copy(staging.join("c.db-wal"), conversations.join(format!("{id}.db-wal"))).unwrap();
        drop(conn);
        fs::remove_dir_all(staging).unwrap();
        fs::create_dir_all(agy.join("presence")).unwrap();
        fs::write(agy.join("presence").join(format!("{id}.lock")), "").unwrap();
    }

    /// What a reading could change of one thing under a folder.
    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct Seen {
        path: PathBuf,
        len: u64,
        inode: u64,
        modified: (i64, i64),
        changed: (i64, i64),
        /// A file's access time. (Not a folder's: listing one moves it, whoever lists it,
        /// this listing too, wherever access times are kept.)
        read: Option<(i64, i64)>,
    }

    /// Everything under `dir`, as [`Seen`].
    fn listing(dir: &Path) -> Vec<Seen> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let m = fs::symlink_metadata(&path).unwrap();
            out.push(Seen {
                path: path.clone(),
                len: m.len(),
                inode: m.ino(),
                modified: (m.mtime(), m.mtime_nsec()),
                changed: (m.ctime(), m.ctime_nsec()),
                read: (!m.is_dir()).then(|| (m.atime(), m.atime_nsec())),
            });
            if m.is_dir() {
                out.extend(listing(&path));
            }
        }
        out.sort();
        out
    }

    /// The workspace's folder for temporary files. (Its access times count only where its
    /// file system keeps them: not on a `noatime` one, as this host's `/var/tmp` is.)
    fn scratch_dir() -> crate::engine::tests::TestDir {
        crate::engine::tests::TestDir(std::env::temp_dir().join(format!("olo-conversations-test-{}", new_id())))
    }

    /// Nothing a read does changes the harness's folder: not a file made beside a database
    /// (a `-shm`, a `-wal`), not a file's time moved, not a byte written. A crashed Antigravity's
    /// conversation, its pages in its `-wal` alone, is read whole from the copy, and the
    /// copy goes. (2026-12-08: read where it was, a database got a `-wal` and a `-shm`
    /// beside it, a crashed one's `-shm` was moved, and an open to write moved the very
    /// time a conversation was then chosen by.) Its record names a folder added with
    /// `--add-dir` first, as Antigravity's does: the agent's own folder, named after it,
    /// is what makes it the agent's, and the first named is never taken for it.
    #[test]
    fn reading_a_conversation_leaves_the_harness_folder_as_it_was() {
        let base = scratch_dir();
        let (home, folder, elsewhere, rules) = (base.join("home"), base.join("work/site"), base.join("work/other"), base.join("state/rules/site"));
        let store = Store::of(&home, &folder.to_string_lossy(), &BTreeMap::new(), &base.join("reads"));
        agy_conversation(&store.agy(), "c-1", &[&rules, &folder], &base.join("staging"));
        let before = listing(&home);
        assert!(before.iter().any(|seen| seen.path.ends_with("c-1.db-wal")), "{before:?}");

        assert_eq!(owner(CliKind::Antigravity, &store, &folder.to_string_lossy(), "c-1"), Owner::Its);
        assert_eq!(owner(CliKind::Antigravity, &store, &elsewhere.to_string_lossy(), "c-1"), Owner::Another { record: store.agy_db("c-1"), folders: vec![rules.clone(), folder.clone()] });
        assert!(crate::harness::probe_conversation(CliKind::Antigravity, &store, &folder.to_string_lossy(), "c-1").found);
        let lock = fs::File::open(store.agy().join("presence/c-1.lock")).unwrap();
        let since = SystemTime::now() - Duration::from_secs(60);
        assert_eq!(find(CliKind::Antigravity, &store, &folder.to_string_lossy(), since, &Held::of(&[std::process::id()])), Finding::Known("c-1".into()));
        drop(lock);

        assert_eq!(listing(&home), before, "the harness's folder changed");
        assert!(fs::read_dir(base.join("reads")).map(|d| d.count()).unwrap_or(0) == 0, "a copy was left");
    }

    /// A run's conversation is the one made since it started whose record names its folder
    /// and that its own process holds: never the newest of the account's. Antigravity opens
    /// the conversation before its own to write as it starts, which made that the newest and
    /// had it recorded (2026-12-08); another agent's, made beside it in another folder, isn't
    /// held by this run. Codex's rollout is found in the agent's own `CODEX_HOME`.
    #[test]
    fn a_runs_conversation_is_the_one_its_process_holds_and_its_record_names() {
        let base = scratch_dir();
        let (home, folder, beside) = (base.join("home"), base.join("work/site"), base.join("work/api"));
        let cwd = folder.to_string_lossy().into_owned();
        let store = Store::of(&home, &cwd, &BTreeMap::new(), &base.join("reads"));
        // (What this process holds, as a look reads it: at each look.)
        let ours = || Held::of(&[std::process::id()]);

        // (The one before, made before this run started; then this run's; then another
        // agent's, in another folder.)
        agy_conversation(&store.agy(), "before", &[&folder], &base.join("staging"));
        std::thread::sleep(Duration::from_millis(50));
        let since = SystemTime::now();
        agy_conversation(&store.agy(), "this-run", &[&folder], &base.join("staging"));
        agy_conversation(&store.agy(), "another", &[&beside], &base.join("staging"));
        // (Antigravity, starting, opens the one before to write: it is the newest, and open.)
        let older_open = fs::OpenOptions::new().append(true).open(store.agy_db("before")).unwrap();
        std::io::Write::write_all(&mut &older_open, b"").unwrap();
        assert_eq!(find(CliKind::Antigravity, &store, &cwd, since, &ours()), Finding::NotYet, "nothing of this run's is held yet");
        let lock = fs::File::open(store.agy().join("presence/this-run.lock")).unwrap();
        let before_lock = fs::File::open(store.agy().join("presence/before.lock")).unwrap();
        assert_eq!(find(CliKind::Antigravity, &store, &cwd, since, &ours()), Finding::Known("this-run".into()));
        // (Another folder's agent: what this process holds names none of its.)
        assert_eq!(find(CliKind::Antigravity, &store, &beside.to_string_lossy(), since, &ours()), Finding::NotYet);
        drop((lock, before_lock, older_open));

        // Codex, its home the agent's own (relative to its folder, as Codex takes it).
        let env = BTreeMap::from([("CODEX_HOME".to_owned(), "codex-home".to_owned())]);
        let store = Store::of(&home, &cwd, &env, &base.join("reads"));
        let day = store.codex_sessions().join("2026/12/08");
        fs::create_dir_all(&day).unwrap();
        let rollout = |id: &str, folder: &Path| {
            let path = day.join(format!("rollout-2026-12-08T09-00-00-{id}.jsonl"));
            let meta = serde_json::json!({ "type": "session_meta", "payload": { "id": id, "session_id": id, "cwd": folder } });
            fs::write(&path, format!("{meta}\n")).unwrap();
            path
        };
        let mine = fs::File::open(rollout("01a2-mine", &folder)).unwrap();
        let _theirs = rollout("01a2-theirs", &folder);
        assert_eq!(find(CliKind::Codex, &store, &cwd, since, &ours()), Finding::Known("01a2-mine".into()));
        assert!(store.codex_sessions().starts_with(folder.join("codex-home")), "{:?}", store.codex_sessions());
        drop(mine);
        assert_eq!(find(CliKind::Codex, &store, &cwd, since, &ours()), Finding::NotYet, "neither held: none is guessed");
    }

    /// What is copied of a conversation to be read is the daemon's alone: its folder 0700,
    /// the copy 0600, as Antigravity keeps its own. Made with the daemon's umask (0644 in
    /// 0755 folders), a conversation was readable by every account that can enter its
    /// home while it stood. A copy a daemon ending mid-read left goes at the next read, once
    /// a minute old; one being made stays.
    #[test]
    fn a_conversations_copy_is_the_daemons_alone_and_none_is_left_behind() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_dir();
        let (home, folder, reads) = (base.join("home"), base.join("work/site"), base.join("state/reads"));
        let store = Store::of(&home, &folder.to_string_lossy(), &BTreeMap::new(), &reads);
        agy_conversation(&store.agy(), "c-1", &[&folder], &base.join("staging"));
        // (One left a while ago by a daemon that ended mid-read, and one under way.)
        let (left, under_way) = (reads.join("read-left"), reads.join("read-under-way"));
        for dir in [&left, &under_way] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("c.db"), "a conversation").unwrap();
        }
        let long_ago = SystemTime::now() - Duration::from_secs(120);
        fs::File::options().write(true).open(left.join("c.db")).unwrap().set_modified(long_ago).unwrap();
        fs::File::open(&left).unwrap().set_modified(long_ago).unwrap();

        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let seen = read_agy_db(&store.agy_db("c-1"), &reads, |conn| {
            let copy = PathBuf::from(conn.path().unwrap_or_default());
            Ok((mode(&copy), mode(copy.parent().unwrap()), mode(&reads)))
        })
        .unwrap();
        assert_eq!(seen, (0o600, 0o700, 0o700), "the copy, its folder, the reads' folder");
        assert!(!left.exists(), "a copy left by an earlier daemon stayed");
        assert!(under_way.join("c.db").exists(), "a copy being made was taken away");
    }
}
