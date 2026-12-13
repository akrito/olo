use std::time::{Duration, Instant};

use olo_armada_proto::{AgentState, CODEX_RATE_LIMIT_SWITCH_DIALOG, CliKind, EventKind, KeptBecause, PtyKey, QuestionBox, ServerPush, new_id};
use olo_armada_pty::{InputScreenStamp, PtySession};

use super::{ArmadaEngine, StoredAgent};
use olo_agent_screen::{Agent, CodexFasterModelPicker, CodexRateLimitMenu, at_prompt, codex_faster_model_picker, codex_rate_limit_switch, field_empty, field_span, field_text};

const RATE_LIMIT_ANSWER_GRACE: Duration = Duration::from_secs(2);

pub(super) fn output_mentions_model_menu(bytes: &[u8]) -> bool {
    bytes.iter().enumerate().any(|(at, byte)| {
        let words: &[u8] = match byte {
            b'A' => b"Approaching rate limits",
            b'K' => b"Keep current model",
            b'R' => b"Retry with a faster model",
            _ => return false,
        };
        bytes[at..].starts_with(words)
    })
}

#[derive(Clone, Debug, Default)]
pub(super) struct WaitPicker {
    blank_input: Option<u64>,
    sent: Option<Sent>,
    pub(super) default_keys: Option<bool>,
    pub(super) setting_effort: bool,
    pub(super) wait_for_prompt: bool,
    pub(super) footer: Option<Box<(String, String)>>,
    rate_limit_left: bool,
    update_skipped: bool,
}

#[derive(Clone, Copy, Debug)]
struct Sent {
    stamp: InputScreenStamp,
    may_erase: bool,
    written: bool,
    erasing: bool,
    rate_limit_sent_at: Option<Instant>,
}

impl WaitPicker {
    pub(super) fn with_default_keys(default_keys: Option<bool>) -> Self {
        Self { default_keys, ..Self::default() }
    }

    pub(super) fn taken_up(state: &AgentState) -> Self {
        let rate_limit_left = matches!(state, AgentState::WaitingQuestion(q) if q.dialog.as_deref() == Some(CODEX_RATE_LIMIT_SWITCH_DIALOG));
        Self { rate_limit_left, ..Self::default() }
    }

    pub(super) fn holds_input(&self) -> bool {
        self.setting_effort || self.wait_for_prompt || self.sent.is_some() || self.rate_limit_left
    }
}

pub(super) fn key(name: &str, text: &str) -> PtyKey {
    PtyKey { at: 0, len: 1, key: name.into(), text: text.into(), shift: false, ctrl: false, alt: false, repeat: false }
}

pub(super) fn may_submit(screen: &str, _unfaint: &str) -> bool {
    let agent = Agent::Codex;
    codex_faster_model_picker(screen).is_none() && at_prompt(agent, screen) && olo_agent_screen::parse_question(agent, screen).is_none() && olo_agent_screen::parse_approval(agent, screen).is_none()
}

pub(super) fn may_paste(screen: &str, unfaint: &str) -> bool {
    may_submit(screen, unfaint) && olo_agent_screen::field_empty_drawn(Agent::Codex, screen, unfaint)
}

/// Match the prompt's actual row and cursor, in terminal cells.
fn cursor_after_digit(screen: &str, cursor: Option<(u16, u16)>) -> bool {
    let Some((x, y)) = cursor else { return false };
    let Some((top, bottom)) = field_span(Agent::Codex, screen) else { return false };
    let row = usize::from(y);
    if !(top..=bottom).contains(&row) {
        return false;
    }
    screen.lines().nth(row).is_some_and(|line| matches!(line.trim(), "› 2" | "» 2") && line.chars().position(|c| c == '2').is_some_and(|col| col + 1 == usize::from(x)))
}

impl ArmadaEngine {
    /// The question can outlive the screen. Check the live title, Skip row
    /// and footer even when the last frame was also an update offer.
    pub(super) fn skip_codex_update(&self, id: &(String, String), sess: &PtySession, screen: &str, stamp: InputScreenStamp) -> bool {
        if stamp.human_input != 0
            || !screen.split_whitespace().take(3).eq(["Update", "available", "·"])
            || !olo_agent_screen::codex_update_offer(screen)
            || !screen.lines().any(|row| matches!(row.trim(), "2. Skip" | "› 2. Skip"))
        {
            return false;
        }
        let startup = self.with_run(id, |run| {
            !run.taken_up && !run.prompt_seen && run.typed.is_none() && !run.codex_wait.holds_input() && run.codex_wait.default_keys == Some(true) && !run.codex_wait.update_skipped
        });
        // A timeout can follow a write. Retry only if the writer refused the key.
        if startup && !matches!(sess.write_seen_key(&key("escape", ""), stamp), Ok(false)) {
            self.with_run(id, |run| run.codex_wait.update_skipped = true);
            return true;
        }
        false
    }

    pub(super) fn keep_for_codex_picker(&self, stored: &StoredAgent) {
        if let Err(error) = self.db.note_inbox_deferral(&stored.manifest.tree_id, &stored.manifest.handle, KeptBecause::CodexWaitMenu) {
            tracing::warn!(agent = %stored.manifest.handle, %error, "could not record why the inbox was kept");
        }
    }

    pub(super) fn codex_wait_holds(&self, stored: &StoredAgent, screen: &str) -> bool {
        stored.manifest.cli == CliKind::Codex
            && (codex_rate_limit_switch(screen).is_some()
                || codex_faster_model_picker(screen).is_some()
                || self.with_run(&(stored.manifest.tree_id.clone(), stored.manifest.handle.clone()), |run| run.codex_wait.holds_input()))
    }

    pub(super) fn watch_codex_model_menu(&self, stored: &mut StoredAgent, sess: &PtySession, screen: &str, cursor: Option<(u16, u16)>, stamp: InputScreenStamp) -> Option<AgentState> {
        let id = (stored.manifest.tree_id.clone(), stored.manifest.handle.clone());
        let footer = olo_agent_screen::codex_model_now(screen);
        let (mut pending, rate_limit_left, default_keys) = self.with_run(&id, |run| {
            if run.codex_wait.wait_for_prompt && may_paste(screen, screen) {
                run.codex_wait.wait_for_prompt = false;
            }
            if let Some(footer) = footer
                && !run.codex_wait.setting_effort
            {
                run.codex_wait.footer = Some(Box::new(footer));
            }
            (run.codex_wait.sent, run.codex_wait.rate_limit_left, run.codex_wait.default_keys)
        });
        let rate_limit = codex_rate_limit_switch(screen);
        let faster = if rate_limit.is_none() { codex_faster_model_picker(screen) } else { None };
        if rate_limit.is_some() || faster.is_some() {
            let is_rate_limit = rate_limit.is_some();
            // A different picker is a new menu, even if Codex drew no composer
            // between them. Preserve a hold through a partial redraw of either.
            if pending.is_some_and(|sent| sent.rate_limit_sent_at.is_some() != is_rate_limit) || (!is_rate_limit && rate_limit_left) {
                self.with_run(&id, |run| {
                    run.codex_wait.sent = None;
                    run.codex_wait.blank_input = None;
                    run.codex_wait.rate_limit_left = false;
                });
                pending = None;
            }
            if is_rate_limit && rate_limit_left {
                return Some(self.rate_limit_question(&stored.state));
            }
            if rate_limit == Some(CodexRateLimitMenu::Changed) {
                return Some(self.leave_rate_limit_menu(stored, &id, "changed", "Codex’s rate-limit menu has changed. Choose an option in the terminal."));
            }
            if let Some(sent) = pending {
                if sent.rate_limit_sent_at.is_some_and(|at| self.clock_at().duration_since(at) >= RATE_LIMIT_ANSWER_GRACE) {
                    return Some(self.leave_rate_limit_menu(stored, &id, "still_open", "Codex’s rate-limit menu stayed open. Choose an option in the terminal."));
                }
                return Some(AgentState::Working);
            }
            let complete = faster == Some(CodexFasterModelPicker::Complete) || rate_limit == Some(CodexRateLimitMenu::KeepCurrentModel);
            if complete {
                // Codex applies /keymap edits in the running TUI after writing them.
                let default_keys = default_keys != Some(false) && crate::harness::codex_has_default_picker_keys(&stored.manifest, &self.store_of(&stored.manifest).codex, None);
                self.with_run(&id, |run| run.codex_wait.default_keys = Some(default_keys));
                if !default_keys {
                    if is_rate_limit {
                        return Some(self.leave_rate_limit_menu(
                            stored,
                            &id,
                            "unverified_keys",
                            "Armada couldn’t verify the shortcut for Codex’s rate-limit menu. Choose an option in the terminal.",
                        ));
                    }
                    return Some(AgentState::Working);
                }
                let blank = self.with_run(&id, |run| run.typed.is_none() && run.codex_wait.blank_input == Some(stamp.human_input));
                // A numbered shortcut accepts its own row. Escape can interrupt a
                // turn if Codex closes the picker before reading the key.
                let result = sess.write_seen_key(&key("2", "2"), stamp);
                if !matches!(result, Ok(false)) {
                    let rate_limit_sent_at = is_rate_limit.then(|| self.clock_at());
                    self.with_run(&id, |run| {
                        run.codex_wait.sent = Some(Sent { stamp, may_erase: blank, written: matches!(result, Ok(true)), erasing: false, rate_limit_sent_at });
                    });
                }
            }
            return Some(AgentState::Working);
        }

        let another_dialog = || {
            olo_agent_screen::parse_question(Agent::Codex, screen).is_some()
                || olo_agent_screen::parse_approval(Agent::Codex, screen).is_some()
                || super::PersonsDialog::on_screen(CliKind::Codex, screen).is_some()
        };
        let at_field = at_prompt(Agent::Codex, screen) && olo_agent_screen::parse_question(Agent::Codex, screen).is_none();
        let blank = at_field && field_empty(Agent::Codex, screen);
        if rate_limit_left {
            if !at_field && !another_dialog() {
                return Some(self.rate_limit_question(&stored.state));
            }
            self.with_run(&id, |run| run.codex_wait.rate_limit_left = false);
        }
        let Some(sent) = pending else {
            if at_field {
                self.with_run(&id, |run| run.codex_wait.blank_input = blank.then_some(stamp.human_input));
            }
            return None;
        };
        let person_typed = sent.stamp.human_input != stamp.human_input;
        if person_typed {
            self.with_run(&id, |run| {
                run.codex_wait.blank_input = None;
                run.codex_wait.sent = None;
            });
            return None;
        }
        if !at_field {
            // A different, visible chooser belongs to its own handler. A partial
            // redraw leaves the existing hold in place.
            if another_dialog() {
                self.with_run(&id, |run| {
                    run.codex_wait.blank_input = None;
                    run.codex_wait.sent = None;
                });
                return None;
            }
            return Some(AgentState::Working);
        }
        let digit = field_text(Agent::Codex, screen).as_deref() == Some("2");
        if digit && sent.written && sent.may_erase && !sent.erasing && cursor_after_digit(screen, cursor) {
            let result = sess.write_seen_key(&key("backspace", ""), stamp);
            if !matches!(result, Ok(false)) {
                self.with_run(&id, |run| {
                    run.codex_wait.sent = Some(Sent { stamp, erasing: true, ..sent });
                });
            }
            return Some(AgentState::Working);
        }
        if stamp == sent.stamp {
            return Some(AgentState::Working);
        }
        // A response can close the picker before Codex reads our shortcut.
        // That empty frame cannot confirm a dismissal, even on a later look
        // after Codex has read the digit. Wait for its next redraw.
        if blank && sent.written && !sent.erasing && !sess.input_drained() {
            self.with_run(&id, |run| run.codex_wait.sent = Some(Sent { stamp, ..sent }));
            return Some(AgentState::Working);
        }
        self.with_run(&id, |run| {
            run.codex_wait.blank_input = blank.then_some(stamp.human_input);
            run.codex_wait.sent = None;
        });
        if sent.written && !sent.erasing && !digit && !rate_limit_left {
            let saved = if sent.rate_limit_sent_at.is_some() {
                self.db.record_codex_rate_limit_keep(stored).map(|(count, updated_at, event)| {
                    stored.codex_rate_limit_keeps = count;
                    self.broadcast(ServerPush::Event(event));
                    updated_at
                })
            } else {
                self.db.record_codex_wait_dismissal(&stored.agent_id).map(|(count, updated_at)| {
                    stored.codex_wait_menu_dismissals = count;
                    updated_at
                })
            };
            match saved {
                Ok(updated_at) => stored.updated_at = updated_at,
                Err(err) => tracing::warn!(agent = %stored.manifest.handle, error = %err, "could not record Codex’s model menu answer"),
            }
        }
        None
    }

    fn leave_rate_limit_menu(&self, stored: &StoredAgent, id: &(String, String), outcome: &str, summary: &str) -> AgentState {
        self.with_run(id, |run| run.codex_wait.rate_limit_left = true);
        self.rate_limit_notice(stored, outcome, summary);
        self.rate_limit_question(&stored.state)
    }

    fn rate_limit_question(&self, previous: &AgentState) -> AgentState {
        if matches!(previous, AgentState::WaitingQuestion(q) if q.dialog.as_deref() == Some(CODEX_RATE_LIMIT_SWITCH_DIALOG)) {
            return previous.clone();
        }
        AgentState::WaitingQuestion(QuestionBox {
            question_id: new_id(),
            prompt: "Codex asks whether to switch models at its account’s rate limit. Choose an option in the agent’s terminal.".into(),
            options: Vec::new(),
            queued: false,
            raised_at: self.clock_ms(),
            dialog: Some(CODEX_RATE_LIMIT_SWITCH_DIALOG.into()),
        })
    }

    fn rate_limit_notice(&self, stored: &StoredAgent, outcome: &str, summary: &str) {
        if let Err(error) = self.emit(
            &stored.manifest.tree_id,
            Some(&stored.agent_id),
            Some(&stored.manifest.handle),
            EventKind::DaemonNotice,
            summary.into(),
            serde_json::json!({ "codex_rate_limit_menu": outcome }),
            None,
        ) {
            tracing::warn!(agent = %stored.manifest.handle, %error, "could not record what happened at Codex’s rate-limit menu");
        }
    }
}
