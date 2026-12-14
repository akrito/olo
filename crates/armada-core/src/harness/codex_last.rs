//! A Codex prompt can return before the answer reaches the rollout.
//! Keep the pending screen end with the reader for this run and file.
//! A later append can then correct it without a second read or a timer.

use super::{AgentState, ExtractedMessage, TurnRecord, extract_assistant_text_from_json, truncate_chars};
use olo_agent_screen::{Agent, at_prompt, field_span};
use serde_json::Value;
use std::time::{Duration, Instant};

pub(super) enum Line {
    Start([u8; 32]),
    Input,
    Final(FinalPhase),
    Abort,
    Progress(String, Message),
    Answer(String, Option<Message>),
    Complete(String, Option<String>),
}

// Codex can put the phase on the completed item alone. Its response
// follows, sometimes in the next read. As in handoff, compare the IDs
// when both are present and the words otherwise.
#[derive(Clone, Copy, Debug)]
pub(super) struct Message {
    id: Option<[u8; 32]>,
    text: [u8; 32],
}

impl Message {
    fn of(item: &Value, text: &str) -> Self {
        let id = item["id"].as_str().filter(|id| !id.is_empty()).map(TurnRecord::input_id);
        let text = if text.len() > olo_armada_proto::WORDS_MAX { TurnRecord::input_id(&truncate_chars(text.trim(), olo_armada_proto::WORDS_MAX)) } else { TurnRecord::input_id(text) };
        Self { id, text }
    }

    fn matches(self, other: Self) -> bool {
        match (self.id, other.id) {
            (Some(a), Some(b)) => a == b,
            _ => self.text == other.text,
        }
    }

    fn echoes(self, text: &str) -> bool {
        self.text == TurnRecord::input_id(text)
    }
}

// An event can confirm the phase of a response or completion. Only
// those records supply words, so keep just the turn and message hashes.
#[derive(Clone, Copy, Debug)]
pub(super) struct FinalPhase {
    turn: [u8; 32],
    message: Message,
}

impl FinalPhase {
    fn read(payload: &Value, item: &Value, text: &str) -> Option<Line> {
        let turn = payload["turn_id"].as_str().filter(|id| !id.trim().is_empty())?;
        if text.trim().is_empty() || (text.len() > olo_armada_proto::WORDS_MAX && text.chars().count() > olo_armada_proto::WORDS_MAX) {
            return None;
        }
        let ordinary = |row: &Value| row.get("role").is_none_or(|role| role == "assistant") && row["delivery"] != "async" && row["questions"].is_null();
        if !ordinary(payload) || !ordinary(item) {
            return None;
        }
        Some(Line::Final(Self { turn: TurnRecord::input_id(turn), message: Message::of(item, text) }))
    }

    fn for_turn(self, turn: &str) -> bool {
        self.turn == TurnRecord::input_id(turn)
    }

    fn confirms(self, reply: Message) -> bool {
        self.message.text == reply.text && self.message.matches(reply)
    }
}

fn progress(item: &Value, text: String) -> Line {
    let key = Message::of(item, &text);
    Line::Progress(text, key)
}

fn words(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| truncate_chars(text, olo_armada_proto::WORDS_MAX))
}

// Codex puts the event and turn before an oversized body. Close
// the payload just before the unfinished field and let serde check
// the nesting and quoting. A UserMessage has one more object, item.
pub(super) fn envelope(head: &[u8]) -> Option<Value> {
    let mut prefix = head[..head.len().min(512)].to_vec();
    while let Some(comma) = prefix.iter().rposition(|&c| c == b',') {
        prefix.truncate(comma);
        prefix.extend_from_slice(b"}}");
        if let Ok(entry) = serde_json::from_slice(&prefix) {
            return Some(entry);
        }
        prefix.push(b'}');
        if let Ok(entry) = serde_json::from_slice(&prefix) {
            return Some(entry);
        }
    }
    None
}

pub(super) fn foreign(entry: &Value, current: &str) -> bool {
    let p = &entry["payload"];
    !current.is_empty() && entry["type"] == "event_msg" && p["type"].as_str().is_some_and(|kind| kind != "task_started") && p["turn_id"].as_str().is_some_and(|id| !id.is_empty() && id != current)
}

// The backwards search at exit and the incremental reader need the
// same boundaries. Older Codex messages have no phase.
pub(super) fn line(entry: &Value, prefix: bool) -> Option<Line> {
    let p = &entry["payload"];
    match entry["type"].as_str()? {
        "event_msg" => match p["type"].as_str()? {
            "task_started" => Some(Line::Start(TurnRecord::input_id(p["turn_id"].as_str().unwrap_or_default()))),
            "user_message" => Some(Line::Input),
            "item_completed" if p["item"]["type"] == "UserMessage" => Some(Line::Input),
            "item_completed" if p["item"]["type"] == "AgentMessage" => {
                let item = &p["item"];
                if prefix {
                    return Some(progress(&Value::Null, String::new()));
                }
                if item["phase"] == "final_answer" {
                    let [part] = item["content"].as_array()?.as_slice() else { return None };
                    if part["type"] != "Text" || item["id"].as_str()?.trim().is_empty() {
                        return None;
                    }
                    return FinalPhase::read(p, item, part["text"].as_str()?);
                }
                if item["phase"].is_null() {
                    return None;
                }
                let text = item["content"].as_array().into_iter().flatten().filter(|part| part["type"] == "Text").filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n");
                Some(progress(item, text))
            }
            "turn_aborted" => Some(Line::Abort),
            "task_complete" => {
                let said = if prefix { None } else { p["last_agent_message"].as_str().and_then(words) };
                Some(Line::Complete(p["turn_id"].as_str().unwrap_or_default().to_owned(), said))
            }
            "agent_message" if prefix => Some(progress(&Value::Null, String::new())),
            "agent_message" if p["phase"] == "final_answer" => FinalPhase::read(p, p, p["message"].as_str()?),
            "agent_message" if !p["phase"].is_null() => Some(progress(p, p["message"].as_str().unwrap_or_default().to_owned())),
            _ => None,
        },
        "response_item" if p["role"] == "user" => Some(Line::Input),
        "response_item" if p["role"] == "assistant" && prefix => Some(progress(&Value::Null, String::new())),
        "response_item" if p["role"] == "assistant" => {
            let (text, done) = extract_assistant_text_from_json(entry).unwrap_or_default();
            if !done || (!p["phase"].is_null() && p["phase"] != "final_answer") || p["delivery"] == "async" {
                return Some(progress(p, text));
            }
            words(&text).map(|answer| Line::Answer(answer, p["phase"].is_null().then(|| Message::of(p, &text))))
        }
        _ => None,
    }
}

// Read backwards only as far as the response and, if its phase
// is missing, the item that can supply it. An explicit final settles
// the question immediately. Never cross a previous end or an input.
#[derive(Default)]
pub(super) struct Tail {
    pub turn: Option<String>,
    completed: Option<String>,
    legacy: Option<(String, Message)>,
    phase_turn: Option<[u8; 32]>,
    check_start: bool,
}

impl Tail {
    pub fn take(&mut self, line: Line) -> bool {
        // Without a completion, only the start can confirm which
        // turn the final phase belongs to. Look for it only when
        // the response would otherwise repeat progress. The user
        // row can follow the start. Past that row we can check the
        // task ID, but never take words from before the input.
        if self.check_start {
            match line {
                Line::Start(turn) => self.check_start = self.phase_turn != Some(turn),
                Line::Abort | Line::Complete(..) => {}
                _ => return false,
            }
            return true;
        }
        match line {
            Line::Complete(turn, text) if self.turn.is_none() && self.legacy.is_none() => {
                self.turn = Some(turn);
                self.completed = text;
                return false;
            }
            Line::Answer(text, Some(key)) if self.legacy.is_none() => {
                self.legacy = Some((text, key));
                return false;
            }
            Line::Answer(text, None) if self.legacy.is_none() => {
                self.completed.get_or_insert(text);
            }
            Line::Final(phase) => {
                let matches = match &self.legacy {
                    Some((_, reply)) => phase.confirms(*reply),
                    None => self.completed.as_ref().is_some_and(|text| phase.message.echoes(text)),
                };
                if matches {
                    if let Some(turn) = &self.turn {
                        return phase.for_turn(turn);
                    }
                    self.phase_turn = Some(phase.turn);
                }
                return false;
            }
            Line::Progress(_, key) if self.legacy.as_ref().is_none_or(|(_, reply)| key.matches(*reply)) => {
                if self.phase_turn.is_some() {
                    self.check_start = true;
                    return false;
                }
                self.legacy = None;
                self.completed = self.completed.take().filter(|text| !key.echoes(text));
            }
            _ => {}
        }
        true
    }

    pub fn words(self) -> Option<String> {
        if self.check_start {
            return None;
        }
        self.completed.or_else(|| self.legacy.map(|(text, _)| text))
    }
}

#[derive(Clone, Debug, Default)]
enum End {
    #[default]
    Open,
    Holding(Instant),
    Screen,
    Answered,
    Cancelled,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Last {
    answer: Option<String>,
    progress: Option<Message>,
    final_phase: Option<FinalPhase>,
    exclude: String,
    uncertain: bool,
    end: End,
    // A local request can get ahead of its user row. A new screen
    // reply is still possible while the old record catches up.
    needs_input: bool,
    input: (u64, u64),
}

pub(crate) enum Decision {
    Wait,
    End(Option<ExtractedMessage>),
    Correct(String),
    None,
}

impl Last {
    // Older progress can still be the last bullet on screen. Keep
    // those comparisons bounded even during a long run of updates.
    fn exclude(&mut self, text: &str) {
        if text.is_empty() || self.exclude.len() + text.len() >= olo_armada_proto::WORDS_MAX {
            self.uncertain = true;
        } else {
            self.exclude.extend(text.chars().filter(|c| !c.is_whitespace()));
            self.exclude.push('\0');
        }
    }

    // Only take a separate response above the composer. A progress
    // bullet can wrap differently from the original text.
    fn screen_words(&self, bottom: &str, previous: Option<&str>) -> Option<ExtractedMessage> {
        if self.uncertain {
            return None;
        }
        let (field, _) = field_span(Agent::Codex, bottom)?;
        let lines: Vec<_> = bottom.lines().take(field).map(str::trim).collect();
        let start = lines.iter().rposition(|s| s.starts_with("• "))?;
        let mut reply = lines[start].trim_start_matches("• ").to_owned();
        for row in &lines[start + 1..] {
            if row.starts_with(['─', '›', '»', '■']) || row.starts_with("Worked for ") {
                break;
            }
            reply.push('\n');
            reply.push_str(row);
        }
        let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let visible = compact(&reply);
        let overlaps = |old: &str| !old.is_empty() && (old.contains(&visible) || visible.contains(old));
        if visible.is_empty() || self.exclude.split('\0').any(overlaps) || previous.is_some_and(|s| overlaps(&compact(s))) {
            return None;
        }
        Some(ExtractedMessage { text: truncate_chars(reply.trim(), 2048), is_final_turn: true, from_record: false })
    }
}

impl TurnRecord {
    pub(super) fn boundary(&mut self, interrupted: bool) {
        let last = &mut self.last;
        if let Some(old) = self.ended.take().and_then(|(_, words)| words).or_else(|| last.answer.take()) {
            last.exclude(&old);
        }
        last.answer = None;
        last.progress = None;
        last.final_phase = None;
        last.end = End::Open;
        last.needs_input = interrupted;
    }

    pub(super) fn observe(&mut self, line: Line) {
        match line {
            Line::Start(_) | Line::Input => {
                // In older records the only evidence of a new turn
                // can be the input. Both completions have an empty ID.
                if self.told.as_deref() == Some("") {
                    self.told = None;
                }
                if matches!(self.last.end, End::Answered | End::Screen | End::Cancelled) {
                    self.last.exclude.clear();
                    self.last.uncertain = false;
                }
                self.boundary(false);
            }
            Line::Abort => {
                self.boundary(true);
                self.last.end = End::Cancelled;
            }
            Line::Final(phase) => self.last.final_phase = Some(phase),
            Line::Progress(text, key) => {
                self.last.answer = None;
                self.last.final_phase = None;
                // A clipped row has no words. Keep the last known
                // progress so a completion cannot echo it as a reply.
                if !text.is_empty() {
                    self.last.progress = Some(key);
                }
                self.last.exclude(&text);
            }
            Line::Answer(text, legacy) => {
                let paired = self.last.progress.zip(legacy).is_some_and(|(item, reply)| item.matches(reply));
                self.last.final_phase = self.last.final_phase.filter(|phase| legacy.is_some_and(|reply| phase.confirms(reply)));
                let confirmed = self.last.final_phase.is_some_and(|phase| self.under_way.as_deref().is_some_and(|turn| phase.for_turn(turn)));
                if (paired && !confirmed) || (self.last.needs_input && !self.under_way_now()) {
                    self.last.exclude(&text);
                } else {
                    self.last.progress = None;
                    self.last.answer = Some(text);
                }
            }
            Line::Complete(turn, said) => {
                // An append can change ctime before the file grows.
                // Keep new words after a gap only if the completion
                // names the task that was already open.
                if self.last.needs_input {
                    if turn.is_empty() || !self.begun_seen || self.under_way.as_ref() != Some(&turn) {
                        self.boundary(true);
                        if let Some(text) = said {
                            self.last.exclude(&text);
                        }
                        return;
                    }
                    self.last.needs_input = false;
                }
                if self.ended.as_ref().is_some_and(|(old, _)| *old != turn) {
                    self.boundary(false);
                }
                let phase = self.last.final_phase.take().filter(|phase| phase.for_turn(&turn));
                let answer = said.filter(|text| !self.last.progress.is_some_and(|key| key.echoes(text)) || phase.is_some_and(|p| p.message.echoes(text)));
                self.ended = Some((turn, answer));
            }
        }
    }

    pub(crate) fn codex_input(&mut self, input: (u64, u64)) {
        if self.last.input != input {
            self.boundary(self.last.needs_input || (!self.under_way_now() && !matches!(self.last.end, End::Open)));
            self.last.input = input;
        }
    }

    pub(crate) fn codex_exit(&mut self, input: (u64, u64)) -> Option<ExtractedMessage> {
        self.codex_input(input);
        self.read_on();
        if self.last.needs_input || self.catching_up || self.passing {
            return None;
        }
        let text = self.ended.take().and_then(|(_, words)| words).or_else(|| self.last.answer.take())?;
        Some(ExtractedMessage { text, is_final_turn: true, from_record: true })
    }

    pub(crate) fn codex_end(&mut self, prev: &AgentState, next: &AgentState, bottom: &str, previous: Option<&str>, now: Instant, wait: Duration) -> Decision {
        if !matches!(next, AgentState::Idle) {
            if matches!(self.last.end, End::Holding(_)) && matches!(next, AgentState::Working) {
                self.last.end = End::Open;
            } else if matches!(self.last.end, End::Screen | End::Answered | End::Holding(_)) {
                self.boundary(self.last.needs_input || !matches!(next, AgentState::Working));
            }
            return Decision::None;
        }
        if self.catching_up() || self.under_way_now() {
            return Decision::None;
        }

        let completion = self.untold_end();
        let working = matches!(prev, AgentState::Working);
        let last = &mut self.last;
        if matches!(last.end, End::Cancelled) {
            last.end = End::Open;
            return if working { Decision::End(None) } else { Decision::None };
        }
        if !working && completion.is_none() && matches!(last.end, End::Open) {
            return Decision::None;
        }
        let completed = completion.is_some();
        if matches!(last.end, End::Answered) {
            return Decision::None;
        }
        let answer = completion.flatten().or_else(|| last.answer.clone());
        if matches!(last.end, End::Screen) {
            if let Some(text) = answer {
                last.end = End::Answered;
                return Decision::Correct(text);
            }
            return Decision::None;
        }
        if let Some(text) = answer {
            last.end = End::Answered;
            return Decision::End(Some(ExtractedMessage { text, is_final_turn: true, from_record: true }));
        }
        if !completed && self.file_id.is_some() && !self.missing {
            if !at_prompt(Agent::Codex, bottom) {
                last.end = End::Open;
                return Decision::Wait;
            }
            let End::Holding(since) = last.end else {
                last.end = End::Holding(now);
                return Decision::Wait;
            };
            if now.saturating_duration_since(since) < wait {
                return Decision::Wait;
            }
        }
        last.end = End::Screen;
        Decision::End(last.screen_words(bottom, previous))
    }
}
