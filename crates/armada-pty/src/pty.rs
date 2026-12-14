//! Low-level Linux PTY spawning, privilege separation, environment hygiene,
//! and `SIGURG` hot-upgrade FD handoff.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::init::SUPERVISE_FD;

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("pty syscall failed: {0}")]
    Io(#[from] io::Error),
    #[error("empty command argv")]
    EmptyArgv,
    #[error("invalid NUL byte in spawn argument")]
    InvalidString,
    #[error("a run of it is going already (pid {0})")]
    Running(u32),
}

pub(crate) type Checked<T> = Result<T, LaunchFailure>;

#[derive(Debug)]
pub(crate) enum LaunchFailure {
    NoFork(PtyError),
    Unknown(PtyError),
}

impl LaunchFailure {
    pub(crate) fn into_error(self) -> PtyError {
        match self {
            Self::NoFork(e) | Self::Unknown(e) => e,
        }
    }
}

// Only the parent can recover proof that fork failed, from a negative PID.
pub(crate) enum ForkStage {
    NoFork,
    Unknown,
}

impl ForkStage {
    pub(crate) fn before_syscall(&mut self) {
        *self = Self::Unknown;
    }

    pub(crate) fn negative_pid(&mut self, error: io::Error) -> PtyError {
        *self = Self::NoFork;
        PtyError::Io(error)
    }
}

pub(crate) fn record_launch<T>(body: impl FnOnce(&mut ForkStage) -> Result<T, PtyError>) -> Checked<T> {
    let mut stage = ForkStage::NoFork;
    body(&mut stage).map_err(|error| match stage {
        ForkStage::NoFork => LaunchFailure::NoFork(error),
        ForkStage::Unknown => LaunchFailure::Unknown(error),
    })
}

/// Configuration for spawning one persistent agent PTY.
#[derive(Clone, Debug)]
pub struct PtySpawnConfig {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub env: BTreeMap<String, String>,
    pub env_strip: Vec<String>,
    /// False strips Token Pool & proxy overrides (e.g. for Antigravity).
    pub allow_token_pool: bool,
    /// The daemon's own program, run first as the run's init (`agent-init`: [`crate::init`]),
    /// which starts the workload and ends everything of the run with it. None runs the
    /// workload as it is: a sign-in's, and tests'.
    pub init: Option<PathBuf>,
    /// The run's end of the socket pair its supervisor talks to the daemon on (an agent's),
    /// given to its init as [`SUPERVISE_FD`].
    pub supervise: Option<std::sync::Arc<OwnedFd>>,
    /// The run of its agent's sockets it is started with (the endpoint's `spawn`): what
    /// asks on those sockets is this terminal's only while it is that run's (0: none). Two
    /// starts at once left a run's process asking for the other terminal's typist.
    pub run: u64,
    /// A person's terminal, as it was started (a shell a person opened): its SSH agent asks
    /// the desktop of whoever typed in it last. Decided at its start and kept for this run
    /// alone: a record changed since into a harness, started again, is no person's.
    pub personal: bool,
    /// What of the daemon's environment it begins with, before its own (`env`).
    pub inherit: Inherit,
    /// A job's terminal (`crate::job`): its output kept as it is read.
    pub job: Option<std::sync::Arc<crate::job::JobTerm>>,
    /// Where a job's process is held before it runs anything of its own, till the daemon has
    /// saved its number (`olo_armada_core::jobs`' gate): the reading end of a pipe, of which
    /// it reads one byte and then runs; at the pipe's end, the daemon's end closed without a
    /// word (its update went on without the start, or it went), it ends with 126, having run
    /// nothing. While it waits there it holds no other descriptor of the daemon's: another
    /// job's gate, held open here, would never close for that job, nor this one's for it.
    pub gate: Option<std::sync::Arc<OwnedFd>>,
}

/// What of the daemon's environment a program it starts on a terminal begins with, before
/// its own ([`PtySpawnConfig::env`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Inherit {
    /// The names a terminal's program is given ([`BASE_ENV_ALLOWLIST`]): an agent's run, a
    /// person's terminal.
    #[default]
    Allowlisted,
    /// All of it: a person's job, as one not on a terminal has it.
    Whole,
    /// None: an agent's job, which has its agent's environment alone.
    Nothing,
}

/// Serialized record for `SIGURG` hot-upgrade FD handoff across `exec`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HandoffEntry {
    pub pty_id: String,
    pub tree_id: String,
    pub handle: String,
    pub master_fd: RawFd,
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    /// The terminal's screen and scrollback as they stood when its reading stopped (a
    /// `GHOSTSNP` snapshot, in a file of the state folder): the build that takes over
    /// starts from it and reads on from where this one stopped, so nothing the program
    /// wrote is lost and the screen isn't blank until the program draws again.
    #[serde(default)]
    pub screen: Option<PathBuf>,
    /// The last write taken from each client that numbers its writes
    /// (`PtySession::write_input_once`): one sent again after the hand-over is known.
    #[serde(default)]
    pub input_seen: Vec<(String, u64)>,
    /// Its run (`PtySpawnConfig::run`): 0 from a build that didn't say.
    #[serde(default)]
    pub run: u64,
    /// A person's terminal (`PtySpawnConfig::personal`): false from a build that didn't say
    /// (before v2026.12.07), whose runs the start's sweep ends (`handoff::sweep_legacy`),
    /// none of them taken up as an agent's that was a person's.
    #[serde(default)]
    pub personal: bool,
    /// When its program started, on the boot's monotonic clock (`CLOCK_MONOTONIC`, which an
    /// exec keeps), in nanoseconds: 0 from a build that didn't say.
    #[serde(default)]
    pub started_ns: u64,
    /// The number of the last change of its screen the saved screen holds
    /// ([`crate::Snapshot`]): the next build numbers on from it. 0 from a build that didn't
    /// say (its clients attach again after the update all the same).
    #[serde(default)]
    pub seq: u64,
    /// Its program's end, where it had ended and the build handing it over hadn't told it
    /// (`PtySession::claim_end`): told by the build that takes it, with this code. None from
    /// a build that didn't say, which handed over only terminals still running; a build from
    /// before this field reads such a one as running, finds it ended and gives it no code
    /// (as it gave none to an end it wasn't handed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<HandedEnd>,
}

/// A terminal's program's end, handed to the daemon's next build untold ([`HandoffEntry::ended`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandedEnd {
    /// Its exit code: 128 and the signal, where one ended it.
    pub code: i32,
    /// How long it ran, in nanoseconds, where known.
    #[serde(default)]
    pub lived_ns: Option<u64>,
}

/// How child `pid` of this process ended, read without waiting for it (`waitid`'s
/// `WNOWAIT`): it stays as it is, its number its own, till it is waited for. Its exit code
/// (128 and the signal, where one ended it) and that signal; none where it hasn't ended, or
/// isn't a child of this process. `block`: waits till it has ended.
pub fn ended_unwaited(pid: libc::pid_t, block: bool) -> Option<(i32, Option<i32>)> {
    loop {
        // SAFETY: a zeroed siginfo of ours, for waitid to fill.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOWAIT | if block { 0 } else { libc::WNOHANG };
        // SAFETY: a wait for one child of this process, into a siginfo of ours.
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } != 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        // SAFETY: as waitid filled it: a child's end, or (WNOHANG, none yet) zeroes.
        let (who, status) = unsafe { (info.si_pid(), info.si_status()) };
        if who != pid {
            return None;
        }
        return Some(if info.si_code == libc::CLD_EXITED { (status, None) } else { (128 + status, Some(status)) });
    }
}

/// Whether a terminal of run `run` is the one of an agent's sockets of run `spawn`: the same
/// run, or one handed over by a build that didn't say its run ([`HandoffEntry::run`] 0: a
/// build before v2026.12.07, the first to say it), which is its agent's by tree and handle.
/// (Taken for another run, every agent running through an update from such a build would be
/// refused on its own socket.) Today the start's sweep (`handoff::sweep_legacy`) ends such a
/// build's agents before any of them asks, for the commit that began saying a run also raised
/// the runs' version (`handoff::RUNS_VERSION`) to 3: this is what holds if that sweep goes.
pub fn same_run(run: u64, spawn: u64) -> bool {
    run == spawn || run == 0
}

/// Now, on the boot's monotonic clock, in nanoseconds ([`HandoffEntry::started_ns`]).
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime into a timespec of ours.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64)
}

/// Live PTY master fd + child PID.
pub struct SpawnedPty {
    pub master: OwnedFd,
    pub pid: libc::pid_t,
    /// When its program was forked ([`monotonic_ns`]): none for one adopted whose start
    /// wasn't said.
    pub started_ns: Option<u64>,
    /// Its other end's device number (`crate::job::waits_at_its_terminal`): 0 where it
    /// couldn't be read.
    pub slave_rdev: u64,
}

pub fn set_cloexec(fd: RawFd, on: bool) {
    // SAFETY: fcntl on an owned fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let new_flags = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
            libc::fcntl(fd, libc::F_SETFD, new_flags);
        }
    }
}

/// Token Pool & proxy env vars stripped automatically whenever `allow_token_pool == false`;
/// an entry can't set one (`olo_armada_core::harness::env_name_refused`).
pub const TOKEN_POOL_ENV_VARS: &[&str] = &[
    "OLO_POOL_URL",
    "OLO_POOL_HOST",
    "OLO_POOL_PORT",
    "OLO_POOL_TOKEN",
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
    "GOOGLE_GEMINI_BASE_URL",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
    "AGY_CA_CERT",
    "NODE_EXTRA_CA_CERTS",
];

/// Safe baseline environment keys inherited from the daemon when starting a child agent.
/// Prevents leaking unrelated daemon secrets or session variables into subagents.
const BASE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TZ",
    "TERM",
    "COLORTERM",
    "EDITOR",
    "VISUAL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "GOPATH",
    "NODE_PATH",
    "SSH_AUTH_SOCK",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "GEMINI_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "OLO_POOL_URL",
    "OLO_POOL_HOST",
    "OLO_POOL_PORT",
    "OLO_POOL_TOKEN",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "PI_CODING_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    // (The account's temporary folder, `~/tmp`, which the daemon sets as its own as it
    // starts: a run's own folder in it is given in its configuration.)
    "TMPDIR",
    "TMP",
    "TEMP",
    "TEMPDIR",
    "CLAUDE_CODE_TMPDIR",
];

/// The providers' keys the daemon may be given: each harness is given its own provider's
/// alone (`provider_keys_for`), a command none.
pub const PROVIDER_KEYS: &[&str] = &["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"];

fn env_key_allowed(k: &str) -> bool {
    k.starts_with("LC_") || BASE_ENV_ALLOWLIST.contains(&k)
}

impl PtySpawnConfig {
    /// Including the manifest's final overrides. A private run can check
    /// this map and use it with Inherit::Nothing to freeze its decision.
    pub fn environment(&self) -> BTreeMap<String, String> {
        // Construct clean child environment from an explicit allowlist before fork (no heap allocs after fork).
        let mut merged_env: BTreeMap<String, String> = match self.inherit {
            Inherit::Allowlisted => std::env::vars().filter(|(k, _)| env_key_allowed(k)).collect(),
            Inherit::Whole => std::env::vars().collect(),
            Inherit::Nothing => BTreeMap::new(),
        };
        for k in &self.env_strip {
            merged_env.remove(k);
        }
        if !self.allow_token_pool {
            for &k in TOKEN_POOL_ENV_VARS {
                merged_env.remove(k);
            }
        }
        // Standard terminal identity for rich TUIs (Claude Code, Codex, Antigravity, Pi).
        merged_env.entry("TERM".into()).or_insert_with(|| "xterm-256color".into());
        merged_env.entry("COLORTERM".into()).or_insert_with(|| "truecolor".into());
        for (k, v) in &self.env {
            merged_env.insert(k.clone(), v.clone());
        }
        merged_env
    }
}

impl SpawnedPty {
    /// Spawn a process inside a new Linux PTY, under its init.
    pub fn spawn(cfg: &PtySpawnConfig) -> Result<Self, PtyError> {
        Self::spawn_checked(cfg).map_err(LaunchFailure::into_error)
    }

    pub(crate) fn spawn_checked(cfg: &PtySpawnConfig) -> Checked<Self> {
        record_launch(|stage| Self::spawn_inner(cfg, stage))
    }

    fn spawn_inner(cfg: &PtySpawnConfig, stage: &mut ForkStage) -> Result<Self, PtyError> {
        if cfg.argv.is_empty() {
            return Err(PtyError::EmptyArgv);
        }

        let merged_env = cfg.environment();

        // (Under its init, which runs the workload with the environment it is given.)
        let (program, argv) = match &cfg.init {
            Some(init) => {
                let init = init.to_string_lossy().into_owned();
                let mut argv = vec![init.clone(), "agent-init".into()];
                if cfg.supervise.is_some() {
                    argv.extend(["--supervise".into(), SUPERVISE_FD.to_string()]);
                }
                argv.push("--".into());
                argv.extend(cfg.argv.iter().cloned());
                (init, argv)
            }
            None => (cfg.argv[0].clone(), cfg.argv.clone()),
        };
        let env = merged_env;
        let c_program = CString::new(program).map_err(|_| PtyError::InvalidString)?;
        let c_argv: Vec<CString> = argv.iter().map(|a| CString::new(a.as_str()).map_err(|_| PtyError::InvalidString)).collect::<Result<_, _>>()?;
        let mut c_argv_ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|s| s.as_ptr()).collect();
        c_argv_ptrs.push(std::ptr::null());
        let c_cwd = CString::new(cfg.cwd.to_string_lossy().as_ref()).map_err(|_| PtyError::InvalidString)?;
        let c_env: Vec<CString> = env.iter().map(|(k, v)| CString::new(format!("{k}={v}")).map_err(|_| PtyError::InvalidString)).collect::<Result<_, _>>()?;
        let mut c_env_ptrs: Vec<*const libc::c_char> = c_env.iter().map(|s| s.as_ptr()).collect();
        c_env_ptrs.push(std::ptr::null());
        // (Above the numbers they are given in the child, so putting one there can't close
        // the other.)
        let high = |fd: RawFd| -> Result<OwnedFd, PtyError> {
            // SAFETY: F_DUPFD_CLOEXEC of a descriptor we hold.
            let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
            if dup < 0 {
                return Err(PtyError::Io(io::Error::last_os_error()));
            }
            Ok(unsafe { OwnedFd::from_raw_fd(dup) })
        };
        let supervise_fd = cfg.supervise.as_ref().map(|f| high(f.as_raw_fd())).transpose()?;
        let supervise_raw = supervise_fd.as_ref().map_or(-1, |f| f.as_raw_fd());
        let gate_fd = cfg.gate.as_ref().map(|f| high(f.as_raw_fd())).transpose()?;
        let gate_raw = gate_fd.as_ref().map_or(-1, |f| f.as_raw_fd());
        let under_init = cfg.init.is_some();
        // SAFETY: getpid has no preconditions.
        let parent = unsafe { libc::getpid() };

        let ws = libc::winsize { ws_row: cfg.rows, ws_col: cfg.cols, ws_xpixel: 0, ws_ypixel: 0 };
        // (Both ends close-on-exec from the moment they exist: `olo_pty::open` says why.)
        let (master, slave) = olo_pty::open(&ws).map_err(PtyError::Io)?;

        // Enable UTF-8 input processing on the PTY.
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(master.as_raw_fd(), &mut tio) == 0 {
                tio.c_iflag |= libc::IUTF8;
                libc::tcsetattr(master.as_raw_fd(), libc::TCSANOW, &tio);
            }
        }

        let slave_fd = slave.as_raw_fd();

        stage.before_syscall();
        // SAFETY: fork + strictly async-signal-safe child setup (ZERO heap allocations!) + execvpe.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            let error = io::Error::last_os_error();
            return Err(stage.negative_pid(error));
        }
        if pid == 0 {
            // Child process — strictly async-signal-safe calls only!
            unsafe {
                libc::setsid();
                libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0);
                libc::dup2(slave_fd, 0);
                libc::dup2(slave_fd, 1);
                libc::dup2(slave_fd, 2);
                // Reset signal dispositions inherited from daemon.
                for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGPIPE, libc::SIGTERM, libc::SIGHUP, libc::SIGCHLD] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                let _ = libc::chdir(c_cwd.as_ptr());
                // The supervisor's channel where it is looked for, and nothing else of the
                // daemon's: every other descriptor closes as it starts (another agent's
                // terminal, a socket of the daemon's).
                if supervise_raw >= 0 {
                    libc::dup2(supervise_raw, SUPERVISE_FD);
                }
                // (From the first one not given: with no supervisor, whatever had its number
                // went in, a terminal of another run's while the daemon was handing over.)
                let first_closed = if supervise_raw >= 0 { SUPERVISE_FD + 1 } else { 3 };
                if olo_armada_proto::fds::cloexec_from(first_closed as u32).is_err() {
                    libc::_exit(126);
                }
                // (Its init ends the run if the daemon ends: as `SIGTERM` would. Asked of the
                // forking thread, which is the daemon's main one ([`crate::PtyManager::
                // fork_on_this_thread`]): the one that executes the next build at an update,
                // so the run is the next build's, not ended.)
                if under_init {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
                    if libc::getppid() != parent {
                        libc::_exit(126);
                    }
                }
                // (A job's gate, holding nothing else of the daemon's: `gate`'s doc says why.)
                if gate_raw >= 0 {
                    if olo_armada_proto::fds::close_from_but(first_closed as u32, gate_raw as u32).is_err() {
                        libc::_exit(126);
                    }
                    let mut word = 0u8;
                    loop {
                        match libc::read(gate_raw, (&raw mut word).cast(), 1) {
                            1 => break,
                            n if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) => continue,
                            _ => libc::_exit(126),
                        }
                    }
                    libc::close(gate_raw);
                }
            }

            unsafe {
                libc::execvpe(c_program.as_ptr(), c_argv_ptrs.as_ptr(), c_env_ptrs.as_ptr());
                libc::_exit(127);
            }
        }
        drop((supervise_fd, gate_fd));
        // SAFETY: a stat of a descriptor we hold into a struct of ours.
        let slave_rdev = unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(slave.as_raw_fd(), &mut st) == 0 { st.st_rdev } else { 0 }
        };
        drop(slave);
        Ok(Self { master, pid, started_ns: Some(monotonic_ns()), slave_rdev })
    }

    /// Adopt a master fd + pid inherited across a `SIGURG` hot-upgrade `exec`.
    ///
    /// # Safety
    /// `master_fd` must be a valid open PTY master file descriptor inherited from the previous daemon.
    pub unsafe fn adopt(master_fd: RawFd, pid: libc::pid_t, started_ns: Option<u64>) -> Self {
        set_cloexec(master_fd, true);
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let slave_rdev = crate::job::slave_rdev(master.as_raw_fd()).unwrap_or(0);
        Self { master, pid, started_ns, slave_rdev }
    }

    /// Update the PTY kernel window size (`TIOCSWINSZ`).
    pub fn resize(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> io::Result<()> {
        let ws = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: cols.saturating_mul(cell_w), ws_ypixel: rows.saturating_mul(cell_h) };
        // SAFETY: TIOCSWINSZ on valid master fd.
        if unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send a POSIX signal to the PTY's foreground process group (fallback to child pid).
    pub fn signal(&self, sig: libc::c_int) {
        unsafe {
            if libc::kill(-self.pid, sig) != 0 {
                let _ = libc::kill(self.pid, sig);
            }
        }
    }

    /// Its program's end, where it has ended, read without waiting for it
    /// ([`ended_unwaited`]): its exit code.
    pub fn ended(&self) -> Option<i32> {
        self.ended_signal().map(|(code, _)| code)
    }

    /// [`Self::ended`], with the signal that ended it, where one did.
    pub fn ended_signal(&self) -> Option<(i32, Option<i32>)> {
        ended_unwaited(self.pid, false)
    }

    /// Non-blocking check whether the child has exited.
    pub fn try_wait(&self) -> Option<i32> {
        self.try_wait_signal().map(|(code, _)| code)
    }

    /// [`Self::try_wait`], with the signal that ended it, where one did (its code 128 and it).
    pub fn try_wait_signal(&self) -> Option<(i32, Option<i32>)> {
        let mut status: libc::c_int = 0;
        // SAFETY: waitpid WNOHANG on our direct child.
        let r = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        if r == self.pid {
            if libc::WIFEXITED(status) {
                Some((libc::WEXITSTATUS(status), None))
            } else if libc::WIFSIGNALED(status) {
                Some((128 + libc::WTERMSIG(status), Some(libc::WTERMSIG(status))))
            } else {
                Some((-1, None))
            }
        } else {
            None
        }
    }

    /// Keep master fd open across an imminent `exec` hot-upgrade.
    pub fn prepare_for_exec(&self) -> RawFd {
        let fd = self.master.as_raw_fd();
        set_cloexec(fd, false);
        fd
    }
}

/// Write a `SIGURG` hot-upgrade handoff manifest with `0600` permissions.
pub fn write_handoff_file(path: &Path, entries: &[HandoffEntry]) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(entries).map_err(io::Error::other)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)
}
