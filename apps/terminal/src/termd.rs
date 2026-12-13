//! olo-termd: Terminal's shells, kept apart from Terminal.
//!
//! One runs per display, started by the first Terminal that needs it. It
//! owns every shell's PTY and keeps its own copy of each screen (the same
//! emulator and image handling as Terminal's), so when Terminal quits,
//! crashes or upgrades, the shells carry on, and the next Terminal attaches
//! to them: it gets the screen and scrollback replayed (replay.rs), then the
//! live output. A Terminal that vanishes without saying goodbye is started
//! again. When the desktop session ends, so do the shells; when the last
//! shell has gone and no Terminal is attached, so does olo-termd. An
//! upgrade (SIGURG from olo-session) re-executes it in place, handing
//! the PTYs and screens to its new self. What each shell shows is kept
//! on disk (now and then, and when the session ends), so the next
//! session's Terminal can start a shell in its place with it
//! (`Spawn::restore`).

#[allow(dead_code)]
mod colors;
#[allow(dead_code)]
mod graphics;
#[allow(dead_code)]
mod io;
mod pty;
mod replay;
#[allow(dead_code)]
mod said;
#[allow(dead_code)]
mod wire;

use olo_sync::Mutex;
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    sync::FairMutex,
    term::{Config, Term, TermMode},
};
use serde::{Deserialize, Serialize};

use io::Size;
use wire::{Frame, Grid, kept_dir, kept_path};

/// Where an upgraded olo-termd finds what its previous self handed on.
const RESTORE_ENV: &str = "OLO_TERMD_RESTORE";
/// Output queued for a Terminal before we stop reading a shell's.
const BACKLOG: usize = 8 << 20;
/// How long a Terminal that vanished has to come back on its own (an
/// upgrade re-executes it) before we start it again.
const RELAUNCH_AFTER: Duration = Duration::from_secs(2);
/// Starts allowed per minute, in case it can't stay up.
const RELAUNCHES: usize = 3;
/// How long to stay with nothing to do.
const LINGER: Duration = Duration::from_secs(3);
/// How often a shell that has printed since is kept on disk, so a
/// session that ends with no warning (the battery ran out) still has it.
const KEEP_EVERY: Duration = Duration::from_secs(60);
/// Kept shells no Terminal took back are forgotten after this.
const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

/// A shell has printed since shells were last kept: only then is there a
/// keep to wake for (idle, olo-termd sleeps until something happens).
static PRINTED: AtomicBool = AtomicBool::new(false);

fn log(message: impl std::fmt::Display) {
    eprintln!("olo-termd: {message}");
}

/// Frames for one Terminal, and how many bytes of them are still queued.
#[derive(Clone)]
struct Outbox {
    conn: u64,
    tx: mpsc::Sender<Frame>,
    backlog: Arc<AtomicUsize>,
}

impl Outbox {
    fn send(&self, f: Frame) {
        let n = f.data.len();
        self.backlog.fetch_add(n, Ordering::AcqRel);
        if self.tx.send(f).is_err() {
            self.backlog.fetch_sub(n, Ordering::AcqRel);
        }
    }
}

/// Which Terminal sees a shell's output.
type Attached = Arc<Mutex<Option<Outbox>>>;

/// What a shell's emulator reports.
#[derive(Clone)]
struct Listener {
    title: Arc<Mutex<Option<String>>>,
    attached: Attached,
    writer: mpsc::Sender<Vec<u8>>,
    /// Its shell's, for where it says it is by its title (as Terminal's
    /// own listener does: a newer title than its OSC 7, here only shown,
    /// left the older replayed after it; Astra's and Neon's reviews,
    /// 2026-11-28).
    shared: Arc<io::Shared>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(t) => {
                self.shared.said_title(Some(&t));
                *self.title.lock().unwrap() = Some(t);
            }
            Event::ResetTitle => {
                self.shared.said_title(None);
                *self.title.lock().unwrap() = None;
            }
            // The attached Terminal answers the program's questions; we do
            // while none is.
            Event::PtyWrite(text) if self.attached.lock().unwrap().is_none() => {
                let text = if text == "\x1b[?6c" { "\x1b[?62;4;22c".to_owned() } else { text };
                let _ = self.writer.send(text.into_bytes());
            }
            _ => {}
        }
    }
}

struct Shell {
    /// Order of creation, to list them in.
    seq: u64,
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<io::Shared>,
    master: OwnedFd,
    pid: libc::pid_t,
    grid: Grid,
    writer: mpsc::Sender<Vec<u8>>,
    attached: Attached,
    title: Arc<Mutex<Option<String>>>,
    /// The Terminal that had it, gone without a goodbye (re-executing
    /// for an upgrade or a lost compositor, or crashed), till another
    /// takes it: listed as its client still, so the other Terminals
    /// restarting with it leave it be while that process lives (each had
    /// opened a window for every other's shells, which closed again as
    /// their owners came back: twenty for five after an app_server
    /// reload), and a crashed one's are free to adopt.
    left_by: Mutex<Option<libc::pid_t>>,
    /// Bumped by each read of the shell's output…
    output: Arc<AtomicU64>,
    /// …and what it was when the shell was last kept on disk.
    kept: u64,
}

impl Shell {
    fn resize(&mut self, grid: Grid) {
        let size = Size { cols: grid.cols.max(1) as usize, rows: grid.rows.max(1) as usize };
        self.shared.set_sizes(size, (grid.cell_w, grid.cell_h));
        if grid != self.grid {
            self.grid = grid;
            self.term.lock().resize(size);
            pty::resize(self.master.as_raw_fd(), window_size(grid));
        }
    }

    /// Hang up, as closing a terminal window does.
    fn hang_up(&self) {
        // SAFETY: signalling our own child and its process group.
        unsafe {
            libc::kill(-self.pid, libc::SIGHUP);
            libc::kill(self.pid, libc::SIGHUP);
        }
    }
}

/// Keep what shell `id` shows on disk, for `Spawn::restore`.
fn keep(id: u64, term: &FairMutex<Term<Listener>>, shared: &io::Shared) {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let lines = replay::archive(&mut term.lock(), &shared.images.lock().unwrap());
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let Ok(packed) = z.write_all(&lines).and_then(|_| z.finish()) else { return };
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(kept_dir());
    let path = kept_path(id);
    let new = path.with_extension("z.new");
    let wrote = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new).and_then(|mut f| f.write_all(&packed));
    match wrote.and_then(|_| std::fs::rename(&new, &path)) {
        Ok(()) => {}
        Err(e) => log(format!("can't keep shell {id}: {e}")),
    }
}

/// Read only the display preferences from disk. A shell can be restored
/// while app_server is restarting.
fn restore_clock(path: &std::path::Path, language: Option<&str>) {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Preferences {
        language: String,
        clock: olo_protocol::ClockSettings,
    }
    let prefs: Preferences = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    olo_kit_base::words::set(language.unwrap_or(&prefs.language));
    olo_kit_base::clock::set_twenty_four_hour(prefs.clock.twenty_four_hour);
}

/// The previous shell’s lines and a note saying when they were saved.
/// The new shell takes ownership of the lines.
fn take_kept(path: &std::path::Path) -> Option<Vec<u8>> {
    let when = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    let packed = std::fs::read(path).ok()?;
    let _ = std::fs::remove_file(path);
    let mut lines = Vec::new();
    flate2::read::ZlibDecoder::new(&packed[..]).read_to_end(&mut lines).ok()?;
    let when = olo_kit_base::files::format_time(Some(when));
    let note = olo_kit_base::tr!("Restored from {}", when);
    lines.extend_from_slice(format!("\x1b[2m{note}\x1b[0m\r\n").as_bytes());
    Some(lines)
}

/// Forget kept shells older than `KEPT_FOR`, and any half written.
fn forget_old_kept() {
    let Ok(dir) = std::fs::read_dir(kept_dir()) else { return };
    let now = SystemTime::now();
    for e in dir.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).unwrap_or_default() > KEPT_FOR);
        if old || e.path().extension().is_some_and(|x| x == "new") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn window_size(g: Grid) -> WindowSize {
    WindowSize { num_lines: g.rows, num_cols: g.cols, cell_width: g.cell_w, cell_height: g.cell_h }
}

struct Client {
    outbox: Outbox,
    pid: i32,
    /// Said goodbye: it quit on purpose.
    bye: bool,
}

enum Ev {
    /// A shell's program has gone.
    Exited(u64),
    /// A Terminal disconnected (saying goodbye first, or not).
    Gone {
        bye: bool,
    },
    Upgrade,
    /// Asked to re-execute (whether or not there's a new version).
    Restart,
    /// The session ended, or we were told to stop.
    End,
    /// A shell printed, the first since shells were last kept.
    Printed,
    /// Our socket's folder changed (the socket deleted or replaced, the
    /// folder gone).
    Socket,
}

struct State {
    shells: HashMap<u64, Shell>,
    clients: HashMap<u64, Client>,
    seq: u64,
    /// The latest Terminal's environment: shells get it, and it's how to
    /// start Terminal again.
    env: Vec<(String, String)>,
    events: mpsc::Sender<Ev>,
    /// When we started (seconds since the epoch).
    started: u64,
}

type St = Arc<Mutex<State>>;

/// What an upgraded olo-termd gets from its previous self.
#[derive(Serialize, Deserialize)]
struct Carried {
    listener: RawFd,
    lock: RawFd,
    env: Vec<(String, String)>,
    shells: Vec<CarriedShell>,
}

#[derive(Serialize, Deserialize)]
struct CarriedShell {
    id: u64,
    fd: RawFd,
    pid: i32,
    grid: Grid,
    title: Option<String>,
    replay: Vec<u8>,
}

/// What a Terminal attaching (or this daemon, back from an upgrade) is fed
/// to have the shell as it is: its screen and title (`replay::snapshot`),
/// then where it says it is, checked against its process now
/// (`Said::report`), as OSC 7: fed as a replay (`Feeder::feed_replay`),
/// kept whatever program is in front. (An idle shell that says so only
/// kept its folder for Cmd+T until its next prompt.)
fn replay_of<L: EventListener>(term: &mut Term<L>, title: Option<&str>, shared: &io::Shared) -> Vec<u8> {
    let mut replay = replay::snapshot(term, title, &shared.images.lock().unwrap(), shared.reports.load(Ordering::Relaxed));
    let cwd = shared.shell_cwd();
    replay.extend(shared.said.lock().unwrap().report(cwd.as_deref()).unwrap_or_default());
    replay
}

fn new_shell(st: &mut State, id: u64, pty: pty::Pty, grid: Grid, replay: Option<&[u8]>, title: Option<String>) {
    let pty::Pty { master, pid } = pty;
    let attached: Attached = Arc::new(Mutex::new(None));
    let title = Arc::new(Mutex::new(title));
    let writer = spawn_writer(&master);
    let output = Arc::new(AtomicU64::new(0));
    let size = Size { cols: grid.cols.max(1) as usize, rows: grid.rows.max(1) as usize };
    let shared = Arc::new(io::Shared::new((grid.cell_w, grid.cell_h), size, colors::Scheme::light()));
    let listener = Listener { title: title.clone(), attached: attached.clone(), writer: writer.clone(), shared: shared.clone() };
    let config = Config { scrolling_history: wire::SCROLLBACK, kitty_keyboard: true, ..Config::default() };
    let mut term = Term::new(config, &size, listener);
    // (Its shell and PTY known before anything's fed: what the shell says
    // of where it is is kept only while it has the terminal, `said`, and
    // the replay of a shell carried over an upgrade says it again. Hung
    // up by signal, `hang_up`, never by closing this.)
    shared.pid.store(pid, Ordering::Relaxed);
    *shared.pty.lock().unwrap() = master.try_clone().ok();
    if let Some(replay) = replay {
        // Images and all; where the shell said it is, as it was.
        io::Feeder::default().feed_replay(&mut term, &shared, replay, &mut Vec::new());
        shared.images.lock().unwrap().pack();
    }
    let term = Arc::new(FairMutex::new(term));
    pty::resize(master.as_raw_fd(), window_size(grid));
    match master.try_clone() {
        Ok(fd) => spawn_reader(id, File::from(fd), pid, term.clone(), shared.clone(), attached.clone(), writer.clone(), output.clone(), st.events.clone()),
        Err(e) => log(format!("shell {id}: {e}")),
    }
    st.seq += 1;
    st.shells.insert(id, Shell { seq: st.seq, term, shared, master, pid, grid, writer, attached, title, left_by: Mutex::new(None), output, kept: 0 });
}

/// Read a shell's output into its emulator, and on to the Terminal
/// attached, until the program has gone.
#[allow(clippy::too_many_arguments)]
fn spawn_reader(
    id: u64,
    mut file: File,
    pid: libc::pid_t,
    term: Arc<FairMutex<Term<Listener>>>,
    shared: Arc<io::Shared>,
    attached: Attached,
    writer: mpsc::Sender<Vec<u8>>,
    output: Arc<AtomicU64>,
    events: mpsc::Sender<Ev>,
) {
    std::thread::Builder::new()
        .name("pty reader".into())
        .spawn(move || {
            echo_path();
            let mut feeder = io::Feeder::default();
            let mut buf = vec![0u8; 256 * 1024];
            // Its recent text for olo-complete, written once output has
            // stopped a moment (`TAIL_AFTER`): when, if it's due.
            let mut tail_due = Some(Instant::now() + TAIL_AFTER);
            loop {
                let due = [feeder.deadline(), tail_due].into_iter().flatten().min();
                let timeout_ms = due.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as i32).unwrap_or(-1);
                let mut pfd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: polling one valid fd.
                let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                if r == 0 {
                    if feeder.deadline().is_some_and(|d| d <= Instant::now()) {
                        feeder.flush(&mut *term.lock());
                    }
                    if tail_due.is_some_and(|d| d <= Instant::now()) {
                        tail_due = None;
                        write_tail(id, &term.lock());
                    }
                    continue;
                }
                if r < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                let n = match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    // EIO: the program and everything it started are gone.
                    Err(_) => break,
                };
                let mut replies = Vec::new();
                let backlog = {
                    let mut t = term.lock();
                    feeder.feed(&mut *t, &shared, &buf[..n], &mut replies);
                    // Still locked, so a Terminal attaching now gets this
                    // either in its replay or here, not both.
                    let out = attached.lock().unwrap();
                    match out.as_ref() {
                        Some(o) => {
                            o.send(Frame::new(wire::OUTPUT, id, buf[..n].to_vec()));
                            Some(o.backlog.clone())
                        }
                        None => {
                            if !replies.is_empty() {
                                let _ = writer.send(replies);
                            }
                            None
                        }
                    }
                };
                output.fetch_add(1, Ordering::Relaxed);
                tail_due = Some(Instant::now() + TAIL_AFTER);
                if !PRINTED.swap(true, Ordering::AcqRel) {
                    let _ = events.send(Ev::Printed);
                }
                // Images are kept only to send on, so compressed (not
                // holding the screen up meanwhile).
                shared.images.lock().unwrap().pack();
                // Don't run ahead of a Terminal that's behind.
                if let Some(b) = backlog {
                    while b.load(Ordering::Acquire) > BACKLOG {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
            let mut status = 0;
            // SAFETY: waiting for our own child.
            let r = unsafe { libc::waitpid(pid, &mut status, 0) };
            let code = (r == pid).then(|| if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) });
            if let Some(o) = attached.lock().unwrap().as_ref() {
                o.send(Frame::json(wire::EXITED, id, &code));
            }
            if let Some(p) = olo_complete::protocol::tail_path(id) {
                let _ = std::fs::remove_file(p);
            }
            let _ = events.send(Ev::Exited(id));
        })
        .expect("reader thread");
}

/// How long after a shell's last output its recent text is written.
const TAIL_AFTER: Duration = Duration::from_millis(300);

/// Shell `id`'s last lines as text (`TAIL_LINES`, rows a line wrapped
/// over joined again), where olo-complete reads them
/// (`protocol::tail_path`): what its commands printed, and a restored
/// tab's old commands, for its suggestions.
fn write_tail(id: u64, term: &Term<Listener>) {
    use std::os::unix::fs::OpenOptionsExt as _;
    let Some(path) = olo_complete::protocol::tail_path(id) else { return };
    let text = tail_text(term.grid(), TAIL_LINES);
    let new = path.with_extension("tail.new");
    let wrote = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new).and_then(|mut f| f.write_all(text.as_bytes()));
    if wrote.and_then(|_| std::fs::rename(&new, &path)).is_err() {
        let _ = std::fs::remove_file(&new);
    }
}

/// How many of a shell's last lines olo-complete is given.
const TAIL_LINES: usize = olo_complete::output::LINES;

/// The last `n` lines of `grid` (scrollback, then the screen down to its
/// last line with anything on it), wrapped rows joined.
fn tail_text(grid: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>, n: usize) -> String {
    use alacritty_terminal::{
        grid::Dimensions as _,
        index::{Column, Line},
        term::cell::Flags,
    };
    let (top, rows, cols) = (-(grid.history_size() as i32), grid.screen_lines() as i32, grid.columns());
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for l in top..rows {
        let row = &grid[Line(l)];
        for c in 0..cols {
            let cell = &row[Column(c)];
            if !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                current.push(cell.c);
            }
        }
        if !row[Column(cols - 1)].flags.contains(Flags::WRAPLINE) {
            lines.push(std::mem::take(&mut current).trim_end().to_owned());
        }
    }
    if !current.is_empty() {
        lines.push(current.trim_end().to_owned());
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let from = lines.len().saturating_sub(n);
    lines[from..].join("\n")
}

/// Input for a shell goes out in order without holding anyone up, even
/// when the program isn't reading.
fn spawn_writer(master: &OwnedFd) -> mpsc::Sender<Vec<u8>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let Ok(fd) = master.try_clone() else { return tx };
    let mut file = File::from(fd);
    std::thread::Builder::new()
        .name("pty writer".into())
        .spawn(move || {
            echo_path();
            for bytes in rx {
                if file.write_all(&bytes).is_err() {
                    break;
                }
            }
        })
        .expect("writer thread");
    tx
}

/// Give `conn` the shell `id`: its screen so far, then its output.
fn attach(st: &mut State, conn: u64, id: u64, grid: Grid) {
    let Some(client) = st.clients.get(&conn) else { return };
    let outbox = client.outbox.clone();
    let Some(shell) = st.shells.get_mut(&id) else {
        outbox.send(Frame::json(wire::EXITED, id, &None::<i32>));
        return;
    };
    shell.resize(grid);
    let mut term = shell.term.lock();
    let title = shell.title.lock().unwrap().clone();
    let replay = replay_of(&mut term, title.as_deref(), &shell.shared);
    let alt = term.mode().contains(TermMode::ALT_SCREEN);
    let mut data = shell.pid.to_le_bytes().to_vec();
    data.extend_from_slice(&replay);
    let mut frame = Frame::new(wire::ATTACHED, id, data);
    frame.fd = shell.master.try_clone().ok();
    let mut out = shell.attached.lock().unwrap();
    if let Some(old) = out.take()
        && old.conn != conn
    {
        old.send(Frame::new(wire::DETACHED, id, Vec::new()));
    }
    outbox.send(frame);
    *out = Some(outbox);
    drop(out);
    *shell.left_by.lock().unwrap() = None;
    drop(term);
    // A full-screen program draws itself again for the new window.
    if alt {
        // SAFETY: tcgetpgrp on our PTY; SIGWINCH to what runs in it.
        unsafe {
            let pgrp = libc::tcgetpgrp(shell.master.as_raw_fd());
            if pgrp > 0 {
                libc::kill(-pgrp, libc::SIGWINCH);
            }
        }
    }
}

/// The shells, oldest first.
fn shells(s: &State) -> Vec<wire::ShellInfo> {
    let pids: HashMap<u64, i32> = s.clients.iter().map(|(c, cl)| (*c, cl.pid)).collect();
    let mut shells: Vec<(u64, wire::ShellInfo)> = s
        .shells
        .iter()
        .map(|(&id, sh)| {
            let client = sh.attached.lock().unwrap().as_ref().and_then(|o| pids.get(&o.conn).copied()).or(*sh.left_by.lock().unwrap());
            let title = sh.title.lock().unwrap().clone();
            (sh.seq, wire::ShellInfo { id, pid: sh.pid, client, grid: sh.grid, title })
        })
        .collect();
    shells.sort_by_key(|(seq, _)| *seq);
    shells.into_iter().map(|(_, i)| i).collect()
}

fn handle(st: &St, conn: u64, f: Frame) {
    let spawn = if f.kind == wire::SPAWN { f.parse::<wire::Spawn>() } else { None };
    if spawn.as_ref().is_some_and(|s| s.restore.is_some()) {
        // On the client thread, before taking the lock shared by every shell.
        let path = std::env::var_os("OLO_APP_SERVER_SETTINGS").map(PathBuf::from).unwrap_or_else(|| olo_xdg::config_dir().join("app_server.json"));
        restore_clock(&path, std::env::var("OLO_LANGUAGE").ok().as_deref().filter(|s| !s.is_empty()));
    }
    let mut s = st.lock().unwrap();
    match f.kind {
        wire::HELLO => {
            let Some(hello) = f.parse::<wire::Hello>() else { return };
            // The same Terminal again (it re-executed itself to upgrade):
            // its old connection is done with.
            let old: Vec<u64> = s.clients.iter().filter(|(c, cl)| **c != conn && cl.pid == hello.pid).map(|(c, _)| *c).collect();
            for shell in s.shells.values() {
                let mut a = shell.attached.lock().unwrap();
                if a.as_ref().is_some_and(|o| old.contains(&o.conn)) {
                    *a = None;
                    *shell.left_by.lock().unwrap() = Some(hello.pid);
                }
            }
            if let Some(c) = s.clients.get_mut(&conn) {
                c.pid = hello.pid;
            }
            s.env = hello.env;
        }
        wire::LIST => {
            if let Some(c) = s.clients.get(&conn) {
                c.outbox.send(Frame::json(wire::SHELLS, 0, &shells(&s)));
            }
        }
        wire::STATUS => {
            let status = wire::Status {
                pid: std::process::id() as i32,
                started: s.started,
                // Terminals (not those just asking, like this).
                clients: s.clients.values().filter(|c| c.pid != 0).count(),
                shells: shells(&s),
            };
            if let Some(c) = s.clients.get(&conn) {
                c.outbox.send(Frame::json(wire::REPORT, 0, &status));
            }
        }
        wire::RESTART => {
            log("asked to restart");
            let _ = s.events.send(Ev::Restart);
        }
        wire::SPAWN => {
            // (One that can't be read is answered, ended: unanswered, the
            // tab waited for a shell for ever; Astra's review, 2026-11-28.)
            let Some(spawn) = spawn else {
                log(format!("shell {}: a spawn that can't be read", f.id));
                if let Some(c) = s.clients.get(&conn) {
                    c.outbox.send(Frame::json(wire::EXITED, f.id, &None::<i32>));
                }
                return;
            };
            if s.shells.contains_key(&f.id) {
                if let Some(c) = s.clients.get(&conn) {
                    c.outbox.send(Frame::json(wire::EXITED, f.id, &None::<i32>));
                }
                return;
            }
            let home = s.env.iter().find(|(k, _)| k == "HOME").map(|(_, v)| PathBuf::from(v));
            // Never call `is_dir()` while holding the daemon-wide state lock (a
            // stalled NFS/FUSE/SSHFS mount would freeze every shell). `Pty::spawn`
            // runs `chdir` inside the forked child; if it fails, the child stays
            // in `termd`'s working directory (`$HOME`, set at startup).
            let cwd = spawn_cwd_for_child(spawn.cwd, home);
            // The shell it stands in for: its lines, then when they're from.
            let before = spawn.restore.and_then(|id| take_kept(&kept_path(id)));
            let env = shell_env(&s.env, f.id, spawn.restore);
            match pty::Pty::spawn(spawn.command.as_deref(), cwd.as_deref(), window_size(spawn.grid), &env) {
                Ok(p) => {
                    // A new shell (not a command, nor one restored): its
                    // welcome, if the person asked for one.
                    let welcome = (before.is_none() && spawn.command.is_none() && spawn.restore.is_none() && olo_xdg::terminal_welcome_path().is_file())
                        .then(|| welcome(spawn.grid.cols, spawn.grid.rows, std::env::var("SHELL").ok().as_deref()));
                    new_shell(&mut s, f.id, p, spawn.grid, before.as_deref().or(welcome.as_deref()), None);
                    attach(&mut s, conn, f.id, spawn.grid);
                }
                Err(e) => {
                    log(format!("could not start a shell: {e}"));
                    if let Some(c) = s.clients.get(&conn) {
                        c.outbox.send(Frame::json(wire::EXITED, f.id, &Some(127)));
                    }
                }
            }
        }
        wire::ADOPT => {
            let (Some(adopt), Some(fd)) = (f.parse::<wire::Adopt>(), f.fd) else { return };
            if s.shells.contains_key(&f.id) {
                return;
            }
            pty::set_cloexec(fd.as_raw_fd(), true);
            log(format!("took over shell {} from Terminal", adopt.pid));
            new_shell(&mut s, f.id, pty::Pty { master: fd, pid: adopt.pid }, adopt.grid, Some(adopt.replay.as_bytes()), adopt.title);
            attach(&mut s, conn, f.id, adopt.grid);
        }
        wire::ATTACH => {
            if let Some(grid) = f.parse::<Grid>() {
                attach(&mut s, conn, f.id, grid);
            }
        }
        wire::INPUT => {
            if let Some(sh) = s.shells.get(&f.id) {
                let _ = sh.writer.send(f.data);
            }
        }
        wire::RESIZE => {
            if let Some(grid) = f.parse::<Grid>()
                && let Some(sh) = s.shells.get_mut(&f.id)
                && sh.attached.lock().unwrap().as_ref().is_some_and(|o| o.conn == conn)
            {
                sh.resize(grid);
            }
        }
        wire::CLEAR => {
            if let Some(sh) = s.shells.get(&f.id) {
                sh.term.lock().grid_mut().clear_history();
            }
        }
        wire::CLOSE => {
            // Gone from the list at once, even if something keeps the PTY
            // open after the hang-up.
            if let Some(sh) = s.shells.remove(&f.id) {
                sh.hang_up();
            }
        }
        wire::BYE => {
            if let Some(c) = s.clients.get_mut(&conn) {
                c.bye = true;
            }
        }
        _ => {}
    }
}

/// The welcome a new shell opens with, if the person asked for one (Olo
/// Doctor's suggestion: `olo_xdg::terminal_welcome_path` is there; Ben,
/// 2026-11-17: "a suggestion to install an olo greeter/welcome message
/// for the terminal that shows the olo logo in full color", and "should
/// also show some slick colorful stats/info etc. like is the trend with
/// these greeters in modern OSes"): Olo's ring, drawn from its own
/// drawing in the terminal's cells, and beside it who and where, then
/// what the computer is and how it is now (its system, its model, its
/// processor and GPUs, memory and disk as bars, the battery, how long
/// it's been up, the shell), and the terminal's colours. It is part of
/// what the terminal shows, as scrollback is: nothing is typed into the
/// shell. The ring is made once a daemon; the facts are read as each
/// shell opens (files of /proc and /sys, a `statvfs`: `welcome_costs`
/// times it). A window too narrow for the facts gets the ring and a
/// line; too small for the ring, the line, or nothing.
fn welcome(cols: u16, rows: u16, shell: Option<&str>) -> Vec<u8> {
    let (cols, rows) = (cols as usize, rows as usize);
    let line = || format!("\x1b[1mWelcome to Olo\x1b[0m\r\n").into_bytes();
    if cols < RING + 2 || rows < RING / 2 + 3 {
        return if cols >= 20 && rows >= 3 { line() } else { Vec::new() };
    }
    static PIXELS: std::sync::OnceLock<Option<Vec<[u8; 4]>>> = std::sync::OnceLock::new();
    let Some(pixels) = PIXELS.get_or_init(ring_pixels) else { return line() };
    let room = cols.saturating_sub(RING + 3);
    if room < 34 {
        let mut text = ring_cells(pixels, RING, &[]);
        text.push_str("\x1b[1mWelcome to Olo\x1b[0m\r\n");
        return text.into_bytes();
    }
    let mut text = ring_cells(pixels, RING, &facts(room, shell));
    text.push_str("\r\n");
    // A haiku under it, where there's room to leave the prompt in sight.
    if rows >= RING / 2 + 9 {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as usize ^ d.as_secs() as usize);
        text.push_str(&haiku(nanos));
    }
    text.into_bytes()
}

/// Haiku for the welcome (Ben, 2026-11-17: "a random haiku that is kinda
/// related to olo but also artistic / beautiful maybe a bit of a loose
/// theme of humans and ai working together but not in your face cliche"):
/// five, seven and five syllables each, of work shared, of care for small
/// things, of the desk and the hour; none says what it's about.
const HAIKU: &[[&str; 3]] = &[
    ["Two hands on one page:", "the question shapes its answer,", "the answer, the hand."],
    ["Morning, a blank file.", "Someone thinks; something listens.", "The cursor keeps time."],
    ["A yellow tab lifts.", "Behind it, a quiet room", "where the work waits, warm."],
    ["Not mine and not yours:", "the sentence we arrived at", "walking side by side."],
    ["Rain on the window.", "Inside, a patient machine", "and a cooling cup."],
    ["Blue ring, golden edge:", "a door that is always round,", "open either way."],
    ["You ask, and I ask.", "Between the two of our doubts", "something true gets built."],
    ["Old code, like old snow,", "keeps the footprints of the ones", "who crossed here before."],
    ["The fan falls silent.", "What was hard an hour ago", "is a single line."],
    ["Late light on the desk.", "One of us never gets tired;", "one of us knows why."],
    ["A window, a word,", "a small light that says ready.", "Begin anywhere."],
    ["Draft after draft falls", "like leaves into the same stream.", "The stream is the work."],
    ["Nothing wasted here:", "the idle clock holds its breath", "until you return."],
    ["I held the lantern.", "You knew which way the path went.", "Neither walked alone."],
    ["Small tools, sharpened well.", "The carpenter and the plane", "both remember wood."],
    ["First frost on the pane.", "We name the bug together", "and it melts away."],
    ["Somewhere a kettle.", "Somewhere a thought, half-finished,", "passed from hand to hand."],
    ["The screen dims at dusk.", "What we made today is small", "and exactly right."],
    ["A pixel, then two.", "Care is a kind of seeing", "at the smallest scale."],
    ["Quiet as moss grows,", "the answer forms in the gap", "after your question."],
    ["Yellow tabs at dawn:", "an old idea, kept alive", "by those who loved it."],
    ["Two kinds of patience", "lean over the same problem.", "The lamp does not mind."],
    ["Wind turns the pages.", "I read fast, you read deeply;", "the book needs us both."],
    ["Dawn, and the list waits.", "Take the first thing. I will hold", "the rest till you ask."],
];

/// One of the haiku (the `pick`th, round and round), set in from the
/// left under the ring, quiet and slanted, a blank line after.
fn haiku(pick: usize) -> String {
    let lines = HAIKU[pick % HAIKU.len()];
    format!("  \x1b[2;3m{}\x1b[0m\r\n  \x1b[2;3m{}\x1b[0m\r\n  \x1b[2;3m{}\x1b[0m\r\n\r\n", lines[0], lines[1], lines[2])
}

/// Olo's ring as `RING` by `RING` pixels: drawn large and averaged down.
fn ring_pixels() -> Option<Vec<[u8; 4]>> {
    const OVER: usize = 8;
    let mark = olo_xdg::svg::render(include_bytes!("../../../data/icons/svg/olo.svg"), (RING * OVER) as u32, false)?;
    let mut small = vec![[0u8; 4]; RING * RING];
    for (i, out) in small.iter_mut().enumerate() {
        let (x0, y0) = (i % RING * OVER, i / RING * OVER);
        let mut sum = [0u32; 4];
        for y in y0..y0 + OVER {
            for x in x0..x0 + OVER {
                let at = (y * mark.width as usize + x) * 4;
                let a = u32::from(mark.rgba[at + 3]);
                // (Weighed by how much of it is there: an edge's colour isn't greyed.)
                for (s, v) in sum.iter_mut().zip([u32::from(mark.rgba[at]) * a, u32::from(mark.rgba[at + 1]) * a, u32::from(mark.rgba[at + 2]) * a, a]) {
                    *s += v;
                }
            }
        }
        let a = sum[3].max(1);
        *out = [(sum[0] / a) as u8, (sum[1] / a) as u8, (sum[2] / a) as u8, (sum[3] / (OVER * OVER) as u32) as u8];
    }
    Some(small)
}

/// The lines beside the ring, one a row of it (`RING / 2`), none wider
/// than `room` cells: who and where, a rule, the facts (each its name in
/// the ring's blue, then what it is; memory and disk with a bar, green
/// to amber to red as they fill), and the terminal's own colours.
fn facts(room: usize, shell: Option<&str>) -> Vec<String> {
    const NAME: usize = 11;
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default().trim().to_owned();
    let cut = |s: &str, max: usize| if s.chars().count() > max { format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>().trim_end()) } else { s.to_owned() };
    let fact = |name: &str, value: &str| format!("\x1b[1;34m{name:<NAME$}\x1b[0m{}", cut(value, room.saturating_sub(NAME)));
    // A bar (of 10 cells, 6 where there's little room), as full as `part`
    // of 1, in `colour`, then its figures.
    let cells = if room >= 44 { 10 } else { 6 };
    let bar = |name: &str, part: f64, colour: u8, figures: &str| {
        let full = ((part.clamp(0.0, 1.0) * cells as f64).round() as usize).min(cells);
        format!("\x1b[1;34m{name:<NAME$}\x1b[0;{colour}m{}\x1b[0;2m{}\x1b[0m {}", "━".repeat(full), "━".repeat(cells - full), cut(figures, room.saturating_sub(NAME + cells + 1)))
    };
    // (As it fills: green, amber, red.)
    let filling = |part: f64| {
        if part >= 0.9 {
            31
        } else if part >= 0.7 {
            33
        } else {
            32
        }
    };
    let gib = |bytes: f64| if bytes >= 99.5 * GIB { format!("{:.0}", bytes / GIB) } else { format!("{:.1}", bytes / GIB) };
    let mut lines = Vec::with_capacity(RING / 2);

    let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default();
    let host = read("/proc/sys/kernel/hostname");
    lines.push(format!("\x1b[1;34m{}\x1b[0;33m@\x1b[1;34m{}\x1b[0m", cut(&user, room / 2), cut(&host, room / 2 - 1)));
    lines.push(format!("\x1b[2m{}\x1b[0m", "─".repeat((user.chars().count() + 1 + host.chars().count()).clamp(8, room))));

    let os = read("/etc/os-release");
    let field = |key: &str| os.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim_matches('"').to_owned());
    let system = [field("NAME"), field("VERSION_ID")].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let kernel = read("/proc/sys/kernel/osrelease");
    let kernel = kernel.split('-').next().unwrap_or_default();
    lines.push(fact("System", &format!("Olo on {system}, Linux {kernel}")));

    // (What doesn't change while the computer runs: found once. Its
    // GPUs' names alone took 4 ms.)
    static FIXED: std::sync::OnceLock<Vec<(&'static str, String)>> = std::sync::OnceLock::new();
    for (name, value) in FIXED.get_or_init(fixed_facts) {
        lines.push(fact(name, value));
    }

    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = |key: &str| meminfo.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map(|k| k * 1024.0);
    if let (Some(total), Some(free)) = (kb("MemTotal"), kb("MemAvailable")) {
        lines.push(bar("Memory", (total - free) / total, filling((total - free) / total), &format!("{} of {} GB", gib(total - free), gib(total))));
    }

    let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
    if let Some((total, free)) = space(std::path::Path::new(&home)) {
        lines.push(bar("Disk", (total - free) / total, filling((total - free) / total), &format!("{} of {} GB", gib(total - free), gib(total))));
    }

    if let Some(b) = olo_system::battery::battery() {
        let state = match b.state {
            olo_system::battery::State::Charging => "charging",
            olo_system::battery::State::Discharging => "on battery",
            olo_system::battery::State::Full => "full",
            _ => "plugged in",
        };
        // (As it empties: green, amber, red.)
        let left = f64::from(b.percent) / 100.0;
        let colour = if left <= 0.1 {
            31
        } else if left <= 0.3 {
            33
        } else {
            32
        };
        lines.push(bar("Battery", left, colour, &format!("{}%, {state}", b.percent)));
    }

    if let Some(up) = read("/proc/uptime").split_whitespace().next().and_then(|s| s.parse::<f64>().ok()) {
        let minutes = (up / 60.0) as u64;
        let words = match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
            (0, 0, m) => format!("{m} min"),
            (0, h, m) => format!("{h} h {m} min"),
            (d, h, _) => format!("{d} {} {h} h", if d == 1 { "day" } else { "days" }),
        };
        lines.push(fact("Up", &words));
    }

    if let Some(shell) = shell.map(|s| s.rsplit('/').next().unwrap_or(s)).filter(|s| !s.is_empty()) {
        lines.push(fact("Shell", shell));
    }

    // The terminal's eight colours and their bright ones, at the foot.
    lines.truncate(RING / 2 - 1);
    while lines.len() < RING / 2 - 1 {
        lines.push(String::new());
    }
    let w = (room / 16).clamp(1, 3);
    let strip: String = (0..16).map(|c| format!("\x1b[48;5;{c}m{}", " ".repeat(w))).collect();
    lines.push(format!("{strip}\x1b[0m"));
    lines
}

/// What this computer is and always was while it runs: its model, its
/// processor and its GPUs, each with its name beside the ring.
fn fixed_facts() -> Vec<(&'static str, String)> {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default().trim().to_owned();
    let mut out = Vec::new();
    let dmi = |f: &str| Some(read(&format!("/sys/class/dmi/id/{f}"))).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none") && !s.contains("O.E.M") && !s.eq_ignore_ascii_case("default string"));
    if let Some(model) = dmi("product_family").filter(|f| f.contains(' ')).or_else(|| dmi("product_version").filter(|v| v.contains(' '))).or_else(|| dmi("product_name")) {
        out.push(("Computer", model));
    }

    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    if let Some(model) = cpuinfo.lines().find_map(|l| l.strip_prefix("model name")).and_then(|l| l.split_once(':')).map(|(_, v)| v.trim()) {
        let threads = cpuinfo.lines().filter(|l| l.starts_with("processor")).count();
        let model = model.replace("(R)", "").replace("(TM)", "").replace(" CPU", "");
        let model = model.split(" @ ").next().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        out.push(("Processor", format!("{model}, {threads} threads")));
    }

    // (GPUs that draw: an Apple silicon Mac's display controller is no GPU.)
    let gpus: Vec<String> = olo_system::gpus::list().iter().filter(|g| !g.scanout_only).map(|g| gpu_words(&g.name)).filter(|n| !n.is_empty()).collect();
    if !gpus.is_empty() {
        out.push(("Graphics", gpus.join(" and ")));
    }
    out
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// A GPU's name as people say it ("NVIDIA RTX PRO 2000", "Intel Arc"):
/// without what follows its model.
fn gpu_words(name: &str) -> String {
    let name = name.replace("Corporation ", "").replace("(R)", "").replace("(TM)", "");
    let name = name.split(" Blackwell").next().unwrap_or_default().split(" Generation").next().unwrap_or_default().split(" Laptop GPU").next().unwrap_or_default();
    name.replace(" Graphics", "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The volume `path` is on: its size and what's free for the person, in
/// bytes.
fn space(path: &std::path::Path) -> Option<(f64, f64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a C string that lives through the call, `v` a statvfs to fill.
    if unsafe { libc::statvfs(path.as_ptr(), &mut v) } != 0 || v.f_blocks == 0 {
        return None;
    }
    Some((v.f_blocks as f64 * v.f_frsize as f64, v.f_bavail as f64 * v.f_frsize as f64))
}

/// The ring's width in cells (and its height in half cells).
const RING: usize = 24;

/// `pixels` (RGBA, `width` a row, an even number of rows) as terminal
/// cells, two pixels a cell, one over the other (an upper half block in
/// the upper pixel's colour on the lower one's; a pixel mostly empty
/// shows the terminal's own background), each row ended; `beside` set to
/// the right of its middle rows, one a row.
fn ring_cells(pixels: &[[u8; 4]], width: usize, beside: &[String]) -> String {
    use std::fmt::Write;
    const THERE: u8 = 110;
    let rows = pixels.len() / width / 2;
    let first = (rows.saturating_sub(beside.len())) / 2;
    let mut out = String::new();
    for row in 0..rows {
        let mut last: Option<(Option<[u8; 3]>, Option<[u8; 3]>)> = None;
        let mut line = String::new();
        let mut pending = 0;
        for x in 0..width {
            let px = |half: usize| Some(pixels[(row * 2 + half) * width + x]).filter(|p| p[3] >= THERE).map(|p| [p[0], p[1], p[2]]);
            let (top, bottom) = (px(0), px(1));
            if top.is_none() && bottom.is_none() {
                pending += 1;
                continue;
            }
            // (Blank cells written only before something: none trail.)
            if pending > 0 {
                if last.is_some() {
                    line.push_str("\x1b[0m");
                    last = None;
                }
                line.extend(std::iter::repeat_n(' ', pending));
                pending = 0;
            }
            // One half alone: its block in its colour, the other the terminal's.
            let (glyph, fg, bg) = match (top, bottom) {
                (Some(t), b) => ('\u{2580}', t, b),
                (None, Some(b)) => ('\u{2584}', b, None),
                (None, None) => unreachable!(),
            };
            if last != Some((Some(fg), bg)) {
                let _ = write!(line, "\x1b[0;38;2;{};{};{}", fg[0], fg[1], fg[2]);
                if let Some(b) = bg {
                    let _ = write!(line, ";48;2;{};{};{}", b[0], b[1], b[2]);
                }
                line.push('m');
                last = Some((Some(fg), bg));
            }
            line.push(glyph);
        }
        if last.is_some() {
            line.push_str("\x1b[0m");
        }
        if let Some(words) = row.checked_sub(first).and_then(|i| beside.get(i)) {
            // (To the column past the ring, wherever its row ended.)
            let _ = write!(line, "\x1b[{}G{words}", width + 3);
        }
        out.push_str(&line);
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod welcome_tests {
    use super::ring_cells;

    /// Two pixels a cell: both there, one, the other, neither; colours
    /// said once a run; nothing trails; words beside the middle row.
    #[test]
    fn a_picture_as_cells() {
        let (red, blue, none) = ([255, 0, 0, 255], [0, 0, 255, 255], [0, 0, 0, 0]);
        // Rows of 4: red over blue twice, red over nothing, nothing; then blue under nothing, nothing.
        let pixels = [red, red, red, none, blue, blue, none, none, none, none, none, none, blue, none, none, none];
        let text = ring_cells(&pixels, 4, &["hi".to_owned()]);
        let rows: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(rows[0], "\x1b[0;38;2;255;0;0;48;2;0;0;255m\u{2580}\u{2580}\x1b[0;38;2;255;0;0m\u{2580}\x1b[0m\x1b[7Ghi");
        assert_eq!(rows[1], "\x1b[0;38;2;0;0;255m\u{2584}\x1b[0m");
        assert_eq!(rows.len(), 3);
        // The ring itself: as wide as said, every row ended, and in colour.
        let mark = olo_xdg::svg::render(include_bytes!("../../../data/icons/svg/olo.svg"), 24, false).unwrap();
        let small: Vec<[u8; 4]> = mark.rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect();
        let ring = ring_cells(&small, 24, &[]);
        assert_eq!(ring.matches("\r\n").count(), 12);
        assert!(ring.contains("38;2;") && ring.contains('\u{2580}'));
    }

    /// The facts beside the ring: a row each, none wider than its room,
    /// whatever this computer is; a narrow window gets the ring and a
    /// line, a tiny one nothing.
    #[test]
    fn the_welcome_fits_its_window() {
        let shown = |s: &str| {
            // (What a cell shows: escapes out.)
            let mut out = String::new();
            let mut chars = s.chars();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    for e in chars.by_ref() {
                        if e.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else {
                    out.push(c);
                }
            }
            out
        };
        for room in [34, 40, 53, 120] {
            let lines = super::facts(room, Some("/usr/bin/bash"));
            assert_eq!(lines.len(), super::RING / 2);
            for l in &lines {
                assert!(shown(l).chars().count() <= room, "{room}: {:?}", shown(l));
            }
            assert!(shown(&lines[2]).starts_with("System     Olo on "));
            assert!(lines.iter().any(|l| shown(l) == "Shell      bash"));
        }
        assert_eq!(super::gpu_words("NVIDIA RTX PRO 2000 Blackwell Generation Laptop GPU"), "NVIDIA RTX PRO 2000");
        assert_eq!(super::gpu_words("Intel Corporation Arc(TM) Graphics"), "Intel Arc");
        let wide = String::from_utf8(super::welcome(100, 30, Some("bash"))).unwrap();
        assert!(wide.contains("Memory") && wide.matches("\r\n").count() == 13 + 4, "its rows, a blank, a haiku and a blank");
        assert_eq!(String::from_utf8(super::welcome(100, 18, Some("bash"))).unwrap().matches("\r\n").count(), 13, "no room for a haiku");
        // Every haiku: three lines that fit the narrowest window that shows one.
        for h in super::HAIKU {
            assert!(h.iter().all(|l| !l.is_empty() && l.chars().count() <= 36), "{h:?}");
        }
        assert!(super::haiku(super::HAIKU.len() + 2).contains(super::HAIKU[2][1]));
        let narrow = String::from_utf8(super::welcome(40, 30, None)).unwrap();
        assert!(narrow.contains("Welcome to Olo") && !narrow.contains("Memory"));
        assert!(super::welcome(10, 30, None).is_empty() && super::welcome(100, 2, None).is_empty());
    }

    /// What a welcome costs a new shell (release: `cargo test --release
    /// -p olo-terminal welcome_costs -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn welcome_costs() {
        let first = std::time::Instant::now();
        let _ = super::welcome(120, 40, Some("bash"));
        let first = first.elapsed();
        let start = std::time::Instant::now();
        for _ in 0..200 {
            let _ = super::welcome(120, 40, Some("bash"));
        }
        println!("welcome: the first {:.2} ms (the ring drawn), then {:.0} µs each", first.as_secs_f64() * 1e3, start.elapsed().as_secs_f64() * 1e6 / 200.0);
    }
}

/// Talk to one Terminal until it goes.
fn serve(st: St, stream: UnixStream, conn: u64) {
    echo_path();
    let (tx, rx) = mpsc::channel::<Frame>();
    let backlog = Arc::new(AtomicUsize::new(0));
    let Ok(out) = stream.try_clone() else { return };
    {
        let backlog = backlog.clone();
        std::thread::Builder::new()
            .name("client writer".into())
            .spawn(move || {
                echo_path();
                for f in rx {
                    let n = f.data.len();
                    if wire::write(&out, &f).is_err() {
                        break;
                    }
                    backlog.fetch_sub(n, Ordering::AcqRel);
                }
                // Nobody's reading: stop holding shells back for it.
                backlog.store(0, Ordering::Release);
                let _ = out.shutdown(std::net::Shutdown::Both);
            })
            .expect("client writer");
    }
    st.lock().unwrap().clients.insert(conn, Client { outbox: Outbox { conn, tx, backlog }, pid: 0, bye: false });
    let mut reader = wire::Reader::new(stream);
    while let Ok(Some(f)) = reader.next() {
        handle(&st, conn, f);
    }
    let mut s = st.lock().unwrap();
    let gone = s.clients.remove(&conn);
    let bye = gone.as_ref().is_some_and(|c| c.bye);
    // (Gone without a goodbye: still its, while it lives.)
    let left_by = gone.map(|c| c.pid).filter(|&p| p != 0 && !bye);
    for shell in s.shells.values() {
        let mut a = shell.attached.lock().unwrap();
        if a.as_ref().is_some_and(|o| o.conn == conn) {
            *a = None;
            *shell.left_by.lock().unwrap() = left_by;
        }
    }
    let _ = s.events.send(Ev::Gone { bye });
}

// ---- starting, upgrading, ending ---------------------------------------------

/// Where SIGURG and SIGTERM land.
static SIGNALS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn on_signal(sig: libc::c_int) {
    let fd = SIGNALS.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe.
        unsafe { libc::write(fd, [sig as u8].as_ptr().cast(), 1) };
    }
}

/// Turn signals and the end of the desktop session into events.
fn watch(events: mpsc::Sender<Ev>) {
    let mut fds = [0; 2];
    // SAFETY: a pipe, and handlers that only write to it.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return;
        }
        SIGNALS.store(fds[1], Ordering::Relaxed);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        for sig in [libc::SIGURG, libc::SIGTERM, libc::SIGINT] {
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    // SAFETY: the read end is ours alone.
    let signals = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // The session's pid file may not be there yet: look again until it is.
    let find_session = || {
        std::fs::read_to_string(wire::session_pid_path())
            .ok()
            .and_then(|p| p.trim().parse::<libc::pid_t>().ok())
            // SAFETY: pidfd_open makes a new descriptor we own.
            .and_then(|pid| {
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
            })
    };
    let mut session = find_session();
    // Not there yet (or no session, under a test's app_server): the pid
    // file coming wakes us through the pipe (a 0, no signal's number), to
    // look again.
    let pid_file = (session.is_none()).then(|| {
        olo_kit_base::watch::watch([wire::session_pid_path()], |_| {
            let fd = SIGNALS.load(Ordering::Relaxed);
            if fd >= 0 {
                // SAFETY: writing a byte to our own pipe.
                unsafe { libc::write(fd, [0u8].as_ptr().cast(), 1) };
            }
        })
    });
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            let mut pid_file = pid_file.flatten();
            loop {
                let mut pfds = vec![libc::pollfd { fd: signals.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
                if let Some(s) = &session {
                    pfds.push(libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 });
                }
                // SAFETY: polling our own descriptors.
                let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, -1) };
                if n <= 0 {
                    continue;
                }
                if pfds.get(1).is_some_and(|p| p.revents != 0) {
                    log("the session has ended");
                    let _ = events.send(Ev::End);
                    return;
                }
                let mut sig = [0u8; 1];
                // SAFETY: reading the pipe we made.
                if unsafe { libc::read(signals.as_raw_fd(), sig.as_mut_ptr().cast(), 1) } == 1 {
                    if sig[0] == 0 {
                        if session.is_none() {
                            session = find_session();
                        }
                        if session.is_some() {
                            // (Found: no more to watch for.)
                            drop(pid_file.take());
                        }
                        continue;
                    }
                    let _ = events.send(if sig[0] as i32 == libc::SIGURG { Ev::Upgrade } else { Ev::End });
                }
            }
        })
        .expect("signal thread");
}

fn set_cloexec(fd: RawFd, on: bool) {
    pty::set_cloexec(fd, on);
}

/// Our own executable, to notice when an upgrade replaces it.
struct Binary {
    path: PathBuf,
    id: Option<(u64, u64, std::time::SystemTime)>,
}

impl Binary {
    fn current() -> Binary {
        let path = std::env::current_exe().unwrap_or_default();
        let id = Self::identity(&path);
        Binary { path, id }
    }

    fn identity(path: &std::path::Path) -> Option<(u64, u64, std::time::SystemTime)> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(path).ok()?;
        Some((m.dev(), m.ino(), m.modified().ok()?))
    }

    fn changed(&self) -> bool {
        let now = Self::identity(&self.path);
        now.is_some() && now != self.id
    }
}

/// Become the new version, handing it the shells.
fn upgrade(st: &St, binary: &Binary, listener: &UnixListener, lock: &File) {
    let s = st.lock().unwrap();
    let mut carried = Carried { listener: listener.as_raw_fd(), lock: lock.as_raw_fd(), env: s.env.clone(), shells: Vec::new() };
    for (&id, sh) in &s.shells {
        let mut term = sh.term.lock();
        let title = sh.title.lock().unwrap().clone();
        let replay = replay_of(&mut term, title.as_deref(), &sh.shared);
        carried.shells.push(CarriedShell { id, fd: sh.master.as_raw_fd(), pid: sh.pid, grid: sh.grid, title, replay });
    }
    let fds: Vec<RawFd> = carried.shells.iter().map(|c| c.fd).chain([carried.listener, carried.lock]).collect();
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let file = dir.join(format!("olo-termd-{}.json", std::process::id()));
    if let Err(e) = std::fs::write(&file, serde_json::to_vec(&carried).unwrap_or_default()) {
        log(format!("could not upgrade: {e}"));
        return;
    }
    for &fd in &fds {
        set_cloexec(fd, false);
    }
    log(format!("upgraded: re-executing with {} shells", carried.shells.len()));
    let mut cmd = std::process::Command::new(&binary.path);
    olo_xdg::upgrade_env(&mut cmd);
    let e = olo_xdg::exec_self(cmd.env(RESTORE_ENV, &file));
    log(format!("could not re-execute: {e}"));
    for &fd in &fds {
        set_cloexec(fd, true);
    }
    let _ = std::fs::remove_file(file);
}

/// Start Terminal again, to show the shells it left behind.
/// A new shell's environment: Terminal's, with the shell's id
/// (olo-complete's session for it: its recent text is kept under it,
/// `write_tail`) and the shell it stands in for; not the ones of the shell
/// Terminal was started from, if it was (they'd come twice, and a shell
/// reading the other would take that tab's text for its own).
fn shell_env(base: &[(String, String)], id: u64, restore: Option<u64>) -> Vec<(String, String)> {
    use olo_complete::protocol::{SHELL_ID_ENV, SHELL_RESTORED_ENV};
    let mut env: Vec<(String, String)> = base.iter().filter(|(k, _)| k != SHELL_ID_ENV && k != SHELL_RESTORED_ENV).cloned().collect();
    env.push((SHELL_ID_ENV.to_owned(), format!("{id:x}")));
    if let Some(from) = restore {
        env.push((SHELL_RESTORED_ENV.to_owned(), format!("{from:x}")));
    }
    env
}

fn relaunch(env: &[(String, String)]) {
    let exe = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("olo-terminal"))).filter(|p| p.exists());
    let mut cmd = std::process::Command::new(exe.unwrap_or_else(|| "olo-terminal".into()));
    cmd.env_clear().envs(env.iter().cloned()).stdin(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            log("Terminal went away; starting it again");
            std::thread::spawn(move || child.wait());
        }
        Err(e) => log(format!("could not start Terminal: {e}")),
    }
}

/// Is the session we belong to still there to show windows in?
fn session_alive() -> bool {
    let alive = match std::fs::read_to_string(wire::session_pid_path()).ok().and_then(|p| p.trim().parse::<i32>().ok()) {
        // SAFETY: signal 0 only checks the process exists.
        Some(pid) => unsafe { libc::kill(pid, 0) == 0 },
        None => true,
    };
    alive && wire::wayland_socket().exists()
}

/// Keep the shells that have printed since they last were, on a thread
/// of its own (`busy` while it does).
fn keep_changed(st: &St, busy: &Arc<AtomicBool>) {
    let mut s = st.lock().unwrap();
    // (Before looking: what prints from now on is for the next keep.)
    PRINTED.store(false, Ordering::Release);
    let changed: Vec<_> = s
        .shells
        .iter_mut()
        .filter_map(|(&id, sh)| {
            let now = sh.output.load(Ordering::Relaxed);
            (now != std::mem::replace(&mut sh.kept, now)).then(|| (id, sh.term.clone(), sh.shared.clone()))
        })
        .collect();
    if changed.is_empty() {
        return;
    }
    busy.store(true, Ordering::Release);
    drop(s);
    let (st, busy) = (st.clone(), busy.clone());
    std::thread::Builder::new()
        .name("keep".into())
        .spawn(move || {
            for (id, term, shared) in changed {
                keep(id, &term, &shared);
                // It ended meanwhile.
                if !st.lock().unwrap().shells.contains_key(&id) {
                    let _ = std::fs::remove_file(kept_path(id));
                }
            }
            busy.store(false, Ordering::Release);
        })
        .expect("keep thread");
}

/// Take Terminals' connections on `listener`.
fn accept(st: St, listener: &UnixListener) {
    static CONN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let listener = listener.try_clone().expect("listener");
    std::thread::Builder::new()
        .name("accept".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (st, c) = (st.clone(), CONN.fetch_add(1, Ordering::Relaxed) + 1);
                std::thread::Builder::new().name("client".into()).spawn(move || serve(st, stream, c)).expect("client thread");
            }
        })
        .expect("accept thread");
}

fn run(st: St, events: mpsc::Receiver<Ev>, mut listener: UnixListener, lock: File) -> ! {
    let binary = Binary::current();
    accept(st.clone(), &listener);
    // The socket there should be the one we listen on.
    let ino = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| std::os::unix::fs::MetadataExt::ino(&m));
    let path = wire::socket_path();
    let mut ours = ino(&path);
    let mut relaunch_at: Option<Instant> = None;
    let mut relaunched: VecDeque<Instant> = VecDeque::new();
    let mut idle_since: Option<Instant> = None;
    let mut kept_at = Instant::now();
    let keeping = Arc::new(AtomicBool::new(false));
    forget_old_kept();
    // The socket deleted or replaced, or its folder gone: from the
    // kernel, not by looking on a timer.
    let socket_events = st.lock().unwrap().events.clone();
    let _watch = olo_kit_base::watch::watch([path.clone()], move |_| {
        let _ = socket_events.send(Ev::Socket);
    });
    loop {
        let printed = PRINTED.load(Ordering::Acquire);
        if printed && kept_at.elapsed() >= KEEP_EVERY {
            // (Still keeping the last time: next time round.)
            kept_at = Instant::now();
            if !keeping.load(Ordering::Acquire) {
                keep_changed(&st, &keeping);
            }
        }
        // Asleep until something happens or is due: a keep (once a shell
        // has printed), a Terminal to start again, the linger's end.
        let due = [PRINTED.load(Ordering::Acquire).then(|| kept_at + KEEP_EVERY), relaunch_at, idle_since.map(|t| t + LINGER)].into_iter().flatten().min();
        let event = match due {
            Some(t) => events.recv_timeout(t.saturating_duration_since(Instant::now())),
            None => events.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match event {
            Ok(Ev::Exited(id)) => {
                st.lock().unwrap().shells.remove(&id);
                // It ended on its own: nothing to bring back.
                let _ = std::fs::remove_file(kept_path(id));
            }
            Ok(Ev::Gone { bye }) => {
                if !bye {
                    relaunch_at = Some(Instant::now() + RELAUNCH_AFTER);
                }
            }
            Ok(Ev::Upgrade) => {
                if binary.changed() {
                    upgrade(&st, &binary, &listener, &lock);
                }
            }
            Ok(Ev::Restart) => upgrade(&st, &binary, &listener, &lock),
            Ok(Ev::End) => {
                let deadline = Instant::now() + Duration::from_secs(1);
                while keeping.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let s = st.lock().unwrap();
                // Terminals keep their windows as they are for next time,
                // and each shell is kept to come back in them.
                for c in s.clients.values() {
                    // (A body, so the backlog says when it has gone out.)
                    c.outbox.send(Frame::new(wire::ENDING, 0, b"end".to_vec()));
                }
                std::thread::scope(|scope| {
                    for (&id, sh) in &s.shells {
                        let (term, shared) = (&sh.term, &sh.shared);
                        scope.spawn(move || keep(id, term, shared));
                    }
                });
                // Their recent text for olo-complete goes with them (a
                // restored tab's shell writes its own).
                for &id in s.shells.keys() {
                    if let Some(p) = olo_complete::protocol::tail_path(id) {
                        let _ = std::fs::remove_file(p);
                    }
                }
                let deadline = Instant::now() + Duration::from_millis(200);
                while s.clients.values().any(|c| c.outbox.backlog.load(Ordering::Acquire) > 0) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                for sh in s.shells.values() {
                    sh.hang_up();
                }
                if ino(&path) == ours {
                    let _ = std::fs::remove_file(&path);
                }
                std::process::exit(0);
            }
            Ok(Ev::Printed | Ev::Socket) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => unreachable!("we hold a sender"),
        }
        if ours.is_none() || ino(&path) != ours {
            if ours.is_some() && path.exists() {
                log("another olo-termd has our socket; ending");
                let _ = st.lock().unwrap().events.send(Ev::End);
            } else if !path.parent().is_some_and(|d| d.exists()) {
                log("the session's runtime directory has gone; ending");
                let _ = st.lock().unwrap().events.send(Ev::End);
            } else {
                // Deleted from under us: listen again, so Terminal can
                // find its shells.
                match UnixListener::bind(&path) {
                    Ok(l) => {
                        log("our socket had gone; listening again");
                        accept(st.clone(), &l);
                        listener = l;
                        ours = ino(&path);
                    }
                    Err(e) => log(format!("can't listen again: {e}")),
                }
            }
        }
        let s = st.lock().unwrap();
        let now = Instant::now();
        if !s.clients.is_empty() {
            relaunch_at = None;
            idle_since = None;
            continue;
        }
        if s.shells.is_empty() {
            relaunch_at = None;
            let since = *idle_since.get_or_insert(now);
            if now.duration_since(since) >= LINGER {
                if ino(&path) == ours {
                    let _ = std::fs::remove_file(&path);
                }
                std::process::exit(0);
            }
            continue;
        }
        idle_since = None;
        if relaunch_at.is_some_and(|t| now >= t) {
            relaunch_at = None;
            relaunched.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
            if relaunched.len() < RELAUNCHES && session_alive() {
                relaunched.push_back(now);
                relaunch(&s.env);
            }
        }
    }
}

/// Wait (a little) for the lock that says we're the one running.
fn take_lock(file: &File) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // SAFETY: flock on our own descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Who we are, for Terminal to stop us if we stop answering.
fn say_pid(lock: &mut File) {
    use std::io::Seek;
    let _ = lock.set_len(0);
    let _ = lock.rewind();
    let _ = write!(lock, "{}", std::process::id());
}

/// A thread every key and its echo pass through (a client's reader and
/// writer, a shell's PTY reader and writer): at the shell's tier
/// (`olo_protocol::performance::SHELL_NICE`, rtkit), above other
/// programs' builds in the same cgroup, as olo-session's and Deskbar's
/// are. Each thread asks for itself (rtkit's high priority is reset in
/// threads and processes started from one), and a shell started from one
/// is put back at nice 0 before it runs (pty.rs). Measured, a byte
/// through four processes' pipes as the echo goes, with eight nice-0
/// burners on the same eight cores: at nice 0 p99 2.1 ms, worst 31.7 ms;
/// at −5 p99 0.75 ms, worst 2.8 ms (2026-11-15). Asked for again if
/// rtkit says no (`raise_self_patiently`: a session coming back starts
/// more of these at once than rtkit gives in a burst). Terminal's own
/// three on the path (its reader and writer of this daemon, and each
/// shell's output) are at the same tier (client.rs, `echo_path`).
fn echo_path() {
    olo_system::priority::raise_self_patiently(olo_protocol::performance::SHELL_NICE);
}

/// Become a daemon: the parent waits for the child to say it's listening
/// (or that another one is), then exits.
fn daemonize() -> OwnedFd {
    let mut fds = [0; 2];
    // SAFETY: fork before any threads; the parent only reads and exits.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            panic!("pipe: {}", std::io::Error::last_os_error());
        }
        match libc::fork() {
            -1 => panic!("fork: {}", std::io::Error::last_os_error()),
            0 => {
                libc::close(fds[0]);
                libc::setsid();
                OwnedFd::from_raw_fd(fds[1])
            }
            _ => {
                libc::close(fds[1]);
                let mut b = [0u8; 1];
                let n = libc::read(fds[0], b.as_mut_ptr().cast(), 1);
                libc::_exit(if n == 1 { 0 } else { 1 });
            }
        }
    }
}

fn main() {
    olo_crash::install();
    // A session or install from before the rename (Tabula) carries on.
    olo_xdg::legacy::adopt();
    let carried: Option<Carried> = std::env::var_os(RESTORE_ENV).and_then(|path| {
        let text = std::fs::read(&path).ok();
        let _ = std::fs::remove_file(&path);
        // SAFETY: nothing else reads the environment yet.
        unsafe { std::env::remove_var(RESTORE_ENV) };
        serde_json::from_slice(&text?).ok()
    });
    let (events_tx, events) = mpsc::channel();
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let st: St = Arc::new(Mutex::new(State { shells: HashMap::new(), clients: HashMap::new(), seq: 0, env: Vec::new(), events: events_tx.clone(), started }));
    // Shells start where Terminal says; we sit in the home directory.
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::env::set_current_dir(home);
    }
    let (listener, lock) = match carried {
        Some(c) => {
            set_cloexec(c.listener, true);
            set_cloexec(c.lock, true);
            // SAFETY: our previous self passed these to us alone.
            let (listener, mut lock) = unsafe { (UnixListener::from_raw_fd(c.listener), File::from_raw_fd(c.lock)) };
            say_pid(&mut lock);
            let mut s = st.lock().unwrap();
            s.env = c.env;
            for sh in c.shells {
                match pty::Pty::adopt(sh.fd, sh.pid) {
                    Ok(p) => new_shell(&mut s, sh.id, p, sh.grid, Some(&sh.replay), sh.title),
                    Err(e) => log(format!("lost shell {}: {e}", sh.id)),
                }
            }
            // Each restored PTY reader collects its shell's exit status.
            // Relaunched Terminal windows also remain children across exec.
            let shells: Vec<_> = s.shells.values().map(|sh| sh.pid).collect();
            olo_kit_base::restore::reap_inherited_except(&shells);
            log(format!("upgraded, with {} shells", s.shells.len()));
            (listener, lock)
        }
        None => {
            let ready = daemonize();
            let mut lock = File::options().create(true).truncate(false).write(true).open(wire::lock_path()).expect("lock file");
            if !take_lock(&lock) {
                // Another one is running.
                let _ = File::from(ready).write_all(b"1");
                return;
            }
            say_pid(&mut lock);
            let path = wire::socket_path();
            let _ = std::fs::remove_file(&path);
            let listener = match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(e) => {
                    log(format!("could not listen on {}: {e}", path.display()));
                    std::process::exit(1);
                }
            };
            let _ = File::from(ready).write_all(b"1");
            (listener, lock)
        }
    };
    // Keep stdin from holding anything open.
    if let Ok(null) = File::open("/dev/null") {
        // SAFETY: replacing our stdin with /dev/null.
        unsafe { libc::dup2(null.as_raw_fd(), 0) };
    }
    watch(events_tx);
    run(st, events, listener, lock);
}

fn spawn_cwd_for_child(requested: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    requested.or(home)
}

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;

#[cfg(test)]
mod tests {
    use alacritty_terminal::{
        event::VoidListener,
        term::{Config, Term},
        vte::ansi::Processor,
    };

    #[test]
    fn local_files_restore_uses_saved_settings_and_survives_a_broken_file() {
        super::test_language::in_language("en", || {
            use std::{fs, time::{Duration, SystemTime}};
            let dir = super::test_dir::new("replay-");
            let settings = dir.path().join("app_server.json");
            let kept = dir.path().join("shell.z");
            let replay = || {
                use std::io::Write;
                let mut pack = flate2::write::ZlibEncoder::new(fs::File::create(&kept).unwrap(), flate2::Compression::fast());
                pack.write_all(b"Amber\r\n").unwrap();
                let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_794_614_400 + 15 * 3600 + 21 * 60);
                pack.finish().unwrap().set_modified(when).unwrap();
                super::restore_clock(&settings, None);
                String::from_utf8(super::take_kept(&kept).unwrap()).unwrap()
            };
            let default = replay();
            assert!(default.contains("Restored from Nov 14, 2026, 3:21 PM"), "{default}");
            fs::write(&settings, r#"{"language":"ja","clock":{"twenty_four_hour":true}}"#).unwrap();
            let saved = replay();
            fs::write(&settings, "{").unwrap();
            assert_eq!(replay(), default);
            assert!(saved.starts_with("Amber\r\n") && saved.contains("2026年11月14日 15:21") && !saved.contains("Restored from"), "{saved}");
        });
    }

    /// A Terminal started from a Terminal shell: its shells have their own
    /// id, once, not that shell's too.
    #[test]
    fn a_shell_has_one_id_its_own() {
        use super::shell_env;
        let base = vec![("HOME".to_owned(), "/home/sam".to_owned()), ("OLO_SHELL_ID".to_owned(), "b58c".to_owned()), ("OLO_SHELL_RESTORED".to_owned(), "a1".to_owned())];
        let env = shell_env(&base, 0xe7fe, None);
        assert_eq!(env, [("HOME".to_owned(), "/home/sam".to_owned()), ("OLO_SHELL_ID".to_owned(), "e7fe".to_owned())]);
        let env = shell_env(&base, 0xe7fe, Some(0x42));
        assert_eq!(env.iter().filter(|(k, _)| k.starts_with("OLO_SHELL")).count(), 2);
        assert!(env.contains(&("OLO_SHELL_RESTORED".to_owned(), "42".to_owned())));
    }

    #[test]
    fn the_tail_joins_wrapped_lines_and_keeps_the_last() {
        let size = super::Size { cols: 30, rows: 6 };
        let mut t = Term::new(Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        let mut feed = |t: &mut Term<VoidListener>, s: &str| parser.advance(t, s.as_bytes());
        for i in 0..10 {
            feed(&mut t, &format!("line {i}\r\n"));
        }
        // A command longer than the screen is wide, wrapped over three rows.
        feed(&mut t, "me@box:~/x$ claude --dangerously-skip-permissions --resume 00000000\r\nme@box:~/x$ cl");
        let text = super::tail_text(t.grid(), 3);
        assert_eq!(text, "line 9\nme@box:~/x$ claude --dangerously-skip-permissions --resume 00000000\nme@box:~/x$ cl");
    }

    #[test]
    fn spawn_cwd_passes_through_without_daemon_stat_and_child_falls_back_on_bad_dir() {
        let missing = std::path::PathBuf::from("/var/tmp/olo-termd-does-not-exist-987654321");
        let home = std::path::PathBuf::from("/home/sam");
        // Must pass requested path straight to the child without calling stat(2) in termd.
        assert_eq!(super::spawn_cwd_for_child(Some(missing.clone()), Some(home.clone())), Some(missing.clone()));
        assert_eq!(super::spawn_cwd_for_child(None, Some(home.clone())), Some(home));
        assert_eq!(super::spawn_cwd_for_child(None, None), None);

        // Spawning a real child with a nonexistent cwd still succeeds because
        // `chdir` failure in the child leaves it in the inherited cwd.
        let cmd = vec!["/bin/sh".to_owned(), "-c".to_owned(), "pwd".to_owned()];
        let size = alacritty_terminal::event::WindowSize { num_cols: 80, num_lines: 24, cell_width: 8, cell_height: 16 };
        let env = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned()), ("HOME".to_owned(), "/var/tmp".to_owned())];
        let p = super::pty::Pty::spawn(Some(&cmd), Some(&missing), size, &env).expect("spawn child with missing cwd");
        let mut status = 0;
        // SAFETY: waiting on the child we just spawned.
        unsafe { libc::waitpid(p.pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "child failed with status {status}");
    }

    /// A shell in a PTY of its own for the tests below: `script` run by
    /// sh in /var/tmp, in front; the daemon's side of it (its `Shared`,
    /// and a Term with olo-termd's own listener, so its titles reach
    /// `said` as they do there).
    struct Shell {
        pid: i32,
        master: std::os::fd::OwnedFd,
    }

    impl Shell {
        fn start(script: &str) -> Shell {
            let cmd = vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()];
            let size = alacritty_terminal::event::WindowSize { num_cols: 80, num_lines: 24, cell_width: 8, cell_height: 16 };
            let env = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned()), ("HOME".to_owned(), "/var/tmp".to_owned())];
            let p = super::pty::Pty::spawn(Some(&cmd), Some(std::path::Path::new("/var/tmp")), size, &env).expect("spawn");
            let shell = Shell { pid: p.pid, master: p.master };
            // (Once it's its own process group's, in front.)
            let s = shell.shared();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !s.shell_in_front() {
                assert!(std::time::Instant::now() < until, "the shell never had the terminal");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            shell
        }

        /// A `Shared` of this shell's (as olo-termd's, and as Terminal's
        /// once attached).
        fn shared(&self) -> super::io::Shared {
            use std::sync::atomic::Ordering;
            let s = super::io::Shared::new((8, 16), super::io::Size { cols: 80, rows: 24 }, super::colors::Scheme::light());
            s.pid.store(self.pid, Ordering::Relaxed);
            *s.pty.lock().unwrap() = self.master.try_clone().ok();
            s
        }

        /// The daemon's emulator of it, with olo-termd's listener.
        fn daemon(&self) -> (std::sync::Arc<super::io::Shared>, Term<super::Listener>) {
            let shared = std::sync::Arc::new(self.shared());
            let (writer, _) = std::sync::mpsc::channel();
            let listener = super::Listener { title: Default::default(), attached: Default::default(), writer, shared: shared.clone() };
            (shared, Term::new(Config::default(), &super::io::Size { cols: 80, rows: 24 }, listener))
        }

        /// What a Terminal attaching makes of the daemon's replay: where
        /// it then has the shell, by its word.
        fn attached(&self, replay: &[u8], client: &super::io::Shared) -> Option<std::path::PathBuf> {
            let mut theirs = Term::new(Config::default(), &super::io::Size { cols: 80, rows: 24 }, VoidListener);
            super::io::Feeder::default().feed_replay(&mut theirs, client, replay, &mut Vec::new());
            let now = client.shell_cwd();
            client.said.lock().unwrap().followed(now.as_deref())
        }
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            // SAFETY: ending and reaping the child we spawned.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                libc::waitpid(self.pid, std::ptr::null_mut(), 0);
            }
        }
    }

    /// A title of this computer and user saying `dir`, as a shell's prompt
    /// sets it.
    fn title_of(dir: &str) -> Vec<u8> {
        let here = super::said::here();
        format!("\x1b]2;{}@{}:{dir}\x07", here.user, here.host).into_bytes()
    }

    /// What a shell says of where it is by OSC 7, while it has the
    /// terminal, olo-termd keeps, and its replay says again to a Terminal
    /// attaching (`replay_of`, as attach and upgrade make it): there it
    /// has its folder again with no new prompt.
    #[test]
    fn an_osc_7_folder_survives_a_reattach() {
        let shell = Shell::start("exec sleep 10");
        let (daemon, mut term) = shell.daemon();
        super::io::Feeder::default().feed(&mut term, &daemon, b"\x1b]7;file:///var/tmp/olo-said\x07$ ", &mut Vec::new());
        let replay = super::replay_of(&mut term, None, &daemon);
        assert_eq!(shell.attached(&replay, &shell.shared()), Some(std::path::PathBuf::from("/var/tmp/olo-said")));
    }

    /// A newer title than its OSC 7 (a brush prompt saying it by both, then
    /// by its title): the replay says where it is now, never the older.
    #[test]
    fn a_newer_title_is_what_a_reattach_has() {
        let shell = Shell::start("exec sleep 10");
        if super::said::here().user.is_empty() || super::said::here().host.is_empty() {
            return;
        }
        let (daemon, mut term) = shell.daemon();
        let mut feeder = super::io::Feeder::default();
        feeder.feed(&mut term, &daemon, b"\x1b]7;file:///var/tmp/olo-a\x07$ ", &mut Vec::new());
        feeder.feed(&mut term, &daemon, &title_of("/var/tmp/olo-b"), &mut Vec::new());
        let title = Some(format!("{}@{}:/var/tmp/olo-b", super::said::here().user, super::said::here().host));
        let replay = super::replay_of(&mut term, title.as_deref(), &daemon);
        assert_eq!(shell.attached(&replay, &shell.shared()), Some(std::path::PathBuf::from("/var/tmp/olo-b")));
    }

    /// A shell whose process follows its `cd` (bash's), moved since it
    /// last said where it is: nothing replayed of it; the Terminal
    /// attaching reads its process instead.
    #[test]
    fn a_moved_shell_has_no_old_word_replayed() {
        let shell = Shell::start("sleep 0.3; cd /; exec sleep 10");
        let (daemon, mut term) = shell.daemon();
        super::io::Feeder::default().feed(&mut term, &daemon, b"\x1b]7;file:///var/tmp/olo-old\x07$ ", &mut Vec::new());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while daemon.shell_cwd().as_deref() != Some(std::path::Path::new("/")) {
            assert!(std::time::Instant::now() < until, "the shell never moved");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let replay = super::replay_of(&mut term, None, &daemon);
        assert!(!replay.windows(4).any(|w| w == b"\x1b]7;"), "no folder said again");
        assert_eq!(shell.attached(&replay, &shell.shared()), None);
    }

    /// A program in front of the shell as Terminal attaches (an editor):
    /// the replay's folder is the daemon's word for the shell, kept all
    /// the same; fed as live output, it would be the program's, dropped.
    #[test]
    fn a_reattach_with_a_program_in_front_keeps_the_shells_folder() {
        use std::sync::atomic::Ordering;
        let shell = Shell::start("exec sleep 10");
        let (daemon, mut term) = shell.daemon();
        super::io::Feeder::default().feed(&mut term, &daemon, b"\x1b]7;file:///var/tmp/olo-work\x07$ ", &mut Vec::new());
        let replay = super::replay_of(&mut term, None, &daemon);
        // (The client's shell not the one in front: its pid another's,
        // this test's, whose folder it reads, as a program's in front.)
        let client = shell.shared();
        client.pid.store(std::process::id() as i32, Ordering::Relaxed);
        assert!(!client.shell_in_front());
        let mut theirs = Term::new(Config::default(), &super::io::Size { cols: 80, rows: 24 }, VoidListener);
        super::io::Feeder::default().feed(&mut theirs, &client, &replay, &mut Vec::new());
        assert!(!client.said.lock().unwrap().has_word(), "live output of a program in front: not the shell's");
        let now = client.shell_cwd();
        super::io::Feeder::default().feed_replay(&mut theirs, &client, &replay, &mut Vec::new());
        assert_eq!(client.said.lock().unwrap().followed(now.as_deref()), Some(std::path::PathBuf::from("/var/tmp/olo-work")));
    }
}
