//! The daemon handed to its next build in place (`SIGURG`: an update), and what that
//! build takes up: each terminal (`handoff.json`, as every build has written it), each
//! running agent's sockets (`handoff-v2.json`), which its programs know by their paths and
//! which must be the same ones after, and each job's terminal (`handoff-jobs.json`,
//! ARMADA-HOST-8 B-2), named in that plan. Both are taken up only by the build this one executes:
//! it is given a token in its environment that the plan names, and the plan names the very
//! terminals file written with it. A build before v2026.12.07 leaves no such plan, nor says
//! each terminal's run and whether it is a person's: what it started is ended, by the sweep
//! ([`sweep_legacy`]).
//!
//! And the people's socket, to a build that says it takes it ([`Next`]): kept listening
//! across the exec, so that a person's ask made meanwhile waits for the next build instead
//! of being refused ([`peoples_socket`]).

use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use olo_armada_core::ArmadaEngine;
use olo_armada_core::endpoints::EndpointHandoff;
use olo_armada_core::engine::{CodexSubmissions, OpenTurns};
use olo_armada_core::jobs::AgentChildren;
use olo_armada_pty::{HandoffEntry, JobHandoff};
use serde::{Deserialize, Serialize};

/// What the runs a build takes over must be: an older build's are ended at this one's first
/// start. Raised whenever a run of an older build can't be taken up as it is (3, v2026.12.07:
/// each terminal's run and whether it is a person's said in the hand-over, each agent's own
/// sockets handed over in a plan). Kept in the state as `sandbox_version`, its name while
/// runs were sandboxes, which builds from then read; a run one of them started in its sandbox
/// is taken up as it is, and keeps that sandbox till it is started again.
pub const RUNS_VERSION: u32 = 3;
/// The token the build executed for an update is given.
const TOKEN_ENV: &str = "OLO_ARMADA_HANDOFF_TOKEN";
const PLAN_FILE: &str = "handoff-v2.json";
/// The jobs' terminals handed over: a file of its own, which a build before B-2 never reads
/// (its terminals file keeps its format).
pub const JOBS_FILE: &str = "handoff-jobs.json";

#[derive(Serialize, Deserialize)]
struct Plan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_runs: Option<serde_json::Value>,
    version: u32,
    token: String,
    endpoints: Vec<EndpointHandoff>,
    /// The terminals file written with it ([`file_id`]): a plan is taken up only with that
    /// very file. (A build of the older kind put in between, which reads only that file and
    /// leaves the plan and the token in its environment, executed this kind again: its own
    /// terminals were taken with the plan's sockets, whose numbers were its things now.)
    #[serde(default)]
    terminals_file: Option<FileId>,
    /// The people's socket, listening, open across the exec: for a build that says it takes
    /// it ([`Next::takes_peoples_socket`]), none for any other. (A build that doesn't read
    /// it would find its socket answering, its own, and end, saying another daemon was.)
    #[serde(default)]
    people_fd: Option<i32>,
    /// The file at the daemon's socket's path as it was handed over (the socket's own): taken
    /// only where the path is that file still. (Removed and bound again by another program
    /// since, a second daemon, the path leads to it: the socket handed over would be served
    /// where nobody finds it, and the next build would never ask whether another daemon
    /// answers there.)
    #[serde(default)]
    people_file: Option<FileId>,
    /// The jobs' terminals file written with it ([`JOBS_FILE`]), where any job ran on one,
    /// for a build that says it takes them ([`Next::takes_job_terminals`]); taken up only
    /// with that very file.
    #[serde(default)]
    jobs_file: Option<FileId>,
    /// Agent jobs that write directly to their logs. Older builds omit
    /// these and end such jobs when they take over.
    #[serde(default)]
    agent_children: AgentChildren,
    /// Only this plan's terminals can continue their open turns.
    #[serde(default, skip_serializing_if = "OpenTurns::is_empty")]
    codex_turns: OpenTurns,
    #[serde(default, skip_serializing_if = "OpenTurns::is_empty")]
    agy_turns: OpenTurns,
    #[serde(default, skip_serializing_if = "CodexSubmissions::is_empty")]
    codex_submissions: CodexSubmissions,
}

/// Which file it is: its device, inode and change time (a file put in its place by rename,
/// as every build writes the terminals file, is another).
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy, Debug)]
pub struct FileId {
    dev: u64,
    ino: u64,
    ctime_ns: i128,
}

/// The terminals file the build before wrote at `path`, read once, from the one file opened
/// (its identity and its entries both that file's: a file put in its place between a look
/// at which it was and the reading of it gave entries the identity didn't vouch for), and
/// gone: its entries; which file it was, where it was read whole (none: nothing vouches
/// for them); and whether one was there.
pub fn take_terminals<T: serde::de::DeserializeOwned>(path: &Path) -> (Vec<T>, Option<FileId>, bool) {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    const MAX: u64 = 16 << 20;
    let opened = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path);
    // (Its identity before it is removed: the removal changes its inode's change time, and
    // no plan was ever taken up.)
    let met = opened.as_ref().ok().map(|f| f.metadata());
    let there = opened.is_ok() || std::fs::symlink_metadata(path).is_ok();
    if there {
        let _ = std::fs::remove_file(path);
    }
    let (Ok(file), Some(Ok(m))) = (opened, met) else { return (Vec::new(), None, there) };
    if !m.is_file() {
        return (Vec::new(), None, true);
    }
    let id = FileId { dev: m.dev(), ino: m.ino(), ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()) };
    let mut bytes = Vec::new();
    if file.take(MAX + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX {
        return (Vec::new(), None, true);
    }
    match serde_json::from_slice(&bytes) {
        Ok(entries) => (entries, Some(id), true),
        Err(_) => (Vec::new(), None, true),
    }
}

/// [`FileId`] of the file at `path`, if one is there.
pub fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::symlink_metadata(path).ok()?;
    Some(FileId { dev: m.dev(), ino: m.ino(), ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()) })
}

fn token() -> String {
    let mut raw = [0u8; 16];
    let _ = getrandom::fill(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes what the next build takes up, with the terminals file written for it just before
/// (`terminals`), the people's socket where it is handed over (`people`, its descriptor),
/// and the jobs' terminals file where one was (`jobs`); the token it is to be given.
pub fn write(state_dir: &Path, engine: &ArmadaEngine, terminals: &Path, people: Option<(RawFd, FileId)>, jobs: Option<&Path>, account_runs: Option<serde_json::Value>) -> std::io::Result<String> {
    let token = token();
    let terminals_file = Some(file_id(terminals).ok_or_else(|| std::io::Error::other("the terminals file isn't there"))?);
    let jobs_file = jobs.map(|jobs| file_id(jobs).ok_or_else(|| std::io::Error::other("the jobs' terminals file isn't there"))).transpose()?;
    let (codex_turns, agy_turns) = engine.open_turns();
    let plan = Plan {
        account_runs,
        version: 2,
        token: token.clone(),
        endpoints: engine.endpoints.handoff(),
        terminals_file,
        people_fd: people.map(|(fd, _)| fd),
        people_file: people.map(|(_, file)| file),
        jobs_file,
        agent_children: engine.jobs.agent_children(),
        codex_turns,
        agy_turns,
        codex_submissions: engine.codex_submissions(),
    };
    let path = state_dir.join(PLAN_FILE);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&plan).map_err(std::io::Error::other)?)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path)?;
    Ok(token)
}

/// The jobs' terminals handed over (`entries`) written for the next build at `path`, the
/// account's alone, put in place whole.
/// The jobs' terminals handed over (`entries`), written at `path` ([`JOBS_FILE`]) for a build
/// that says it takes them ([`Next::takes_job_terminals`]).
pub fn write_jobs_file(path: &Path, entries: &[JobHandoff]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(entries).map_err(std::io::Error::other)?)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)
}

/// The hand-over didn't happen: the sockets are this daemon's alone again.
pub fn undo(state_dir: &Path, engine: &ArmadaEngine) {
    let _ = std::fs::remove_file(state_dir.join(PLAN_FILE));
    let _ = std::fs::remove_file(state_dir.join(JOBS_FILE));
    engine.endpoints.handoff_undone();
}

/// The token for the build to be executed, by its environment's name.
pub fn token_env() -> &'static str {
    TOKEN_ENV
}

/// What a start takes up, and whether it came from a build of this kind (else the
/// terminals are a build from before's, to be ended by the sweep).
pub struct TakenUp {
    pub account_runs: Option<serde_json::Value>,
    pub terminals: Vec<HandoffEntry>,
    /// The jobs' terminals ([`JOBS_FILE`]).
    pub jobs: Vec<JobHandoff>,
    pub agent_children: AgentChildren,
    pub codex_turns: OpenTurns,
    pub agy_turns: OpenTurns,
    pub codex_submissions: CodexSubmissions,
    pub endpoints: Vec<EndpointHandoff>,
    pub ours: bool,
}

/// The people's socket the build before handed over, where this start is its update and
/// its plan names one: taken, and marked close-on-exec at once, where it is what that
/// plan says, a Unix stream socket listening, bound at `sock` itself, which is a socket on
/// disk still; else closed (a descriptor of this process's, as only the plan whose token
/// this start was given names it), and why said. None: none named (a cold start, an update
/// from a build that kept its socket, a plan this start wasn't given the token of). Read
/// before anything else of the plan is taken ([`take`], which leaves this alone), and
/// before any thread runs.
pub fn peoples_socket(state_dir: &Path, given: Option<&str>, sock: &Path) -> Option<Result<OwnedFd, String>> {
    let given = given?;
    let plan: Plan = std::fs::read(state_dir.join(PLAN_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok())?;
    if plan.version != 2 || plan.token != given {
        return None;
    }
    let fd = plan.people_fd?;
    // (Standard input, output and errors are never one, nor is a number open to nothing.)
    // SAFETY: a look at a descriptor number of this process's; changes nothing.
    if fd <= 2 || unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Some(Err(format!("the descriptor it names, {fd}, isn't one handed over")));
    }
    // SAFETY: open, and named by the plan of this very start (its token): the descriptor
    // the build before left open across its exec for this one, and nothing else's.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    olo_armada_pty::set_cloexec(fd.as_raw_fd(), true);
    Some(listening_at(&fd, sock, plan.people_file).map(|()| {
        if let Some(file) = plan.people_file {
            olo_armada_core::endpoints::wake_old_waiters(sock, (file.dev, file.ino));
        }
        fd
    }))
}

/// Whether `fd` is a Unix stream socket listening, bound at `path` itself, which is `file`
/// still (the socket's own file as it was handed over); else why not.
fn listening_at(fd: &OwnedFd, path: &Path, file: Option<FileId>) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::FileTypeExt as _;
    let raw = fd.as_raw_fd();
    let option = |name: libc::c_int| {
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: an integer option of a descriptor of ours, into an integer of ours.
        (unsafe { libc::getsockopt(raw, libc::SOL_SOCKET, name, (&raw mut value).cast(), &mut len) } == 0).then_some(value)
    };
    if option(libc::SO_DOMAIN) != Some(libc::AF_UNIX) || option(libc::SO_TYPE) != Some(libc::SOCK_STREAM) {
        return Err("it isn't a Unix stream socket".into());
    }
    if option(libc::SO_ACCEPTCONN) != Some(1) {
        return Err("it isn't listening".into());
    }
    // SAFETY: zeroes are a valid sockaddr_un.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    // SAFETY: the address of a descriptor of ours, into a sockaddr_un of ours, `len` its size.
    if unsafe { libc::getsockname(raw, (&raw mut addr).cast(), &mut len) } != 0 {
        return Err("its address can't be read".into());
    }
    let named = (len as usize).saturating_sub(std::mem::size_of::<libc::sa_family_t>()).min(addr.sun_path.len());
    let mut bound: Vec<u8> = addr.sun_path[..named].iter().map(|&c| c as u8).collect();
    while bound.last() == Some(&0) {
        bound.pop();
    }
    if bound != path.as_os_str().as_bytes() {
        return Err(format!("it is bound at {}", String::from_utf8_lossy(&bound)));
    }
    let Some(file) = file else { return Err("the plan names no file for it".into()) };
    match file_id(path) {
        None => Err(format!("{} is gone", path.display())),
        Some(now) if now != file || !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) => {
            Err(format!("{} is another file now than the one handed over", path.display()))
        }
        Some(_) => Ok(()),
    }
}

/// The next build, as the file installed at the daemon's path is when it hands itself
/// over: opened once, its word read from that descriptor
/// ([`olo_armada_proto::handover`]), and, where it takes the people's socket, executed
/// from that same descriptor, so that the build handed the socket is the very file that
/// said it takes it (one put at the path between the look and the exec isn't run).
pub struct Next {
    file: std::fs::File,
    path: PathBuf,
    /// It says it takes the people's socket open.
    pub takes_peoples_socket: bool,
    /// It says it takes the jobs' terminals ([`JOBS_FILE`]). One that doesn't (a build before
    /// jobs had terminals) would hold each open and never read it: the job would stop once
    /// its terminal's buffer filled, its end never told.
    pub takes_job_terminals: bool,
}

impl Next {
    /// The file at `path` (no pipe or device waited on: anything but a file says nothing).
    pub fn open(path: &Path) -> Option<Next> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path).ok()?;
        let takes_peoples_socket = olo_armada_proto::handover::takes_peoples_socket(&file);
        let takes_job_terminals = olo_armada_proto::handover::takes_job_terminals(&file);
        Some(Next { file, path: path.to_owned(), takes_peoples_socket, takes_job_terminals })
    }

    pub fn takes_account_runs(&self) -> bool {
        olo_armada_proto::handover::takes_account_runs(&self.file)
    }

    pub fn takes_accounts(&self) -> bool {
        use olo_armada_proto::handover;
        handover::takes_accounts(&self.file, handover::ACCOUNT_DAEMON)
    }

    /// Executes it in place of this process, with this process's arguments and environment
    /// and `env` set: by its descriptor (`fexecve`) where `handing` (it takes the people's
    /// socket or the jobs' terminals, open across the exec for it), else by its path, as every
    /// build was executed.
    /// Returns only where it couldn't be.
    pub fn exec(&self, handing: bool, env: &[(&str, std::ffi::OsString)]) -> std::io::Error {
        exec_next(handing.then_some(&self.file), &self.path, env)
    }
}

/// The program at `path` executed in place of this process, with this process's arguments
/// and environment and `env` set, as every build executed its next. Returns only where it
/// couldn't be.
pub fn exec_by_path(path: &Path, env: &[(&str, std::ffi::OsString)]) -> std::io::Error {
    exec_next(None, path, env)
}

/// Keep SIGPIPE ignored through the exec. Resetting it even for the duration
/// of fexecve lets a write to a closed pipe on any thread end the daemon.
/// Command::exec resets it too and leaves it reset on failure.
fn exec_next(file: Option<&std::fs::File>, path: &Path, env: &[(&str, std::ffi::OsString)]) -> std::io::Error {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let c = |bytes: &[u8]| CString::new(bytes).map_err(|_| std::io::Error::other("an argument or a variable of the environment holds a NUL"));
    let built = (|| -> std::io::Result<(Vec<CString>, Vec<CString>)> {
        let mut argv = vec![c(path.as_os_str().as_bytes())?];
        for arg in std::env::args_os().skip(1) {
            argv.push(c(arg.as_bytes())?);
        }
        let mut envp = Vec::new();
        let set = std::env::vars_os().filter(|(k, _)| !env.iter().any(|(name, _)| k.as_bytes() == name.as_bytes()));
        for (k, v) in set.chain(env.iter().map(|(k, v)| (std::ffi::OsString::from(k), v.clone()))) {
            envp.push(c(&[k.as_bytes(), b"=", v.as_bytes()].concat())?);
        }
        Ok((argv, envp))
    })();
    let (argv, envp) = match built {
        Ok(built) => built,
        Err(e) => return e,
    };
    let argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
    let envp_ptrs: Vec<*const libc::c_char> = envp.iter().map(|e| e.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
    // SAFETY: both arrays of live C strings end in a null pointer. Only the
    // calling thread changes its mask for the descriptor handoff.
    unsafe {
        let Some(file) = file else {
            libc::execve(argv_ptrs[0], argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
            return std::io::Error::last_os_error();
        };
        let mut none: libc::sigset_t = std::mem::zeroed();
        let mut was: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, &mut was);
        libc::fexecve(file.as_raw_fd(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
        let err = std::io::Error::last_os_error();
        libc::pthread_sigmask(libc::SIG_SETMASK, &was, std::ptr::null_mut());
        err
    }
}

/// The token this start was given ([`token_env`]), taken out of its environment: read once.
pub fn given_token() -> Option<String> {
    let given = std::env::var(TOKEN_ENV).ok();
    // SAFETY: at the daemon's start, before any thread reads the environment.
    unsafe { std::env::remove_var(TOKEN_ENV) };
    given
}

/// What the build before handed over, if this start is its update: read once, and gone.
/// `terminals`: the terminals file's entries, read from the file `terminals_file` names;
/// `given`: the token this start was given ([`given_token`]).
pub fn take(state_dir: &Path, terminals: Vec<HandoffEntry>, terminals_file: Option<FileId>, given: Option<String>) -> TakenUp {
    let path = state_dir.join(PLAN_FILE);
    let plan: Option<Plan> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let _ = std::fs::remove_file(&path);
    let (jobs, jobs_file, _) = take_terminals::<JobHandoff>(&state_dir.join(JOBS_FILE));
    match plan {
        Some(plan) if plan.version == 2 && given.as_deref() == Some(plan.token.as_str()) && terminals_file.is_some() && plan.terminals_file == terminals_file => {
            // (Its jobs' terminals, from the very file it names: none where it names none.)
            let jobs = if plan.jobs_file.is_some() && plan.jobs_file == jobs_file { jobs } else { Vec::new() };
            let jobs = jobs.into_iter().map(|j| JobHandoff { entry: confined(j.entry, state_dir), ..j }).collect();
            TakenUp {
                terminals: terminals.into_iter().map(|e| confined(e, state_dir)).collect(),
                jobs,
                agent_children: plan.agent_children,
                codex_turns: plan.codex_turns,
                agy_turns: plan.agy_turns,
                codex_submissions: plan.codex_submissions,
                endpoints: plan.endpoints,
                account_runs: plan.account_runs,
                ours: true,
            }
        }
        // (Anything else is a build from before's hand-over, or none: a plan this start
        // wasn't given the token of, or of a terminals file not this one's, was left by an
        // update that didn't happen or another build's put in between, its descriptors no
        // one's. A terminal is taken only where it is shown to have come with this process,
        // and its screen only from the state folder: a file left by one, read at a cold
        // start, named descriptors and files that were no one's of this process.)
        _ => TakenUp {
            terminals: terminals.into_iter().filter(inherited).map(|e| confined(e, state_dir)).collect(),
            jobs: jobs.into_iter().filter(|j| inherited(&j.entry)).map(|j| JobHandoff { entry: confined(j.entry, state_dir), ..j }).collect(),
            agent_children: AgentChildren::new(),
            codex_turns: OpenTurns::new(),
            agy_turns: OpenTurns::new(),
            codex_submissions: CodexSubmissions::new(),
            endpoints: Vec::new(),
            account_runs: None,
            ours: false,
        },
    }
}

/// Whether `entry`'s descriptor is, in this process, the master of a terminal whose session
/// is the one its process leads: as a build that executed this one held it, and as no
/// descriptor of a cold start is.
fn inherited(entry: &HandoffEntry) -> bool {
    let mut n: libc::c_uint = 0;
    let mut sid: libc::pid_t = 0;
    // SAFETY: two queries of a descriptor into integers of ours; on any descriptor that
    // isn't a terminal's master they fail and change nothing.
    entry.master_fd > 2
        && unsafe { libc::ioctl(entry.master_fd, libc::TIOCGPTN, &mut n) } == 0
        && unsafe { libc::ioctl(entry.master_fd, libc::TIOCGSID, &mut sid) } == 0
        && sid > 1
        && sid as u32 == entry.pid
}

/// `entry` with its screen kept only where it is a file of the state folder's own.
fn confined(mut entry: HandoffEntry, state_dir: &Path) -> HandoffEntry {
    // (The very file a hand-over writes for this terminal, and no other: by any name in the
    // state folder, a damaged record had the database, or the vault's key, read as a screen
    // and removed.)
    let own = state_dir.join(format!("handoff-{}.screen", entry.pty_id));
    if entry.screen.as_deref().is_some_and(|f| f != own || entry.pty_id.contains('/') || !std::fs::symlink_metadata(f).is_ok_and(|m| m.file_type().is_file() && m.len() <= 64 * 1024 * 1024)) {
        entry.screen = None;
    }
    entry
}

/// What the sweep is told of this process by the machine (`/proc`, `/sys`): read once,
/// and given to [`sweep`] (a test gives its own).
pub(crate) struct Machine {
    /// This process's cgroup, as `/proc/self/cgroup`'s unified line names it.
    pub cgroup: Option<String>,
    /// That cgroup's `cgroup.procs`, as this process reads it.
    pub members: Option<String>,
    /// systemd started this process as a service's (`INVOCATION_ID` is set).
    pub invocation_id: bool,
    /// Its parent is systemd (the system's, or an account's `systemd --user`), as the kernel
    /// says its parent's name: a service's daemon is systemd's child, and an update in place
    /// (an exec) keeps it so.
    pub parent_is_systemd: bool,
    /// This process.
    pub me: i32,
    /// Its children.
    pub children: Vec<i32>,
}

impl Machine {
    fn this() -> Self {
        // SAFETY: getpid has no preconditions.
        let me = unsafe { libc::getpid() };
        let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|line| line.lines().find_map(|l| l.strip_prefix("0::")).map(|p| p.trim().to_owned()));
        let members = cgroup.as_ref().and_then(|path| std::fs::read_to_string(PathBuf::from("/sys/fs/cgroup").join(path.trim_start_matches('/')).join("cgroup.procs")).ok());
        let children = std::fs::read_to_string(format!("/proc/{me}/task/{me}/children")).unwrap_or_default().split_whitespace().filter_map(|c| c.parse::<i32>().ok()).collect();
        // SAFETY: getppid has no preconditions.
        let parent = unsafe { libc::getppid() };
        // (Its name, not its number: in a PID namespace of its own (a container's, an older
        // build's sandbox) the first process has the number 1 too.)
        let parent_is_systemd = std::fs::read_to_string(format!("/proc/{parent}/comm")).is_ok_and(|name| name.trim_end() == "systemd");
        Self { cgroup, members, invocation_id: std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty()), parent_is_systemd, me, children }
    }

    /// Every process of this daemon's own service (`olo-armadad.service`), where this
    /// process is that service's daemon: everything it ever started is in its cgroup, and
    /// what outlived a daemon before it (`KillMode=process`) is there too, a state made
    /// anew or not. None elsewhere: a daemon run by hand, by a shell or a test, or one
    /// started from an agent's run, which is in the service's cgroup too (2026-12-07: a
    /// builder's scratch daemon, for a picture, took the cgroup for its own and ended the
    /// builder's whole run).
    fn service_members(&self) -> Option<Vec<i32>> {
        let path = self.cgroup.as_deref()?;
        // (systemd's word that it started this as a service, which an agent's environment
        // can say too; and systemd its parent, which the kernel says and nothing started by
        // anyone else can be.)
        if !path.ends_with("/olo-armadad.service") || !self.invocation_id || !self.parent_is_systemd {
            return None;
        }
        let members: Vec<i32> = self.members.as_deref()?.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| l.parse::<i32>().ok()).collect::<Option<_>>()?;
        // (A member read as 0 is one this process can't see: it is in a PID namespace of its
        // own (a container's, an older build's sandbox), and the service's own daemon sees
        // every member. The kernel says this, not the environment: nothing in there can
        // change it.)
        if !members.contains(&self.me) || members.iter().any(|&p| p <= 0) {
            return None;
        }
        Some(members)
    }
}

/// What the sweep ends: a process, or a process group (a job's, all of it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Process(i32),
    Group(i32),
}

/// Every process in session `sid` (a terminal's, by its first process).
fn session_members(sid: i32) -> Vec<i32> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|stat| stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(3)?.parse::<i32>().ok())) == Some(sid)
        })
        .collect()
}

/// At the first start of a build that can't take up the runs of the builds before it
/// ([`RUNS_VERSION`]), what they started is ended, once: their terminals say neither their
/// run nor whether they are a person's, and their agents have no sockets of their own here
/// (a person's terminal would be taken for an agent's, and every agent refused on the
/// sockets it knows). Where the daemon is its service, everything else in
/// its cgroup; elsewhere, each terminal it took up (its whole session) and, where a build
/// executed this one, its children. `handed_over`: a build executed this one (an update in
/// place). `from_older`: this start took over from a build of the older kind (terminals
/// handed over with no token of this kind), which is swept whatever the database says: put
/// back for a while, an older build started agents of its kind on a database this kind had
/// swept once. How many processes were ended.
pub fn sweep_legacy(engine: &ArmadaEngine, handed_over: bool, from_older: bool) -> usize {
    sweep(engine, handed_over, from_older, &Machine::this(), &mut |what| {
        let target = match what {
            Ended::Process(pid) => pid,
            Ended::Group(group) => -group,
        };
        // SAFETY: SIGKILL to a process (or a group) of the account's, never this one.
        unsafe { libc::kill(target, libc::SIGKILL) == 0 }
    })
}

/// [`sweep_legacy`], told of the machine by `machine` and ending each process with `end`
/// (true: it was there, and is ended).
pub(crate) fn sweep(engine: &ArmadaEngine, handed_over: bool, from_older: bool, machine: &Machine, end: &mut dyn FnMut(Ended) -> bool) -> usize {
    let seen = engine.db.get_meta("sandbox_version").ok().flatten().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    if seen >= RUNS_VERSION && !from_older {
        return 0;
    }
    let me = machine.me;
    // (Never this process, nor the first of its namespace.)
    let ours = |pid: i32| pid > 1 && pid != me;
    let mut doomed: Vec<Ended> = Vec::new();
    if let Some(members) = machine.service_members() {
        doomed.extend(members.into_iter().filter(|&p| ours(p)).map(Ended::Process));
    } else {
        for sess in engine.ptys.all() {
            doomed.extend(session_members(sess.pid as i32).into_iter().filter(|&p| ours(p)).map(Ended::Process));
        }
        // (Children from before are a build's only where it executed this one: at a cold
        // start they are this start's own.)
        if handed_over {
            // (A job's own process group, all of it, then the child.)
            doomed.extend(machine.children.iter().filter(|&&c| ours(c)).flat_map(|&c| [Ended::Group(c), Ended::Process(c)]));
        }
    }
    let ended = doomed.into_iter().filter(|&what| end(what) && matches!(what, Ended::Process(_))).count();
    engine.forget_legacy_screens();
    let _ = engine.db.set_meta("sandbox_version", Some(&RUNS_VERSION.to_string()));
    // (Said where something was: a daemon on a state of its own, a test's, ends nothing.)
    if ended > 0 {
        tracing::warn!(ended, "ended what the daemon's builds from before v2026.12.07 started: this build can't take their runs up. Start the agents again.");
    }
    ended
}

/// What an older build of Armada left on the host for its keys: the link to a forwarded
/// agent, and the file (and its `Include`) that pointed `ssh` at it. The keys come by each
/// agent's own SSH agent now. Only Armada's own file is taken out of an `Include` (one may
/// name others, which stay); a config that is a link to another file is left as it is.
pub fn remove_old_keys_link(home: &Path) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    const OURS: &str = "olo-armada-keys.conf";
    let _ = std::fs::remove_dir_all(home.join(".local/state/olo-armada-keys"));
    let _ = std::fs::remove_file(home.join(".ssh/olo-armada-keys.conf"));
    let config = home.join(".ssh/config");
    let Ok(meta) = std::fs::symlink_metadata(&config) else { return };
    if !meta.file_type().is_file() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&config) else { return };
    if !text.contains(OURS) {
        return;
    }
    let kept = olo_armada_core::engine::runs::without_old_keys_include(&text);
    if kept == text {
        return;
    }
    let kept = kept.trim_start_matches('\n');
    // (Written beside it under a name of its own, then put in its place whole.)
    let tmp = config.with_extension(format!("olo-armada-{}.tmp", olo_armada_proto::new_id()));
    // The daemon's umask can remove bits at creation. Give the finished
    // file the original permissions through its open descriptor.
    let written = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o000).open(&tmp).and_then(|mut f| {
        f.write_all(kept.as_bytes())?;
        f.set_permissions(std::fs::Permissions::from_mode(meta.permissions().mode() & 0o777))?;
        f.sync_all()
    });
    if written.is_err() || std::fs::rename(&tmp, &config).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The next build takes the people's socket only from a plan of its own start's token,
    /// and only where it is what the plan says: a Unix stream socket, listening, bound at the
    /// daemon's socket's path, which is still the file it was as it was handed over; marked
    /// close-on-exec at once. Anything else is closed, and the start binds its own: served, a
    /// socket bound elsewhere (another program's) had its asks taken for a person's, and one
    /// whose path another program had bound again since would be served where nobody finds it.
    #[test]
    fn the_peoples_socket_is_taken_only_where_it_listens_at_the_sockets_path() {
        use std::os::fd::IntoRawFd as _;
        use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
        let dir = crate::test_dir::TestDir::new("people");
        let sock = dir.join("armadad.sock");
        // (As the build before leaves it: open across the exec, its number in the plan, and
        // the file its path was then.)
        let handed = |fd: RawFd, file: Option<FileId>| {
            olo_armada_pty::set_cloexec(fd, false);
            let plan = Plan {
                account_runs: None,
                version: 2,
                token: "t0k".into(),
                endpoints: Vec::new(),
                terminals_file: None,
                people_fd: Some(fd),
                people_file: file,
                jobs_file: None,
                agent_children: AgentChildren::new(),
                codex_turns: OpenTurns::new(),
                agy_turns: OpenTurns::new(),
                codex_submissions: CodexSubmissions::new(),
            };
            std::fs::write(dir.join(PLAN_FILE), serde_json::to_vec(&plan).unwrap()).unwrap();
            fd
        };
        let refused = |fd: RawFd, why: &str| match peoples_socket(&dir, Some("t0k"), &sock) {
            Some(Err(said)) => assert!(said.contains(why), "{said}"),
            Some(Ok(_)) => panic!("descriptor {fd} taken, which {why}"),
            None => panic!("descriptor {fd}: not looked at"),
        };
        // (A connection waiting on a socket refused ends: the socket was closed.)
        let ends = |waiting: &UnixStream| {
            waiting.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            match std::io::Read::read(&mut &*waiting, &mut [0u8; 1]) {
                Ok(0) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                other => panic!("a socket refused was kept open: {other:?}"),
            }
        };

        let fd = handed(UnixListener::bind(&sock).unwrap().into_raw_fd(), file_id(&sock));
        assert!(peoples_socket(&dir, Some("another"), &sock).is_none(), "taken from a plan of another start's");
        assert!(peoples_socket(&dir, None, &sock).is_none(), "taken at a cold start");
        let taken = peoples_socket(&dir, Some("t0k"), &sock).expect("named in the plan").expect("taken");
        assert_eq!(taken.as_raw_fd(), fd);
        // SAFETY: a look at a descriptor of ours.
        assert_ne!(unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC, 0, "taken, it would go to every program started");
        // (Its path removed, and bound again since by another program, a second daemon: the
        // path is that one's. Closed, and the start asks whether that daemon answers.)
        let waiting = UnixStream::connect(&sock).unwrap();
        let file = file_id(&sock);
        std::fs::remove_file(&sock).unwrap();
        let second = UnixListener::bind(&sock).unwrap();
        refused(handed(taken.into_raw_fd(), file), "is another file now than the one handed over");
        ends(&waiting);
        drop(second);
        // (Its path gone: closed.)
        std::fs::remove_file(&sock).unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let waiting = UnixStream::connect(&sock).unwrap();
        let file = file_id(&sock);
        std::fs::remove_file(&sock).unwrap();
        refused(handed(listener.into_raw_fd(), file), "is gone");
        ends(&waiting);
        // (A plan that names no file for it: closed.)
        let fd = handed(UnixListener::bind(&sock).unwrap().into_raw_fd(), None);
        refused(fd, "names no file for it");
        std::fs::remove_file(&sock).unwrap();

        let elsewhere = dir.join("another.sock");
        let _ours = UnixListener::bind(&sock).unwrap();
        let fd = handed(UnixListener::bind(&elsewhere).unwrap().into_raw_fd(), file_id(&sock));
        refused(fd, "it is bound at");
        assert!(UnixStream::connect(&elsewhere).is_err(), "a socket refused was kept open");

        let (theirs, other_end) = UnixStream::pair().unwrap();
        refused(handed(theirs.into_raw_fd(), file_id(&sock)), "it isn't listening");
        ends(&other_end);

        std::fs::remove_file(&sock).unwrap();
        refused(handed(UnixDatagram::bind(&sock).unwrap().into_raw_fd(), file_id(&sock)), "it isn't a Unix stream socket");
        let mut pipe = [0 as libc::c_int; 2];
        // SAFETY: a pipe of the test's own.
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        refused(handed(pipe[0], file_id(&sock)), "it isn't a Unix stream socket");
        // (Standard output is never taken, nor closed.)
        let plan = Plan {
            account_runs: None,
            version: 2,
            token: "t0k".into(),
            endpoints: Vec::new(),
            terminals_file: None,
            people_fd: Some(1),
            people_file: file_id(&sock),
            jobs_file: None,
            agent_children: AgentChildren::new(),
            codex_turns: OpenTurns::new(),
            agy_turns: OpenTurns::new(),
            codex_submissions: CodexSubmissions::new(),
        };
        std::fs::write(dir.join(PLAN_FILE), serde_json::to_vec(&plan).unwrap()).unwrap();
        refused(1, "isn't one handed over");
        // SAFETY: a look at standard output.
        assert!(unsafe { libc::fcntl(1, libc::F_GETFD) } >= 0, "standard output was closed");
        // SAFETY: the pipe's other end, the test's.
        unsafe { libc::close(pipe[1]) };
    }

    /// A build from before's hand-over file read at a cold start (nothing was handed over)
    /// takes up nothing: its descriptor numbers are other things of this process's now,
    /// and a file it names outside the state folder is left alone.
    #[test]
    fn a_hand_over_no_build_made_takes_nothing_up() {
        use std::os::fd::AsRawFd as _;
        let dir = crate::test_dir::TestDir::new("take");
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let elsewhere = dir.join("someones-file");
        std::fs::write(&elsewhere, b"kept").unwrap();
        let open = std::fs::File::open(&elsewhere).unwrap();
        let entry = HandoffEntry {
            pty_id: "p".into(),
            tree_id: "terminals".into(),
            handle: "term-1".into(),
            master_fd: open.as_raw_fd(),
            pid: std::process::id(),
            cols: 80,
            rows: 24,
            screen: Some(elsewhere.clone()),
            input_seen: Vec::new(),
            run: 0,
            personal: false,
            started_ns: 0,
            seq: 0,
            ended: None,
        };
        let taken = take(&dir.join("state"), vec![entry], None, None);
        assert!(taken.terminals.is_empty() && !taken.ours, "a terminal was taken up from a file no build handed over");
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"kept");
    }

    /// A downgrade must still inherit the sockets. A subsequent upgrade
    /// has no evidence that the turn is still open.
    #[test]
    fn a_build_before_codex_turns_can_still_take_the_plan() {
        #[derive(Deserialize, Serialize)]
        struct BeforeTurns {
            version: u32,
            token: String,
            endpoints: Vec<EndpointHandoff>,
            terminals_file: Option<FileId>,
            people_fd: Option<i32>,
            people_file: Option<FileId>,
            jobs_file: Option<FileId>,
            agent_children: AgentChildren,
        }
        #[derive(Deserialize, Serialize)]
        struct CodexOnly {
            version: u32,
            token: String,
            endpoints: Vec<EndpointHandoff>,
            terminals_file: Option<FileId>,
            people_fd: Option<i32>,
            people_file: Option<FileId>,
            jobs_file: Option<FileId>,
            agent_children: AgentChildren,
            codex_turns: OpenTurns,
        }
        let dir = crate::test_dir::TestDir::new("turns");
        let file = file_id(&dir);
        let turns = serde_json::json!({"pty": {"path": "rollout.jsonl", "turn": "one", "read_to": 128, "passing": false}});
        let plan = Plan {
            account_runs: None,
            version: 2, token: "once".into(), endpoints: Vec::new(), terminals_file: file, people_fd: Some(7), people_file: file,
            jobs_file: None, agent_children: AgentChildren::new(), codex_turns: serde_json::from_value(turns.clone()).unwrap(),
            codex_submissions: CodexSubmissions::new(),
            agy_turns: serde_json::from_value(serde_json::json!({"agy": {"path": "transcript.jsonl", "turn": "1", "read_to": 72, "passing": false}})).unwrap(),
        };
        let wire = serde_json::to_vec(&plan).unwrap();
        assert!(serde_json::from_slice::<serde_json::Value>(&wire).unwrap().get("account_runs").is_none());
        let mut read: Plan = serde_json::from_slice(&wire).unwrap();
        assert_eq!(read.agy_turns.len(), 1);
        read.agy_turns.clear();
        assert!(serde_json::to_value(read).unwrap().get("agy_turns").is_none());
        let codex: CodexOnly = serde_json::from_slice(&wire).unwrap();
        assert_eq!(serde_json::to_value(&codex.codex_turns).unwrap(), turns);
        std::fs::write(dir.join(PLAN_FILE), serde_json::to_vec(&codex).unwrap()).unwrap();
        let back = take(&dir, Vec::new(), file, Some("once".into()));
        assert!(back.ours && back.agy_turns.is_empty() && back.account_runs.is_none());
        assert_eq!(serde_json::to_value(back.codex_turns).unwrap(), turns);

        let older: BeforeTurns = serde_json::from_slice(&wire).unwrap();
        assert_eq!((older.version, older.token.as_str(), older.people_fd, older.terminals_file), (2, "once", Some(7), file));
        std::fs::write(dir.join(PLAN_FILE), serde_json::to_vec(&older).unwrap()).unwrap();
        let back = take(&dir, Vec::new(), file, Some("once".into()));
        assert!(back.ours && back.codex_turns.is_empty() && back.codex_submissions.is_empty());
    }

    /// A plan is taken up only with the terminals file written with it and the token it
    /// names. A build of the older kind put in between (an update back to the last release,
    /// and forward again) reads only the terminals file, and leaves the plan, and the token
    /// in its environment: its own terminals file, written in place of this one's, is no
    /// plan's, and the plan's sockets, whose numbers were that build's things, are no one's.
    #[test]
    fn a_plan_is_taken_up_only_with_its_own_terminals_file() {
        let dir = crate::test_dir::TestDir::new("plan");
        let terminals = dir.join("handoff.json");
        let write_terminals = || {
            std::fs::write(dir.join("handoff.tmp"), "[]").unwrap();
            std::fs::rename(dir.join("handoff.tmp"), &terminals).unwrap();
        };
        let runs = serde_json::json!({"version":1,"last":83,"programs":[]});
        let plan = |file: Option<FileId>| {
            std::fs::write(
                dir.join(PLAN_FILE),
                serde_json::to_vec(&Plan {
                    account_runs: Some(runs.clone()),
                    version: 2,
                    token: "t0k".into(),
                    endpoints: Vec::new(),
                    terminals_file: file,
                    people_fd: None,
                    people_file: None,
                    jobs_file: None,
                    agent_children: AgentChildren::new(),
                    codex_turns: OpenTurns::new(),
                    agy_turns: OpenTurns::new(),
                    codex_submissions: CodexSubmissions::new(),
                })
                .unwrap(),
            )
            .unwrap()
        };
        write_terminals();
        let mine = file_id(&terminals);
        // (Held open, its inode isn't the next file's: the second case is a file of its own.)
        let _held = std::fs::File::open(&terminals).unwrap();
        // (Removed in a later tick of the file system's clock than it was written in, as a
        // hand-over's is, seen on a file beside it however coarse the clock: in the same
        // tick, a reader that took its identity after removing it found nothing changed,
        // and passed.)
        let changed = |f: &std::path::Path| {
            use std::os::unix::fs::MetadataExt as _;
            let m = std::fs::metadata(f).unwrap();
            (m.ctime(), m.ctime_nsec())
        };
        let written = changed(&terminals);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while {
            std::fs::write(dir.join("tick"), "").unwrap();
            changed(&dir.join("tick")) <= written
        } {
            assert!(std::time::Instant::now() < deadline, "the file system's clock didn't move in 5 s");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        plan(mine);
        let (_, read, there) = take_terminals::<HandoffEntry>(&terminals);
        let taken = take(&dir, Vec::new(), read, Some("t0k".into()));
        assert_eq!(taken.account_runs.as_ref(), Some(&runs));
        assert!(there && taken.ours, "the plan written with its terminals file wasn't taken up");
        plan(mine);
        write_terminals();
        let (_, read, _) = take_terminals::<HandoffEntry>(&terminals);
        let taken = take(&dir, Vec::new(), read, Some("t0k".into()));
        assert_eq!(taken.account_runs.as_ref(), None);
        assert!(!taken.ours, "a plan was taken up with another build's terminals file");
        plan(mine);
        let taken = take(&dir, Vec::new(), mine, Some("other".into()));
        assert_eq!(taken.account_runs.as_ref(), None);
        assert!(!taken.ours, "a plan was taken up with another token");
    }

    /// A daemon on a state folder of its own (`older`: one a build before made, which never
    /// marked it swept), and its folder, removed as the test ends (a failing one's too).
    fn daemon_on(name: &str, older: bool) -> (std::sync::Arc<ArmadaEngine>, crate::test_dir::TestDir) {
        let dir = crate::test_dir::TestDir::new(&format!("sweep-{name}"));
        let run = dir.join("run");
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
        if older {
            drop(olo_armada_core::db::Db::open(dir.join("state/armada.db")).unwrap());
        }
        let engine = ArmadaEngine::open_in(dir.join("state"), dir.join("armadad.sock"), dir.join("home"), "olo-agent-armada".into(), run).unwrap();
        (engine, dir)
    }

    /// The service's cgroup as `me` sees it, with `members` in it, `children` its own, and
    /// systemd its parent or not.
    fn in_the_services_cgroup(me: i32, members: &str, children: Vec<i32>, parent_is_systemd: bool) -> Machine {
        Machine { cgroup: Some("/system.slice/olo-armadad.service".into()), members: Some(members.into()), invocation_id: true, parent_is_systemd, me, children }
    }

    /// What `sweep` ended, and how many it counted.
    fn swept(engine: &ArmadaEngine, machine: &Machine) -> (usize, Vec<Ended>) {
        let mut ended = Vec::new();
        let n = sweep(engine, false, false, machine, &mut |e| {
            ended.push(e);
            true
        });
        (n, ended)
    }

    /// A daemon started by hand (by a shell, a test, a tool) in the service's cgroup, as
    /// everything an agent runs is, ends nothing, on a new state or an older one, even
    /// seeing every member and given `INVOCATION_ID`: systemd isn't its parent (2026-12-07:
    /// a builder's scratch daemon, for a picture, ended its whole run and the builder).
    #[test]
    fn a_daemon_started_by_hand_in_the_services_cgroup_ends_nothing() {
        for older in [false, true] {
            let (engine, _dir) = daemon_on(if older { "hand-older" } else { "hand-new" }, older);
            let said = swept(&engine, &in_the_services_cgroup(40, "7\n9\n40\n", vec![41], false));
            assert_eq!(said, (0, Vec::new()), "a daemon started by hand (older state: {older}) ended processes");
        }
    }

    /// The service's own daemon on a state made a moment ago (a reset, a reinstall) ends
    /// what outlived the daemon before it in its cgroup: no state knows it, and nothing
    /// will take it up.
    #[test]
    fn the_service_on_a_new_state_ends_what_is_left_in_its_cgroup() {
        let (engine, _dir) = daemon_on("service-new", false);
        assert_eq!(swept(&engine, &in_the_services_cgroup(40, "7\n9\n40\n", Vec::new(), true)), (2, vec![Ended::Process(7), Ended::Process(9)]));
        assert_eq!(engine.db.get_meta("sandbox_version").unwrap(), Some(RUNS_VERSION.to_string()), "its state wasn't marked swept");
    }

    /// The service's daemon on a state an older build left ends what that build started,
    /// everything in its cgroup but itself, once.
    #[test]
    fn the_service_on_an_older_state_is_swept_once() {
        let (engine, _dir) = daemon_on("service-older", true);
        let machine = in_the_services_cgroup(40, "7\n9\n40\n", Vec::new(), true);
        assert_eq!(swept(&engine, &machine), (2, vec![Ended::Process(7), Ended::Process(9)]));
        assert_eq!(swept(&engine, &machine), (0, Vec::new()), "swept a second time");
    }

    /// A daemon started in a PID namespace of its own (a container's, an older build's
    /// sandbox), on a state of an older build's (one copied in), with `INVOCATION_ID` set by
    /// whoever started it and a first process of its own named systemd (a nested namespace
    /// makes one), is not the service: the cgroup's members it can't see read as 0. It ends
    /// none of them, nor, at a cold start, its own children.
    #[test]
    fn a_daemon_in_a_namespace_of_its_own_never_takes_the_service_for_its_own() {
        let (engine, _dir) = daemon_on("namespaced", true);
        let said = swept(&engine, &in_the_services_cgroup(3, "0\n0\n0\n3\n5\n", vec![5], true));
        assert_eq!(said, (0, Vec::new()), "a daemon in a namespace of its own ended processes");
    }

    #[test]
    fn the_old_keys_link_and_its_include_go_and_the_rest_stays() {
        use std::os::unix::process::CommandExt as _;
        const TEST: &str = "handoff::tests::the_old_keys_link_and_its_include_go_and_the_rest_stays";
        const CHILD: &str = "OLO_TEST_KEYS_MIGRATION";
        if std::env::var(CHILD).as_deref() == Ok(TEST) {
            for mode in [0o644, 0o600] {
                migrate_config(mode);
            }
            return;
        }
        // The mask belongs to the process. Leave parallel tests' files alone.
        for mask in [0o022, 0o077] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", TEST]).env(CHILD, TEST);
            // SAFETY: umask is async-signal-safe and runs only in the child.
            unsafe {
                child.pre_exec(move || {
                    libc::umask(mask);
                    Ok(())
                });
            }
            let out = child.output().unwrap();
            let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success() && said.contains("1 passed"), "migration under umask {mask:03o}: {said}");
        }
    }

    fn migrate_config(mode: u32) {
        let home = crate::test_dir::TestDir::new("keys");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".local/state/olo-armada-keys")).unwrap();
        std::fs::write(home.join(".ssh/olo-armada-keys.conf"), "Host *\n  IdentityAgent x\n").unwrap();
        std::fs::write(home.join(".ssh/config"), "Include ~/.ssh/olo-armada-keys.conf\n\nInclude ~/.ssh/olo-rex.conf\n\nHost build\n  User sam\n  include ~/.ssh/work.conf ~/.ssh/olo-armada-keys.conf\n  # not olo-armada-keys.conf\nInclude ~/.ssh/team-olo-armada-keys.conf\n").unwrap();
        std::fs::set_permissions(home.join(".ssh/config"), std::fs::Permissions::from_mode(mode)).unwrap();
        remove_old_keys_link(&home);
        assert!(!home.join(".local/state/olo-armada-keys").exists() && !home.join(".ssh/olo-armada-keys.conf").exists());
        // (An Include naming another file as well keeps it; a comment naming it, and a file
        // whose name ends the same, stay as they were.)
        assert_eq!(
            std::fs::read_to_string(home.join(".ssh/config")).unwrap(),
            "Include ~/.ssh/olo-rex.conf\n\nHost build\n  User sam\n  Include ~/.ssh/work.conf\n  # not olo-armada-keys.conf\nInclude ~/.ssh/team-olo-armada-keys.conf\n"
        );
        assert_eq!(std::fs::metadata(home.join(".ssh/config")).unwrap().permissions().mode() & 0o777, mode);
    }
}
