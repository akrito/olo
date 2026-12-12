//! OS Updates' look in the background: `olo-updates --check`, started
//! ten minutes after the person's session starts and then an hour apart,
//! in the background (niced, no signals blocked). It decides itself
//! whether its last look is old enough to look again (12 hours), and
//! tells what's waiting in a notification (apps/updates/src/check.rs);
//! the session reads the switch before starting it. Never in the login
//! screen's session, or one not at the computer (a test's).

use std::{
    os::unix::process::CommandExt as _,
    path::Path,
    time::{Duration, Instant},
};

const FIRST: Duration = Duration::from_secs(600);
const EVERY: Duration = Duration::from_secs(3600);

pub struct Checks {
    next: Instant,
}

impl Checks {
    pub fn new() -> Checks {
        Self::after(Instant::now())
    }

    fn after(login: Instant) -> Checks {
        Checks { next: login + FIRST }
    }

    /// Starts OS Updates' check from `dir` (beside the session's own
    /// program) when it's time. (Reaped by the session's waitpid.)
    pub fn when_due(&mut self, dir: &Path) {
        self.at(Instant::now(), olo_system::packages::automatic_checks, || Self::start(dir));
    }

    fn at(&mut self, now: Instant, enabled: impl FnOnce() -> bool, start: impl FnOnce()) {
        if now < self.next {
            return;
        }
        // Off still takes this turn. Read the choice again next hour.
        self.next = now + EVERY;
        if enabled() {
            start();
        }
    }

    fn start(dir: &Path) {
        let program = dir.join("olo-updates");
        if !program.is_file() {
            return;
        }
        let mut cmd = std::process::Command::new(&program);
        cmd.arg("--check").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        // SAFETY: async-signal-safe calls only, between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(child) => std::mem::forget(child),
            Err(e) => crate::log(format!("couldn't start OS Updates' check: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_checks_off_skips_the_launch_and_the_rest_of_the_hour() {
        let login = Instant::now();
        let mut checks = Checks::after(login);
        let first = login + Duration::from_secs(600);
        let mut starts = 0;
        checks.at(first - Duration::from_secs(1), || panic!("early settings read"), || starts += 1);
        checks.at(first, || false, || starts += 1);
        checks.at(first + Duration::from_secs(3599), || panic!("read again while off"), || starts += 1);
        assert_eq!(starts, 0);
        checks.at(first + Duration::from_secs(3600), || true, || starts += 1);
        assert_eq!(starts, 1);
    }
}
