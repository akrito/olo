//! Managed starts that overlap a pause. Only fixtures call this module.
use crate::db::{
    Db, DbError,
    handoff::{Change, Run, Start, caller::Admission},
    quota::Account,
};
use crate::endpoints::Endpoints;
use olo_sync::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, atomic::{AtomicBool, Ordering::SeqCst}};

#[cfg(test)]
#[path = "account_admission_tests.rs"]
mod tests;

// Closing dispatch and winning it take the same short lock. Drop it
// before touching admission, SQLite or a run. Only pending starts
// need an entry, even on a worker that serves many launches.
#[derive(Default)]
struct Gate {
    open: bool,
    pending: BTreeMap<u64, (Start, bool)>,
}

impl Gate {
    fn win(&mut self, start: &Start) -> bool {
        let Some((reserved, won)) = self.pending.get_mut(&start.spawn) else { return false };
        if !self.open || *won || reserved != start {
            return false;
        }
        *won = true;
        true
    }

    fn won(&self, start: &Start) -> bool {
        matches!(self.pending.get(&start.spawn), Some((reserved, true)) if reserved == start)
    }

    fn successor(frozen: &Frozen) -> Result<Self, DbError> {
        let mut gate = Self::default();
        for start in &frozen.pending {
            if gate.pending.insert(start.spawn, (start.clone(), false)).is_some() {
                return Err(DbError::NotFound("unique reservation".into()));
            }
        }
        for winner in &frozen.winners {
            let Some((start, false)) = gate.pending.get(&winner.spawn) else {
                return Err(DbError::NotFound("pending dispatch".into()));
            };
            if start != winner {
                return Err(DbError::NotFound("matching reservation".into()));
            }
            gate.pending.insert(winner.spawn, (winner.clone(), true));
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

    fn receipt(&self, worker: &Arc<Mutex<Gate>>, outcome: Outcome) -> Option<Option<Run>> {
        if !Arc::ptr_eq(&self.worker, worker) {
            return None;
        }
        match outcome {
            Outcome::NoChild(receipt) if receipt == self.start => Some(None),
            Outcome::Started { endpoint, pty, verified } if endpoint == self.start && pty == endpoint.spawn && worker.lock().unwrap().won(&endpoint)
                && verified.tree == endpoint.tree && verified.agent == endpoint.agent
                && verified.spawn == endpoint.spawn && !verified.session.is_empty() => Some(Some(verified)),
            _ => None,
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
    Launch(Start, Option<Run>),
    Exit(Run),
}

#[derive(Default)]
struct Deferred {
    ready: VecDeque<Receipt>,
    // An exit can arrive before the matching launch. It cannot go
    // ahead of that launch or block an unrelated result.
    early: BTreeMap<String, Run>,
}

// The launcher supplies NoChild only on a definite failure for this
// dispatch. An absent endpoint or a lost reply gives Unknown.
#[derive(Clone)]
enum Outcome {
    Unknown,
    NoChild(Start),
    Started { endpoint: Start, pty: u64, verified: Run },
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
        Self { endpoints, intent: None, deferred: Deferred::default(), live: BTreeMap::new(), admission: Admission::new(db, owner), worker: Arc::new(Mutex::new(Gate { open: true, ..Gate::default() })) }
    }

    fn reserve(&mut self, tree: &str, agent: &str) -> Result<Option<Ticket>, DbError> {
        if !self.worker.lock().unwrap().open || self.live.contains_key(agent) {
            return Ok(None);
        }
        let start = Start { tree: tree.into(), agent: agent.into(), spawn: self.endpoints.next_spawn() };
        if !self.admission.reserve(tree, start.clone())? {
            return Ok(None);
        }
        self.worker.lock().unwrap().pending.insert(start.spawn, (start.clone(), false));
        Ok(Some(Ticket { worker: self.worker.clone(), used: AtomicBool::new(false), start }))
    }

    // Publish under the same admission guard as pause. A failed pause
    // freezes this roster until the original snapshot is durable.
    fn report(&mut self, ticket: &Ticket, outcome: Outcome) -> bool {
        let Some(run) = ticket.receipt(&self.worker, outcome) else { return false };
        if !self.worker.lock().unwrap().open {
            return self.intent.is_some() && self.retain(&ticket.start, run);
        }
        self.worker.lock().unwrap().pending.remove(&ticket.start.spawn);
        if !self.admission.finish(&ticket.start) {
            return false;
        }
        if let Some(run) = run {
            self.live.insert(run.agent.clone(), run);
        }
        true
    }

    fn retain(&mut self, start: &Start, run: Option<Run>) -> bool {
        if !self.admission.contains(start) || self.deferred.ready.iter().any(|r| matches!(r, Receipt::Launch(s, _) if s == start)) {
            return false;
        }
        if let Some(exit) = self.deferred.early.get(&start.agent) && run.as_ref() != Some(exit) {
            return false;
        }
        self.deferred.ready.push_back(Receipt::Launch(start.clone(), run));
        if let Some(exit) = self.deferred.early.remove(&start.agent) {
            self.deferred.ready.push_back(Receipt::Exit(exit));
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

struct Paused<'a> {
    launches: Launches<'a>,
    change: Change,
    epoch: Arc<()>,
    frozen: bool,
}

impl<'a> Paused<'a> {
    fn new(launches: Launches<'a>, change: Change) -> Self {
        Self { launches, change, epoch: Arc::new(()), frozen: false }
    }

    fn transfer(&self) -> Option<Draft> {
        let queue = &self.launches.deferred;
        (!self.frozen && queue.ready.is_empty() && queue.early.is_empty()).then(|| Draft(self.epoch.clone()))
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

    // Retain at most one exit per start. A contradictory NoChild or
    // a different conversation needs reconciliation by the sender.
    fn manual(&mut self, run: &Run) -> bool {
        if self.frozen || run.session.is_empty() {
            return false;
        }
        let queue = &mut self.launches.deferred;
        let start = Start { tree: run.tree.clone(), agent: run.agent.clone(), spawn: run.spawn };
        let mut ready = self.launches.live.get(&run.agent) == Some(run);
        for receipt in &queue.ready {
            match receipt {
                Receipt::Exit(exit) if exit.agent == run.agent => return false,
                Receipt::Launch(s, result) if s == &start => {
                    if result.as_ref() != Some(run) {
                        return false;
                    }
                    ready = true;
                }
                _ => {}
            }
        }
        if ready {
            queue.ready.push_back(Receipt::Exit(run.clone()));
        } else if self.launches.worker.lock().unwrap().won(&start) && !queue.early.contains_key(&run.agent) {
            queue.early.insert(run.agent.clone(), run.clone());
        } else {
            return false;
        }
        self.epoch = Arc::new(());
        true
    }

    // Never advance past a failed write. A later event can only join
    // the tail until the original before and after rows are reconciled.
    fn retry(&mut self) -> Result<(), DbError> {
        if self.frozen {
            return Err(DbError::NotFound("active worker".into()));
        }
        let launches = &mut self.launches;
        while let Some(receipt) = launches.deferred.ready.front() {
            match receipt {
                Receipt::Launch(start, run) => {
                    if !launches.admission.settle(&mut self.change, start, run.clone())? {
                        return Err(DbError::NotFound("reserved start".into()));
                    }
                    launches.worker.lock().unwrap().pending.remove(&start.spawn);
                    if let Some(run) = run {
                        launches.live.insert(run.agent.clone(), run.clone());
                    }
                }
                Receipt::Exit(run) => {
                    launches.admission.manual(&mut self.change, run)?;
                    launches.live.remove(&run.agent);
                }
            }
            launches.deferred.ready.pop_front();
        }
        Ok(())
    }

    // A successor has no dispatch authority while it checks the old
    // worker and roster. Its new tickets can only reconcile receipts.
    fn adopt(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints, transfer: Option<&Frozen>, live: &[Run]) -> Result<(Self, Vec<Ticket>), DbError> {
        let transfer = transfer.ok_or_else(|| DbError::NotFound("managed starts".into()))?;
        let worker = Arc::new(Mutex::new(Gate::successor(transfer)?));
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
        let Some(run) = ticket.receipt(&self.launches.worker, outcome.clone()) else { return Ok(false) };
        let repeated = self.launches.deferred.ready.iter().any(|r|
            matches!(r, Receipt::Launch(s, prior) if s == &ticket.start && prior == &run));
        if !repeated {
            if !self.launches.retain(&ticket.start, run) {
                return Ok(false);
            }
            self.epoch = Arc::new(());
        }
        self.retry()?;
        Ok(true)
    }
}
