//! Local Unix-socket JSON-lines server & client for `olo-armadad` + `oa` CLI,
//! plus `SIGURG` hot-upgrade FD handoff handling.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use olo_armada_core::ArmadaEngine;
use olo_armada_proto::{CallerContext, ENV_SOCK, RpcEnvelope, RpcReply, SOCKET_NAME, ServerPush};
use olo_armada_pty::pty::write_handoff_file;

static RELOAD_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The pipe the signal's handler writes to, to wake the thread that tells the main one.
static RELOAD_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn handle_sigurg(_sig: libc::c_int) {
    RELOAD_REQUESTED.store(true, Ordering::SeqCst);
    let fd = RELOAD_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe; the pipe's end is never closed while the
        // daemon runs, and it doesn't block (a full pipe has a waking pending already). The
        // interrupted code's errno is put back.
        unsafe {
            let errno = *libc::__errno_location();
            libc::write(fd, b"r".as_ptr().cast(), 1);
            *libc::__errno_location() = errno;
        }
    }
}

/// The self-pipe a reload's signal wakes the daemon through: its reading end.
fn reload_pipe() -> Result<std::fs::File, String> {
    use std::os::fd::FromRawFd as _;
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: pipe2 fills the two descriptors; each is owned from here (the reading end by
    // the file returned, the writing end by the handler for as long as the daemon runs).
    unsafe {
        if libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(format!("pipe: {}", std::io::Error::last_os_error()));
        }
        let flags = libc::fcntl(ends[1], libc::F_GETFL);
        libc::fcntl(ends[1], libc::F_SETFL, flags | libc::O_NONBLOCK);
        RELOAD_PIPE.store(ends[1], Ordering::SeqCst);
        Ok(std::fs::File::from_raw_fd(ends[0]))
    }
}

/// Default state directory for `olo-armadad` under `$HOME/.local/state/olo-armada`.
pub fn default_state_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OLO_ARMADA_STATE_DIR")
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    // (No HOME: a path nothing is at. The daemon refuses to start without one, saying so,
    // and a client finds no daemon there.)
    let home = std::env::var("HOME").ok().filter(|h| h.starts_with('/')).unwrap_or_else(|| "/nonexistent".into());
    PathBuf::from(home).join(".local/state/olo-armada")
}

/// Default Unix socket path (`$OLO_ARMADA_SOCK` or `$STATE_DIR/armadad.sock`).
pub fn default_socket_path() -> PathBuf {
    if let Ok(s) = std::env::var(ENV_SOCK)
        && !s.is_empty()
    {
        return PathBuf::from(s);
    }
    default_state_dir().join(SOCKET_NAME)
}

/// The socket `oa` asks: [`default_socket_path`], save in a process of an agent's
/// (`OLO_ARMADA_AGENT` or `OLO_ARMADA_TREE` set) that has lost its own socket from its
/// environment (`OLO_ARMADA_SOCK`): the people's is never asked in its place (the daemon
/// would refuse it, in words; this says it first). A state folder named (a scratch
/// daemon's) is asked as named.
pub fn client_socket_path() -> Result<PathBuf, String> {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if !set(ENV_SOCK) && !set("OLO_ARMADA_STATE_DIR") && (set(olo_armada_proto::ENV_AGENT) || set(olo_armada_proto::ENV_TREE)) {
        let who = [olo_armada_proto::ENV_TREE, olo_armada_proto::ENV_AGENT].iter().filter_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).collect::<Vec<_>>().join("/");
        return Err(format!(
            "this is a process of agent `{who}`, and its own socket isn’t in its environment ({ENV_SOCK}): `oa` doesn’t ask the daemon’s own socket, the people’s, in its place. Give it {ENV_SOCK} again (it is in the agent’s terminal’s environment)"
        ));
    }
    Ok(default_socket_path())
}

/// Why `oa` couldn't reach the daemon at `sock_path` (`e`), in words. In an agent's process
/// asking on its own socket (`OLO_ARMADA_SOCK`), what it means for the agent: its socket
/// gone (its run's folder removed) or not answered, it can't reach the daemon till it is
/// started again, and a person is to be told; never another socket to try (the daemon
/// answers an agent only on its own, and the people's would refuse it).
pub fn connect_failed(sock_path: &Path, e: &std::io::Error) -> String {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let own = std::env::var_os(ENV_SOCK).is_some_and(|s| Path::new(&s) == sock_path);
    if own && (set(olo_armada_proto::ENV_AGENT) || set(olo_armada_proto::ENV_TREE)) {
        let what = match e.kind() {
            std::io::ErrorKind::NotFound => "is gone: its run's sockets were removed",
            std::io::ErrorKind::ConnectionRefused => "doesn't answer: nothing listens on it now (the daemon stopped, or its sockets were replaced)",
            _ => "can't be reached",
        };
        return format!(
            "this agent's own socket to the daemon ({}) {what} ({e}). Until it is started again it can't reach the daemon: no `oa` (messages, slots, the board, files) and no SSH agent. Tell a person, in your answer, that it must be started again. Don't look for another socket: the daemon answers an agent on its own alone",
            sock_path.display()
        );
    }
    format!("cannot connect to `olo-armadad` at {}: {e}", sock_path.display())
}

/// Send one RPC request over the local Unix socket and read its reply.
pub fn unix_rpc(sock_path: &Path, env: &RpcEnvelope) -> Result<RpcReply, String> {
    unix_rpc_at(sock_path, env, olo_armada_proto::WIRE_LEVEL)
}

/// [`unix_rpc`] for a reader of wire `level`: a bridge's for its client, as the client said it.
/// Its answer waited for as long as the request may take (`oa wait`'s time).
pub fn unix_rpc_at(sock_path: &Path, env: &RpcEnvelope, level: u32) -> Result<RpcReply, String> {
    unix_rpc_within(sock_path, env, level, env.request.answered_within())
}

/// [`unix_rpc_at`], its reply waited for as long as `wait` (a slot asked for, which the
/// daemon may take an hour to give).
pub fn unix_rpc_within(sock_path: &Path, env: &RpcEnvelope, level: u32, wait: Duration) -> Result<RpcReply, String> {
    unix_rpc_tracked(sock_path, env, level, wait).map_err(|e| match e {
        RpcFailure::BeforeRequest(message) | RpcFailure::AfterRequest(message) => message,
    })
}

pub(crate) enum RpcFailure {
    BeforeRequest(String),
    AfterRequest(String),
}

pub(crate) fn unix_rpc_tracked(sock_path: &Path, env: &RpcEnvelope, level: u32, wait: Duration) -> Result<RpcReply, RpcFailure> {
    let before = |e: std::io::Error| RpcFailure::BeforeRequest(e.to_string());
    let after = |e: std::io::Error| RpcFailure::AfterRequest(e.to_string());
    let mut stream = UnixStream::connect(sock_path).map_err(|e| RpcFailure::BeforeRequest(connect_failed(sock_path, &e)))?;
    let _ = stream.set_read_timeout(Some(wait));
    let line = env.line_at(level).map_err(|e| RpcFailure::BeforeRequest(e.to_string()))?;
    // The daemon reads a complete line. After the terminating newline has
    // been sent, the request may act even if we never get a reply.
    stream.write_all(format!("{line}\n").as_bytes()).map_err(before)?;
    stream.flush().map_err(after)?;
    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    reader.read_line(&mut reply_line).map_err(after)?;
    serde_json::from_str(&reply_line).map_err(|e| RpcFailure::AfterRequest(format!("invalid reply from daemon: {e}")))
}

/// This build's word that it takes the people's socket open from the build before it
/// ([`olo_armada_proto::handover`]): in a section of its executable of its own, where that
/// build reads it before it executes this one. (Kept by the linker as the daemon names it
/// at its start; the build script of the daemon the app carries fails where it isn't there.)
#[used]
#[unsafe(link_section = ".olo.handover")]
static TAKES_PEOPLES_SOCKET: [u8; olo_armada_proto::handover::TAKES_PEOPLES_SOCKET.len()] = *olo_armada_proto::handover::TAKES_PEOPLES_SOCKET;

/// This build's word that it takes the jobs' terminals from the build before it, as
/// [`TAKES_PEOPLES_SOCKET`] is kept (ARMADA-HOST-8 B-2).
#[used]
#[unsafe(link_section = ".olo.handover.jobs")]
static TAKES_JOB_TERMINALS: [u8; olo_armada_proto::handover::TAKES_JOB_TERMINALS.len()] = *olo_armada_proto::handover::TAKES_JOB_TERMINALS;

#[used]
#[unsafe(link_section = ".olo.account.runs")]
static ACCOUNT_RUNS: [u8; olo_armada_proto::handover::ACCOUNT_RUNS.len()] = if ArmadaEngine::TAKES_ACCOUNT_RUNS {
    *olo_armada_proto::handover::ACCOUNT_RUNS
} else {
    [0; olo_armada_proto::handover::ACCOUNT_RUNS.len()]
};

#[used]
#[unsafe(link_section = ".olo.accounts")]
static ACCOUNTS: [u8; olo_armada_proto::handover::ACCOUNT_DAEMON.len()] = *olo_armada_proto::handover::ACCOUNT_DAEMON;

/// The most the daemon waits, handing itself to its next build, for what the people's socket
/// has in service to be answered ([`olo_armada_core::endpoints::Asks`]). What isn't answered
/// by then is cut, as all of it was before.
const ANSWERED_WITHIN: Duration = Duration::from_secs(2);

/// The most the daemon waits, before it hands itself to its next build, for the jobs' steps
/// under way to end ([`olo_armada_core::jobs::UpdateHold`]): a start's two saves, or an end's
/// save and its process waited for, each a write or two to the database; and for the watch's
/// tells of agents' ends under way ([`ArmadaEngine::hold_end_tells`]). The people's socket
/// answers meanwhile. A job's step not done by then is said in its project's events, and left
/// as its record says: nothing of it lost, nor run twice.
const STEPS_WITHIN: Duration = Duration::from_secs(10);

/// The people's socket, and the thread that takes its connections, which can stop and go
/// on again: stopped as the daemon hands itself to a build that takes the socket open, what
/// comes meanwhile waits on the socket for that build.
struct People {
    listener: UnixListener,
    /// The file at the socket's path that is this listener's, as it was bound or taken: the
    /// socket is handed over only while the path is that file still.
    file: Option<crate::handoff::FileId>,
    /// What wakes the taking thread (an `eventfd`).
    wake: OwnedFd,
    taking: Mutex<Taking>,
    changed: Condvar,
    /// What it has in service.
    asks: Arc<olo_armada_core::endpoints::Asks>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Taking {
    Yes,
    /// Asked to stop: it stops at its next wake.
    Stop,
    Stopped,
}

impl People {
    fn new(listener: UnixListener, file: Option<crate::handoff::FileId>) -> std::io::Result<Arc<People>> {
        // (Never waited in on a connection that went before it was taken: the stop is heard.)
        listener.set_nonblocking(true)?;
        // SAFETY: a new eventfd; the descriptor is ours.
        let wake = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if wake < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just made, and no one else's.
        let wake = unsafe { OwnedFd::from_raw_fd(wake) };
        Ok(Arc::new(People { listener, file, wake, taking: Mutex::new(Taking::Yes), changed: Condvar::new(), asks: Arc::default() }))
    }

    /// Takes connections, each served on a thread of its own and counted in service from
    /// now; asleep in between, and while stopped.
    fn take(&self, engine: &Arc<ArmadaEngine>) {
        loop {
            let mut fds = [libc::pollfd { fd: self.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: self.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            // SAFETY: two pollfds of ours, for descriptors that live as long as `self`.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    tracing::warn!("the people's socket: {e}");
                    std::thread::sleep(Duration::from_millis(50));
                }
                continue;
            }
            if fds[1].revents != 0 {
                let mut count = [0u8; 8];
                // SAFETY: an eventfd's count read into 8 bytes of ours.
                unsafe { libc::read(self.wake.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) };
                let mut taking = self.taking.lock().unwrap_or_else(|e| e.into_inner());
                if *taking == Taking::Stop {
                    *taking = Taking::Stopped;
                    self.changed.notify_all();
                    while *taking == Taking::Stopped {
                        taking = self.changed.wait(taking).unwrap_or_else(|e| e.into_inner());
                    }
                }
                continue;
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let ask = self.asks.ask();
                    let engine = engine.clone();
                    std::thread::Builder::new().name("armadad-conn".into()).spawn(move || handle_unix_client(engine, stream, ask)).ok();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    tracing::warn!("accept error: {e}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    /// Stops taking connections: whether it has (within a second; else it goes on as it was).
    fn stop(&self) -> bool {
        let mut taking = self.taking.lock().unwrap_or_else(|e| e.into_inner());
        *taking = Taking::Stop;
        let one = 1u64.to_ne_bytes();
        // SAFETY: 8 bytes of ours added to an eventfd's count.
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        let (mut taking, _) = self.changed.wait_timeout_while(taking, Duration::from_secs(1), |t| *t == Taking::Stop).unwrap_or_else(|e| e.into_inner());
        if *taking == Taking::Stopped {
            return true;
        }
        // (Its wake left counted: read at its next wake, where it finds itself asked to take,
        // and goes on.)
        *taking = Taking::Yes;
        false
    }

    /// Takes connections again (the hand-over didn't happen).
    fn go_on(&self) {
        *self.taking.lock().unwrap_or_else(|e| e.into_inner()) = Taking::Yes;
        self.changed.notify_all();
    }

    /// Waits for what it has in service to be answered, starting what that asks to be
    /// started meanwhile: within [`ANSWERED_WITHIN`], asleep while it waits. Whether all was.
    fn answer_what_is_taken(&self, engine: &Arc<ArmadaEngine>) -> bool {
        let by = Instant::now() + ANSWERED_WITHIN;
        let waking = Arc::downgrade(engine);
        self.asks.wake_when_none(Box::new(move || {
            if let Some(engine) = waking.upgrade() {
                engine.ptys.wake_forker();
            }
        }));
        while !self.asks.none() {
            let left = by.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            engine.ptys.serve_spawns_within(left);
        }
        self.asks.stop_waking();
        self.asks.none()
    }
}

/// Waits for the jobs' steps under way to end ([`olo_armada_core::jobs::UpdateHold`]), and
/// the watch's tells of agents' ends, starting what is asked to be started meanwhile: within
/// [`STEPS_WITHIN`], asleep while it waits. Whether all did.
fn steps_ended(engine: &Arc<ArmadaEngine>, jobs: &olo_armada_core::jobs::UpdateHold, ends: &olo_armada_core::engine::EndTellsHold) -> bool {
    let by = Instant::now() + STEPS_WITHIN;
    while jobs.under_way() > 0 || ends.under_way() > 0 {
        let left = by.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        engine.ptys.serve_spawns_within(left);
    }
    jobs.under_way() == 0 && ends.under_way() == 0
}

/// Where this executable is installed, for re-executing the build that replaced it: once the
/// file a process runs from is renamed over, the kernel calls it "… (deleted)", and executing
/// that name fails, so an upgraded daemon never took its new build up.
fn installed_path(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(path) => PathBuf::from(path),
        None => exe,
    }
}

/// Run the persistent `olo-armadad` Unix socket server with `SIGURG` hot-upgrade handoff.
pub fn run_daemon(state_dir: PathBuf, sock_path: PathBuf) -> Result<(), String> {
    // (Its home holds its state and the account's temporary folder: a daemon without one
    // stops, saying so, rather than keep either where another account reaches.)
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or_else(|| "HOME isn’t set (or isn’t a path from /): olo-armadad keeps its state and the account’s temporary folder (~/tmp) in the account’s home, so it needs HOME".to_owned())?;
    let user = std::env::var("USER").unwrap_or_else(|_| olo_armada_proto::DEFAULT_HOST_USER.into());
    // (Said with the folder's name: "io error: Permission denied" in a journal names nothing to mend.)
    std::fs::create_dir_all(&state_dir).map_err(|e| format!("cannot create its state folder {}: {e}", state_dir.display()))?;
    // (No other process of the account's, an agent's among them, reads this process's memory
    // or its descriptors (`ptrace`, `/proc/PID/mem` and `fd`): the vault's secrets are in it.)
    // SAFETY: a plain prctl of this process.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };

    // This build's words, named where the linker keeps them ([`TAKES_PEOPLES_SOCKET`],
    // [`TAKES_JOB_TERMINALS`]).
    std::hint::black_box(&ACCOUNTS);
    std::hint::black_box(&ACCOUNT_RUNS);
    std::hint::black_box(&TAKES_PEOPLES_SOCKET);
    std::hint::black_box(&TAKES_JOB_TERMINALS);
    // Named as it is however it was started. (Executed from its descriptor, as a build
    // handing itself over executes the next, a kernel without "exec: fix up /proc/pid/comm
    // in the execveat(AT_EMPTY_PATH) case" (6.14; 6.12 has it from 6.12.14, so every Debian
    // 13) names a program by that descriptor's number: `ps` would show "9" for the daemon,
    // and `pgrep olo-armadad` find none.)
    // SAFETY: a name of fewer than 16 bytes, ended by a zero, for this thread, the process's
    // first (run_daemon is called on it), whose name is the process's.
    unsafe { libc::prctl(libc::PR_SET_NAME, c"olo-armadad".as_ptr(), 0, 0, 0) };
    // What the build before handed over (an update in place), and what it said in this
    // process's environment, read and taken out of it before any thread runs (the engine
    // starts some): the folder its agents' sockets are in believed only where its plan is
    // this start's. (Believed first, a folder named by a service's environment at a cold
    // start had its folders taken for runs, and those not running removed.)
    let token = crate::handoff::given_token();
    // (The people's socket, where the build before kept it listening for this one: its
    // asks made meanwhile wait on it.)
    let handed = match crate::handoff::peoples_socket(&state_dir, token.as_deref(), &sock_path) {
        Some(Ok(listener)) => Some(listener),
        Some(Err(why)) => {
            tracing::warn!(socket = %sock_path.display(), "the people's socket the build before handed over isn't taken ({why}): bound again here");
            None
        }
        None => None,
    };
    // (Another daemon of this account's running: nothing here is touched, its agents'
    // folders and what a build handed it least of all. A build updating in place finds no
    // listener but the one it was handed: one of a build that kept its own closed as it
    // executed.)
    if handed.is_none() && UnixStream::connect(&sock_path).is_ok() {
        return Err(format!("olo-armadad is already listening at {}", sock_path.display()));
    }
    let handed_root = std::env::var_os(olo_armada_core::screens::AGENTS_ROOT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    // SAFETY: at the daemon's start, before any thread reads the environment.
    unsafe { std::env::remove_var(olo_armada_core::screens::AGENTS_ROOT_ENV) };
    // (The account's temporary folder, `~/tmp` (or the one a test's daemon is given): this
    // process's own, and so that of everything it starts that doesn't have one of its own.)
    let temp = olo_armada_core::temp::AccountTemp::for_daemon(&home, &state_dir);
    for (k, v) in temp.account_env() {
        // SAFETY: at the daemon's start, before any thread reads the environment.
        unsafe { std::env::set_var(k, v) };
    }
    if let Some(why) = temp.refused() {
        tracing::warn!(folder = %temp.root().display(), "the account's temporary folder isn't used: {why}");
    }
    let handoff_path = state_dir.join("handoff.json");
    let (terminals, terminals_file, handed_over) = crate::handoff::take_terminals(&handoff_path);
    let taken = crate::handoff::take(&state_dir, terminals, terminals_file, token);
    // (The account's own daemon asks the account's Token Pool; one with its state elsewhere
    // (a test's, a lint's, a live run's) asks none, unless one is named for it: its agents
    // and requests never reached the account's pool through it.)
    let pool = olo_armada_core::pool::PoolAt::for_daemon(&home, &state_dir);
    tracing::info!(?pool, "the Token Pool it asks");
    let engine = ArmadaEngine::open(state_dir.clone(), sock_path.clone(), home.clone(), user, handed_root.as_deref().filter(|_| taken.ours), temp, pool)
        .map_err(|e| format!("cannot open its state in {}: {e}", state_dir.display()))?;
    // (Every run starts under this program as its init, which ends all of it with it and is
    // how the daemon knows whose a process is: a daemon that can't name its own program
    // starts none, saying why, rather than runs nothing ends that count as a person's.)
    let exe = std::env::current_exe().map(installed_path).map_err(|e| format!("cannot find its own program, which every agent's run starts under: {e}"))?;
    engine.set_agent_init(exe);
    engine.jobs.keep_by_retention();

    // (Its socket may be anywhere: another account is kept out by its mode and the uid
    // asked on it, and an agent's process by whose it is (`Whose`). Where it was had to be
    // a folder every agent's sandbox hid, while there were sandboxes.)

    if !taken.terminals.is_empty() {
        engine.take_up_turns(&taken.terminals, taken.codex_turns, taken.agy_turns);
        // SAFETY: entries came from our previous process right before exec.
        let adopted = unsafe { engine.adopt_handoff(&taken.terminals) };
        engine.take_up_submissions(taken.codex_submissions);
        tracing::info!(adopted, "adopted inherited PTYs after SIGURG hot-upgrade");
    }
    // (The jobs' terminals, into the job runner's own table, before it takes up its jobs:
    // each waited for by its terminal, its log kept on.)
    if !taken.jobs.is_empty() {
        // SAFETY: as the terminals above: from our previous process, named by its plan.
        let adopted = unsafe { engine.jobs.adopt_terminals(taken.jobs) };
        tracing::info!(adopted, "took up the jobs' terminals handed over");
    }
    // This thread, the daemon's first, forks every agent's process and is the one that
    // re-executes for an update (`PtyManager::fork_on_this_thread` has why: forked by the
    // thread serving a client, an agent was killed as that client left). It sleeps until
    // there is one to start or a reload is asked for: nothing here polls.
    engine.ptys.fork_on_this_thread();

    // Do this before adopting even the first listening socket. A job
    // can ask for a new launch as soon as that socket starts serving.
    // SAFETY: only a plan authenticated by take can supply inherited streams.
    unsafe { engine.take_account_runs(taken.account_runs, &taken.endpoints)? };

    // A job can ask on its agent's socket as soon as we adopt the listener.
    engine.jobs.adopt_agent_children(taken.agent_children);
    let mut adopted = Vec::new();
    for h in &taken.endpoints {
        // SAFETY: the descriptors were this process's before its exec, named by the plan
        // only the build it executed is given.
        let ep = unsafe { engine.endpoints.adopt(&engine, h) };
        if let Some(ep) = ep {
            adopted.push(ep);
        } else {
            // (Its terminal ended with them: running on, it looked alive with sockets no one
            // answered, and its keys asked nobody.)
            if let Some(sess) = engine.ptys.get(&h.tree_id, &h.handle).filter(|s| olo_armada_pty::pty::same_run(s.run, h.spawn)) {
                engine.ptys.remove_this(&h.tree_id, &h.handle, &sess.pty_id);
                sess.terminate(Duration::from_millis(500));
            }
            tracing::warn!(agent = %h.handle, "an agent's sockets couldn't be taken up: it was ended, to be started again");
        }
    }
    // (Each looked at as it is now: a run whose sockets' folder went while no daemon
    // watched (a login's runtime folder, with its last login) is made again where it can
    // be, and else cut off, its people told once; the daemon runs on either way.)
    engine.sockets_changed(&adopted);
    // (Run folders of agents that ended with a daemon that didn't hand them over.)
    let stale = engine.endpoints.remove_stale();
    if stale > 0 {
        tracing::info!(stale, "removed the run folders of agents that ended with the daemon before");
    }
    // (What a build from before started: ended, once; and whenever one handed over, put
    // back for a while, its jobs as well as its terminals.)
    crate::handoff::sweep_legacy(&engine, handed_over, !taken.ours && handed_over);
    // (The account's own daemon's to do: its own state folder, the default. A daemon on a
    // state of its own, a test's or the live suite's, leaves the account's `~/.ssh` as it
    // is: the live suite's read-only HOME found one trying, 2026-12-08.)
    if state_dir == home.join(".local/state/olo-armada") {
        crate::handoff::remove_old_keys_link(&home);
    }
    // Reconcile any persisted agents whose terminal did not survive a crash/restart.
    engine.reconcile_after_adopt();
    // (Files left half written as the daemon before ended, and what is older than its tree
    // keeps: on a thread of its own, holding nothing up.)
    {
        let engine = engine.clone();
        let _ = std::thread::Builder::new().name("files-sweep".into()).spawn(move || olo_armada_core::engine::files::sweep_at_start(&engine));
    }
    // (What is old in the temporary folder: looked for now, on a thread of its own, and
    // again as agents end, at most once an hour.)
    engine.clean_temp_if_due();

    let listener = match handed {
        Some(listener) => {
            tracing::info!(socket = %sock_path.display(), "took the people's socket open from the build before: asks made as it handed over waited for this one");
            UnixListener::from(listener)
        }
        None => {
            if let Some(parent) = sock_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
            if sock_path.exists() {
                // (Nothing listens on it: asked above.)
                let _ = std::fs::remove_file(&sock_path);
            }
            let listener = UnixListener::bind(&sock_path).map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
            let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
            listener
        }
    };
    // (Which file the path is now: this listener's, bound or taken just now.)
    let people = People::new(listener, crate::handoff::file_id(&sock_path)).map_err(|e| format!("the people's socket {}: {e}", sock_path.display()))?;

    // Arm SIGURG for zero-drop hot-upgrade FD handoff: its handler writes to a pipe, and
    // the thread reading it wakes this one.
    let mut reloads = reload_pipe()?;
    let waking = engine.clone();
    std::thread::Builder::new()
        .name("armadad-reload".into())
        .spawn(move || {
            use std::io::Read as _;
            let mut asked = [0u8; 16];
            loop {
                match reloads.read(&mut asked) {
                    Ok(0) => break,
                    Ok(_) => waking.ptys.wake_forker(),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| format!("cannot start a thread: {e}"))?;
    unsafe {
        libc::signal(libc::SIGURG, handle_sigurg as *const () as libc::sighandler_t);
    }

    // (Presses an older daemon kept on items since acted on, ended before any app lists
    // them.)
    engine.take_up_acted();
    let (taking, accepting) = (people.clone(), engine.clone());
    std::thread::Builder::new().name("armadad-accept".into()).spawn(move || taking.take(&accepting)).map_err(|e| format!("cannot start a thread: {e}"))?;

    tracing::info!(socket = %sock_path.display(), state = %state_dir.display(), "olo-armadad listening");
    // (What the daemon before this one left, its jobs and what was held as it went, taken up
    // now that this one answers: a holder's 30 s to ask again counted from here, not from a
    // start that may be slow.)
    engine.jobs.take_up();
    // (The pins' sources: each runs when its time comes.)
    engine.take_up_sources();
    engine.take_up_waits();
    // (An older database's history read for Activity, once after an update: begun now that
    // the daemon answers, a step at a time.)
    engine.start_activity_read();
    // (Keep installed host pieces in step with a release daemon on a background worker, after
    // the daemon already answers connections.)
    engine.start_host_sync();
    engine.start_elevation();

    loop {
        engine.ptys.serve_spawns();
        if let Some(_permit) = engine.replace_after_login(RELOAD_REQUESTED.swap(false, Ordering::SeqCst)) {
            let status = engine.handle(RpcEnvelope { id: 0, caller: CallerContext::operator(), request: olo_armada_proto::Request::DaemonStatus });
            let held = match status.data {
                Some(olo_armada_proto::ResponseData::DaemonStatus(st)) => st.upgrade_hold_until.is_some_and(|until| until > olo_armada_proto::now_ms()),
                _ => false,
            };
            if held {
                tracing::warn!("SIGURG ignored: daemon upgrade hold is active");
            } else if let Ok(exe) = std::env::current_exe().map(installed_path) {
                let asked = Instant::now();
                // (The next build, read once: one that says it takes the people's socket is
                // handed it listening, what it has in service answered first and nothing
                // taken meanwhile; any other binds its own, as every build did, and asks
                // made till it has are refused.)
                let next = crate::handoff::Next::open(&exe);
                let Ok((_lock, required)) = engine.replacement_lock() else {
                    tracing::warn!("Account Pool ownership cannot be checked. Keeping the running daemon.");
                    continue;
                };
                if required && !next.as_ref().is_some_and(|n| n.takes_accounts()) {
                    tracing::warn!("Account Pool needs a compatible daemon. Keeping the running daemon.");
                    continue;
                }
                if required && ArmadaEngine::TAKES_ACCOUNT_RUNS && !next.as_ref().is_some_and(|n| n.takes_account_runs()) {
                    tracing::warn!("The next daemon cannot take managed runs. Keeping the running daemon.");
                    continue;
                }
                // (Only while its path is the socket's file still: one bound there since by
                // another program, the next build binds its own, and asks whether another
                // daemon answers there first.)
                let own = people.file.is_some_and(|file| crate::handoff::file_id(&sock_path) == Some(file));
                // (The jobs held: no job's step begins from now, and those under way are
                // waited for while the people's socket still answers (a job asked meanwhile is
                // answered and saved, still to start, and the next build starts it). Each
                // job's record says where its process is as the exec comes: an exec between a
                // start's two saves left a job running with no process the next build could
                // wait for, and its process nobody's.)
                // (And the watch's tells of agents' ends: none begins from now, and one whose
                // end isn't told is handed over with it. One being told as the exec came was
                // neither, and the next build said its run "lost its terminal".)
                let ends = engine.hold_end_tells();
                let jobs = engine.jobs.hold_for_update({
                    let waking = Arc::downgrade(&engine);
                    Arc::new(move || {
                        if let Some(engine) = waking.upgrade() {
                            engine.ptys.wake_forker();
                        }
                    })
                });
                if !steps_ended(&engine, &jobs, &ends) {
                    tracing::warn!(
                        "the jobs' steps under way ({}) and the agents' ends being told ({}) didn't end within {} s: the update goes on without them, each job's said in its project",
                        jobs.under_way(),
                        ends.under_way(),
                        STEPS_WITHIN.as_secs()
                    );
                    jobs.went_on_without(STEPS_WITHIN);
                }
                let stepped = asked.elapsed();
                let handing = next.as_ref().is_some_and(|n| n.takes_peoples_socket) && own && people.stop();
                if handing && !people.answer_what_is_taken(&engine) {
                    tracing::warn!("what the people's socket had in service wasn't all answered within {} s: what wasn't is cut", ANSWERED_WITHIN.as_secs());
                }
                // (Each terminal started for another thread in its table first: one forked and
                // answered but not yet put there was left out, closed with the exec, and its
                // run hung up. Nothing is started meanwhile: this is the thread that starts.)
                if !engine.ptys.wait_tabled(Duration::from_secs(2)) {
                    tracing::warn!("a terminal just started wasn't in its table within 2 s: it isn't handed over, and its run is hung up as this build goes");
                }
                // (The jobs' terminals to a build that says it takes them, with the agents',
                // in one bound; to any other (a downgrade), none: each closes as this one
                // executes it, its job hung up, and that build takes its end up by its pid and
                // tells it. Handed to it, a job read by nobody stopped once its terminal's
                // buffer filled, its end never told.)
                let takes_jobs = next.as_ref().is_some_and(|n| n.takes_job_terminals);
                let (entries, job_entries) = engine.ptys.prepare_handoffs_with_jobs(&state_dir, takes_jobs);
                let jobs_path = state_dir.join(crate::handoff::JOBS_FILE);
                let job_entries = if takes_jobs {
                    job_entries
                } else {
                    let jobs = engine.ptys.job_all();
                    for sess in &jobs {
                        if let Some(job) = &sess.job {
                            job.flush();
                        }
                    }
                    if !jobs.is_empty() {
                        tracing::warn!(jobs = jobs.len(), "the build to be executed takes up no job's terminal (an older one): each job on a terminal is hung up as it goes");
                    }
                    Vec::new()
                };
                // (The terminals file, and the jobs' where any, before the plan, which names them.)
                let token = engine.hold_account_runs(required, &entries).map_err(std::io::Error::other).and_then(|runs| {
                    write_handoff_file(&handoff_path, &entries)?;
                    let jobs = if job_entries.is_empty() {
                        None
                    } else {
                        crate::handoff::write_jobs_file(&jobs_path, &job_entries)?;
                        Some(jobs_path.as_path())
                    };
                    let people_handed = people.file.filter(|_| handing).map(|file| (people.listener.as_raw_fd(), file));
                    let token = crate::handoff::write(&state_dir, &engine, &handoff_path, people_handed, jobs, runs.as_ref().map(|guard| guard.plan()))?;
                    Ok((token, runs))
                });
                if let Ok((token, runs)) = token {
                    // (Stop any background host-piece catch-up cleanly before exec.)
                    engine.stop_host_sync();
                    // (The people's keys channels are opened again to the next build.)
                    engine.keys.close_all();
                    // (Pins' changes counted and not yet written, written now: nothing of
                    // them is held across.)
                    engine.write_counted_pin_changes();
                    // (And what people typed at jobs' terminals, recorded a burst at a time.)
                    engine.record_typing_now();
                    // (Agents' board items taken off and held a moment, put in their queues:
                    // the next build gives them.)
                    engine.tell_dismissals_held();
                    // (A job's process that ended while the steps were held, its end saved as
                    // its own (an agent's is its own code, not the exec's); and what the next
                    // build is to wait for named to it, so nothing is left a zombie of it.)
                    jobs.last_look();
                    jobs.hand_over_children(engine.source_runs());
                    // (The socket stays where it is, listening: handed over, or found
                    // answering nobody by the build that takes over, which binds its own;
                    // and if there is no taking over, this daemon is still the one answering.
                    // Removed first, as it was, a failed exec left a daemon nobody could
                    // reach.)
                    let mut env = vec![(crate::handoff::token_env(), std::ffi::OsString::from(token))];
                    // (And the folder this one chose for its agents' sockets: chosen again, an
                    // account's linger turned on since moved it, and the next build took up
                    // none of them.)
                    if let Ok(root) = engine.endpoints.root() {
                        env.push((olo_armada_core::screens::AGENTS_ROOT_ENV, root.as_os_str().to_owned()));
                    }
                    if handing {
                        olo_armada_pty::set_cloexec(people.listener.as_raw_fd(), false);
                    }
                    tracing::info!("handing itself to its next build {} ms after it was asked to, {} ms of them waiting for the jobs' steps under way", asked.elapsed().as_millis(), stepped.as_millis());
                    // (From the very file that said it takes what is handed to it.)
                    let exec = || match &next {
                        Some(next) => next.exec(required || handing || !job_entries.is_empty(), &env),
                        None => crate::handoff::exec_by_path(&exe, &env),
                    };
                    let err = match runs {
                        Some(guard) => guard.exec(exec),
                        None => exec(),
                    };
                    if handing {
                        olo_armada_pty::set_cloexec(people.listener.as_raw_fd(), true);
                    }
                    tracing::error!("could not re-execute {} for the upgrade: {err}; carrying on as the build that was running", exe.display());
                } else if let Err(why) = token {
                    tracing::warn!(%why, "The daemon could not prepare the update. Keeping the running daemon.");
                }
                // (Not handed over after all: the terminals and sockets are this one's again,
                // and neither file is left for a start to come.)
                let _ = std::fs::remove_file(&handoff_path);
                crate::handoff::undo(&state_dir, &engine);
                engine.ptys.resume_after_handoff(&entries);
                engine.ptys.resume_jobs_after_handoff(&job_entries);
                if handing {
                    people.go_on();
                }
                // (The jobs' steps go on, and the watch's tells.)
                drop(jobs);
                drop(ends);
            }
        }
    }
}

/// A connection to the daemon's own socket, the people's: each request a person's, a push
/// stream or their app's keys channel opened on it instead. The account's alone; and an
/// agent's process is refused, in words (a person's terminal is a person's): an agent's
/// `oa` uses its own socket, and one that lost it (a script that cleared its environment)
/// would otherwise act as a person without a word. A check against mistakes, not a wall.
fn handle_unix_client(engine: Arc<ArmadaEngine>, stream: UnixStream, ask: olo_armada_core::endpoints::Ask) {
    let Some(pid) = olo_armada_core::endpoints::peer_of_mine(&stream) else { return };
    let whose = engine.whose(pid);
    if !whose.is_a_persons() {
        let why = match whose {
            olo_armada_core::endpoints::Whose::Gone => format!("this is the daemon’s own socket, the people’s, and the process that asked ({pid}) is nobody’s: gone, of a run that has ended, or where the daemon can’t see it (another PID namespace)"),
            _ => format!(
                "this is the daemon’s own socket, the people’s, and {} ({pid}) is {}, an agent’s: an agent’s `oa` uses the agent’s own socket (`$OLO_ARMADA_SOCK`), which this process’s environment has lost",
                olo_armada_pty::tree::name_of(pid),
                whose.said()
            ),
        };
        tracing::warn!("refused: {why}");
        olo_armada_core::endpoints::serve_refused(&engine, stream, &why);
        return;
    }
    olo_armada_core::endpoints::serve_peoples(&engine, stream, ask);
}

/// Helper to subscribe to push events from a running local `olo-armadad`.
pub fn unix_subscribe_push(sock_path: &Path) -> Result<impl Iterator<Item = ServerPush>, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| connect_failed(sock_path, &e))?;
    stream.write_all(b"SUBSCRIBE_PUSH\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let reader = BufReader::new(stream);
    Ok(reader.lines().filter_map(|l| l.ok().and_then(|s| serde_json::from_str::<ServerPush>(&s).ok())))
}
