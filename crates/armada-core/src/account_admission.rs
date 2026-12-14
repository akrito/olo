//! Managed starts that overlap a pause. Only fixtures call this module.
use crate::db::{
    Db, DbError,
    handoff::{Change, Run, Start, caller::Admission},
    quota::Account,
};
use crate::endpoints::Endpoints;
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering::SeqCst}};

#[cfg(test)]
#[path = "account_admission_tests.rs"]
mod tests;

// A ticket belongs to one worker. The worker never reopens a closed gate.
struct Ticket {
    worker: Arc<AtomicBool>,
    claimed: AtomicBool,
    start: Start,
}

impl Ticket {
    // The final load orders this claim against the pause. A claim
    // that won is already in the roster, even if its reply comes later.
    fn claim(&self) -> bool {
        self.worker.load(SeqCst) && !self.claimed.swap(true, SeqCst) && self.worker.load(SeqCst)
    }

    fn receipt(&self, worker: &Arc<AtomicBool>, outcome: Outcome) -> Option<Option<Run>> {
        if !Arc::ptr_eq(&self.worker, worker) {
            return None;
        }
        match outcome {
            Outcome::NoChild(receipt) if receipt == self.start => Some(None),
            Outcome::Started { endpoint, pty, verified } if endpoint == self.start && pty == endpoint.spawn
                && verified.tree == endpoint.tree && verified.agent == endpoint.agent
                && verified.spawn == endpoint.spawn && !verified.session.is_empty() => Some(Some(verified)),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct Transfer {
    source: Change,
    pending: Vec<Start>,
}

// The launcher supplies NoChild only on a definite failure for this
// dispatch. An absent endpoint or a lost reply gives Unknown.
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
    worker: Arc<AtomicBool>,
}

impl Drop for Launches<'_> {
    fn drop(&mut self) {
        self.worker.store(false, SeqCst);
    }
}

impl<'a> Launches<'a> {
    fn new(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints) -> Self {
        Self { endpoints, intent: None, live: BTreeMap::new(), admission: Admission::new(db, owner), worker: Arc::new(AtomicBool::new(true)) }
    }

    fn reserve(&mut self, tree: &str, agent: &str) -> Result<Option<Ticket>, DbError> {
        if !self.worker.load(SeqCst) || self.live.contains_key(agent) {
            return Ok(None);
        }
        let start = Start { tree: tree.into(), agent: agent.into(), spawn: self.endpoints.next_spawn() };
        Ok(self.admission.reserve(tree, start.clone())?.then(|| Ticket { worker: self.worker.clone(), claimed: AtomicBool::new(false), start }))
    }

    // Publish under the same admission guard as pause. A failed pause
    // freezes this roster until the original snapshot is durable.
    fn report(&mut self, ticket: &Ticket, outcome: Outcome) -> bool {
        let Some(run) = ticket.receipt(&self.worker, outcome) else { return false };
        if !self.worker.load(SeqCst) || (run.is_some() && !ticket.claimed.load(SeqCst)) {
            return false;
        }
        ticket.claimed.store(true, SeqCst);
        if !self.admission.finish(&ticket.start) {
            return false;
        }
        if let Some(run) = run {
            self.live.insert(run.agent.clone(), run);
        }
        true
    }

    fn pause(mut self, now: i64) -> Result<Paused<'a>, (DbError, Box<Self>)> {
        self.worker.store(false, SeqCst);
        match self.admission.save_pause(&mut self.intent, &self.live, now) {
            Ok(change) => Ok(Paused { launches: self, change }),
            Err(error) => Err((error, Box::new(self))),
        }
    }
}

struct Paused<'a> {
    launches: Launches<'a>,
    change: Change,
}

impl<'a> Paused<'a> {
    fn transfer(&self) -> Option<Transfer> {
        let pending = self.launches.admission.transfer()?;
        Some(Transfer { source: self.change.clone(), pending })
    }

    // A successor has no dispatch authority while it checks the old
    // worker and roster. Its new tickets can only reconcile receipts.
    fn adopt(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints, transfer: Option<Transfer>, live: &[Run]) -> Result<(Self, Vec<Ticket>), DbError> {
        let transfer = transfer.ok_or_else(|| DbError::NotFound("managed starts".into()))?;
        let (admission, change) = Admission::recover(db, owner, transfer.source, transfer.pending, live)?;
        let starts = admission.reservations();
        if let Some(last) = starts.iter().map(|s| s.spawn).max() {
            endpoints.include_spawn(last);
        }
        let worker = Arc::new(AtomicBool::new(false));
        let tickets = starts.into_iter().map(|start| Ticket { worker: worker.clone(), claimed: AtomicBool::new(true), start }).collect();
        let launches = Launches { endpoints, admission, worker, intent: None, live: BTreeMap::new() };
        Ok((Self { launches, change }, tickets))
    }

    fn report(&mut self, ticket: &Ticket, outcome: Outcome) -> Result<bool, DbError> {
        let Some(run) = ticket.receipt(&self.launches.worker, outcome) else { return Ok(false) };
        self.launches.admission.settle(&mut self.change, &ticket.start, run)
    }
}
