//! A visit belongs to one locked Agent tab. Only a host offer on its
//! presence channel can supply the option IDs for an answer.

pub(crate) mod panel;
use super::{AgentState, AgentView, ArmadaApp, ArmadaConn, CliKind, Cx, Lock, Msg, Request, ResponseData, agent_head::Run};
use olo_armada_proto::quick::{self, Answer, Choice, Notice, Offer, Showing, Status};
use olo_kit::{Bounds, Element, InteractiveElement as _, IntoElement as _, Messenger, Pixels, Size, widgets::Button};
use std::sync::{Arc, Weak};

struct Channel {
    from: Weak<ArmadaConn>,
    conn: u64,
    ticket: [u8; 32],
}

struct Attachment {
    run: Run,
    request: u64,
    view_seq: u64,
    numbered: bool,
}

#[derive(Clone, PartialEq)]
pub(super) struct Action {
    visit: u64,
    generation: u64,
    layout: u64,
    row: Option<usize>,
}

impl Action {
    // The kit keeps focus and a held press by element ID. A new choice
    // can have the same words and sit exactly where the old one did.
    pub(super) fn button(self, label: String, to: Messenger<Msg>) -> Element {
        let id = format!("quick-{}-{}-{}-{:?}", self.visit, self.generation, self.layout, self.row);
        let key = to.clone();
        let action = self.clone();
        Button::new(label)
            .id(id)
            .on_click(move |event, _| {
                if event.click_count() == 1 {
                    to.send(Msg::QuickAction(self.clone()));
                }
            })
            .into_element()
            .capture_key_down(move |event, cx| {
                // Space becomes a click without the repeat flag after capture.
                // Return belongs only to the focused choice, never the window.
                let k = &event.keystroke;
                if !k.modifiers.modified() && (k.key == "enter" || (k.key == "space" && event.is_held)) {
                    cx.stop_propagation();
                    if !event.is_held {
                        key.send(Msg::QuickAction(action.clone()));
                    }
                }
            })
    }
}

struct Sent {
    run: Run,
    number: u64,
    token: String,
    status: Status,
}

impl Sent {
    fn waiting(&self) -> bool {
        matches!(self.status, Status::Sending | Status::Pending)
    }

    fn update(&mut self, status: Status) {
        if self.waiting() && status != Status::Sending {
            self.status = status;
        }
    }
}

#[derive(Default)]
pub(super) struct Answers {
    pub(crate) panel: panel::Panel,
    channel: Option<Channel>,
    attachment: Option<Attachment>,
    visit: u64,
    showing: Option<Showing>,
    generation: u64,
    layout: u64,
    frames: Vec<Bounds<Pixels>>,
    write_frame: Option<Bounds<Pixels>>,
    drawn_next: Option<Bounds<Pixels>>,
    opening_band: Option<(Pixels, Pixels)>,
    hidden: bool,
    offer: Option<Offer>,
    exposed: Option<String>,
    needs_next: bool,
    number: u64,
    worker: Option<u64>,
    sent: Option<Sent>,
    earlier_unconfirmed: Option<Run>,
}

impl Answers {
    // Use the full hit boxes in window coordinates when drawing the controls.
    // Next moves with the window layout. Keep the row that opened the
    // choices clear too, even across a resize or a change of agent.
    #[must_use]
    pub(super) fn place_buttons(&mut self, window: Size<Pixels>, choices: &[Bounds<Pixels>], write: Option<Bounds<Pixels>>, next: Bounds<Pixels>) -> bool {
        let window = Bounds::new(Default::default(), window);
        let inside = |b: &Bounds<Pixels>| !b.is_empty() && b.is_contained_within(&window);
        // Hit testing includes both edges. A layout that only conflicts
        // with the old row can still show Next in its new position.
        let clear = |b: &Bounds<Pixels>, (top, bottom)| b.bottom() < top || b.top() > bottom;
        let submits = || choices.iter().chain(&write);
        let fits = inside(&next) && !choices.is_empty() && submits().all(|b| inside(b) && clear(b, (next.top(), next.bottom())));
        if fits && self.opening_band.is_some_and(|old| submits().any(|b| !clear(b, old))) {
            self.needs_next = true;
        }
        let hidden = !fits;
        let drawn_next = (fits && self.needs_next).then_some(next);
        let frames = if fits && !self.needs_next { choices } else { &[] };
        let write = if fits && !self.needs_next { write } else { None };
        if self.frames != frames || self.write_frame != write || self.drawn_next != drawn_next || self.hidden != hidden {
            self.drawn_next = drawn_next;
            self.hidden = hidden;
            self.write_frame = write;
            frames.clone_into(&mut self.frames);
            self.layout += 1;
        }
        if fits
            && !self.needs_next
            && self.worker.is_none()
            && let Some(offer) = &self.offer
            && self.exposed.as_ref() != Some(&offer.token)
        {
            self.exposed = Some(offer.token.clone());
        }
        fits
    }

    pub(super) fn numbered(&mut self, request: u64) {
        if let Some(a) = &mut self.attachment
            && a.request == request
        {
            a.numbered = true;
        }
    }

    fn retire(&mut self) {
        self.panel.retire();
        self.drawn_next = None;
        self.offer = None;
        if let Some(sent) = self.sent.take()
            && (sent.waiting() || sent.status == Status::Uncertain)
        {
            self.earlier_unconfirmed = Some(sent.run);
        }
    }

    fn current(&mut self, offer: Option<Offer>) {
        // Withdrawal can precede either reply. It never settles a request.
        let Some(offer) = offer else {
            if self.offer.take().is_some() {
                self.drawn_next = None;
                self.panel.retire();
            }
            return;
        };
        if self.sent.as_ref().is_some_and(|s| s.token == offer.token) || self.offer.as_ref().is_some_and(|o| o.token == offer.token) {
            return;
        }
        self.retire();
        // A saved kit node index can focus its replacement. Keep the
        // last visible token across withdrawals and visits. After Next,
        // a fresh focus and key or a new click carries no earlier token.
        self.needs_next |= self.exposed.as_ref().is_some_and(|old| old != &offer.token);
        self.generation += 1;
        self.offer = Some(offer);
    }

    pub(super) fn action(&self, row: usize) -> Option<Action> {
        self.offer.as_ref()?.choices.get(row)?;
        (!self.hidden && !self.needs_next && self.worker.is_none()).then_some(Action { visit: self.visit, generation: self.generation, layout: self.layout, row: Some(row) })
    }

    pub(super) fn next(&self) -> Option<Action> {
        (!self.hidden && self.needs_next && self.drawn_next.is_some() && self.offer.is_some() && self.worker.is_none()).then_some(Action {
            visit: self.visit,
            generation: self.generation,
            layout: self.layout,
            row: None,
        })
    }

    // The worker can finish after a final push or after another visit has
    // started. Its number is unique for the lifetime of this window.
    pub(super) fn finished(&mut self, number: u64, current: bool, status: Status) {
        if self.worker == Some(number) {
            self.worker = None;
            if current
                && let Some(sent) = &mut self.sent
                && sent.number == number
            {
                sent.update(status);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn in_flight(&self) -> bool {
        self.worker.is_some()
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> Option<Status> {
        self.sent.as_ref().map(|s| s.status)
    }

    #[cfg(test)]
    pub(super) fn earlier_unconfirmed(&self) -> Option<&Run> {
        self.earlier_unconfirmed.as_ref()
    }
}

impl ArmadaApp {
    pub(super) fn unconfirmed_here(&self) -> bool {
        self.quick.earlier_unconfirmed.as_ref().is_some_and(|run| self.current_agent_ref().is_some_and(|agent| run.matches(self, agent)))
    }

    fn quick_enabled(&self) -> bool {
        self.presence_out.as_ref().is_some_and(|out| out.quick == quick::VERSION)
    }

    pub(super) fn quick_attaching(&mut self, agent: &AgentView, view_seq: Option<u64>) {
        self.quick.attachment =
            if self.quick_enabled() { Run::new(self, agent).zip(view_seq).map(|(run, view_seq)| Attachment { run, request: self.term_sync.attachment(), view_seq, numbered: false }) } else { None };
    }

    fn quick_question(&self) -> Option<(&str, &str)> {
        let a = self.quick.attachment.as_ref()?;
        let agent = self.current_agent_ref()?;
        let AgentState::QueuedQuestion(q) = &agent.state else { return None };
        let pty = agent.pty_id.as_deref()?;
        (a.numbered
            && a.view_seq == self.agent_attach_seq
            && a.run.matches(self, agent)
            && self.term_sync.attachment() == a.request
            && !self.term_sync.asking(a.request)
            && self.term_sync.attached_to(pty)
            && agent.cli == CliKind::Codex
            && agent.has_pty
            && !agent.lineage.read_only_fork
            && q.queued
            && q.dialog.is_none()
            && self.agent_in_front().is_some()
            && self.asking.is_none()
            && !self.asking_in_page()
            && matches!(*self.term_lock.borrow(), Lock::Locked(_)))
        .then_some((pty, q.question_id.as_str()))
    }

    // A tab round trip changes the visit even when the public place
    // returns to exactly what it was before the writer flushes.
    pub(super) fn quick_visit(&mut self) -> Option<(u64, Option<Showing>)> {
        let channel = self.quick.channel.as_ref()?;
        if !self.quick_enabled() || self.people.channel() != Some(channel.conn) || !self.still_connected_by(&channel.from) {
            self.quick.retire();
            self.quick.channel = None;
            self.quick.showing = None;
            return None;
        }
        let showing = match (self.quick_question(), &self.quick.showing) {
            (None, None) => return None,
            (None, Some(_)) => None,
            (Some((pty, id)), Some(old)) if old.view_seq == self.agent_attach_seq && old.pty_id == pty && old.question_id == id => return None,
            (Some((pty, id)), _) => Some(Showing { view_seq: self.agent_attach_seq, pty_id: pty.into(), question_id: id.into() }),
        };
        self.quick.retire();
        self.quick.visit += 1;
        self.quick.showing = showing.clone();
        Some((self.quick.visit, showing))
    }

    pub(super) fn quick_notice(&mut self, notice: Notice) {
        if !self.quick_enabled() {
            return;
        }
        let state = &mut self.quick;
        match notice {
            Notice::Ready { version: quick::VERSION, conn, ticket } if self.people.channel() == Some(conn) && state.channel.is_none() => {
                if let Some(from) = &self.conn {
                    state.channel = Some(Channel { from: Arc::downgrade(from), conn, ticket });
                }
            }
            Notice::Current { visit, showing, offer } if state.visit == visit && state.showing.as_ref() == Some(&showing) => state.current(offer),
            Notice::Result { visit, token, number, status } if state.visit == visit => {
                if let Some(sent) = &mut state.sent
                    && number == sent.number
                    && token == sent.token
                {
                    sent.update(status);
                }
            }
            _ => {}
        }
    }

    pub(super) fn quick_activate(&mut self, action: Action, cx: &mut Cx<Self>) {
        if !olo_kit::raise(self.quick.panel.review.as_ref()) {
            self.quick_send(action, None, cx);
        }
    }

    fn quick_send(&mut self, action: Action, text: Option<String>, cx: &mut Cx<Self>) {
        self.say_where(cx);
        let state = &mut self.quick;
        if state.next().as_ref() == Some(&action) {
            let Some(next) = state.drawn_next.take() else { return };
            state.opening_band = Some((next.top(), next.bottom()));
            state.layout += 1;
            state.needs_next = false;
            return;
        }
        let Some(row) = action.row else { return };
        if state.action(row).as_ref() != Some(&action) {
            return;
        }
        let Some(attachment) = &state.attachment else { return };
        let (Some(channel), Some(showing), Some(offer)) = (&state.channel, &state.showing, state.offer.take()) else { return };
        let Some(conn) = channel.from.upgrade() else { return };
        state.number += 1;
        let number = state.number;
        let answer = Answer {
            version: quick::VERSION,
            conn: channel.conn,
            ticket: channel.ticket,
            visit: state.visit,
            view_seq: showing.view_seq,
            token: offer.token.clone(),
            number,
            choice: text.map_or_else(|| Choice::Pick { option: offer.choices[row].0 }, |line| Choice::Write { line }),
        };
        let from = channel.from.clone();
        state.sent = Some(Sent { run: attachment.run.clone(), number, token: offer.token, status: Status::Sending });
        state.needs_next = true;
        state.worker = Some(number);
        cx.work(
            move || match conn.call_reply(Request::AnswerCurrent(answer)) {
                Ok(reply) if reply.ok => match reply.data {
                    Some(ResponseData::CurrentAnswer(status)) => status,
                    _ => Status::Uncertain,
                },
                // The host can report stale_answer after writing. Only
                // CurrentAnswer(Refused) says it never tried to write.
                Ok(_) | Err(_) => Status::Uncertain,
            },
            move |status| Msg::QuickReply(from, number, status),
        );
    }
}
