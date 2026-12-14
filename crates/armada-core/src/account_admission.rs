//! Managed starts that overlap a pause. Only fixtures call this module.
use crate::db::{
    Db, DbError,
    handoff::{Change, Run, Start, caller::Admission},
    quota::Account,
};
use crate::endpoints::Endpoints;
use olo_armada_pty::pty::LaunchFailure;
use olo_sync::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering::SeqCst},
};

#[cfg(test)]
#[path = "account_admission_tests.rs"]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dispatch {
    Reserved,
    Cancelled,
    Won,
    Uncertain,
    Inherited,
}

// Closing dispatch and winning it take the same short lock. Drop it
// before touching admission, SQLite or a run. Only pending starts
// need an entry, even on a worker that serves many launches.
#[derive(Default)]
struct Gate {
    open: bool,
    sign_in: u64,
    generation: u64,
    pending: BTreeMap<u64, (Start, Dispatch)>,
    bindings: BTreeMap<u64, Binding>,
}

impl Gate {
    fn win(&mut self, start: &Start) -> bool {
        let Some((reserved, state)) = self.pending.get_mut(&start.spawn) else { return false };
        if !self.open || *state != Dispatch::Reserved || reserved != start {
            return false;
        }
        *state = Dispatch::Won;
        true
    }

    fn won(&self, start: &Start) -> bool {
        matches!(self.pending.get(&start.spawn), Some((reserved, Dispatch::Won | Dispatch::Uncertain | Dispatch::Inherited)) if reserved == start)
    }

    fn successor(frozen: &Frozen, owner: Account<'_>) -> Result<Self, DbError> {
        let mut gate = Self { sign_in: owner.sign_in, generation: owner.generation, ..Self::default() };
        for start in &frozen.pending {
            if gate.pending.insert(start.spawn, (start.clone(), Dispatch::Reserved)).is_some() {
                return Err(DbError::NotFound("unique reservation".into()));
            }
        }
        for winner in &frozen.winners {
            let Some((start, Dispatch::Reserved)) = gate.pending.get(&winner.spawn) else {
                return Err(DbError::NotFound("pending dispatch".into()));
            };
            if start != winner {
                return Err(DbError::NotFound("matching reservation".into()));
            }
            gate.pending.insert(winner.spawn, (winner.clone(), Dispatch::Inherited));
        }
        Ok(gate)
    }
}

// A ticket belongs to one worker. The worker never reopens a closed gate.
struct Ticket {
    worker: Arc<Mutex<Gate>>,
    used: AtomicBool,
    start: Start,
}

struct Claim<'a>(&'a Ticket);

impl Claim<'_> {
    fn finish(self) -> bool {
        self.0.worker.lock().unwrap().win(&self.0.start)
    }
}

impl Ticket {
    // Taking the ticket prevents reuse. Only finish can win dispatch.
    fn claim(&self) -> bool {
        self.take().is_some_and(Claim::finish)
    }

    fn take(&self) -> Option<Claim<'_>> {
        (!self.used.swap(true, SeqCst)).then_some(Claim(self))
    }

    fn attempt(&self) -> Attempt {
        let gate = self.worker.lock().unwrap();
        Attempt { worker: self.worker.clone(), start: self.start.clone(), sign_in: gate.sign_in, generation: gate.generation }
    }

    fn accepts(&self, worker: &Arc<Mutex<Gate>>, outcome: &Outcome) -> bool {
        let attempt = outcome.attempt();
        if !Arc::ptr_eq(&self.worker, worker) || !Arc::ptr_eq(&attempt.worker, worker) || attempt.start != self.start {
            return false;
        }
        let mut gate = worker.lock().unwrap();
        if attempt.generation != gate.generation || attempt.sign_in != gate.sign_in {
            return false;
        }
        let Some((start, state)) = gate.pending.get_mut(&self.start.spawn) else { return false };
        if start != &self.start {
            return false;
        }
        match (*state, outcome) {
            (Dispatch::Won, Outcome::Inspected(_, candidate)) => {
                // Acceptance and retirement compete under this gate. A new
                // read of identical text still has a different identity.
                let current = gate.bindings.get(&self.start.spawn).and_then(|binding| binding.candidate.as_ref());
                if !current.is_some_and(|c| Arc::ptr_eq(c, candidate)) {
                    return false;
                }
                gate.bindings.remove(&self.start.spawn);
                true
            }
            (Dispatch::Reserved, Outcome::Reply(_, Reply::Cancelled)) => {
                *state = Dispatch::Cancelled;
                true
            }
            (Dispatch::Won, Outcome::Reply(_, Reply::Rejected)) => true,
            (Dispatch::Won, Outcome::Reply(_, Reply::Missing)) => {
                // Only positive evidence of a child can settle this start now.
                *state = Dispatch::Uncertain;
                false
            }
            (Dispatch::Won | Dispatch::Uncertain, Outcome::Started(_, child)) |
            (Dispatch::Won | Dispatch::Uncertain | Dispatch::Inherited, Outcome::Observed(_, child)) => child.matches(start),
            _ => false,
        }
    }
}

// Only freeze can turn a draft into a snapshot for adoption.
#[derive(Clone)]
struct Draft(Arc<()>);

struct Frozen {
    winners: Vec<Start>,
    epoch: Arc<()>,
    source: Change,
    pending: Vec<Start>,
}

#[derive(PartialEq, Eq)]
enum Receipt {
    Launch(Outcome),
    Exit(Run),
}

#[derive(Default)]
struct Deferred {
    issued: BTreeMap<u64, Arc<Issued>>,
    ready: VecDeque<Receipt>,
    // An exit can arrive before the matching launch. It cannot go
    // ahead of that launch or block an unrelated result.
    early: BTreeMap<String, Run>,
}

#[derive(Clone)]
struct Attempt {
    worker: Arc<Mutex<Gate>>,
    start: Start,
    sign_in: u64,
    generation: u64,
}

impl PartialEq for Attempt {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.worker, &other.worker) && self.start == other.start
            && self.generation == other.generation && self.sign_in == other.sign_in
    }
}

impl Eq for Attempt {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    Cancelled, // The ticket never won dispatch.
    Rejected,  // The launcher confirms it never forked this request.
    Missing,   // The request went out but no answer came back.
}

#[derive(Clone, PartialEq, Eq)]
struct Child {
    endpoint: Start,
    pty: u64,
    verified: Run,
}

impl Child {
    fn matches(&self, start: &Start) -> bool {
        self.endpoint == *start && self.pty == start.spawn && self.verified.tree == start.tree
            && self.verified.agent == start.agent && self.verified.spawn == start.spawn
            && !self.verified.session.is_empty()
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Outcome {
    Reply(Attempt, Reply),
    // Capture the attempt at submission. Only its issuer can use the reply.
    Started(Attempt, Child),
    // Capture the current worker before inspecting the endpoint and PTY.
    Observed(Attempt, Child),
    Inspected(Attempt, Arc<Inspection>),
}

impl Outcome {
    fn attempt(&self) -> &Attempt {
        match self {
            Self::Reply(a, _) | Self::Started(a, _) | Self::Observed(a, _) | Self::Inspected(a, _) => a,
        }
    }

    fn run(&self) -> Option<&Run> {
        match self {
            Self::Reply(_, _) => None,
            Self::Inspected(_, observation) => Some(&observation.run),
            Self::Started(_, child) | Self::Observed(_, child) => Some(&child.verified),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Registration {
    endpoint: Start,
    pty: u64,
    pty_id: String,
    cwd: String,
}

impl Registration {
    fn matches(&self, start: &Start) -> bool {
        self.endpoint == *start && self.pty != 0 && self.pty == start.spawn && !self.pty_id.is_empty() && !self.cwd.is_empty()
    }
}

// The worker keeps the exact ticket and the evidence. The waiter can
// give up its reply without losing either one.
struct Issued {
    ticket: Ticket,
    registration: OnceLock<(Attempt, Registration)>,
    result: OnceLock<Outcome>,
}

// A synthetic witness stands for a file kept open by this run.
type Witness = Arc<()>;
type Records = Vec<(String, String)>;

enum Snapshot {
    Live(Registration, Option<Witness>, Records),
    Late(Witness, Records),
}

enum Event<'a> {
    Changed,
    Replaced,
    Exited(&'a Registration),
}

struct Inspection {
    pty_id: String,
    run: Run,
}

// Repeating the same text cannot turn an old observation into a retry.
impl PartialEq for Inspection {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Inspection {}

// Only the newest read can supply a candidate for this registration.
// The candidate never owns the gate through an Attempt.
#[derive(Default)]
struct Binding {
    dirty: bool,
    exited: bool,
    witness: Option<Witness>,
    read: Option<Arc<()>>,
    candidate: Option<Arc<Inspection>>,
}

impl Issued {
    // Events cancel the read in flight before asking the caller for
    // another look. Only the first event in a burst needs to wake it.
    fn event(&self, event: Event<'_>) -> bool {
        let Some((_, original)) = self.registration.get() else { return false };
        let mut gate = self.ticket.worker.lock().unwrap();
        let Some(binding) = gate.bindings.get_mut(&original.pty) else { return false };
        match event {
            Event::Replaced => {
                gate.bindings.remove(&original.pty);
                return false;
            }
            Event::Exited(terminal) => {
                if terminal != original || binding.exited {
                    return false;
                }
                binding.exited = true;
            }
            Event::Changed => {}
        }
        binding.candidate = None;
        binding.read = None;
        if binding.exited && binding.witness.is_none() {
            gate.bindings.remove(&original.pty);
            return false;
        }
        !std::mem::replace(&mut binding.dirty, true)
    }

    fn inspect(&self, read: impl FnOnce() -> (Registration, Records)) -> bool {
        self.event(Event::Changed);
        self.read(|| {
            let (terminal, records) = read();
            Snapshot::Live(terminal, None, records)
        })
    }

    fn read(&self, read: impl FnOnce() -> Snapshot) -> bool {
        let Some((attempt, original)) = self.registration.get() else { return false };
        let token = Arc::new(());
        let (exited, previous) = {
            let mut gate = self.ticket.worker.lock().unwrap();
            if gate.generation != attempt.generation || gate.sign_in != attempt.sign_in {
                return false;
            }
            let Some(binding) = gate.bindings.get_mut(&original.pty) else { return false };
            if !std::mem::take(&mut binding.dirty) {
                return false;
            }
            binding.read = Some(token.clone());
            (binding.exited, binding.witness.clone())
        };

        let (witness, records) = match read() {
            Snapshot::Live(current, file, records) if !exited && current == *original => (file, records),
            Snapshot::Live(current, ..)
                if !exited && current.pty != 0 && !current.pty_id.is_empty() && current.pty_id != original.pty_id =>
            {
                let mut gate = self.ticket.worker.lock().unwrap();
                if gate.bindings.get(&original.pty).and_then(|b| b.read.as_ref()).is_some_and(|r| Arc::ptr_eq(r, &token)) {
                    gate.bindings.remove(&original.pty);
                }
                return false;
            }
            Snapshot::Late(file, records) if exited && previous.is_some_and(|f| Arc::ptr_eq(&file, &f)) => {
                (Some(file), records)
            }
            _ => return false,
        };
        let candidate = match records.as_slice() {
            [(session, cwd)] if cwd == &original.cwd && !session.trim().is_empty() => {
                let Start { tree, agent, spawn } = original.endpoint.clone();
                let run = Run { tree, agent, spawn, session: session.clone(), cwd: cwd.clone() };
                Some(Arc::new(Inspection { pty_id: original.pty_id.clone(), run }))
            }
            _ => None,
        };
        let mut gate = self.ticket.worker.lock().unwrap();
        let Some(binding) = gate.bindings.get_mut(&original.pty) else { return false };
        if !binding.read.as_ref().is_some_and(|current| Arc::ptr_eq(current, &token)) {
            return false;
        }
        binding.witness = witness;
        binding.candidate = candidate;
        binding.candidate.is_some()
    }

    fn evidence(&self) -> Option<Outcome> {
        if let Some(result) = self.result.get() {
            return Some(result.clone());
        }
        let (attempt, terminal) = self.registration.get()?;
        let candidate = self.ticket.worker.lock().unwrap().bindings.get(&terminal.pty)?.candidate.clone()?;
        Some(Outcome::Inspected(attempt.clone(), candidate))
    }
}

enum WaitFailure {
    Launcher(LaunchFailure),
    Uncertain,
}

struct Producer(Arc<Issued>);

impl Producer {
    fn start(&self) -> &Start {
        &self.0.ticket.start
    }

    // No borrow of admission or a held run crosses the launch.
    fn submit(self, launch: impl FnOnce(&Start) -> Result<Registration, LaunchFailure>) -> Option<Result<Registration, WaitFailure>> {
        let ticket = &self.0.ticket;
        if !ticket.claim() {
            return None;
        }
        let attempt = ticket.attempt();
        let (outcome, reply) = match launch(self.start()) {
            Ok(pty) if pty.matches(self.start()) => {
                ticket.worker.lock().unwrap().bindings.insert(pty.pty, Binding::default());
                if self.0.registration.set((attempt, pty.clone())).is_err() {
                    return Some(Err(WaitFailure::Uncertain));
                }
                return Some(Ok(pty));
            }
            Ok(_) => (Outcome::Reply(attempt, Reply::Missing), Err(WaitFailure::Uncertain)),
            Err(error) => {
                let evidence = match &error {
                    LaunchFailure::NoFork(_) => Reply::Rejected,
                    LaunchFailure::Unknown(_) => Reply::Missing,
                };
                (Outcome::Reply(attempt, evidence), Err(WaitFailure::Launcher(error)))
            }
        };
        let _ = self.0.result.set(outcome);
        Some(reply)
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        if self.0.registration.get().is_some() {
            return;
        }
        // Withdrawal can cancel only a ticket that never won. If the
        // launcher unwinds after a win, we still owe an observation.
        self.0.result.get_or_init(|| {
            let ticket = &self.0.ticket;
            let attempt = ticket.attempt();
            let won = ticket.worker.lock().unwrap().won(&ticket.start);
            Outcome::Reply(attempt, if won { Reply::Missing } else { Reply::Cancelled })
        });
    }
}

struct Launches<'a> {
    endpoints: &'a Endpoints,
    admission: Admission<'a>,
    live: BTreeMap<String, Run>,
    intent: Option<Change>,
    deferred: Deferred,
    worker: Arc<Mutex<Gate>>,
}

impl Drop for Launches<'_> {
    fn drop(&mut self) {
        self.worker.lock().unwrap().open = false;
    }
}

impl<'a> Launches<'a> {
    fn new(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints) -> Self {
        Self { endpoints, intent: None, deferred: Deferred::default(), live: BTreeMap::new(), admission: Admission::new(db, owner), worker: Arc::new(Mutex::new(Gate { open: true, sign_in: owner.sign_in, generation: owner.generation, ..Gate::default() })) }
    }

    fn issue(&mut self, tree: &str, agent: &str) -> Result<Option<Producer>, DbError> {
        let Some(ticket) = self.reserve(tree, agent)? else { return Ok(None) };
        let slot = Arc::new(Issued { ticket, registration: OnceLock::new(), result: OnceLock::new() });
        self.deferred.issued.insert(slot.ticket.start.spawn, slot.clone());
        Ok(Some(Producer(slot)))
    }

    fn collect(&mut self, spawn: u64) -> bool {
        let Some(slot) = self.deferred.issued.get(&spawn).cloned() else { return false };
        let Some(result) = slot.evidence() else { return false };
        self.report(&slot.ticket, result)
    }

    fn reserve(&mut self, tree: &str, agent: &str) -> Result<Option<Ticket>, DbError> {
        if !self.worker.lock().unwrap().open || self.live.contains_key(agent) {
            return Ok(None);
        }
        let start = Start { tree: tree.into(), agent: agent.into(), spawn: self.endpoints.next_spawn() };
        if !self.admission.reserve(tree, start.clone())? {
            return Ok(None);
        }
        self.worker.lock().unwrap().pending.insert(start.spawn, (start.clone(), Dispatch::Reserved));
        Ok(Some(Ticket { worker: self.worker.clone(), used: AtomicBool::new(false), start }))
    }

    fn accepts(&self, ticket: &Ticket, outcome: &Outcome) -> bool {
        // A registered terminal can only settle with its own inspection.
        if let Some(slot) = self.deferred.issued.get(&ticket.start.spawn) {
            if let Outcome::Inspected(attempt, evidence) = outcome {
                let Some((original, pty)) = slot.registration.get() else { return false };
                if attempt != original || pty.pty_id != evidence.pty_id || !ticket.accepts(&self.worker, outcome) {
                    return false;
                }
                // Only the winning collector can fill this cell. A failed
                // write must retain the same evidence through its retry.
                return slot.result.set(outcome.clone()).is_ok();
            }
            match slot.result.get() {
                Some(result) if result == outcome => {}
                Some(Outcome::Reply(_, Reply::Missing)) if matches!(outcome, Outcome::Observed(..)) => {}
                _ => return false,
            }
        }
        ticket.accepts(&self.worker, outcome)
    }

    // Publish under the same admission guard as pause. A failed pause
    // freezes this roster until the original snapshot is durable.
    fn report(&mut self, ticket: &Ticket, outcome: Outcome) -> bool {
        if !self.worker.lock().unwrap().open {
            return self.intent.is_some() && self.queued(&ticket.start).is_none() && self.retain(ticket, outcome);
        }
        if !self.admission.contains(&ticket.start) || !self.accepts(ticket, &outcome) {
            return false;
        }
        if !self.admission.finish(&ticket.start) {
            return false;
        }
        self.finished(ticket.start.spawn);
        if let Some(run) = outcome.run() {
            self.live.insert(run.agent.clone(), run.clone());
        }
        true
    }

    fn finished(&mut self, spawn: u64) {
        self.worker.lock().unwrap().pending.remove(&spawn);
        self.deferred.issued.remove(&spawn);
    }

    fn queued(&self, start: &Start) -> Option<&Outcome> {
        self.deferred.ready.iter().find_map(|r| match r {
            Receipt::Launch(prior) if prior.attempt().start == *start => Some(prior),
            _ => None,
        })
    }

    fn retain(&mut self, ticket: &Ticket, outcome: Outcome) -> bool {
        let start = &ticket.start;
        if !self.admission.contains(start) {
            return false;
        }
        if let Some(exit) = self.deferred.early.get(&start.agent) && outcome.run() != Some(exit) {
            return false;
        }
        if !self.accepts(ticket, &outcome) {
            return false;
        }
        self.deferred.ready.push_back(Receipt::Launch(outcome));
        if let Some(exit) = self.deferred.early.remove(&start.agent) {
            self.deferred.ready.push_back(Receipt::Exit(exit));
        }
        true
    }

    // Retain at most one exit per start. A contradictory NoChild or
    // a different conversation needs reconciliation by the sender.
    fn manual(&mut self, run: &Run) -> bool {
        if run.session.is_empty() || self.worker.lock().unwrap().open {
            return false;
        }
        let queue = &mut self.deferred;
        let start = Start { tree: run.tree.clone(), agent: run.agent.clone(), spawn: run.spawn };
        let mut ready = self.live.get(&run.agent) == Some(run);
        for receipt in &queue.ready {
            match receipt {
                Receipt::Exit(exit) if exit.agent == run.agent => return false,
                Receipt::Launch(result) if result.attempt().start == start => {
                    if result.run() != Some(run) {
                        return false;
                    }
                    ready = true;
                }
                _ => {}
            }
        }
        if ready {
            queue.ready.push_back(Receipt::Exit(run.clone()));
        } else if self.worker.lock().unwrap().won(&start) && !queue.early.contains_key(&run.agent) {
            queue.early.insert(run.agent.clone(), run.clone());
        } else {
            return false;
        }
        true
    }

    fn pause(mut self, now: i64) -> Result<Paused<'a>, (DbError, Box<Self>)> {
        self.worker.lock().unwrap().open = false;
        match self.admission.save_pause(&mut self.intent, &self.live, now) {
            Ok(change) => Ok(Paused::new(self, change)),
            Err(error) => Err((error, Box::new(self))),
        }
    }
}

// A wake belongs to one failed write. A later write may have to wait
// for the worker to take an obsolete wake out of its single slot.
struct Retry(Arc<()>);

enum Wake {
    Idle,
    Deferred,
    Sent(Arc<()>),
}

struct Paused<'a> {
    wake: Option<std::sync::mpsc::SyncSender<Retry>>,
    sent: Wake,
    launches: Launches<'a>,
    change: Change,
    epoch: Arc<()>,
    frozen: bool,
}

impl<'a> Paused<'a> {
    fn new(launches: Launches<'a>, change: Change) -> Self {
        Self { launches, change, wake: None, sent: Wake::Idle, epoch: Arc::new(()), frozen: false }
    }

    fn collect(&mut self, spawn: u64) -> Result<bool, DbError> {
        let Some(slot) = self.launches.deferred.issued.get(&spawn).cloned() else { return Ok(false) };
        let Some(result) = slot.evidence() else { return Ok(false) };
        self.report(&slot.ticket, &result)
    }

    fn transfer(&self) -> Option<Draft> {
        let queue = &self.launches.deferred;
        if self.frozen || !queue.ready.is_empty() || !queue.early.is_empty() {
            return None;
        }
        // An uncertain start can cross the update as a pending winner
        // only once this worker has collected the missing reply.
        let gate = self.launches.worker.lock().unwrap();
        queue.issued.keys().all(|id| matches!(gate.pending.get(id), Some((_, Dispatch::Uncertain)))).then(|| Draft(self.epoch.clone()))
    }

    fn freeze(&mut self, draft: Draft) -> Option<Frozen> {
        if !Arc::ptr_eq(&draft.0, &self.transfer()?.0) {
            return None;
        }
        let pending = self.launches.admission.transfer()?;
        let gate = self.launches.worker.lock().unwrap();
        let winners = pending.iter().filter(|s| gate.won(s)).cloned().collect();
        drop(gate);
        self.frozen = true;
        Some(Frozen { winners, epoch: draft.0, source: self.change.clone(), pending })
    }

    fn abort(&mut self, frozen: Frozen) -> Result<(), DbError> {
        if !self.frozen || !Arc::ptr_eq(&self.epoch, &frozen.epoch) {
            return Err(DbError::NotFound("frozen worker".into()));
        }
        self.launches.admission.check_source(&self.change)?;
        self.epoch = Arc::new(());
        self.frozen = false;
        Ok(())
    }

    fn manual(&mut self, run: &Run) -> bool {
        if self.frozen || !self.launches.manual(run) {
            return false;
        }
        self.epoch = Arc::new(());
        true
    }

    fn on_retry(&mut self, retry: Retry) -> Result<(), DbError> {
        match &self.sent {
            Wake::Sent(id) if Arc::ptr_eq(id, &retry.0) => return self.retry(),
            Wake::Deferred => self.post_retry(),
            _ => {}
        }
        Ok(())
    }

    fn post_retry(&mut self) {
        let Some(wake) = &self.wake else { return };
        let id = Arc::new(());
        self.sent = match wake.try_send(Retry(id.clone())) {
            Ok(()) => Wake::Sent(id),
            Err(std::sync::mpsc::TrySendError::Full(_)) => Wake::Deferred,
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => Wake::Idle,
        };
    }

    // Never advance past a failed write. A later event can only join
    // the tail until the original before and after rows are reconciled.
    fn retry(&mut self) -> Result<(), DbError> {
        if self.frozen {
            return Err(DbError::NotFound("active worker".into()));
        }
        let result = self.flush();
        // A second failure of this write needs an explicit retry. A wake
        // must never schedule its own replacement for the same write.
        if result.is_err() && matches!(self.sent, Wake::Idle) {
            self.post_retry();
        }
        result
    }

    fn flush(&mut self) -> Result<(), DbError> {
        let launches = &mut self.launches;
        while let Some(receipt) = launches.deferred.ready.front() {
            match receipt {
                Receipt::Launch(outcome) => {
                    let start = &outcome.attempt().start;
                    let run = outcome.run();
                    if !launches.admission.settle(&mut self.change, start, run.cloned())? {
                        return Err(DbError::NotFound("reserved start".into()));
                    }
                    let spawn = start.spawn;
                    let run = run.cloned();
                    launches.finished(spawn);
                    if let Some(run) = run {
                        launches.live.insert(run.agent.clone(), run);
                    }
                }
                Receipt::Exit(run) => {
                    launches.admission.manual(&mut self.change, run)?;
                    launches.live.remove(&run.agent);
                }
            }
            launches.deferred.ready.pop_front();
            self.sent = Wake::Idle;
        }
        Ok(())
    }

    // A successor has no dispatch authority while it checks the old
    // worker and roster. Its new tickets can only reconcile receipts.
    fn adopt(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints, transfer: Option<&Frozen>, live: &[Run]) -> Result<(Self, Vec<Ticket>), DbError> {
        let transfer = transfer.ok_or_else(|| DbError::NotFound("managed starts".into()))?;
        let worker = Arc::new(Mutex::new(Gate::successor(transfer, owner)?));
        let (admission, change) = Admission::recover(db, owner, transfer.source.clone(), transfer.pending.clone(), live)?;
        let starts = admission.reservations();
        if let Some(last) = starts.iter().map(|s| s.spawn).max() {
            endpoints.include_spawn(last);
        }
        let tickets = starts.into_iter().map(|start| Ticket { worker: worker.clone(), used: AtomicBool::new(true), start }).collect();
        let live = live.iter().map(|run| (run.agent.clone(), run.clone())).collect();
        let launches = Launches { endpoints, admission, worker, intent: None, live, deferred: Deferred::default() };
        Ok((Self::new(launches, change), tickets))
    }

    fn report(&mut self, ticket: &Ticket, outcome: &Outcome) -> Result<bool, DbError> {
        // The producer still owns the evidence if freeze won.
        if self.frozen {
            return Err(DbError::NotFound("active worker".into()));
        }
        // Once queued, only the same evidence can retry the write. In
        // particular, Missing must not undo a confirmed rejection.
        if let Some(prior) = self.launches.queued(&ticket.start) {
            if prior != outcome || !Arc::ptr_eq(&ticket.worker, &self.launches.worker) {
                return Ok(false);
            }
        } else {
            if matches!(outcome, Outcome::Observed(..) | Outcome::Inspected(..)) {
                self.launches.admission.check_source(&self.change)?;
            }
            if !self.launches.retain(ticket, outcome.clone()) {
                return Ok(false);
            }
            self.epoch = Arc::new(());
        }
        self.retry()?;
        Ok(true)
    }
}
