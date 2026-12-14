//! Managed starts that overlap a pause. Only fixtures call this module.
use crate::db::{
    Db, DbError,
    handoff::{Change, Run, Start, caller::Admission},
    quota::{Account, Action},
};
use crate::endpoints::Endpoints;
use std::sync::Arc;

#[cfg(test)]
#[path = "account_admission_tests.rs"]
mod tests;

// A run can carry a ticket after leaving admission. It cannot carry
// that worker's authority into the successor, even for the same start.
struct Ticket {
    worker: Arc<()>,
    start: Start,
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
    worker: Arc<()>,
}

impl<'a> Launches<'a> {
    fn new(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints) -> Self {
        Self { endpoints, admission: Admission::new(db, owner), worker: Arc::new(()) }
    }

    fn reserve(&mut self, tree: &str, agent: &str) -> Result<Option<Ticket>, DbError> {
        let start = Start { tree: tree.into(), agent: agent.into(), spawn: self.endpoints.next_spawn() };
        Ok(self.admission.reserve(tree, start.clone())?.then(|| Ticket { worker: self.worker.clone(), start }))
    }

    // The caller keeps admission closed on a write error. Return the
    // reservations with it so reconciliation still has their identities.
    fn pause(self, live: Vec<Run>, now: i64) -> Result<Paused<'a>, (DbError, Box<Self>)> {
        match self.admission.pause(live, now, Action::Pause) {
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
    // The update worker supplies the outstanding starts independently
    // of the sockets it could adopt. The journal must agree on every one.
    fn adopt(db: &'a Db, owner: Account<'a>, endpoints: &'a Endpoints, pending: Vec<Start>, live: &[Run]) -> Result<(Self, Vec<Ticket>), DbError> {
        let (admission, change) = Admission::recover(db, owner, pending, live)?;
        let starts = admission.reservations();
        // Do this once during adoption, before admitting any new launch.
        if let Some(last) = starts.iter().map(|s| s.spawn).max() {
            endpoints.include_spawn(last);
        }
        let worker = Arc::new(());
        let tickets = starts.into_iter().map(|start| Ticket { worker: worker.clone(), start }).collect();
        let launches = Launches { endpoints, admission, worker };
        Ok((Self { launches, change }, tickets))
    }

    fn report(&mut self, ticket: &Ticket, outcome: Outcome) -> Result<bool, DbError> {
        if !Arc::ptr_eq(&ticket.worker, &self.launches.worker) {
            return Ok(false);
        }
        let run = match outcome {
            Outcome::NoChild(receipt) if receipt == ticket.start => None,
            Outcome::Started { endpoint, pty, verified } if endpoint == ticket.start && pty == endpoint.spawn => Some(verified),
            _ => return Ok(false),
        };
        self.launches.admission.settle(&mut self.change, &ticket.start, run)
    }
}
