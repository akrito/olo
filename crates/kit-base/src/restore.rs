//! The state an app hands its new self across an in-place upgrade: the
//! old process writes it to a file in XDG_RUNTIME_DIR and names it in
//! `OLO_RESTORE` for the binary it re-executes as. Both kits claim the
//! file as they start ([`claim`]: read, then removed, asked for or not),
//! so a version that doesn't ask, or asks only on some paths, leaves
//! nothing behind in the runtime directory (memory, on tmpfs).

use olo_sync::Mutex;
use std::{path::PathBuf, process::Command, sync::OnceLock};

/// The variable naming the file.
pub const ENV: &str = "OLO_RESTORE";
/// Set for every re-execution in place, whether or not any state is
/// carried: a program started again with the same arguments can tell
/// that it is not a fresh start ([`restarted`]).
pub const RESTARTED_ENV: &str = "OLO_RESTARTED";

static RESTARTED: OnceLock<bool> = OnceLock::new();

fn claim_restart() {
    RESTARTED.get_or_init(|| {
        let set = std::env::var_os(RESTARTED_ENV).is_some();
        // SAFETY: as in `slot`, claimed at start-up before any threads.
        unsafe { std::env::remove_var(RESTARTED_ENV) };
        set
    });
}

/// Whether this process is a re-execution of an earlier self in place
/// (an upgrade, the compositor or the GPU lost: [`hand_over`]), rather
/// than a fresh start. A copy started on another display is not one. Camera refuses a command line's capture
/// that comes back with no saved state, since it would otherwise start
/// over without the person's say.
pub fn restarted() -> bool {
    RESTARTED.get().copied().unwrap_or(false)
}

fn slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| {
        let text = std::env::var_os(ENV).and_then(|path| {
            // SAFETY: claimed at start-up (the kits' `run`, first thing),
            // before the app starts threads that read the environment.
            unsafe { std::env::remove_var(ENV) };
            let text = std::fs::read_to_string(&path).ok();
            let _ = std::fs::remove_file(&path);
            text
        });
        Mutex::new(text.filter(|t| !t.is_empty()))
    })
}

/// Takes the file the previous version left, if any, now: kept for
/// [`take`], the file gone; and waits, on a thread, for the children the
/// previous self left (see [`reap_inherited_except`]).
pub fn claim() {
    slot();
    claim_restart();
    reap_inherited_except(&[]);
}

/// A program re-executed in place (an upgrade, the compositor or the GPU
/// lost) keeps its pid, so the children its previous self started are
/// still its own, but nothing in it waits for them: Activity Monitor's
/// helper, whose input pipe closed with the exec, ended and stayed a
/// zombie, one an upgrade (eleven in a day). A program starts with none
/// of its own, so whatever children it has as it starts are those: one
/// thread waits for them all at once, whichever ends first (a few
/// microseconds; nothing when there are none, the usual start).
///
/// All at once, not one after another: waited for in turn, the first
/// (Deskbar's oldest app, an agent screen running for days) held the
/// rest, and an app that quit behind it stayed a zombie (2026-11-19).
///
/// `owned` lists children whose exit status the new image handles itself.
pub fn reap_inherited_except(owned: &[libc::pid_t]) {
    // (Each of our threads' children: after an exec there is one thread.)
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return };
    let mut pids: Vec<libc::pid_t> =
        tasks.flatten().filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok()).flat_map(|list| list.split_whitespace().filter_map(|p| p.parse().ok()).collect::<Vec<_>>()).collect();
    pids.retain(|pid| !owned.contains(pid));
    if pids.is_empty() {
        return;
    }
    tracing::info!(?pids, "waiting for the children the previous version left");
    let _ = std::thread::Builder::new().name("reap-inherited".into()).stack_size(64 * 1024).spawn(move || reap(pids));
}

/// Waits for each of `pids` (children of ours nothing else waits for) as
/// it ends, whichever first: each a pidfd (readable once it has ended),
/// all of them polled at once, asleep until one ends. A child whose pidfd
/// can't be had (a kernel without them) is waited for by a thread of its
/// own.
fn reap(pids: Vec<libc::pid_t>) {
    let mut watched: Vec<(libc::pid_t, libc::c_int)> = Vec::new();
    for pid in pids {
        // SAFETY: pidfd_open takes a pid and flags, and returns a new fd
        // (or -1), which is ours to close.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as libc::c_int;
        if fd >= 0 {
            watched.push((pid, fd));
        } else {
            let _ = std::thread::Builder::new().name("reap-inherited".into()).stack_size(64 * 1024).spawn(move || {
                // SAFETY: waits for a child of ours that nothing else waits for.
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
            });
        }
    }
    while !watched.is_empty() {
        let mut fds: Vec<libc::pollfd> = watched.iter().map(|(_, fd)| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
        // SAFETY: `fds` is ours and as long as said.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        let ended: Vec<usize> = fds.iter().enumerate().filter(|(_, f)| f.revents != 0).map(|(i, _)| i).collect();
        for i in ended.into_iter().rev() {
            let (pid, fd) = watched.remove(i);
            // SAFETY: it has ended: reaped at once; the fd is ours.
            unsafe {
                libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG);
                libc::close(fd);
            }
        }
    }
}

/// What the previous version left (once; None on a normal start, or if
/// it left nothing).
pub fn take() -> Option<String> {
    slot().lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Has `cmd` (the binary re-executing as the new version) carry
/// `state`: a file named for this process (whose pid it keeps), unless
/// there is nothing to carry. Either way it is told it was restarted
/// ([`RESTARTED_ENV`]).
pub fn hand_over(cmd: &mut Command, state: Option<&str>) {
    cmd.env(RESTARTED_ENV, "1");
    let Some(state) = state.filter(|s| !s.is_empty()) else { return };
    let file = olo_xdg::runtime_dir().join(format!("olo-restore-{}.json", std::process::id()));
    if std::fs::write(&file, state).is_ok() {
        cmd.env(ENV, &file);
    }
}

/// Where SIGURG lands, for [`exec_on_upgrade`].
static UPGRADE_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn on_upgrade_signal(_: libc::c_int) {
    let fd = UPGRADE_PIPE.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe.
        unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
    }
}

/// For a program with a loop of its own (polling its input): a file
/// that becomes readable (a byte in it) when olo-session says the
/// program's file was replaced (SIGURG, ignored by default), for it to
/// become the new version ([`exec_new_version`]) when it's between
/// things. Once per program; None if it can't be had.
pub fn upgrade_signal() -> Option<std::fs::File> {
    use std::os::fd::FromRawFd as _;
    let mut fds = [0; 2];
    // SAFETY: a pipe, and a handler that only writes to it.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return None;
        }
        UPGRADE_PIPE.store(fds[1], std::sync::atomic::Ordering::Relaxed);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_upgrade_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGURG, &action, std::ptr::null_mut());
        // SAFETY: the read end, ours alone.
        Some(std::fs::File::from_raw_fd(fds[0]))
    }
}

/// While an upgrade waits for what this process has under way (its
/// `upgrade_waits_while`, or a hand-over to a new copy of itself), it says
/// so in `$XDG_RUNTIME_DIR/olo-upgrade-waits/PID`, which olo-session reads
/// (its `check_stale`, under the same name): a process still on its old
/// version then isn't stopped 90 s after the upgrade (Token Pool streaming
/// an answer for minutes).
pub fn waiting_marker(pid: u32) -> PathBuf {
    let rt = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    rt.join("olo-upgrade-waits").join(pid.to_string())
}

/// Says this process waits for what it has under way before it becomes
/// the new version (`on`), or no longer does.
pub fn mark_waiting(on: bool) {
    let path = waiting_marker(std::process::id());
    if on {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, b"");
    } else {
        let _ = std::fs::remove_file(&path);
    }
}

/// Becomes the new version of this program, with the same arguments
/// and what's open without close-on-exec (stdin, stdout and stderr: a
/// server over them carries on); returns only if it couldn't.
pub fn exec_new_version() -> std::io::Error {
    exec_new_version_with(&[])
}

/// [`exec_new_version`] with `env` set for the new version: what it is
/// handed (a listening socket's descriptor, left open across the exec).
pub fn exec_new_version_with(env: &[(&str, String)]) -> std::io::Error {
    // (The file it ran from was replaced: /proc names it "(deleted)".)
    let exe = match std::env::current_exe() {
        Ok(exe) => PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)")),
        Err(e) => return e,
    };
    olo_xdg::exec_self(Command::new(&exe).args(std::env::args_os().skip(1)).envs(env.iter().map(|(k, v)| (*k, v.as_str()))))
}

/// For a program with no kit loop (a session service's watcher, a
/// browser's messaging host): `then` runs, on a thread of its own, when
/// olo-session says the program's file was replaced (SIGURG, ignored by
/// default), to become the new version ([`exec_on_upgrade`]) or make
/// way for it.
pub fn on_upgrade(then: impl FnOnce() + Send + 'static) {
    let Some(mut signals) = upgrade_signal() else { return };
    let _ = std::thread::Builder::new().name("upgrade".into()).spawn(move || {
        use std::io::Read as _;
        let mut b = [0u8; 1];
        if signals.read_exact(&mut b).is_ok() {
            then();
        }
    });
}

/// [`on_upgrade`]: re-executes as the new version with the same
/// arguments. Whatever the program must carry across is to be on disk
/// already.
pub fn exec_on_upgrade() {
    on_upgrade(|| {
        let e = exec_new_version();
        eprintln!("couldn't become the new version: {e}");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_to_carry_writes_nothing() {
        let mut cmd = Command::new("true");
        hand_over(&mut cmd, Some(""));
        hand_over(&mut cmd, None);
        assert!(cmd.get_envs().all(|(k, _)| k != ENV));
    }

    // A zombie still has a /proc entry. Waiting on the child here would
    // collect it ourselves and hide a missing wait in the reaper.
    fn wait_for_reap(pid: u32) {
        use std::time::{Duration, Instant};
        const REAP_HANG_GUARD: Duration = Duration::from_secs(75);
        let deadline = Instant::now() + REAP_HANG_GUARD;
        let path = PathBuf::from(format!("/proc/{pid}"));
        while path.try_exists().unwrap() {
            assert!(Instant::now() < deadline, "child {pid} was never reaped");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Deskbar's oldest app once held up the wait for every later app.
    #[test]
    fn inherited_children_are_reaped_whichever_ends_first() {
        let mut long = Command::new("cat").stdin(std::process::Stdio::piped()).spawn().unwrap();
        let hold = long.stdin.take().unwrap();
        let short = Command::new("true").spawn().unwrap();
        let (long_pid, short_pid) = (long.id(), short.id());
        std::mem::forget(long);
        std::mem::forget(short);
        let reaper = std::thread::spawn(move || super::reap(vec![long_pid as libc::pid_t, short_pid as libc::pid_t]));
        wait_for_reap(short_pid);
        assert!(std::path::Path::new(&format!("/proc/{long_pid}")).try_exists().unwrap());
        drop(hold);
        wait_for_reap(long_pid);
        reaper.join().unwrap();
    }

    /// A child the previous self left (forgotten, as an exec forgets it)
    /// is waited for, so it doesn't stay a zombie.
    #[test]
    fn inherited_children_are_reaped() {
        // The snapshot includes every thread's children. Give it a
        // process of its own or it can take another test's exit status.
        const CHILD: &str = "OLO_KIT_TEST_REAP";
        const CASE: [&str; 3] = ["--exact", "restore::tests::inherited_children_are_reaped", "--nocapture"];
        if std::env::var_os(CHILD).is_none() || !std::env::args().skip(1).eq(CASE) {
            let out = Command::new(std::env::current_exe().unwrap()).args(CASE).env(CHILD, "1").output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let child = Command::new("true").spawn().expect("true runs");
        let pid = child.id();
        std::mem::forget(child);
        reap_inherited_except(&[]);
        wait_for_reap(pid);
    }
}
