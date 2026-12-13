//! A quota check has its own terminal and one program lease. It has no
//! agent, transcript, subscription, history or input channel.
#[cfg(not(test))]
use super::ArmadaEngine;
use crate::{
    Db, DbError,
    db::quota::{Account, Clock, Decision, Sample, reader},
    pool::{PoolAt, managed::{self, Cancel, CheckLease, Selection, State}},
};
use olo_armada_proto::CliKind;
use olo_armada_pty::SpawnedPty;
use std::{
    collections::VecDeque,
    io::{self, Read},
    os::fd::AsRawFd,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const WITHIN: Duration = Duration::from_secs(30);
const LIMIT: usize = 1 << 20;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub program: CliKind,
    pub account: String,
    // The scheduler supplies the verified program version. The pool
    // accepts only consumer sign-ins for Antigravity.
    pub version: String,
    pub generation: u64,
    pub sign_in: u64,
    pub buckets: Vec<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum Trigger {
    Missing,
    Disagreement,
    StaleBoundary,
    UnknownCandidate,
    Reset,
}

#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Failure {
    Unavailable,
    Unknown,
    Timeout,
    Writer(State),
}

impl From<State> for Failure {
    fn from(state: State) -> Self {
        Self::Writer(state)
    }
}

type Result<T> = std::result::Result<T, Failure>;

pub(crate) struct Reading {
    target: Target,
    samples: Vec<Sample>,
}

impl Reading {
    /// The scheduler supplies the current selection again under its
    /// lock. A model or sign-in can change while the program runs.
    pub fn record(self, current: &Target, db: &Db, clock: Clock, paused: bool) -> std::result::Result<Option<Decision>, DbError> {
        let current = current.clone().normalized();
        if self.target != current {
            return Ok(None);
        }
        let account = Account { program: current.program, id: &current.account, generation: current.generation, sign_in: current.sign_in };
        let ids = current.buckets.iter().map(String::as_str).collect::<Vec<_>>();
        account.observe(db, clock, &ids, self.samples, paused).map(Some)
    }
}

/// One queue per program across projects. Its front includes any check
/// in flight. A busy writer leaves the request here for the release wake.
#[derive(Default)]
pub(crate) struct Checks(Mutex<Queue>);

#[derive(Default)]
struct Queue {
    pending: VecDeque<Target>,
    running: bool,
}

impl Checks {
    pub fn request(&self, target: Target, _why: Trigger) -> bool {
        let target = target.normalized();
        let mut queue = self.0.lock().unwrap();
        if queue.pending.contains(&target) {
            return false;
        }
        queue.pending.push_back(target);
        true
    }

    pub(crate) fn take(&self) -> Option<Target> {
        let mut queue = self.0.lock().unwrap();
        if queue.running {
            return None;
        }
        let target = queue.pending.front()?.clone();
        queue.running = true;
        Some(target)
    }

    pub(crate) fn done(&self, busy: bool) {
        let mut queue = self.0.lock().unwrap();
        if !busy {
            queue.pending.pop_front();
        }
        queue.running = false;
    }

    #[cfg(not(test))]
    pub fn wake(self: &std::sync::Arc<Self>, engine: &std::sync::Arc<ArmadaEngine>, program: CliKind, stop: Cancel, report: impl Fn(Result<Reading>) + Send + 'static) {
        let checks = self.clone();
        let daemon = engine.clone();
        engine.after_private_login(program, move || {
            std::thread::spawn(move || {
                while let Some(target) = checks.take() {
                    let result = (|| {
                        if program != target.program || !daemon.account_holds().iter().any(|h| {
                            h.reason == olo_armada_proto::AccountReason::Managed && h.programs.contains(&program)
                        }) {
                            return Err(Failure::Unavailable);
                        }
                        let bin = daemon.agy_auth.find_cli_binary(program).ok_or(Failure::Unavailable)?;
                        target.run(&daemon.pool, &daemon.home_dir, &bin, &stop, &|| managed::processes(&[]), &|start, _| start.elapsed())
                    })();
                    let busy = matches!(result, Err(Failure::Writer(State::Busy)));
                    checks.done(busy);
                    report(result);
                    if busy { break }
                }
            });
        });
    }
}

impl Target {
    fn normalized(mut self) -> Self {
        self.buckets.sort_unstable();
        self.buckets.dedup();
        self
    }

    pub(crate) fn run(
        &self, pool: &PoolAt, home: &Path, bin: &Path, stop: &Cancel,
        candidates: &impl Fn() -> std::result::Result<Vec<i32>, State>,
        elapsed: &impl Fn(Instant, usize) -> Duration,
    ) -> Result<Reading> {
        // Earlier versions can report an absent count as zero. Enable
        // only the version whose usage output fields we have checked.
        if self.program != CliKind::Antigravity || self.version != "1.5.30" || !bin.is_absolute() || self.sign_in == 0
            || self.buckets.is_empty() || self.buckets.windows(2).any(|pair| pair[0] >= pair[1])
            || pool.required(home) != Ok(true)
        {
            return Err(Failure::Unavailable);
        }
        for attempt in 0..2 {
            let operation = format!("{:016x}", getrandom::u64().map_err(|_| Failure::Unknown)?);
            let selection = Selection { cli: self.program, generation: self.generation, id: &self.account, operation: &operation };
            let mut lease = CheckLease::open(&selection, pool, home, stop, candidates)?;
            let mut cfg = crate::agy_auth::private_config(self.program, bin.to_owned(), lease.root.clone());
            cfg.argv.extend(["usage".into(), "--json".into()]);
            let result = (|| {
                stop.wait(None)?;
                let start = Instant::now();
                let child = Child(SpawnedPty::spawn(&cfg).map_err(|_| Failure::Unknown)?);
                let output = child.read(stop, start, elapsed);
                let observed = olo_armada_proto::now_ms();
                let saved = lease.save();
                drop(child);
                saved?;
                let samples = reader::usage(&output?, &self.buckets, observed).ok_or(Failure::Unknown)?;
                Ok(Reading { target: self.clone(), samples })
            })();
            lease.finish()?;
            stop.wait(None)?;
            if attempt != 0 || !matches!(result, Err(Failure::Timeout)) {
                return result;
            }
        }
        Err(Failure::Timeout)
    }
}

struct Child(SpawnedPty);

impl Drop for Child {
    fn drop(&mut self) {
        // The group ID belongs to this unreaped child, even after the
        // command exits with a helper still holding the terminal open.
        self.0.signal(libc::SIGKILL);
        olo_armada_pty::ended_unwaited(self.0.pid, true);
        self.0.try_wait();
    }
}

impl Child {
    fn read(&self, stop: &Cancel, start: Instant, elapsed: &impl Fn(Instant, usize) -> Duration) -> Result<Zeroizing<Vec<u8>>> {
        let mut file = std::fs::File::from(self.0.master.try_clone().map_err(|_| Failure::Unknown)?);
        let exit = managed::process(self.0.pid).map_err(|_| Failure::Unknown)?;
        let mut closed = false;
        let mut bytes = Zeroizing::new(Vec::with_capacity(LIMIT + 1));
        let mut chunk = Zeroizing::new([0u8; 8192]);
        loop {
            let remaining = WITHIN.checked_sub(elapsed(start, bytes.len())).filter(|t| !t.is_zero()).ok_or(Failure::Timeout)?;
            let event = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let fd = if closed { exit.as_raw_fd() } else { file.as_raw_fd() };
            let mut events = [event(stop.event().as_raw_fd()), event(fd)];
            // SAFETY: both descriptors and the two output slots live through poll.
            let n = unsafe { libc::poll(events.as_mut_ptr(), 2, remaining.as_millis().max(1) as i32) };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue }
                return Err(Failure::Unknown);
            }
            if n == 0 { return Err(Failure::Timeout) }
            if events[0].revents != 0 { return Err(State::Cancelled.into()) }
            if closed {
                return if self.0.ended() == Some(0) { Ok(bytes) } else { Err(Failure::Unknown) };
            }
            let length = chunk.len().min(LIMIT + 1 - bytes.len());
            match file.read(&mut chunk[..length]) {
                Ok(0) => closed = true,
                Ok(n) => {
                    bytes.extend_from_slice(&chunk[..n]);
                    if bytes.len() > LIMIT { return Err(Failure::Unknown) }
                }
                Err(e) if e.raw_os_error() == Some(libc::EIO) => closed = true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(Failure::Unknown),
            }
        }
    }
}
