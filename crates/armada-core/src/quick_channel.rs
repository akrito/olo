//! A private offer belongs to one app's current visit to the Agent tab.
//! Keep at most one offer and one submission per presence channel.
use super::{
    ArmadaEngine,
    codex_choice::quick_answer::{Gesture, Offer},
};
use crate::harness::quick_record::{Receipt, Status as Recorded};
use olo_armada_proto::{
    AuthLevel, CallerContext, Principal, ResponseData, ServerPush, UserIdentity, new_id,
    presence::{Place, PlaceTab, PresenceVia},
    quick::{self, Answer, Choice, Notice, Showing, Status},
};
use olo_sync::Mutex;

type Key = (String, String);
type Failure = (String, String);

fn stale() -> Failure {
    ("stale_answer".into(), "Check the current question in the agent's terminal.".into())
}

pub(super) struct Channel {
    conn: u64,
    ticket: [u8; 32],
    actor: UserIdentity,
    identity: [u8; 32],
    state: Mutex<State>,
    #[cfg(test)]
    pub(crate) writing: super::deliver::AgentHold,
    #[cfg(test)]
    pub(crate) before_send: super::deliver::AgentHold,
}

#[derive(Default)]
struct State {
    visit: u64,
    target: Option<Target>,
    offer: Option<(String, Offer)>,
    last: Option<Submission>,
    refresh: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct Target {
    key: Key,
    visit: u64,
    showing: Showing,
}

struct Submission {
    visit: u64,
    number: u64,
    token: String,
    gesture: [u8; 32],
    status: Status,
    receipt: Option<Receipt>,
}

impl Submission {
    fn status(&self) -> Status {
        match self.receipt.as_ref().map(Receipt::status) {
            None => self.status,
            Some(Recorded::Pending) => Status::Pending,
            Some(Recorded::Confirmed) => Status::Confirmed,
            Some(Recorded::Uncertain) => Status::Uncertain,
        }
    }
}

impl Channel {
    pub(super) fn new(conn: u64, actor: UserIdentity, via: PresenceVia) -> Option<Self> {
        let valid = match (&actor.auth_level, via) {
            (AuthLevel::LocalPeer { .. }, PresenceVia::Local) => true,
            (AuthLevel::VerifiedKey { fingerprint }, PresenceVia::Quic | PresenceVia::Ssh) => !fingerprint.trim().is_empty(),
            (AuthLevel::ClaimedHandle { handle, email }, PresenceVia::Quic | PresenceVia::Ssh) => handle == &actor.handle && email == &actor.email,
            _ => false,
        };
        if !valid {
            return None;
        }
        let mut ticket = [0; 32];
        getrandom::fill(&mut ticket).ok()?;
        let identity = Self::identity(&actor)?;
        Some(Self {
            conn,
            ticket,
            identity,
            actor: actor.as_told(),
            state: Mutex::default(),
            #[cfg(test)]
            writing: Default::default(),
            #[cfg(test)]
            before_send: Default::default(),
        })
    }

    // Presence lists omit the fingerprint. Compare the bridge's
    // original identity privately, before that redaction.
    fn identity(user: &UserIdentity) -> Option<[u8; 32]> {
        Some(crate::harness::TurnRecord::input_id(&serde_json::to_string(user).ok()?))
    }

    pub(super) fn belongs_to(&self, user: &UserIdentity) -> bool {
        Self::identity(user) == Some(self.identity)
    }

    pub(super) fn handle(&self) -> &str {
        &self.actor.handle
    }

    // Typing updates may be coalesced. They can end a visit but
    // cannot turn an old visit back into a current one.
    pub(super) fn check_place(&self, place: &Place) {
        let mut state = self.state.lock().unwrap();
        if let Some(t) = &state.target
            && (place.unlocked || place.tab != Some(PlaceTab::Agent) || place.tree_id.as_ref() != Some(&t.key.0) || place.agent.as_ref() != Some(&t.key.1))
        {
            state.target = None;
            state.offer = None;
        }
    }

    pub(super) fn ready(&self) -> Notice {
        Notice::Ready { version: quick::VERSION, conn: self.conn, ticket: self.ticket }
    }

    pub(super) fn visit(&self, eng: &ArmadaEngine, place: &Place, visit: u64, showing: Option<Showing>) -> Option<bool> {
        let mut state = self.state.lock().unwrap();
        if visit == 0 || visit <= state.visit {
            return None;
        }
        state.visit = visit;
        state.offer = None;
        state.target = match (&place.tree_id, &place.agent, place.tab, showing) {
            (Some(tree), Some(agent), Some(PlaceTab::Agent), Some(showing)) if showing.view_seq != 0 && !place.unlocked => Some(Target { key: (tree.clone(), agent.clone()), visit, showing }),
            _ => None,
        };
        // A delayed attach cannot make an earlier visit valid.
        if state.target.as_ref().is_some_and(|target| !self.attached(eng, target)) {
            state.target = None;
        }
        Some(state.target.is_some())
    }

    fn attached(&self, eng: &ArmadaEngine, target: &Target) -> bool {
        if !eng.people.quick(self.conn).is_some_and(|live| std::ptr::eq(self, live.as_ref())) {
            return false;
        }
        let views = eng.agent_viewers.lock().unwrap();
        views.attached.get(&self.conn).and_then(|proof| proof.get()) == Some(&target.showing.pty_id)
            && views.by_channel.get(&self.conn).is_some_and(|(seq, key)| *seq == target.showing.view_seq && key.as_ref() == Some(&target.key))
    }

    fn current(&self, eng: &ArmadaEngine, target: &Target) -> bool {
        self.attached(eng, target) && self.state.lock().unwrap().target.as_ref() == Some(target)
    }

    pub(super) fn refresh(&self, eng: &ArmadaEngine) {
        let (target, generation, result) = {
            let mut state = self.state.lock().unwrap();
            let Some(target) = state.target.clone() else { return };
            // Completion will refresh whichever visit is current then.
            // The writer may already hold the transcript.
            if state.last.as_ref().is_some_and(|sent| sent.status == Status::Sending) {
                return;
            }
            let result = state.last.as_mut().and_then(|sent| {
                let status = sent.status();
                if sent.visit != target.visit || status == sent.status {
                    return None;
                }
                sent.status = status;
                Some(Notice::Result { visit: target.visit, number: sent.number, token: sent.token.clone(), status })
            });
            state.refresh += 1;
            (target, state.refresh, result)
        };
        if !self.current(eng, &target) {
            return;
        }
        if let Some(result) = result {
            eng.people.quick_push(self.conn, result);
        }
        let caller = CallerContext { user: Some(self.actor.clone()), ..CallerContext::operator() };
        let showing = &target.showing;
        let offer = eng.offer(&caller, &target.key.0, &target.key.1, showing.view_seq).filter(|o| o.pty == showing.pty_id && o.question == showing.question_id);
        let Some(out) = eng.people.quick_sender(self.conn) else { return };
        let mut state = self.state.lock().unwrap();
        if state.last.as_ref().is_some_and(|s| s.status == Status::Sending)
            || state.refresh != generation
            || state.target.as_ref() != Some(&target)
            || state.offer.as_ref().map(|(_, o)| o) == offer.as_ref()
        {
            return;
        }
        state.offer = offer.map(|o| (new_id(), o));
        let offer = state.offer.as_ref().map(|(token, o)| quick::Offer {
            token: token.clone(),
            title: o.words.title.clone(),
            write_cells: o.write_cells,
            choices: o.choices.iter().copied().zip(o.words.options.iter().cloned()).collect(),
        });
        // Queue in the order we changed the offer. A withdrawal on this
        // same visit must never arrive before the offer it withdraws.
        let current = Notice::Current { visit: target.visit, showing: target.showing, offer };
        let full = out.try_send(ServerPush::Quick(current)).is_err();
        drop(state);
        if full {
            eng.people.evict(&[self.conn]);
        }
    }
}

impl ArmadaEngine {
    pub(super) fn refresh_answers_except(&self, key: &Key, except: Option<u64>) {
        let viewers = self.agent_viewers.lock().unwrap().by_agent.get(key).cloned().unwrap_or_default();
        for conn in viewers {
            if Some(conn) != except
                && let Some(channel) = self.people.quick(conn)
            {
                channel.refresh(self);
            }
        }
    }

    pub(super) fn answer_current(&self, caller: &CallerContext, answer: Answer) -> Result<ResponseData, Failure> {
        let app = self.people.quick(answer.conn).ok_or_else(stale)?;
        let user = caller.user.as_ref().ok_or_else(stale)?;
        if !matches!(caller.principal, Principal::Operator)
            || caller.agent_hint.is_some()
            || caller.tree_hint.is_some()
            || caller.harness_session_id.is_some()
            || caller.screen_token.is_some()
            || !app.belongs_to(user)
            || answer.ticket != app.ticket
            || answer.version != quick::VERSION
            || answer.number == 0
            || answer.token.len() > 64
        {
            return Err(stale());
        }
        let target = app.state.lock().unwrap().target.clone().ok_or_else(stale)?;
        if target.visit != answer.visit || target.showing.view_seq != answer.view_seq || !app.attached(self, &target) {
            return Err(stale());
        }
        let gesture = match &answer.choice {
            Choice::Pick { option } => Gesture::Pick(option),
            Choice::Write { line } if line.len() <= quick::MAX_WRITE_BYTES => Gesture::Write(line),
            _ => return Err(stale()),
        };
        let digest = crate::harness::TurnRecord::input_id(&serde_json::to_string(&answer.choice).map_err(|_| stale())?);
        let offer = {
            let mut state = app.state.lock().unwrap();
            if state.target.as_ref() != Some(&target) {
                return Err(stale());
            }
            if let Some(last) = &state.last
                && answer.number <= last.number
            {
                return if last.visit == answer.visit && answer.number == last.number && last.token == answer.token && last.gesture == digest {
                    Ok(ResponseData::CurrentAnswer(last.status()))
                } else {
                    Err(stale())
                };
            }
            let Some((token, offer)) = &state.offer else { return Err(stale()) };
            if token != &answer.token {
                return Err(stale());
            }
            let offer = offer.clone();
            state.refresh += 1;
            state.offer = None;
            state.last = Some(Submission { visit: answer.visit, number: answer.number, token: answer.token, gesture: digest, status: Status::Sending, receipt: None });
            offer
        };
        // No registry lock spans a PTY operation, a redraw or a notification.
        let checked = || {
            #[cfg(test)]
            app.writing.here(&target.key);
            if app.current(self, &target) { answer.view_seq } else { 0 }
        };
        let mut attempted = false;
        let who = CallerContext { user: Some(app.actor.clone()), ..caller.clone() };
        let written = self.send_choice_with(&who, checked, &offer, gesture, |send| {
            #[cfg(test)]
            app.before_send.here(&target.key);
            if !app.current(self, &target) {
                return Err("The terminal changed.");
            }
            attempted = true;
            send()
        });
        let status = {
            let mut state = app.state.lock().unwrap();
            let Some(last) = state.last.as_mut().filter(|s| s.number == answer.number) else { return Err(stale()) };
            last.receipt = written.ok();
            last.status = if attempted { Status::Uncertain } else { Status::Refused };
            last.status = last.status();
            last.status
        };
        // Even a stale answer ends the wait for a new visit on this
        // channel. Other viewers of the original agent can also be due
        // a withdrawal, but only if we tried a write.
        app.refresh(self);
        if attempted {
            self.refresh_answers_except(&target.key, Some(app.conn));
        }
        if !app.current(self, &target) {
            return Err(stale());
        }
        Ok(ResponseData::CurrentAnswer(status))
    }
}
