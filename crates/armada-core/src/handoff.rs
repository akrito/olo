//! Account Pool's request to pause. The caller holds admission for the
//! program while it snapshots live runs and outstanding starts. A Stop
//! decision records intent only. No process control belongs here.
use super::{Db, DbError, quota::{Account, Action}, write_tx};
use olo_armada_proto::{CliKind, Principal, new_id};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[path = "handoff/proof.rs"]
mod proof;
#[path = "handoff/caller.rs"]
pub(crate) mod caller;
use proof::Proof;

#[cfg(test)]
#[path = "handoff/tests.rs"]
mod tests;

const NOTICE: &str = "Please write a handoff in this conversation, run `oa ack-drain`, and pause work.";
type Result<T> = std::result::Result<T, DbError>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Run {
    pub tree: String,
    pub agent: String,
    pub spawn: u64,
    pub session: String,
    pub cwd: String,
}

/// Reserved by the launch path before leaving program admission.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Start {
    pub tree: String,
    pub agent: String,
    pub spawn: u64,
}

pub(crate) struct Request {
    pub id: String,
    pub text: String,
    attempt: u32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    run: Run,
    manual: bool,
    notice: String,
    attempts: u32,
    proof: Option<Proof>,
    acknowledged: bool,
}

impl Member {
    fn text(&self) -> String {
        format!("[Olo Agent Armada; id {}]\n{NOTICE}", self.notice)
    }

    fn waiting(&self) -> bool {
        !self.manual && (!self.acknowledged || !self.proof.as_ref().is_some_and(Proof::complete))
    }

    fn new(run: Run) -> Self {
        Self { run, manual: false, notice: new_id(), attempts: 0, proof: None, acknowledged: false }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    program: CliKind,
    account: String,
    generation: u64,
    sign_in: u64,
    id: String,
    revision: i64,
    worker: String,
    requested: i64,
    hard_limit: bool,
    starting: Vec<Start>,
    members: Vec<Member>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Wait,
    Offer(usize),
    Stop,
}

// A newer journal can coexist with the old tables after an update.
// Only a host with neither table nor a newer version is unconfigured.
fn unknown(c: &Connection) -> Result<bool> {
    Ok(c.prepare("SELECT 1 FROM sqlite_schema WHERE
        (name GLOB 'account_handoff_v*' OR name GLOB 'account_hold_v*')
        AND name NOT IN ('account_handoff_v1', 'account_hold_v1')")?.exists([])?)
}

fn exists(c: &Connection, table: &str) -> Result<bool> {
    Ok(c.prepare("SELECT 1 FROM sqlite_schema WHERE name=?1")?.exists([table])?)
}

fn program_held(c: &Connection, program: CliKind) -> Result<bool> {
    Ok(unknown(c)? || (exists(c, "account_handoff_v1")?
        && c.prepare("SELECT 1 FROM account_handoff_v1 WHERE program=?1")?.exists([program.as_str()])?))
}

fn stale() -> DbError {
    DbError::NotFound("current handoff".into())
}

#[derive(Clone)]
struct Settlement {
    start: Start,
    launched: Option<Run>,
    before: Change,
    after: Change,
}

impl Settlement {
    fn persist(&self, db: &Db) -> Result<()> {
        self.before.write(db, &self.after, true)
    }
}

impl Change {
    pub fn begin(db: &Db, owner: Account<'_>, runs: Vec<Run>, starting: Vec<Start>, now: i64, action: Action) -> Result<Self> {
        let change = Self::prepare(owner, runs, starting, now, action)?;
        change.persist(db)?;
        Ok(change)
    }

    fn prepare(owner: Account<'_>, runs: Vec<Run>, starting: Vec<Start>, now: i64, action: Action) -> Result<Self> {
        if action == Action::None || owner.generation == 0 || owner.sign_in == 0 || owner.program != CliKind::Codex
            || owner.id.len() != 16 || !owner.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(stale());
        }
        let mut agents = std::collections::HashSet::new();
        if runs.iter().any(|run| run.agent.is_empty() || run.tree.is_empty() || run.session.is_empty() || run.spawn == 0 || !agents.insert(&run.agent))
            || starting.iter().any(|start| start.agent.is_empty() || start.tree.is_empty() || start.spawn == 0 || !agents.insert(&start.agent))
        {
            return Err(stale());
        }
        Ok(Self {
            program: owner.program, account: owner.id.into(), generation: owner.generation, sign_in: owner.sign_in,
            id: new_id(), worker: new_id(), revision: 0, requested: now, hard_limit: action == Action::Stop,
            starting, members: runs.into_iter().map(Member::new).collect(),
        })
    }

    fn persist(&self, db: &Db) -> Result<()> {
        let c = db.conn.lock().unwrap();
        let tx = write_tx(&c)?;
        if unknown(&tx)? || self.revision != 0 {
            return Err(stale());
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS account_handoff_v1 (
            program TEXT PRIMARY KEY, change_id TEXT NOT NULL, revision INTEGER NOT NULL, record TEXT NOT NULL
        ) WITHOUT ROWID")?;
        let record = serde_json::to_string(self)?;
        if tx.execute("INSERT INTO account_handoff_v1 VALUES(?1,?2,0,?3) ON CONFLICT(program) DO NOTHING",
            params![self.program.as_str(), self.id, record])? == 0 && !self.matches(&tx, &record)? {
            return Err(stale());
        }
        tx.commit()?;
        Ok(())
    }

    fn save(&mut self, db: &Db, mut next: Self) -> Result<()> {
        if next.worker == self.worker {
            next.revision = self.revision.checked_add(1).ok_or_else(stale)?;
        }
        self.write(db, &next, false)?;
        *self = next;
        Ok(())
    }

    fn matches(&self, c: &Connection, record: &str) -> Result<bool> {
        Ok(c.prepare("SELECT 1 FROM account_handoff_v1 WHERE program=?1 AND change_id=?2 AND revision=?3 AND record=?4")?
            .exists(params![self.program.as_str(), self.id, self.revision, record])?)
    }

    fn write(&self, db: &Db, next: &Self, confirm_result: bool) -> Result<()> {
        // Compare the entire source. A replacement can have the same
        // revision and change ID as the worker that read the old row.
        let expected = serde_json::to_string(self)?;
        let record = serde_json::to_string(next)?;
        let c = db.conn.lock().unwrap();
        let tx = write_tx(&c)?;
        if unknown(&tx)? {
            return Err(stale());
        }
        let written = tx.execute("UPDATE account_handoff_v1 SET revision=?1,record=?2 WHERE program=?3 AND change_id=?4 AND revision=?5 AND record=?6",
            params![next.revision, record, self.program.as_str(), self.id, self.revision, expected])?;
        // A queued launch or exit can have lost its commit reply.
        // Replaying a notice must never authorize another delivery.
        if written != 1 && !(confirm_result && next.matches(&tx, &record)?) {
            return Err(stale());
        }
        if next.worker != self.worker {
            // A failed upgrade of the hold lookup leaves the old worker in charge.
            caller::index_holds(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn adopt(db: &Db, owner: Account<'_>, live: &[Run], starting: &[Start]) -> Result<Self> {
        let record: String = db.conn.lock().unwrap().query_row("SELECT record FROM account_handoff_v1 WHERE program=?1",
            [owner.program.as_str()], |r| r.get(0))?;
        let change: Self = serde_json::from_str(&record)?;
        change.take_over(db, owner, live, starting)
    }

    fn take_over(self, db: &Db, owner: Account<'_>, live: &[Run], starting: &[Start]) -> Result<Self> {
        let mut change = self;
        if change.program != owner.program || change.account != owner.id || change.generation != owner.generation || change.sign_in != owner.sign_in
            || change.starting.len() != starting.len() || change.starting.iter().any(|agent| !starting.contains(agent))
            || change.members.iter().filter(|m| !m.manual).count() != live.len()
            || !change.members.iter().filter(|m| !m.manual).all(|m| live.contains(&m.run)) {
            return Err(stale());
        }
        // Adoption changes the worker even when the roster and its
        // revision stay the same. Only one successor can claim the row.
        let mut next = change.clone();
        next.worker = new_id();
        change.save(db, next)?;
        Ok(change)
    }

    fn settle(&mut self, db: &Db, start: &Start, launched: Option<Run>) -> Result<bool> {
        let Some(update) = self.settlement(start, launched)? else { return Ok(false) };
        update.persist(db)?;
        *self = update.after;
        Ok(true)
    }

    fn settlement(&self, start: &Start, launched: Option<Run>) -> Result<Option<Settlement>> {
        let Some(i) = self.starting.iter().position(|s| s == start) else { return Ok(None) };
        let mut next = self.clone();
        if let Some(run) = &launched {
            if run.session.is_empty() || start.tree != run.tree || start.agent != run.agent || start.spawn != run.spawn {
                return Ok(None);
            }
            next.members.push(Member::new(run.clone()));
        }
        next.starting.remove(i);
        next.revision = self.revision.checked_add(1).ok_or_else(stale)?;
        Ok(Some(Settlement { start: start.clone(), launched, before: self.clone(), after: next }))
    }

    fn member(&mut self, run: &Run) -> Result<&mut Member> {
        self.members.iter_mut().find(|m| m.run == *run && !m.manual).ok_or_else(stale)
    }

    /// Record an independently verified manual exit. The program hold
    /// stays in place, and the run cannot become eligible to restart.
    pub fn manual_stop(&mut self, db: &Db, run: &Run) -> Result<()> {
        let mut next = self.clone();
        next.member(run)?.manual = true;
        next.revision = self.revision.checked_add(1).ok_or_else(stale)?;
        self.write(db, &next, true)?;
        *self = next;
        Ok(())
    }

    pub fn manually_stopped(&self, run: &Run) -> bool {
        self.members.iter().any(|m| m.run == *run && m.manual)
    }

    pub fn request(&mut self, db: &Db, run: &Run, path: &Path, turn: Option<&str>) -> Result<Option<Request>> {
        let mut next = self.clone();
        let m = next.member(run)?;
        if m.proof.is_some() {
            return Ok(None);
        }
        m.attempts = m.attempts.checked_add(1).ok_or_else(stale)?;
        m.proof = Some(Proof::before(run, path, turn)?);
        let request = Request { id: m.notice.clone(), text: m.text(), attempt: m.attempts };
        self.save(db, next)?;
        Ok(Some(request))
    }

    /// Only a definitive failure before writing can free the claim.
    /// An uncertain write waits for its receipt across daemon updates.
    pub fn unwritten(&mut self, db: &Db, run: &Run, request: &Request) -> Result<bool> {
        let mut next = self.clone();
        let m = next.member(run)?;
        if m.acknowledged || m.proof.as_ref().is_none_or(Proof::accepted) || m.notice != request.id || m.attempts != request.attempt {
            return Ok(false);
        }
        m.proof = None;
        self.save(db, next)?;
        Ok(true)
    }

    /// The daemon supplies both the socket principal and pending notice.
    /// This can arrive before the transcript shows delivery.
    pub fn ack(&mut self, db: &Db, caller: &Principal, notice: &str) -> Result<bool> {
        let Principal::Agent { agent_id, spawn } = caller else { return Ok(false) };
        let mut next = self.clone();
        let Some(m) = next.members.iter_mut().find(|m| m.run.agent == *agent_id && m.run.spawn == *spawn) else { return Ok(false) };
        if m.proof.is_none() || m.notice != notice || m.manual || m.acknowledged {
            return Ok(false);
        }
        m.acknowledged = true;
        self.save(db, next)?;
        Ok(true)
    }

    /// Another batch is ready when this returns true. Otherwise wait
    /// for the next file event, even after a screen reports an idle turn.
    pub fn observe(&mut self, db: &Db, run: &Run, path: &Path) -> Result<bool> {
        let mut next = self.clone();
        let member = next.member(run)?;
        let request = member.text();
        let proof = member.proof.as_mut().ok_or_else(stale)?;
        let more = proof.advance(run, path, &request)?;
        if self.member(run)?.proof.as_ref() != Some(proof) {
            self.save(db, next)?;
        }
        Ok(more)
    }

    pub fn limit(&mut self, db: &Db, action: Action) -> Result<()> {
        if action == Action::Stop && !self.hard_limit {
            let mut next = self.clone();
            next.hard_limit = true;
            self.save(db, next)?;
        }
        Ok(())
    }

    pub fn decision(&self, db: &Db, now: i64) -> Result<Decision> {
        let expected = serde_json::to_string(self)?;
        let c = db.conn.lock().unwrap();
        if unknown(&c)? || !self.matches(&c, &expected)? {
            return Err(stale());
        }
        let missing = self.starting.len() + self.members.iter().filter(|m| m.waiting()).count();
        Ok(if self.hard_limit || missing == 0 {
            Decision::Stop
        } else if now.saturating_sub(self.requested) >= 120_000 {
            Decision::Offer(missing)
        } else {
            Decision::Wait
        })
    }
}
