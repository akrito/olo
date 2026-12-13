//! Keep It Going's count of an agent's nudges, and its rest: as Rex counts them
//! (`apps/rex/src/agent.rs`, `Watch`), with Rex's limits but the session's. A nudge is in a
//! row while the agent does no work for it: it is not seen working later than the wait
//! after it (its "standing by" is no work; Ben, 2026-12-01: "the idea is just to detect
//! whether or not an agent actually does any real work after getting the message"). After
//! the most in a row, Keep It Going says nothing more, and says once that it rests, until
//! the count begins again:
//! - the agent works later than the wait after the last nudge;
//! - it is given a message, anyone's but the daemon's own words (a reminder given again,
//!   its brief, a nudge): it has been told something new;
//! - keys are typed in its terminal and it then works (keys alone are no news: the wheel
//!   over a terminal is keys to its program, and Rex counted reading back as typing);
//! - Keep It Going is turned on again, or its session is another.
//!
//! The count and the last nudge's time are kept in `daemon_meta`, so a daemon started
//! again neither forgets them nor nudges again; when it was last seen working is not, so
//! after a restart it hasn't worked until it is seen to (told once fewer is no fault, told
//! again and again was). Times are the engine's clock ([`ArmadaEngine::clock_ms`]), which a
//! test turns.

use olo_armada_proto::{AgentPolicy, EventKind, KEEP_GOING_MOST_IN_A_ROW, KEEP_GOING_MOST_MINUTES};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::ArmadaEngine;
use crate::db::StoredAgent;

/// Where an agent's count is kept: `daemon_meta`, under this and its tree and handle.
const META: &str = "keep_going/";

/// What Keep It Going has said to one agent's session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    /// Its session: another's is counted from nothing.
    #[serde(default)]
    pub session: Option<String>,
    /// Nudges in a row, the agent doing no work for them.
    #[serde(default)]
    pub row: u32,
    /// When the last was given (the engine's clock, ms).
    #[serde(default)]
    pub said_at: Option<i64>,
    /// Its rest told: once a rest.
    #[serde(default)]
    pub rest_told: bool,
    /// When it was last seen working.
    #[serde(skip)]
    pub worked_at: Option<i64>,
    /// Keys typed in its terminal since: it counts from nothing once it works.
    #[serde(skip)]
    pub keys: bool,
    /// When it was last given a message: its quiet counts from then.
    #[serde(skip)]
    pub heard_at: Option<i64>,
}

/// What Keep It Going does now, its agent idle with work left.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Not quiet long enough, or resting (told already).
    Wait,
    /// Nudge it, the `n`th time in a row.
    Say(u32),
    /// Said `row` times in a row, the agent doing no work for them: rest, and tell it.
    Rested(u32),
}

/// Keep It Going's wait, in ms.
fn wait_ms(policy: &AgentPolicy) -> i64 {
    i64::from(policy.keep_going_after_minutes.clamp(1, KEEP_GOING_MOST_MINUTES)) * 60_000
}

/// Its most in a row.
fn most(policy: &AgentPolicy) -> u32 {
    policy.keep_going_in_a_row.clamp(1, KEEP_GOING_MOST_IN_A_ROW)
}

impl Count {
    /// Whether the agent did nothing for the last nudge: not seen working later than the
    /// wait after it.
    fn idle_since_said(&self, wait: i64) -> bool {
        self.said_at.is_some_and(|said| self.worked_at.is_none_or(|worked| worked <= said + wait))
    }

    /// Said this many times in a row, the agent doing no work for them, and the next due
    /// and not said (its rest told): resting. Never before, while the agent may yet work
    /// for the last (a rest said from the last nudge on was taken back when it did).
    pub fn rested(&self, policy: &AgentPolicy) -> Option<u32> {
        (self.rest_told && self.row >= most(policy) && self.idle_since_said(wait_ms(policy))).then_some(self.row)
    }

    /// Of `session`: another's count is from nothing. Whether it was.
    fn of_session(&mut self, session: Option<&str>) -> bool {
        if session.is_some() && self.session.as_deref() != session {
            *self = Count { session: session.map(str::to_owned), ..Count::default() };
            return true;
        }
        false
    }

    /// Seen working at `now`. Whether its count began again (keys were typed before).
    fn worked(&mut self, now: i64) -> bool {
        self.worked_at = Some(now);
        if std::mem::take(&mut self.keys) && (self.row > 0 || self.rest_told) {
            (self.row, self.rest_told) = (0, false);
            return true;
        }
        false
    }

    /// Its nudge given at `now`, by whichever road (it waits in the queue as a message
    /// does): what its row is counted from. Whether that changed what is kept.
    fn given(&mut self, now: i64) -> bool {
        let changed = self.row > 0 && self.said_at != Some(now);
        if self.row > 0 {
            self.said_at = Some(now);
        }
        changed
    }

    /// Given a message at `now`: counted from nothing, and quiet from then. Whether that
    /// changed what is kept.
    fn heard(&mut self, now: i64) -> bool {
        let changed = self.row > 0 || self.rest_told;
        (self.row, self.rest_told, self.keys, self.heard_at) = (0, false, false, Some(now));
        changed
    }

    /// Its turn over with work left, quiet `quiet` ms: what to do at `now`.
    fn next(&mut self, policy: &AgentPolicy, quiet: i64, now: i64) -> Next {
        let wait = wait_ms(policy);
        let quiet = self.heard_at.map_or(quiet, |heard| quiet.min(now - heard));
        if quiet < wait {
            return Next::Wait;
        }
        // (In a row only while it does nothing for them: one that worked on after the last
        // is counted from nothing.)
        let row = if self.idle_since_said(wait) { self.row } else { 0 };
        if row >= most(policy) {
            if std::mem::replace(&mut self.rest_told, true) {
                return Next::Wait;
            }
            return Next::Rested(row);
        }
        (self.row, self.said_at, self.rest_told, self.keys) = (row + 1, Some(now), false, false);
        Next::Say(self.row)
    }
}

/// How often a pause on the engine's clock reads it again ([`ArmadaEngine::pause_on_clock`]):
/// in a test, which may hold the clock and turn it; on a host, never (one sleep).
#[cfg(test)]
pub(super) const CLOCK_STEP: Duration = Duration::from_millis(20);
#[cfg(not(test))]
pub(super) const CLOCK_STEP: Duration = Duration::MAX;

/// Its session, as the record names it.
fn session_of(ag: &StoredAgent) -> Option<&str> {
    ag.lineage.conversation_id.as_deref().or(ag.lineage.cli_session_id.as_deref())
}

impl ArmadaEngine {
    /// The engine's clock, ms since the epoch: Keep It Going's and Auto Approve's times. A
    /// test turns it ([`Self::turn_clock`]) where it would otherwise wait minutes, and holds
    /// it ([`Self::hold_clock`]) where a bound of a few seconds must not pass meanwhile.
    pub(super) fn clock_ms(&self) -> i64 {
        let ahead = self.clock_ahead_ms.load(Ordering::Relaxed);
        #[cfg(test)]
        if let Some((held, _)) = *self.clock_held.lock().unwrap_or_else(|e| e.into_inner()) {
            return held + ahead;
        }
        super::now_ms() + ahead
    }

    /// The engine's clock as an instant: the bounds of a few seconds Auto Approve and the
    /// watch judge a box by (`KEPT_AFTER` from a hook's allow, `MARK_SEEN_WITHIN`,
    /// `GONE_WITHIN`, `hooks::HOOK_GRACE`, `BOX_KEPT_BLANK`, a hook's request's age). On a
    /// host, `Instant::now()`.
    pub(super) fn clock_at(&self) -> Instant {
        let ahead = Duration::from_millis(u64::try_from(self.clock_ahead_ms.load(Ordering::Relaxed)).unwrap_or(0));
        #[cfg(test)]
        if let Some((_, held)) = *self.clock_held.lock().unwrap_or_else(|e| e.into_inner()) {
            return held + ahead;
        }
        Instant::now() + ahead
    }

    /// `ms` passed on the engine's clock, a wait named `what` ([`Self::clock_wait_set`]): on
    /// a host, a sleep of `ms`; in a test that holds the clock, until the test turns it that
    /// far.
    pub(super) fn pause_on_clock(&self, ms: u64, what: &'static str) {
        let until = self.clock_at() + Duration::from_millis(ms);
        self.clock_wait_set(what);
        loop {
            let left = until.saturating_duration_since(self.clock_at());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(CLOCK_STEP));
        }
    }

    /// The engine once its clock is at `until`, for a thread that holds it only weakly
    /// ([`Self::pause_on_clock`]'s steps; on a host, one sleep): None where it ended meanwhile,
    /// the wait not keeping it.
    pub(super) fn when_clock_at(me: &std::sync::Weak<ArmadaEngine>, until: Instant) -> Option<std::sync::Arc<ArmadaEngine>> {
        loop {
            let eng = me.upgrade()?;
            let left = until.saturating_duration_since(eng.clock_at());
            if left.is_zero() {
                return Some(eng);
            }
            drop(eng);
            std::thread::sleep(left.min(CLOCK_STEP));
        }
    }

    /// A wait of the code's, `what`, begun: counted in a test; nothing on a host. One on the
    /// engine's clock, its deadline set: a test turns a held clock past that deadline only
    /// once it is set (turned sooner, the deadline is set from the clock turned, and no turn
    /// passes it). One by the real clock that a test says isn't made
    /// ([`deliver::WAKE_WRITTEN`](super::deliver::WAKE_WRITTEN)): counted, which no bound of
    /// time can tell on a busy computer.
    pub(super) fn clock_wait_set(&self, what: &'static str) {
        #[cfg(test)]
        {
            *self.clock_waits.lock().unwrap_or_else(|e| e.into_inner()).entry(what).or_insert(0) += 1;
        }
        #[cfg(not(test))]
        let _ = what;
    }

    /// How many waits `what` have set their deadline ([`Self::clock_wait_set`]).
    #[cfg(test)]
    pub(super) fn clock_waits(&self, what: &str) -> u32 {
        self.clock_waits.lock().unwrap_or_else(|e| e.into_inner()).get(what).copied().unwrap_or(0)
    }

    /// The engine's clock turned on by `ms`.
    #[cfg(test)]
    pub(crate) fn turn_clock(&self, ms: i64) {
        self.clock_ahead_ms.fetch_add(ms, Ordering::Relaxed);
        // (A hook held for Auto Approve's countdown looks at the clock again, and a look at
        // a pin waiting for its app.)
        self.auto_answer_wake.notify_all();
        self.pin_draws.wake();
    }

    /// The engine's clock held where it is: from now it moves only as the test turns it, so
    /// no bound of a few seconds passes while the test's own thread takes its steps.
    #[cfg(test)]
    pub(super) fn hold_clock(&self) {
        *self.clock_held.lock().unwrap_or_else(|e| e.into_inner()) = Some((super::now_ms(), Instant::now()));
    }

    /// `key`'s count, read from `daemon_meta` the first time it is asked for, and changed by
    /// `change`; kept again where it says it changed what is kept.
    fn with_count<T>(&self, key: &(String, String), change: impl FnOnce(&mut Count) -> (T, bool)) -> T {
        let mut all = self.keep_going.lock().unwrap_or_else(|e| e.into_inner());
        let count =
            all.entry(key.clone()).or_insert_with(|| self.db.get_meta(&format!("{META}{}/{}", key.0, key.1)).ok().flatten().and_then(|kept| serde_json::from_str(&kept).ok()).unwrap_or_default());
        let (out, keep) = change(count);
        if keep {
            let kept = serde_json::to_string(count).ok();
            let _ = self.db.set_meta(&format!("{META}{}/{}", key.0, key.1), kept.as_deref());
        }
        out
    }

    /// `ag` seen working (its screen, at the watch's look).
    pub(super) fn keep_going_worked(&self, ag: &StoredAgent) {
        let key = (ag.manifest.tree_id.clone(), ag.manifest.handle.clone());
        let now = self.clock_ms();
        self.with_count(&key, |c| ((), c.of_session(session_of(ag)) | c.worked(now)));
    }

    /// Something was given to `key`'s agent that isn't the daemon's own words: its count
    /// begins again.
    pub(super) fn keep_going_heard(&self, key: &(String, String)) {
        let now = self.clock_ms();
        self.with_count(key, |c| ((), c.heard(now)));
    }

    /// Keep It Going's nudge given to `key`'s agent now.
    pub(super) fn keep_going_given(&self, key: &(String, String)) {
        let now = self.clock_ms();
        self.with_count(key, |c| ((), c.given(now)));
    }

    /// Keys were typed in `key`'s terminal: its count begins again once it works.
    pub(super) fn keep_going_keys(&self, key: &(String, String)) {
        self.with_count(key, |c| {
            c.keys = true;
            ((), false)
        });
    }

    /// Keep It Going turned on again for `key`'s agent: counted from nothing.
    pub(super) fn keep_going_again(&self, key: &(String, String)) {
        self.with_count(key, |c| ((), std::mem::take(c) != Count::default()));
    }

    /// Keep It Going's rest for `ag`, as its view says it: said this many times in a row
    /// and nothing done for them, from when its rest is told.
    pub(super) fn keep_going_rested(&self, ag: &StoredAgent) -> Option<u32> {
        if !ag.manifest.policy.keep_going {
            return None;
        }
        let key = (ag.manifest.tree_id.clone(), ag.manifest.handle.clone());
        let session = session_of(ag).map(str::to_owned);
        self.with_count(&key, |c| ((c.session.is_none() || c.session == session).then(|| c.rested(&ag.manifest.policy)).flatten(), false))
    }

    /// Keep It Going's turn for `ag`, idle with work left and quiet `quiet` ms: whether to
    /// nudge it. Its rest, the first time, is told: one event in its tree, for a lead that
    /// isn't watching it (its view says it as the watch's look sends it).
    pub(super) fn keep_going_next(&self, ag: &StoredAgent, quiet: i64) -> bool {
        let key = (ag.manifest.tree_id.clone(), ag.manifest.handle.clone());
        let now = self.clock_ms();
        let policy = &ag.manifest.policy;
        let next = self.with_count(&key, |c| {
            let new = c.of_session(session_of(ag));
            let next = c.next(policy, quiet, now);
            let keep = new || next != Next::Wait;
            (next, keep)
        });
        match next {
            Next::Say(_) => true,
            Next::Rested(row) => {
                // (Once is no row.)
                let said = if row == 1 { "once".to_owned() } else { format!("{row} times in a row") };
                let _ = self.emit(
                    &ag.manifest.tree_id,
                    Some(&ag.agent_id),
                    Some(&ag.manifest.handle),
                    EventKind::KeepGoingRested,
                    format!("Keep It Going: said {said}, waiting for {} to work", ag.manifest.handle),
                    serde_json::json!({ "said": row, "after_minutes": policy.keep_going_after_minutes }),
                    None,
                );
                false
            }
            Next::Wait => false,
        }
    }
}
