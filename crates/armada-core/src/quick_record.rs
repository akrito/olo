//! The question in a live Codex rollout and the reply Codex recorded.
//! The watcher feeds these from the same read as steer acknowledgements.
use super::{CodexQuestion, TurnRecord};
use serde_json::Value;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub turn: String,
    pub call: String,
    pub words: CodexQuestion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Pending,
    Confirmed,
    Uncertain,
}

#[derive(Clone, Debug)]
pub(crate) struct Receipt(Arc<OnceLock<Status>>);

impl Receipt {
    pub fn status(&self) -> Status {
        self.0.get().copied().unwrap_or(Status::Pending)
    }

    fn settle(&self, status: Status) {
        let _ = self.0.set(status);
    }
}

#[derive(Debug)]
struct Sent {
    item: Item,
    answer: [u8; 32],
    receipt: Receipt,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Questions {
    requested: Option<Item>,
    pub current: Option<Item>,
    pending: Option<Arc<Sent>>,
    ambiguous: bool,
    needs_input: bool,
    seen: Vec<String>,
}

const ASK: &str = "request_user_input_async";

fn single(raw: &Value) -> Option<CodexQuestion> {
    let [q] = raw.as_array()?.as_slice() else { return None };
    let words: CodexQuestion = serde_json::from_value(q.clone()).ok()?;
    if q.as_object()?.len() != 2 || !(1..=8).contains(&words.options.len()) {
        return None;
    }
    // The 0.177.4 editor silently removes a label over 512 bytes.
    // Never assign its shortcut to the row below.
    if words.options.iter().enumerate().any(|(i, s)| words.options[..i].contains(s))
        || std::iter::once(&words.title).chain(&words.options).any(|s| s.is_empty() || s.len() > 512 || s.contains(char::is_control) || s.split_whitespace().collect::<Vec<_>>().join(" ") != *s)
    {
        return None;
    }
    Some(words)
}

// An upgrade transfers the turn and byte offset only. Once the last
// reader goes away, no later reader can vouch for this submission.
impl Drop for Sent {
    fn drop(&mut self) {
        self.receipt.settle(Status::Uncertain);
    }
}

impl Sent {
    // A steer or a reply to another question can precede ours. Once
    // Codex records a different answer to this occurrence, no later
    // message can prove what our write did.
    fn result(&self, turn: &str, text: &str) -> Option<Status> {
        let body = text.strip_prefix("<send_user_message_question_reply>\n")?.strip_suffix("\n</send_user_message_question_reply>")?;
        let [reply] = serde_json::from_str::<[Value; 1]>(body).ok()?;
        let (tool, call, index) = serde_json::from_str::<(String, String, usize)>(reply["questionItemId"].as_str()?).ok()?;
        if turn != self.item.turn || tool != ASK || call != self.item.call || index != 0 {
            return None;
        }
        let same = reply["question"] == self.item.words.title && reply["answer"].as_str().is_some_and(|s| TurnRecord::input_id(s) == self.answer && s.trim() == s);
        Some(if same { Status::Confirmed } else { Status::Uncertain })
    }
}

impl Questions {
    pub fn watching(&self) -> bool {
        self.current.is_some() || self.pending.is_some()
    }

    pub fn invalidate(&mut self) {
        self.ambiguous = true;
        self.retire();
    }

    // An append can change ctime before the file grows. A rewrite
    // looks the same. Retire the old call in either case and keep
    // its ID. An incomplete request still rules out the whole turn.
    pub fn changed_in_place(&mut self) {
        self.ambiguous |= self.requested.is_some();
        self.needs_input = true;
        self.retire();
    }

    fn retire(&mut self) {
        self.current = None;
        self.requested = None;
        if let Some(sent) = self.pending.take() {
            sent.receipt.settle(Status::Uncertain);
        }
    }

    pub fn request(&mut self, turn: &str, p: &Value) {
        if p["type"] != "function_call" || p["name"] != ASK {
            return;
        }
        if self.ambiguous
            || self.needs_input
            || self.current.is_some()
            || self.requested.is_some()
            || self.pending.is_some()
            || self.seen.len() >= 32
            || self.seen.iter().any(|old| p["call_id"] == *old)
        {
            self.invalidate();
            return;
        }
        if turn.is_empty() || p["namespace"] != "functions" || p["status"] != "completed" || p["internal_chat_message_metadata_passthrough"]["turn_id"] != turn {
            return;
        }
        self.requested = (|| {
            let args: Value = serde_json::from_str(p["arguments"].as_str()?).ok()?;
            let call = p["call_id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256)?;
            Some(Item { turn: turn.into(), call: call.into(), words: single(&args["questions"])? })
        })();
    }

    pub fn completed(&mut self, p: &Value) {
        let item = &p["item"];
        if self.ambiguous {
            return;
        }
        if let Some(asked) = self.requested.take()
            && p["type"] == "item_completed"
            && p["turn_id"] == asked.turn
            && item["type"] == "AgentMessage"
            && item["delivery"] == "async"
            && item["id"] == asked.call
            && single(&item["questions"]).as_ref() == Some(&asked.words)
        {
            self.seen.push(asked.call.clone());
            self.current = Some(asked);
        } else {
            self.invalidate();
        }
    }

    pub fn message(&mut self, turn: &str, text: &str) {
        // A late reply to an earlier question cannot start a new exchange.
        if self.needs_input && !text.trim().is_empty() && !text.contains("send_user_message_question_reply") {
            self.needs_input = false;
        }
        self.current = None;
        self.requested = None;
        if let Some(sent) = &self.pending
            && let Some(status) = sent.result(turn, text)
        {
            sent.receipt.settle(status);
            self.pending = None;
        }
    }

    pub fn lost_write(&mut self) -> Receipt {
        self.current = None;
        Receipt(Arc::new(OnceLock::from(Status::Uncertain)))
    }

    pub fn sent(&mut self, answer: &str) -> Option<Receipt> {
        let item = self.current.take()?;
        let receipt = Receipt(Arc::default());
        self.pending = Some(Arc::new(Sent { item, answer: TurnRecord::input_id(answer), receipt: receipt.clone() }));
        Some(receipt)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    file: (u64, u64),
    len: u64,
    changed: (i64, i64),
}

impl Stamp {
    pub fn of(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self { file: (m.dev(), m.ino()), len: m.len(), changed: (m.ctime(), m.ctime_nsec()) }
    }

    pub fn same_file_and_size(&self, next: &Self) -> bool {
        self.file == next.file && self.len == next.len
    }

    pub fn can_append(&self, next: &Self) -> bool {
        self == next || (self.file == next.file && self.len < next.len)
    }
}
