//! A Codex list can take its shortcut immediately. Return after that
//! shortcut would accept whatever Codex draws next.

use super::{ArmadaEngine, PersonsDialog, StoredAgent, codex_wait::key};
use crate::harness::CodexQuestion;
use olo_armada_proto::{AgentState, CliKind, new_id};
use olo_armada_pty::{InputScreen, PtySession};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// One budget for all the moves of an answer. A lost redraw leaves the
/// dialog open for the person at the terminal.
const CODEX_CHOICE_REDRAW: Duration = Duration::from_secs(2);
const CLIPPED: &str = "Codex needs you to scroll through the choice in the terminal before answering.";
const GONE: &str = "This question is no longer on screen. Someone may have answered it or the turn may have ended.";
const CHANGED: &str = "The Codex screen or its input changed. Check the choices in the agent's terminal.";
const UNCLEAR: &str = "Armada can't read a complete Codex list with one marked choice. Answer in the agent's terminal.";

/// Keep one ID while a queued question counts down, opens or folds.
/// The answer still has to match the editor on the current terminal.
#[derive(Clone, Debug)]
pub(super) struct Standing {
    terminal: String,
    id: String,
    contents: String,
    page: Option<Page>,
    detail: Option<CodexQuestion>,
    taken: bool,
    spent: Option<Page>,
    // A second look at the same page must not renew the claim after a
    // person typed. Codex may still be drawing the result of that key.
    human_input: u64,
}

impl Standing {
    fn available(&self, input: &InputScreen) -> bool {
        !self.taken && (self.page.is_none() || self.human_input == input.stamp.human_input)
    }

    // A redraw can hide the editor long enough for the watcher to
    // issue a new question ID. Keep the last spent page even across
    // an incomplete read. A new batch has its own ID.
    fn spent_page(self, human_input: u64) -> Option<Page> {
        if (self.taken || self.human_input != human_input)
            && let Some(page) = self.page
            && page.batch.is_some() && page.number != 0
        {
            return Some(page);
        }
        self.spent
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Page {
    number: usize,
    total: usize,
    batch: Option<String>,
}

// In a folded queue Shift+Left opens the first question. Once open,
// Codex prints the position only when more than one question remains.
fn position(asked: &olo_agent_screen::CodexQuestions, screen: &str) -> Option<usize> {
    if asked.open.is_none() || asked.waiting == 1 {
        return Some(1);
    }
    let (number, total) = editor(screen)?.lines().next()?.trim().split_once(" of ")?;
    let number = number.parse().ok()?;
    (total.parse() == Ok(asked.waiting) && (1..=asked.waiting).contains(&number)).then_some(number)
}

/// Look up from the foot to the first numbered choice and its own
/// title. Stop at the preceding block. An earlier turn can quote a
/// complete list, and its running time can change on every draw.
fn block(screen: &str) -> Option<&str> {
    let mut above = screen.trim_end();
    let mut found_first = false;
    let mut gap = 0;
    while !above.is_empty() {
        let (before, line) = above.rsplit_once('\n').unwrap_or(("", above));
        let text = line.trim();
        if !found_first {
            found_first = text.strip_prefix("› ").unwrap_or(text).starts_with("1. ");
        } else if text.is_empty() {
            gap += 1;
            if gap > 2 {
                return None;
            }
        } else {
            if title(text) {
                return Some(&screen[above.len() - line.len()..]);
            }
            if text.starts_with(['›', '•', '─']) || text.split_once(". ").is_some_and(|(n, _)| n.parse::<usize>().is_ok()) {
                return None;
            }
            gap = 0;
        }
        above = before;
    }
    None
}

fn title(text: &str) -> bool {
    matches!(text,
        "Skills" | "Select Model and Effort" | "TUI mode for next launch" | "Chat paused as a precaution"
        | "This conversation is archived" | "Choose an import source" | "Working directory · resume"
        | "Working directory · fork" | "Action required" | "Finish in Browser" | "Could not archive task"
        | "Implement this plan?" | "How was this?" | "Update Model Permissions" | "Usage limit resets"
        | "Usage" | "Plugins" | "Model providers" | "Voice settings" | "Notify when" | "Export conversation"
        | "Edit Shortcut" | "Turn on Daybreak for your next request?" | "Right-click paste" | "Effects"
        | "Select a status line provider" | "Select voice" | "Start preset from current settings" | "Subagents"
        | "Worktrees" | "Where should the forked conversation run?" | "Unable to complete action" | "Copy to clipboard"
    ) || text.starts_with("Field ") || text.starts_with("Worktree: ") || text.starts_with("Codex just got an upgrade.")
        || text.ends_with("needs your approval.")
        || ["Replace preset ", "Delete preset ", "Save preset "].iter().any(|s| text.starts_with(s) && text.ends_with('?'))
}

fn contents(screen: &str) -> String {
    screen.lines().map(|line| {
        let line = line.trim();
        line.strip_prefix("› ").unwrap_or(line)
    }).collect::<Vec<_>>().join("\n").trim().to_owned()
}

impl ArmadaEngine {
    pub(super) fn observe_codex_question(&self, sess: &PtySession, screen: &str, state: &mut AgentState, previous: &AgentState) {
        let (AgentState::WaitingQuestion(q) | AgentState::QueuedQuestion(q)) = state else { return };
        if q.dialog.is_some() {
            return;
        }
        let run_key = (sess.tree_id.clone(), sess.handle.clone());
        let queue = q.queued.then(|| olo_agent_screen::codex_questions(screen)).flatten();
        let mut detail = None;
        let mut page = None;
        let body = if let Some(asked) = &queue {
            let record = self.with_run(&run_key, |run| run.turn_record.as_ref().map(|(_, r)| r.clone()));
            let record = record.as_ref().map(|r| r.lock().unwrap_or_else(|e| e.into_inner()));
            let batch = record.as_ref().and_then(|r| r.question_batch()).map(str::to_owned);
            let number = position(asked, screen).unwrap_or(0);
            page = Some(Page { number, total: asked.waiting, batch });
            // Codex can print its question far above the active screen.
            // The rollout has the whole text. Never guess from a quote.
            detail = question_words(asked, screen).or_else(|| {
                let questions = record.as_ref()?.current_questions();
                if questions.len() != asked.waiting {
                    return None;
                }
                questions.get(number.checked_sub(1)?).cloned()
            });
            queued_contents(screen).unwrap_or_default()
        } else {
            let list = block(screen);
            q.options = list.map(crate::harness::extract_numbered_options).unwrap_or_default();
            list.map(contents).unwrap_or_default()
        };
        self.with_run(&run_key, |run| {
            if let Some(old) = &mut run.codex_question
                && let AgentState::WaitingQuestion(prev) | AgentState::QueuedQuestion(prev) = previous
                && prev.question_id == old.id
                && old.terminal == sess.pty_id
                && old.page == page
                && match &page {
                    Some(_) => old.detail.is_none() || detail.is_none() || old.detail == detail,
                    None => old.contents == body,
                }
            {
                q.question_id.clone_from(&old.id);
                q.raised_at = prev.raised_at;
                old.contents = body;
                if detail.is_some() {
                    old.detail.clone_from(&detail);
                } else {
                    detail.clone_from(&old.detail);
                }
                return;
            }
            q.question_id = new_id();
            let human_input = sess.human_input();
            let spent = run.codex_question.take().filter(|old| old.terminal == sess.pty_id).and_then(|old| old.spent_page(human_input));
            run.codex_question = Some(Standing {
                terminal: sess.pty_id.clone(),
                id: q.question_id.clone(),
                contents: body,
                taken: spent.is_some() && spent == page,
                spent,
                page,
                detail: detail.clone(),
                human_input,
            });
        });
        if let Some(asked) = queue {
            if let Some(words) = detail {
                q.prompt = words.title;
                q.options = words.options;
                if !q.options.is_empty() {
                    let named = q.options.iter().any(|s| s.eq_ignore_ascii_case("Other"));
                    q.options.push(if named { "Other (write an answer)" } else { "Other" }.into());
                }
            } else {
                q.prompt.push_str(" Question details are unavailable. Verify them in the agent's terminal.");
            }
            if let Some(seconds) = asked.seconds {
                q.prompt.push_str(&format!(" [Codex shows {seconds}s]"));
            }
        }
    }

    fn check_codex_keys(&self, ag: &StoredAgent) -> Result<(), &'static str> {
        // Earlier daemons kept no verdict. Check those runs against
        // today's settings too. A keymap removed since such a run
        // started goes unseen until its next start records the keys.
        if ag.lineage.started_with.as_ref().is_some_and(|start| start.codex_default_keys == Some(false) || start.entry_changed) {
            return Err("Armada couldn't verify the default Codex keys at startup or the entry changed. Answer in the agent's terminal.");
        }
        let home = self.store_of(&ag.manifest).codex;
        let account = crate::harness::CodexAccount::of(&home);
        if matches!(account, crate::harness::CodexAccount::Unreadable(_)) {
            return Err("Armada can't read Codex's settings. Answer in the agent's terminal, or fix the settings and restart the agent.");
        }
        if !crate::harness::codex_has_default_picker_keys(&ag.manifest, &home, Some(&account)) {
            return Err("Armada can't verify the default Codex keys for this run. Answer in the agent's terminal.");
        }
        Ok(())
    }

    pub(super) fn answer_codex(&self, ag: &StoredAgent, id: &str, answer: &str) -> Result<(), &'static str> {
        let m = &ag.manifest;
        let sess = self.ptys.get(&m.tree_id, &m.handle).ok_or("The Codex terminal closed. Check the current run.")?;
        self.check_codex_keys(ag)?;
        let input = sess.input_screen().ok_or(UNCLEAR)?;
        if PersonsDialog::on_screen(CliKind::Codex, &input.text).is_some() {
            return Err("Codex needs a person at the terminal. Answer there.");
        }
        let queued = matches!(ag.state, AgentState::QueuedQuestion(_));
        let body = if queued { queued_contents(&input.text).ok_or(GONE)? } else { contents(block(&input.text).ok_or(UNCLEAR)?) };
        let run_key = (m.tree_id.clone(), m.handle.clone());
        let (detail, batch) = self.with_run(&run_key, |run| {
            let Some(q) = &mut run.codex_question else {
                return Err("This run has no recorded question. Check the agent's terminal.");
            };
            if q.terminal != sess.pty_id {
                return Err("The agent has a new terminal. Check its current question there.");
            }
            if q.id != id {
                return Err("This question has ended. Read the current question in the agent's terminal.");
            }
            if q.contents != body || q.page.as_ref().is_some_and(|p| p.number == 0) {
                return Err("The Codex list changed. Check the choices in the agent's terminal.");
            }
            if !q.available(&input) || run.codex_answering {
                return Err(if q.taken || run.codex_answering { "Armada already took an answer to this question. Check the agent's terminal." } else { CHANGED });
            }
            q.taken = true;
            run.codex_answering = true;
            Ok((q.detail.clone(), q.page.as_ref().and_then(|p| p.batch.clone())))
        })?;
        let mut keep_claim = false;
        let result = if queued {
            // Opening the editor and pasting both wait for a redraw.
            // The watcher may have read a replacement in the meantime.
            let current = || {
                let Some(record) = self.with_run(&run_key, |run| {
                    let q = run.codex_question.as_ref()?;
                    (q.id == id && q.taken).then(|| run.turn_record.as_ref().map(|(_, r)| r.clone()))
                }) else {
                    return false;
                };
                let record = record.as_ref().map(|r| r.lock().unwrap_or_else(|e| e.into_inner()));
                match record {
                    Some(r) => r.question_read_complete() && r.question_batch() == batch.as_deref(),
                    None => batch.is_none(),
                }
            };
            answer_queue(&sess, input, answer.trim(), detail.as_ref(), Selection::Legacy, |submit, write| {
                if !current() {
                    return Err(CHANGED);
                }
                // The writer can lose its acknowledgement after sending
                // bytes. Opening the editor alone still lets the caller
                // correct a choice that did not match a row.
                let result = write();
                keep_claim |= submit || result.is_err();
                result
            })
        } else {
            choose(&sess, input, answer.trim())
        };
        self.with_run(&run_key, |run| {
            run.codex_answering = false;
            if result.is_err()
                && !keep_claim
                && let Some(q) = &mut run.codex_question
                && q.id == id
            {
                q.taken = false;
            }
        });
        result
    }
}

/// Start below messages listed above the question. The shared reader
/// checks the queue heading and the editor's own footer before this.
fn editor(screen: &str) -> Option<&str> {
    // The heading can itself occur in a queued message. Only a line
    // of its own at the left margin begins a queue.
    const HEAD: &str = "\n• Queued follow-up inputs\n";
    let mut below = screen.rsplit_once(HEAD).map(|(_, rest)| rest).or_else(|| screen.strip_prefix(&HEAD[1..]))?;
    while let Some((row, rest)) = below.split_once('\n') {
        if !row.trim().is_empty() && !row.starts_with("  ↳") && !row.starts_with("    ") {
            return Some(below.trim_end());
        }
        below = rest;
    }
    None
}

fn queued_contents(screen: &str) -> Option<String> {
    let asked = olo_agent_screen::codex_questions(screen)?;
    if asked.open.is_some() {
        Some(contents(editor(screen)?))
    } else {
        // The countdown beside the question count changes each second.
        Some(asked.describe())
    }
}

/// Codex wraps a suggestion under its first letter, seven columns
/// in for a single digit. Read the continuation as part of that
/// suggestion. Keep the editor itself intact for the redraw check.
fn choices(body: &str) -> String {
    body.replace("\n       ", " ")
}

/// The last numbered row is editable. Never report a person's draft
/// there as a suggestion. Only extend a title past its first paragraph
/// when a known first choice or an empty field marks the end.
fn question_words(asked: &olo_agent_screen::CodexQuestions, screen: &str) -> Option<CodexQuestion> {
    let mut title = asked.open.clone()?;
    let body = editor(screen)?;
    let mut options = Vec::new();
    let above = if body.lines().any(|l| l.starts_with("  › ")) {
        let rows = choices(body);
        let list = List::rows(&rows, true).ok()?;
        let (_, suggestions) = list.labels.split_last()?;
        options.extend(suggestions.iter().map(|s| (*s).to_owned()));
        body.split_once("\n\n  › 1. ").or_else(|| body.split_once("\n\n    1. "))
    } else {
        body.split_once("\n\n  Type your answer\n\n  enter submit")
    };
    if let Some((text, _)) = above {
        // A count such as "1 of 2" can precede the first paragraph.
        let mut lines = text.trim().lines();
        let first = lines.next()?;
        let counted = first.split_once(" of ").is_some_and(|(n, count)| n.parse::<usize>().is_ok() && count.parse() == Ok(asked.waiting));
        let words = if counted { text.trim().strip_prefix(first)? } else { text };
        title = words.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    Some(CodexQuestion { title, options })
}

#[cfg(test)]
#[path = "quick_answer.rs"]
pub(crate) mod quick_answer;

#[derive(Clone, Copy)]
enum Selection {
    Legacy,
    #[cfg(test)]
    Explicit(Option<usize>),
}

type WriteResult = Result<(), &'static str>;

fn answer_queue(
    sess: &PtySession,
    mut input: InputScreen,
    answer: &str,
    expected: Option<&CodexQuestion>,
    selection: Selection,
    mut checked: impl FnMut(bool, &dyn Fn() -> WriteResult) -> WriteResult,
) -> WriteResult {
    let asked = olo_agent_screen::codex_questions(&input.text).ok_or(CHANGED)?;
    let deadline = Instant::now() + CODEX_CHOICE_REDRAW;
    let (tx, events) = std::sync::mpsc::channel();
    sess.subscribe(tx);
    let redraw = |before: &InputScreen| {
        let left = deadline.checked_duration_since(Instant::now()).ok_or(CHANGED)?;
        events.recv_timeout(left).map_err(|_| "Codex didn't redraw its question. Check the agent's terminal.")?;
        let now = sess.input_screen().ok_or(CHANGED)?;
        if now.stamp.human_input != before.stamp.human_input {
            return Err(CHANGED);
        }
        Ok(now)
    };
    // The key can reach Codex without answering anything. For example,
    // Codex keeps a clipped choice open until someone has read it all.
    let submitted = |before: &InputScreen| {
        // Only the completed reply in the rollout confirms an explicit
        // answer. A redraw can precede that reply by a whole tool call.
        if !matches!(selection, Selection::Legacy) {
            return Ok(());
        }
        loop {
            let now = redraw(before).map_err(|_| "Armada couldn't confirm that Codex took the answer. Check the agent's terminal before trying again.")?;
            if let Some(next) = olo_agent_screen::codex_questions(&now.text) {
                if next.waiting == asked.waiting - 1 {
                    return Ok(());
                }
                if next.waiting != asked.waiting {
                    return Err(CHANGED);
                }
                if now.text.trim_end().ends_with(olo_agent_screen::CodexQuestions::CLIPPED) {
                    return Err(CLIPPED);
                }
            } else {
                // The PTY can split a redraw between the count and
                // its hint. A prompt from the transcript proves nothing.
                let tail = now.text.rsplit_once("• Queued follow-up inputs\n").map_or(now.text.as_str(), |(_, tail)| tail);
                if !tail.lines().any(|l| l.starts_with("  ? ")) && olo_agent_screen::at_prompt(olo_agent_screen::Agent::Codex, tail) {
                    return Ok(());
                }
            }
        }
    };
    if asked.open.is_none() {
        if !olo_agent_screen::field_empty(olo_agent_screen::Agent::Codex, &input.text) {
            return Err("Codex doesn't show an empty prompt. Leave the draft for the person at the terminal.");
        }
        if !matches!(asked.key.as_deref(), Some("shift+←" | "⇧←")) {
            return Err("Codex shows another key for its queue. Answer in the agent's terminal.");
        }
        let mut open = key("left", "");
        open.shift = true;
        checked(false, &|| sess.write_seen_key(&open, input.stamp).unwrap_or(false).then_some(()).ok_or(CHANGED))?;
        loop {
            let now = redraw(&input)?;
            let next = olo_agent_screen::codex_questions(&now.text).ok_or(GONE)?;
            if next.waiting != asked.waiting || position(&next, &now.text) != Some(1) {
                return Err(CHANGED);
            }
            if next.open.is_some() {
                input = now;
                break;
            }
        }
    }
    let open = olo_agent_screen::codex_questions(&input.text).ok_or(CHANGED)?;
    if expected.is_some() && question_words(&open, &input.text).as_ref() != expected {
        return Err("Codex now shows a different question or different choices. The editor is still open. Read the new question before answering.");
    }
    let body = editor(&input.text).ok_or(CHANGED)?;
    if body.ends_with(olo_agent_screen::CodexQuestions::CLIPPED) {
        return Err(CLIPPED);
    }
    #[cfg(test)]
    if matches!(selection, Selection::Explicit(_)) && !quick_answer::checked_footer(body) {
        return Err(UNCLEAR);
    }
    if !body.lines().rev().take(2).any(|line| line.trim_start().starts_with("enter submit")) {
        return Err(UNCLEAR);
    }
    let (row, start, expected) = if body.lines().any(|line| line.starts_with("  › ")) {
        let rows = choices(body);
        let list = List::rows(&rows, true)?;
        // Codex replaces Other with any draft when the cursor moves
        // away. Never paste or submit while a draft may be there.
        let other = list.labels.len() - 1;
        if !matches!(list.labels[other], "Other" | "Other (write an answer)") || list.marked == other {
            return Err("Codex doesn't show an empty Other field below the choices. Leave any draft for the person at the terminal.");
        }
        let target = match selection {
            Selection::Legacy => list.row(answer).ok(),
            #[cfg(test)]
            Selection::Explicit(row) => row,
        };
        if let Some(target) = target {
            if target == other || target >= 9 {
                return Err("Choose a numbered answer or give the text you want to send.");
            }
            let digit = (target + 1).to_string();
            checked(true, &|| press(sess, &input, &digit, &digit))?;
            return submitted(&input);
        }
        if matches!(selection, Selection::Legacy) && (answer.bytes().all(|b| b.is_ascii_digit()) || list.labels.contains(&answer)) {
            return Err(UNCLEAR);
        }
        // A bracketed paste selects Other and moves the mark there.
        // Check both rows on the redraw before sending Return.
        let prefix = format!("  › {}. ", other + 1);
        let placeholder = format!("    {}. {}", other + 1, list.labels[other]);
        let marked = format!("  › {}. ", list.marked + 1);
        // Use the row in this editor even when the transcript quotes it.
        let above = input.text.trim_end().strip_suffix(body).ok_or(UNCLEAR)?;
        let row = above.lines().count() + body.lines().position(|l| l == placeholder).ok_or(UNCLEAR)?;
        if !body.lines().any(|l| l.starts_with(&marked)) {
            return Err(UNCLEAR);
        }
        let expected = body.replace(&marked, &marked.replacen('›', " ", 1)).replace(&placeholder, &format!("{prefix}{answer}"));
        (row, prefix.chars().count(), expected)
    } else {
        const FIELD: &str = "  Type your answer";
        let Some((2, row)) = input.cursor else { return Err(UNCLEAR) };
        if input.text.lines().nth(usize::from(row)) != Some(FIELD) || !body.contains("\n\n  Type your answer\n\n  enter submit") {
            return Err("Codex doesn't show an empty text field for this answer. Answer in the agent's terminal.");
        }
        (usize::from(row), 2, body.replace(FIELD, &format!("  {answer}")))
    };
    if !sess.input_modes().2 || answer.is_empty() || answer.chars().any(char::is_control) {
        return Err("Armada needs a single line of text and bracketed paste to answer Codex.");
    }
    // Codex 0.177.1 leaves two cells on each side. A full line puts
    // the cursor on another row. Its editor measures each grapheme
    // and counts the two halfwidth kana marks as a cell each.
    let cells = answer.graphemes(true).map(UnicodeWidthStr::width).sum::<usize>() + answer.matches(['\u{ff9e}', '\u{ff9f}']).count();
    if start + cells >= usize::from(input.cols.saturating_sub(2)) || answer.contains(['\u{2028}', '\u{2029}']) {
        return Err("This answer won't fit on one line in Codex. Ask a person to answer in the agent's terminal.");
    }
    const DRAFT: &str = "Armada couldn't verify the answer. Check the agent's terminal for an unsent draft before trying again.";
    checked(false, &|| sess.paste_seen(answer, input.stamp).map_err(|_| DRAFT)?.then_some(()).ok_or(CHANGED))?;
    loop {
        let now = redraw(&input).map_err(|_| DRAFT)?;
        let current = editor(&now.text).ok_or(DRAFT)?;
        if current == body {
            continue;
        }
        if current != expected
            || !matches!(now.cursor, Some((x, y)) if usize::from(y) == row && usize::from(x) == start + cells)
            || olo_agent_screen::codex_questions(&now.text).as_ref() != Some(&open)
        {
            return Err(DRAFT);
        }
        checked(true, &|| press(sess, &now, "enter", "")).map_err(|_| DRAFT)?;
        return submitted(&now);
    }
}

struct List<'a> {
    labels: Vec<&'a str>,
    marked: usize,
    confirm: bool,
}

impl<'a> List<'a> {
    fn read(screen: &'a str) -> Result<Self, &'static str> {
        Self::rows(block(screen).ok_or(UNCLEAR)?, false)
    }

    fn rows(screen: &'a str, queued: bool) -> Result<Self, &'static str> {
        let mut labels = Vec::new();
        let mut mark = None;
        let mut footer = "";
        let mut header = "";
        for line in screen.lines().map(str::trim).filter(|s| !s.is_empty()) {
            footer = line;
            let selected = line.strip_prefix("› ");
            let row = selected.unwrap_or(line);
            if let Some((number, text)) = row.split_once(". ")
                && let Ok(n) = number.parse::<usize>()
            {
                if n != labels.len() + 1 || text.trim().is_empty() {
                    return Err(UNCLEAR);
                }
                if selected.is_some() && mark.replace(labels.len()).is_some() {
                    return Err(UNCLEAR);
                }
                labels.push(text.trim());
            } else if selected.is_some() || line == "↓" || line == "↑" {
                return Err(UNCLEAR);
            } else if labels.is_empty() && header.is_empty() {
                header = line;
            }
        }
        let marked = mark.ok_or(UNCLEAR)?;
        // Codex 0.177.1. A new footer leaves the list for a person.
        // Search and text editors can take the same digits as input.
        let standard = queued || matches!(footer,
            "enter select · esc back" | "enter open · esc back" | "enter toggle · esc back"
            | "enter details · esc back" | "enter details · space set default · esc back"
            | "tab / ↑ ↓ move · enter select · esc close"
            | "enter continue · esc use session · ⌃c quit" | "enter continue · esc cancel"
            | "enter/esc confirm · ⌃c quit" | "Press enter to confirm or esc to cancel")
            || (header.starts_with("Field ") && footer.starts_with("enter to submit | "))
            || (header == "Plugins" && footer == "esc close");
        if !standard || header.is_empty() {
            return Err(UNCLEAR);
        }
        let confirm = header == "TUI mode for next launch" || header == "Chat paused as a precaution"
            || labels.iter().any(|s| s.starts_with("Delete") || s.starts_with("Replace preset ") || s.starts_with("Save preset "));
        Ok(Self { labels, marked, confirm })
    }

    fn row(&self, answer: &str) -> Result<usize, &'static str> {
        let mut found = self.labels.iter().enumerate().filter(|(i, text)| {
            answer == (i + 1).to_string() || answer == **text || text.split_once("  ").is_some_and(|(label, _)| label == answer)
        });
        if let Some((at, _)) = found.next() && found.next().is_none() {
            return Ok(at);
        }
        Err("That answer doesn't name one visible Codex choice. Give its printed number or answer in the terminal.")
    }
}

fn press(sess: &PtySession, input: &InputScreen, name: &str, text: &str) -> Result<(), &'static str> {
    match sess.write_seen_key(&key(name, text), input.stamp) {
        Ok(true) => Ok(()),
        Ok(false) => Err(CHANGED),
        Err(_) => Err("The Codex terminal didn't take the key. Check the current screen."),
    }
}

fn choose(sess: &PtySession, input: InputScreen, answer: &str) -> Result<(), &'static str> {
    let list = List::read(&input.text)?;
    let target = list.row(answer)?;
    if !list.confirm && target < 9 {
        let digit = (target + 1).to_string();
        return press(sess, &input, &digit, &digit);
    }
    confirm(sess, input, target, block, |text| Ok(List::read(text)?.marked))
}

fn confirm(sess: &PtySession, mut input: InputScreen, target: usize, area: fn(&str) -> Option<&str>, mark: impl Fn(&str) -> Result<usize, &'static str>) -> Result<(), &'static str> {
    let mut at = mark(&input.text)?;
    let body = contents(area(&input.text).ok_or(UNCLEAR)?);
    let deadline = Instant::now() + CODEX_CHOICE_REDRAW;
    let (tx, events) = std::sync::mpsc::channel();
    sess.subscribe(tx);
    while at != target {
        let down = at < target;
        press(sess, &input, if down { "down" } else { "up" }, "")?;
        let next = if down { at + 1 } else { at - 1 };
        loop {
            let left = deadline.checked_duration_since(Instant::now()).ok_or(CHANGED)?;
            events.recv_timeout(left).map_err(|_| "Codex didn't show the next selection. Check the mark in the terminal.")?;
            let now = sess.input_screen().ok_or(CHANGED)?;
            if now.stamp.human_input != input.stamp.human_input || contents(area(&now.text).ok_or(CHANGED)?) != body {
                return Err(CHANGED);
            }
            let marked = mark(&now.text)?;
            if marked == next {
                at = next;
                input = now;
                break;
            }
            if marked != at {
                return Err(CHANGED);
            }
        }
    }
    press(sess, &input, "enter", "")
}

impl ArmadaEngine {
    /// Manual approval, Auto Approve and a matching allow rule all press
    /// the same key. A hook can supply a command, never a shortcut.
    pub(super) fn press_approval(&self, ag: &StoredAgent, sess: &PtySession, asked: &olo_armada_proto::ApprovalBox, choice: usize) -> Result<(), &'static str> {
        if ag.manifest.cli != CliKind::Codex {
            return sess.write_input(format!("{choice}\r").into_bytes()).map_err(|_| "The terminal didn't take the answer.");
        }
        self.check_codex_keys(ag)?;
        let input = sess.input_screen().ok_or(UNCLEAR)?;
        if PersonsDialog::on_screen(CliKind::Codex, &input.text).is_some() {
            return Err("Codex needs a person at the terminal. Answer there.");
        }
        let prompt = olo_agent_screen::parse_approval(olo_agent_screen::Agent::Codex, &input.text).ok_or(CHANGED)?;
        if asked.screen_key != format!("{:016x}", prompt.key) {
            return Err(CHANGED);
        }
        if prompt.choices.len() != asked.choices.len()
            || prompt.choices.iter().zip(&asked.choices).any(|(live, saved)| live.number.map(|n| n as usize) != Some(saved.index) || live.label != saved.label)
            || prompt.choices.iter().filter(|c| c.selected).count() != 1
            || !(1..=9).contains(&choice)
            || prompt.choices.iter().filter(|c| c.number.map(|n| n as usize) == Some(choice)).count() != 1
        {
            return Err("Codex doesn't show an unambiguous shortcut for this approval. Answer in the terminal.");
        }
        let run_key = (sess.tree_id.clone(), sess.handle.clone());
        if !self.with_run(&run_key, |run| {
            if run.codex_approval.as_ref() == Some(&asked.approval_id) {
                return false;
            }
            run.codex_approval = Some(asked.approval_id.clone());
            true
        }) {
            return Err("Armada already sent an answer to this Codex box. Check the terminal.");
        }
        let digit = choice.to_string();
        let result = press(sess, &input, &digit, &digit);
        if result.is_err() {
            self.with_run(&run_key, |run| {
                if run.codex_approval.as_ref() == Some(&asked.approval_id) {
                    run.codex_approval = None;
                }
            });
        }
        result
    }
}

// Codex binds Up, Down and Return itself on the trust screen. Its 1
// only highlights Trust and its 2 quits without waiting for Return.
pub(super) fn confirm_trust(sess: &PtySession, asked: &olo_armada_proto::ApprovalBox, at: usize) -> Result<(), &'static str> {
    let input = sess.input_screen().ok_or(UNCLEAR)?;
    confirm(sess, input, at, |text| Some(text), |text| {
        let trust = olo_agent_screen::parse_folder_trust_for(olo_agent_screen::Agent::Codex, text).ok_or(CHANGED)?;
        if crate::harness::trust_box(&trust, text).command != asked.command {
            return Err(CHANGED);
        }
        crate::harness::choices_shown(asked, text).ok_or(UNCLEAR)
    })
}
