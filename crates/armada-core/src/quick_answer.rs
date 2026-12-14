//! Match one visible question, then check the person's gesture at the writer.
use super::*;
use crate::harness::quick_record::Receipt;
use olo_armada_proto::CallerContext;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Offer {
    project: String,
    agent: String,
    pub(in crate::engine) pty: String,
    run: u64,
    agent_id: String,
    person: olo_armada_proto::UserIdentity,
    attachment: u64,
    pub(in crate::engine) question: String,
    revision: String,
    turn: String,
    call: String,
    human_input: u64,
    body: String,
    pub words: CodexQuestion,
    pub choices: Vec<[u8; 32]>,
    pub(in crate::engine) write_cells: Option<u16>,
}

pub(crate) enum Gesture<'a> {
    Pick(&'a [u8; 32]),
    Write(&'a str),
}

// A count and a shortcut alone never tell us which question is visible.
// Require the complete, most recent question immediately over Working.
fn folded(screen: &str, item: &CodexQuestion) -> bool {
    let Some((above, _)) = screen.rsplit_once("\n• Queued follow-up inputs\n") else { return false };
    let Some((above, progress)) = above.trim_end().rsplit_once('\n') else { return false };
    let mut rows = above.trim_end().lines().rev();
    progress.starts_with("• Working (")
        && progress.ends_with(" • esc to interrupt)")
        && item.options.iter().rev().all(|s| rows.next().and_then(|l| l.strip_prefix("  • ")) == Some(s.as_str()))
        && rows.next() == Some("")
        && rows.next().and_then(|l| l.strip_prefix("? ")) == Some(item.title.as_str())
}

pub(super) fn checked_footer(body: &str) -> bool {
    body.lines().last() == Some("  enter submit   ^] skip   shift+→ main prompt")
}

// Only the last, unmarked row of an open editor accepts text. A
// printed choice can itself be named “Other”.
fn write_room(sess: &PtySession, input: &InputScreen, body: &str, list: &List<'_>) -> Option<u16> {
    let prefix = format!("    {}. ", list.labels.len());
    let mut lines = body.lines().rev().skip(1);
    if !lines.next()?.is_empty() || lines.next()?.strip_prefix(&prefix)? != *list.labels.last()? {
        return None;
    }
    // Keep two cells at the right and one for the caret, as in answer_queue.
    let cells = input.cols.checked_sub(prefix.len() as u16 + 3)?;
    // The terminal advances its stamp on a mode change. Do not put
    // that stamp in the offer. A repaint can leave the editor intact.
    (cells > 0 && sess.input_modes().2 && sess.input_screen()?.stamp == input.stamp).then_some(cells)
}

impl ArmadaEngine {
    pub(crate) fn offer(&self, who: &CallerContext, project: &str, handle: &str, attachment: u64) -> Option<Offer> {
        if self.resolve_caller_agent(who).ok()?.is_some() {
            return None;
        }
        let person = who.user.clone()?;
        let agent = self.db.get_agent(project, handle).ok()?;
        let AgentState::QueuedQuestion(q) = &agent.state else { return None };
        if agent.manifest.cli != CliKind::Codex || !q.queued || q.dialog.is_some() || self.persons_dialog(&agent).is_some() {
            return None;
        }
        self.check_codex_keys(&agent).ok()?;
        let sess = self.ptys.get(project, handle)?;
        let input = sess.input_screen()?;
        let screen = &input.text;
        let asked = olo_agent_screen::codex_questions(screen)?;
        if asked.waiting != 1 || PersonsDialog::on_screen(CliKind::Codex, screen).is_some() || screen.trim_end().ends_with(olo_agent_screen::CodexQuestions::CLIPPED) {
            return None;
        }
        let body = queued_contents(screen)?;
        let (reader, revision) = self.with_run(&(project.into(), handle.into()), |run| {
            let current = run.codex_question.as_ref()?;
            if current.id != q.question_id || current.terminal != sess.pty_id || current.contents != body || !current.available(&input) || run.codex_answering {
                return None;
            }
            Some((run.turn_record.as_ref()?.1.clone(), current.page.as_ref()?.batch.clone()?))
        })?;
        let r = reader.lock().ok()?;
        if !r.quick_record_is_current() || r.question_batch()? != revision {
            return None;
        }
        let item = r.asked.current.as_ref()?;
        if title(&item.words.title) || r.under_way.as_ref()? != &item.turn || r.current_questions() != std::slice::from_ref(&item.words) {
            return None;
        }
        let write_cells = if asked.open.is_some() {
            let body = editor(screen)?;
            if !checked_footer(body) || body.lines().next()?.trim() != item.words.title {
                return None;
            }
            let rows = choices(body);
            let list = List::rows(&rows, true).ok()?;
            if question_words(&asked, screen)? != item.words || list.marked >= item.words.options.len() || !matches!(list.labels.last()?, &"Other" | &"Other (write an answer)") {
                return None;
            }
            write_room(&sess, &input, body, &list)
        } else {
            if !matches!(asked.key.as_deref(), Some("shift+←" | "⇧←")) || !olo_agent_screen::field_empty(olo_agent_screen::Agent::Codex, screen) || !folded(screen, &item.words) {
                return None;
            }
            None
        };
        // The ordinal belongs to this offer. Two rows can say “Other”,
        // and a numeric label need not equal its shortcut.
        let choices = (0..item.words.options.len())
            .map(|i| {
                let token = format!("{revision}.{}.{}.{attachment}.{i}", q.question_id, input.stamp.human_input);
                crate::harness::TurnRecord::input_id(&token)
            })
            .collect();
        Some(Offer {
            project: project.into(),
            agent: handle.into(),
            pty: sess.pty_id.clone(),
            run: sess.run,
            agent_id: agent.agent_id,
            person,
            attachment,
            question: q.question_id.clone(),
            revision,
            turn: item.turn.clone(),
            call: item.call.clone(),
            human_input: input.stamp.human_input,
            body,
            words: item.words.clone(),
            choices,
            write_cells,
        })
    }
}

impl ArmadaEngine {
    #[cfg(test)]
    pub(crate) fn send_choice(&self, who: &CallerContext, attachment: impl Fn() -> u64, offer: &Offer, gesture: Gesture<'_>) -> Result<Receipt, &'static str> {
        self.send_choice_with(who, attachment, offer, gesture, |send| send())
    }

    pub(crate) fn send_choice_with(
        &self,
        who: &CallerContext,
        attachment: impl Fn() -> u64,
        offer: &Offer,
        gesture: Gesture<'_>,
        mut write: impl FnMut(&mut dyn FnMut() -> WriteResult) -> WriteResult,
    ) -> Result<Receipt, &'static str> {
        let key = (offer.project.clone(), offer.agent.clone());
        let writer = self.with_run(&key, |run| run.codex_send.clone());
        let _sender = writer.try_lock().map_err(|_| CHANGED)?;
        let sess = self.ptys.get(&key.0, &key.1).ok_or(GONE)?;
        let input = sess.input_screen().ok_or(GONE)?;
        if self.offer(who, &key.0, &key.1, attachment()).as_ref() != Some(offer)
            || sess.pty_id != offer.pty
            || input.stamp.human_input != offer.human_input
            || queued_contents(&input.text).as_ref() != Some(&offer.body)
        {
            return Err(CHANGED);
        }
        let (answer, row) = match gesture {
            Gesture::Pick(id) => {
                let n = offer.choices.iter().position(|v| v == id).ok_or(CHANGED)?;
                (offer.words.options[n].as_str(), Some(n))
            }
            Gesture::Write(s) if offer.write_cells.is_some() && !s.is_empty() && !s.contains(char::is_control) && s.trim() == s => (s, None),
            _ => return Err(UNCLEAR),
        };
        let reader = self
            .with_run(&key, |run| {
                let r = run.turn_record.as_ref()?.1.clone();
                let q = run.codex_question.as_mut()?;
                if q.id != offer.question || q.terminal != offer.pty || !q.available(&input) || run.codex_answering {
                    return None;
                }
                q.taken = true;
                run.codex_answering = true;
                Some(r)
            })
            .ok_or(CHANGED)?;
        let mut receipt = None;
        let mut attempted = false;
        let result = answer_queue(&sess, input, answer, Some(&offer.words), Selection::Explicit(row), |submit, send| {
            if attachment() != offer.attachment || !self.ptys.get(&key.0, &key.1).is_some_and(|pty| std::sync::Arc::ptr_eq(&sess, &pty)) {
                return Err(CHANGED);
            }
            let mut r = reader.lock().unwrap_or_else(|e| e.into_inner());
            if !r.quick_record_is_current()
                || r.question_batch() != Some(offer.revision.as_str())
                || !r.asked.current.as_ref().is_some_and(|i| i.turn == offer.turn && i.call == offer.call)
                || !self.with_run(&key, |run| {
                    run.codex_answering
                        && run.turn_record.as_ref().is_some_and(|(_, live)| std::sync::Arc::ptr_eq(live, &reader))
                        && run.codex_question.as_ref().is_some_and(|q| q.id == offer.question && q.terminal == offer.pty && q.taken)
                })
            {
                return Err(CHANGED);
            }
            // Serialize only the checked write with the watcher. Waiting
            // for the next redraw holds neither lock.
            // A channel can refuse before it asks the writer. Once
            // the writer starts, an error can mean a partial paste.
            let mut started = false;
            let result = write(&mut || {
                started = true;
                send()
            });
            attempted |= started;
            if let Err(error) = result {
                if attempted {
                    receipt = Some(r.asked.lost_write());
                }
                return Err(error);
            }
            if !started {
                return Err(CHANGED);
            }
            if submit {
                receipt = r.asked.sent(answer);
            }
            Ok(())
        });
        self.with_run(&key, |run| {
            if !std::sync::Arc::ptr_eq(&writer, &run.codex_send) {
                return;
            }
            run.codex_answering = false;
            if !attempted
                && let Some(q) = &mut run.codex_question
                && q.id == offer.question
            {
                q.taken = false;
            }
        });
        match receipt {
            Some(receipt) => Ok(receipt),
            None => Err(result.err().unwrap_or(CHANGED)),
        }
    }
}
