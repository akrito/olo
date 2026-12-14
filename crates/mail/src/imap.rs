//! The rest of IMAP (RFC 9051, and 3501 where servers are older), for
//! Mail: every mailbox and its special use (RFC 6154), a mailbox opened
//! with its UIDVALIDITY and next UID, messages fetched by UID with their
//! flags, dates and sizes (and Gmail's thread and message ids, its
//! X-GM-EXT-1, where it has them), flags set and cleared, messages moved
//! (MOVE, RFC 6851; else COPY, flagged deleted and expunged), copied and
//! appended (with UIDPLUS's new UIDs, RFC 4315, where it says them), and
//! IDLE that wakes for any change to the mailbox open: a message come,
//! gone, or its flags changed.

use std::{
    io::Write as _,
    time::{Duration, Instant},
};

use crate::{PATIENCE, Session, Untagged, mailbox_name, timed_out, utf7};

/// A mailbox as LIST says it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listed {
    /// Its name as the server writes it (for opening it).
    pub name: String,
    /// What separates its name's levels ("/", "."), if it has levels.
    pub delimiter: Option<char>,
    /// What the server says of it (`\\Sent`, `\\HasNoChildren`).
    pub flags: Vec<String>,
}

/// Messages moved or copied: each UID and the one it has where it went
/// (where the server says, COPYUID), and that mailbox's UIDVALIDITY
/// (0: not said).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Moved {
    pub map: Vec<(u32, u32)>,
    pub validity: u32,
}

/// A mailbox opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Opened {
    pub exists: u32,
    /// Its UIDs hold while this does (RFC 9051 2.3.1.1): another, and
    /// every UID kept of it means nothing. 0: the server didn't say.
    pub validity: u32,
    pub uid_next: u32,
    /// A message's flags changed, or one went, told while it was opened
    /// (the mailbox open before's news: looked at again before waiting).
    pub news: bool,
}

/// What a FETCH said of one message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fetched {
    pub seq: u32,
    pub uid: u32,
    pub flags: Option<Vec<String>>,
    /// When it came to the mailbox (Unix seconds).
    pub internal: Option<u64>,
    pub size: Option<u32>,
    /// Selected header bytes (`BODY[HEADER...]`).
    pub header: Option<Vec<u8>>,
    /// Its bytes (as much as was asked for).
    pub body: Option<Vec<u8>>,
    /// Gmail's: its conversation, and the message wherever it's labelled.
    pub thread: Option<u64>,
    pub gm_id: Option<u64>,
}

/// The most lines a command's go-ahead or answer is waited through
/// (each other news): past them, or [`crate::PATIENCE`] three times over,
/// the server's not one to go on with.
const MOST_LINES: usize = 100_000;

/// UIDs as a set ("3:5,9"), each once, in order.
pub fn set_of(uids: &[u32]) -> String {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end + 1 {
            i += 1;
            end = sorted[i];
        }
        out.push(if end == start { start.to_string() } else { format!("{start}:{end}") });
        i += 1;
    }
    out.join(",")
}

/// A set's numbers ("3:5,9"; `*` none), at most `most` of them: more,
/// None (a server's set is no bigger than the UIDs sent to it; ranges
/// spread out, a short line made a vector of millions: Astra's review).
pub fn numbers_of(set: &str, most: usize) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for part in set.split(',') {
        let (a, b) = part.split_once(':').unwrap_or((part, part));
        let (Ok(a), Ok(b)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) else { return None };
        let (low, high) = (a.min(b), a.max(b));
        if (high - low) as usize >= most.saturating_sub(out.len()) {
            return None;
        }
        out.extend(low..=high);
    }
    Some(out)
}

/// The UIDVALIDITY a COPYUID or an APPENDUID says the mailbox they went
/// to has (its UIDs hold while it does).
pub fn copied_validity(text: &str) -> Option<u32> {
    let up = text.to_ascii_uppercase();
    let at = up.find("[COPYUID ").map(|a| a + 9).or_else(|| up.find("[APPENDUID ").map(|a| a + 11))?;
    text[at..].split_whitespace().next()?.parse().ok()
}

/// What COPYUID says (in an OK's brackets): each UID copied, and the
/// UID it has where it went; nothing where its two sets don't match, or
/// say more than the `sent` UIDs.
pub fn copied_uids(text: &str, sent: usize) -> Vec<(u32, u32)> {
    let Some(at) = text.to_ascii_uppercase().find("[COPYUID ") else { return Vec::new() };
    let inner = &text[at + 9..];
    let inner = &inner[..inner.find(']').unwrap_or(inner.len())];
    let mut words = inner.split_whitespace();
    let (_, from, to) = (words.next(), words.next().unwrap_or_default(), words.next().unwrap_or_default());
    match (numbers_of(from, sent), numbers_of(to, sent)) {
        (Some(from), Some(to)) if from.len() == to.len() => from.into_iter().zip(to).collect(),
        _ => Vec::new(),
    }
}

/// A tokenized FETCH's value.
enum Value {
    Atom(String),
    List(String),
    Quoted(String),
    Literal,
}

/// The items of one FETCH, read from its text (the literals' bytes are
/// in `Untagged::literals`, in order).
struct Items<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Items<'a> {
    fn skip(&mut self) {
        while self.i < self.s.len() && self.s[self.i] == b' ' {
            self.i += 1;
        }
    }

    /// The next item's name (`BODY[HEADER.FIELDS (FROM)]<0>` whole), or
    /// None at the list's end.
    fn key(&mut self) -> Option<String> {
        self.skip();
        if self.i >= self.s.len() || self.s[self.i] == b')' {
            return None;
        }
        let start = self.i;
        let mut depth = 0i32;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'[' => depth += 1,
                b']' => depth -= 1,
                b' ' | b'(' if depth == 0 => break,
                b')' if depth == 0 => break,
                _ => {}
            }
            self.i += 1;
        }
        Some(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
    }

    fn value(&mut self) -> Option<Value> {
        self.skip();
        let c = *self.s.get(self.i)?;
        match c {
            b'(' => {
                let start = self.i + 1;
                let (mut depth, mut quoted, mut escaped) = (0i32, false, false);
                while self.i < self.s.len() {
                    let b = self.s[self.i];
                    if quoted {
                        match b {
                            _ if escaped => escaped = false,
                            b'\\' => escaped = true,
                            b'"' => quoted = false,
                            _ => {}
                        }
                    } else {
                        match b {
                            b'"' => quoted = true,
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    self.i += 1;
                                    return Some(Value::List(String::from_utf8_lossy(&self.s[start..self.i - 1]).into_owned()));
                                }
                            }
                            _ => {}
                        }
                    }
                    self.i += 1;
                }
                Some(Value::List(String::from_utf8_lossy(&self.s[start..]).into_owned()))
            }
            b'"' => {
                self.i += 1;
                let mut out = Vec::new();
                let mut escaped = false;
                while self.i < self.s.len() {
                    let b = self.s[self.i];
                    self.i += 1;
                    match b {
                        _ if escaped => {
                            out.push(b);
                            escaped = false;
                        }
                        b'\\' => escaped = true,
                        b'"' => break,
                        _ => out.push(b),
                    }
                }
                Some(Value::Quoted(String::from_utf8_lossy(&out).into_owned()))
            }
            b'{' => {
                while self.i < self.s.len() && self.s[self.i] != b'}' {
                    self.i += 1;
                }
                self.i += 1;
                Some(Value::Literal)
            }
            _ => {
                let start = self.i;
                while self.i < self.s.len() && !matches!(self.s[self.i], b' ' | b')') {
                    self.i += 1;
                }
                Some(Value::Atom(String::from_utf8_lossy(&self.s[start..self.i]).into_owned()))
            }
        }
    }
}

/// One FETCH response, read.
fn fetched(u: &Untagged, summary: bool) -> Option<Fetched> {
    let rest = u.text.strip_prefix("* ")?;
    let (seq, rest) = rest.split_once(' ')?;
    let seq: u32 = seq.parse().ok()?;
    let rest = rest.get(..6).filter(|w| w.eq_ignore_ascii_case("FETCH ")).map(|_| &rest[6..])?;
    let inner = rest.trim_start().strip_prefix('(')?;
    let mut items = Items { s: inner.as_bytes(), i: 0 };
    let mut f = Fetched { seq, ..Fetched::default() };
    let mut literals = u.literals.iter();
    while let Some(key) = items.key() {
        let Some(value) = items.value() else { break };
        let key = key.to_ascii_uppercase();
        let text = match &value {
            Value::Atom(a) => a.clone(),
            Value::List(l) => l.clone(),
            Value::Quoted(q) => q.clone(),
            Value::Literal => String::new(),
        };
        match (key.as_str(), value) {
            ("UID", _) => f.uid = text.parse().unwrap_or(0),
            ("FLAGS", _) => f.flags = Some(text.split_whitespace().map(str::to_owned).collect()),
            ("INTERNALDATE", _) => f.internal = crate::internal_date(&format!("INTERNALDATE \"{text}\"")),
            ("RFC822.SIZE", _) => f.size = text.parse().ok(),
            ("X-GM-THRID", _) => f.thread = text.parse().ok(),
            ("X-GM-MSGID", _) => f.gm_id = text.parse().ok(),
            (k, value) => {
                let bytes = match value {
                    Value::Literal => literals.next().cloned(),
                    Value::Quoted(q) => Some(q.into_bytes()),
                    _ => continue,
                };
                // A partial FETCH echoes only the origin. Some servers
                // omit zero. A later slice cannot start a preview.
                match k.strip_suffix("<0>").unwrap_or(k) {
                    "BODY[HEADER]" => f.header = bytes,
                    name if name.starts_with("BODY[HEADER.FIELDS (") && name.ends_with(")]") => f.header = bytes,
                    "BODY[TEXT]" if summary => f.body = bytes,
                    "BODY[]" | "RFC822" | "BINARY[]" if !summary => f.body = bytes,
                    _ => {}
                }
            }
        }
    }
    Some(f)
}

/// How much of each message body a list's summary reads: enough for its
/// first words and attachment indicators.
pub const SUMMARY_BYTES: usize = 12 * 1024;

// One extra byte distinguishes an exact fit from a cut field.
const HEADER_BYTES: usize = 256 * 1024;
const HEADER_READ: usize = HEADER_BYTES + 1;
const TEXT_READ: usize = SUMMARY_BYTES + 1;

/// How much of a summary literal to keep if the server ignores our
/// count. The last section name precedes the literal length.
pub(super) fn summary_limit(line: &str) -> usize {
    let section = line.rsplit_once('[').map_or("", |(_, s)| s);
    if section.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("TEXT]")) { TEXT_READ } else { HEADER_READ }
}

/// A continuation at the cut belongs to the preceding field. A field
/// is complete once the first byte of the following line says so.
fn complete_fields(header: &[u8]) -> usize {
    header[..HEADER_READ].windows(2).rposition(|pair| pair[0] == b'\n' && !matches!(pair[1], b' ' | b'\t')).map_or(0, |i| i + 1)
}

fn summary_items_for(gmail: bool) -> String {
    let fields = crate::mime::summary_header_fields();
    let gmail = if gmail { " X-GM-THRID X-GM-MSGID" } else { "" };
    format!("UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS ({fields})]<0.{HEADER_READ}> BODY.PEEK[TEXT]<0.{TEXT_READ}>{gmail}")
}

impl Session {
    /// It says it can do `what` (CAPABILITY's word: "MOVE", "UIDPLUS").
    pub fn can(&self, what: &str) -> bool {
        self.caps.iter().any(|c| c.eq_ignore_ascii_case(what))
    }

    /// Asked nothing (NOOP): whether the connection still answers.
    pub fn noop(&mut self) -> Result<(), String> {
        self.command("NOOP").map(|_| ())
    }

    /// Every mailbox (but those that can't be opened), as LIST says them.
    pub fn list_all(&mut self) -> Result<Vec<Listed>, String> {
        let listed = self.command("LIST \"\" \"*\"")?;
        let mut out = Vec::new();
        for l in listed {
            let Some(rest) = l.text.strip_prefix("* LIST (") else { continue };
            let Some((flags, rest)) = rest.split_once(')') else { continue };
            let flags: Vec<String> = flags.split_whitespace().map(str::to_owned).collect();
            if flags.iter().any(|f| f.eq_ignore_ascii_case("\\Noselect") || f.eq_ignore_ascii_case("\\NonExistent")) {
                continue;
            }
            let rest = rest.trim_start();
            // (`"/" "Name"`, `NIL Name`, `"." {5}` and the name a literal.)
            let (delimiter, after) = if let Some(r) = rest.strip_prefix('"') {
                let mut chars = r.chars();
                let mut d = chars.next();
                if d == Some('\\') {
                    d = chars.next();
                }
                (d, r.split_once('"').map_or("", |(_, r)| r))
            } else {
                (None, rest.split_once(' ').map_or("", |(_, r)| r))
            };
            let after = after.trim();
            // (As a person reads it: modified UTF-7 undone, and done again
            // in each command that names it.)
            let name = utf7::decode(&if let Some(raw) = l.literals.first() {
                String::from_utf8_lossy(raw).into_owned()
            } else if let Some(q) = after.strip_prefix('"') {
                q.strip_suffix('"').unwrap_or(q).replace("\\\"", "\"").replace("\\\\", "\\")
            } else {
                after.to_owned()
            });
            if !name.is_empty() {
                out.push(Listed { name, delimiter, flags });
            }
        }
        Ok(out)
    }

    /// Open `mailbox` (read only, `EXAMINE`: nothing in it changes; else
    /// `SELECT`, for changing what's in it).
    pub fn open_box(&mut self, mailbox: &str, read_only: bool) -> Result<Opened, String> {
        let verb = if read_only { "EXAMINE" } else { "SELECT" };
        let answers = self.command(&format!("{verb} {}", mailbox_name(mailbox)))?;
        let exists = answers.iter().find_map(|a| a.text.strip_prefix("* ").and_then(|r| r.strip_suffix(" EXISTS")).and_then(|n| n.trim().parse().ok())).unwrap_or(0);
        let validity = answers.iter().find_map(|a| crate::bracket_number(&a.text, "UIDVALIDITY")).unwrap_or(0);
        let uid_next = answers.iter().find_map(|a| crate::bracket_number(&a.text, "UIDNEXT")).unwrap_or(0);
        let news = answers.iter().any(|a| a.text.starts_with("* ") && (a.text.ends_with(" EXPUNGE") || a.text.contains(" FETCH (")));
        (self.exists, self.uid_next) = (exists, uid_next);
        self.selected = Some((mailbox.to_owned(), validity));
        Ok(Opened { exists, validity, uid_next, news })
    }

    /// Whether `mailbox` is the one open.
    pub fn is_open(&self, mailbox: &str) -> bool {
        self.selected.as_ref().is_some_and(|(name, _)| name.eq_ignore_ascii_case(mailbox))
    }

    /// The mailbox open asked nothing (NOOP): whether the server told of a
    /// change in it meanwhile (a message come or gone, a flag changed),
    /// and its numbers as they stand. What opening it again wouldn't tell
    /// of: a fresh EXAMINE says how many there are, not which flags
    /// changed before it (Astra's and Neon's reviews).
    pub fn noop_news(&mut self) -> Result<Opened, String> {
        let Some((_, validity)) = self.selected.clone() else { return Err("no mailbox is open".into()) };
        let before = (self.exists, self.uid_next);
        let answers = self.command("NOOP")?;
        let news =
            answers.iter().any(|a| a.text.starts_with("* ") && (a.text.ends_with(" EXISTS") || a.text.ends_with(" EXPUNGE") || a.text.contains(" FETCH ("))) || before != (self.exists, self.uid_next);
        Ok(Opened { exists: self.exists, validity, uid_next: self.uid_next, news })
    }

    /// FETCH `items` of `set` (by UID, else by place in the mailbox).
    pub fn fetch_items(&mut self, by_uid: bool, set: &str, items: &str) -> Result<Vec<Fetched>, String> {
        if set.is_empty() {
            return Ok(Vec::new());
        }
        let summary = items.contains("BODY.PEEK[HEADER.FIELDS");
        let verb = if by_uid { "UID FETCH" } else { "FETCH" };
        let (answers, _) = self.read_command(&format!("{verb} {set} ({items})"), summary)?;
        // (A server may tell of a message's flags changing, unasked, in
        // the middle of what was asked: two rows of one UID, one of its
        // flags alone. Merged, not the first kept: a flags row first, a
        // whole read found nothing and a summary was kept blank: Astra's
        // review.)
        let mut out: Vec<Fetched> = Vec::new();
        for f in answers.iter().filter_map(|u| fetched(u, summary)).filter(|f| f.uid > 0) {
            match out.iter_mut().find(|o| o.uid == f.uid) {
                Some(o) => {
                    o.flags = f.flags.or(o.flags.take());
                    o.internal = o.internal.or(f.internal);
                    o.size = o.size.or(f.size);
                    o.header = o.header.take().or(f.header);
                    o.body = o.body.take().or(f.body);
                    o.thread = o.thread.or(f.thread);
                    o.gm_id = o.gm_id.or(f.gm_id);
                }
                None => out.push(f),
            }
        }
        // Keep a UID whose header did not arrive so sync can retry it.
        // TEXT alone may start with words that look like headers.
        if summary {
            for row in &mut out {
                match &mut row.header {
                    None => row.body = None,
                    Some(head) if head.len() > HEADER_BYTES => {
                        head.truncate(complete_fields(head));
                        // The cut may have hidden the MIME type or encoding.
                        row.body = None;
                    }
                    Some(_) => {
                        if let Some(body) = &mut row.body {
                            body.truncate(TEXT_READ);
                        }
                    }
                }
            }
        }
        out.sort_by_key(|f| f.uid);
        Ok(out)
    }

    fn summary_items(&self) -> String {
        summary_items_for(self.can("X-GM-EXT-1"))
    }

    /// Messages `uids` of the mailbox open, as a summary reads them.
    pub fn summaries(&mut self, uids: &str) -> Result<Vec<Fetched>, String> {
        let items = self.summary_items();
        self.fetch_items(true, uids, &items)
    }

    /// The newest `n` messages of the mailbox open (by their place: the
    /// last `n`), as a summary reads them.
    pub fn newest(&mut self, exists: u32, n: u32) -> Result<Vec<Fetched>, String> {
        if exists == 0 || n == 0 {
            return Ok(Vec::new());
        }
        let items = self.summary_items();
        self.fetch_items(false, &format!("{}:{exists}", exists.saturating_sub(n - 1).max(1)), &items)
    }

    /// Messages `first` to `last` of the mailbox open (by their places),
    /// as a summary reads them: what's missing at the older end of what's
    /// kept.
    pub fn older(&mut self, first: u32, last: u32) -> Result<Vec<Fetched>, String> {
        if first == 0 || last < first {
            return Ok(Vec::new());
        }
        let items = self.summary_items();
        self.fetch_items(false, &format!("{first}:{last}"), &items)
    }

    /// The flags of the messages with UIDs from `low` to `high`: what
    /// isn't among them is gone.
    pub fn flags_between(&mut self, low: u32, high: u32) -> Result<Vec<(u32, Vec<String>)>, String> {
        if low == 0 || high < low {
            return Ok(Vec::new());
        }
        Ok(self.fetch_items(true, &format!("{low}:{high}"), "UID FLAGS")?.into_iter().filter(|f| (low..=high).contains(&f.uid)).map(|f| (f.uid, f.flags.unwrap_or_default())).collect())
    }

    /// Message `uid` of the mailbox open, whole (not marked as read).
    pub fn whole(&mut self, uid: u32) -> Result<Vec<u8>, String> {
        self.fetch_items(true, &uid.to_string(), "UID BODY.PEEK[]")?.into_iter().find(|f| f.uid == uid).and_then(|f| f.body).ok_or_else(|| "the message isn’t there any more".to_owned())
    }

    /// Flags `flags` set on messages `uids` of the mailbox open (or, not
    /// `add`, cleared).
    pub fn store_flags(&mut self, uids: &[u32], add: bool, flags: &[&str]) -> Result<(), String> {
        if uids.is_empty() {
            return Ok(());
        }
        self.command(&format!("UID STORE {} {}FLAGS.SILENT ({})", set_of(uids), if add { '+' } else { '-' }, flags.join(" "))).map(|_| ())
    }

    /// Messages `uids` of the mailbox open moved (or, not `moving`,
    /// copied) to `to`: each UID and the one it has there, where the
    /// server says (UIDPLUS).
    pub fn transfer(&mut self, uids: &[u32], to: &str, moving: bool) -> Result<Moved, String> {
        if uids.is_empty() {
            return Ok(Moved::default());
        }
        let set = set_of(uids);
        let sent = uids.len();
        let said = |answers: &[Untagged], ok: &str| {
            let mut map = copied_uids(ok, sent);
            let mut validity = copied_validity(ok);
            for a in answers {
                map.extend(copied_uids(&a.text, sent.saturating_sub(map.len())));
                validity = validity.or_else(|| copied_validity(&a.text));
            }
            Moved { map, validity: validity.unwrap_or(0) }
        };
        if moving && self.can("MOVE") {
            let (answers, ok) = self.command_said(&format!("UID MOVE {set} {}", mailbox_name(to)))?;
            return Ok(said(&answers, &ok));
        }
        let (answers, ok) = self.command_said(&format!("UID COPY {set} {}", mailbox_name(to)))?;
        let moved = said(&answers, &ok);
        if moving {
            self.store_flags(uids, true, &["\\Deleted"])?;
            // (Only these gone, where the server can: else they stay,
            // flagged deleted (a sync leaves them out), for the server or
            // another program to take away. EXPUNGE alone would take
            // whatever else another program had flagged so.)
            if self.can("UIDPLUS") {
                self.expunge(uids)?;
            }
        }
        Ok(moved)
    }

    /// Messages `uids` of the mailbox open, flagged deleted, gone: only
    /// those (UID EXPUNGE, UIDPLUS). A server without it can't take only
    /// these (EXPUNGE takes every message flagged deleted, another
    /// program's too): Err, nothing taken. None asked, nothing done.
    pub fn expunge(&mut self, uids: &[u32]) -> Result<(), String> {
        if uids.is_empty() {
            return Ok(());
        }
        if self.can("UIDPLUS") {
            return self.command(&format!("UID EXPUNGE {}", set_of(uids))).map(|_| ());
        }
        Err("this server can’t delete only these messages (it has no UIDPLUS); they’re marked deleted".into())
    }

    /// A tagged command's go-ahead (`+`) waited for: the untagged lines
    /// before it (a message come meanwhile) passed over, counted (true:
    /// one said the mailbox changed). Err: the server answered the
    /// command instead (its words), or the connection's lost.
    fn go_ahead(&mut self, tag: &str) -> Result<bool, String> {
        let lost = |e: std::io::Error| format!("the server stopped answering ({e})");
        let mut news = false;
        let until = Instant::now() + crate::PATIENCE * 3;
        for _ in 0..MOST_LINES {
            if Instant::now() > until {
                break;
            }
            let l = self.line().map_err(lost)?;
            if l.starts_with('+') {
                return Ok(news);
            }
            if let Some(rest) = l.strip_prefix(&format!("{tag} ")) {
                return Err(rest.trim().to_owned());
            }
            if l.starts_with("* BYE") {
                return Err("the server ended the connection".into());
            }
            let t = l.trim_end();
            if let Some(n) = t.strip_prefix("* ").and_then(|r| r.strip_suffix(" EXISTS")).and_then(|n| n.trim().parse().ok()) {
                self.exists = n;
            }
            news |= t.starts_with("* ") && (t.ends_with(" EXISTS") || t.ends_with(" EXPUNGE") || t.contains(" FETCH ("));
        }
        // (Talking of other things for ever, it's not a server to go on
        // with: the connection let go of.)
        self.broken = true;
        Err("the server didn’t answer in time".into())
    }

    /// `raw` put in `mailbox` with `flags` (a draft, a message sent): the
    /// mailbox's UIDVALIDITY and its UID there, where the server says
    /// (APPENDUID).
    pub fn append(&mut self, mailbox: &str, flags: &[&str], raw: &[u8]) -> Result<Option<(u32, u32)>, String> {
        self.tag += 1;
        let tag = format!("o{}", self.tag);
        self.send(&format!("{tag} APPEND {} ({}) {{{}}}", mailbox_name(mailbox), flags.join(" "), raw.len()))?;
        let lost = |e: std::io::Error| format!("the server stopped answering ({e})");
        // (A message come to the mailbox open may be told before the
        // go-ahead: taken as the go-ahead, the message's bytes were never
        // sent and the connection was left waiting for them.)
        self.go_ahead(&tag)?;
        let stream = self.stream.get_mut();
        stream.write_all(raw).map_err(|e| format!("couldn’t write to the server ({e})"))?;
        stream.write_all(b"\r\n").map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;
        let until = Instant::now() + crate::PATIENCE * 3;
        for _ in 0..MOST_LINES {
            if Instant::now() > until {
                break;
            }
            let line = self.line().map_err(lost)?;
            if let Some(rest) = line.strip_prefix(&format!("{tag} ")) {
                let rest = rest.trim_end();
                if !rest.starts_with("OK") {
                    return Err(rest.to_owned());
                }
                // ([APPENDUID validity uid])
                let up = rest.to_ascii_uppercase();
                let uid = up.find("[APPENDUID ").and_then(|at| rest[at + 11..].split_whitespace().nth(1)).and_then(|u| u.trim_end_matches(']').parse().ok());
                return Ok(uid.map(|uid| (copied_validity(rest).unwrap_or(0), uid)));
            }
        }
        self.broken = true;
        Err("the server didn’t say whether it took the message in time: it may have; look before saving again".into())
    }

    /// Wait for the mailbox open to change, until `until`: true when
    /// the server says something did (a message came or went, or its
    /// flags changed), false when the time is up. A server without IDLE
    /// is asked every minute.
    pub fn changes(&mut self, until: Instant) -> Result<bool, String> {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let news = |l: &str| {
            let l = l.trim_end();
            l.starts_with("* ") && (l.ends_with(" EXISTS") || l.ends_with(" EXPUNGE") || l.contains(" FETCH ("))
        };
        if !self.idle {
            let pause = left.min(Duration::from_secs(60));
            self.socket.set_read_timeout(Some(pause)).map_err(|e| e.to_string())?;
            let r = self.line();
            self.socket.set_read_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
            return match r {
                Err(e) if timed_out(&e) => {
                    let before = (self.exists, self.uid_next);
                    let answers = self.command("NOOP")?;
                    Ok(answers.iter().any(|a| news(&a.text)) || before != (self.exists, self.uid_next))
                }
                Err(e) => Err(e.to_string()),
                Ok(l) => Ok(news(&l)),
            };
        }
        self.tag += 1;
        let tag = format!("o{}", self.tag);
        self.send(&format!("{tag} IDLE"))?;
        // (Untagged news can come before the go-ahead: then IDLE's ended
        // at once, the news told. Taken as a refusal, the next command
        // went to a server still idling, waiting for DONE.)
        let mut came = match self.go_ahead(&tag) {
            Ok(news) => news,
            // (Out of step (past the bound, or too long), or lost: said,
            // the session let go of. Taken as IDLE refused, the stream out
            // of step was used on: Astra's and Neon's reviews.)
            Err(e) if self.broken || e.contains("stopped answering") || e.contains("ended the connection") => return Err(e),
            // (IDLE refused, the server's own answer: asked every minute
            // from now on.)
            Err(_) => {
                self.idle = false;
                return Ok(true);
            }
        };
        loop {
            if came {
                break;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            // (A server ends an IDLE left 30 minutes: it's renewed before.)
            self.socket.set_read_timeout(Some(left.min(Duration::from_secs(25 * 60)))).map_err(|e| e.to_string())?;
            match self.line() {
                Ok(l) if news(&l) => {
                    came = true;
                    break;
                }
                Ok(l) if l.starts_with("* BYE") => return Err("the server ended the connection".into()),
                Ok(_) => {}
                Err(e) if timed_out(&e) => break,
                Err(e) => return Err(e.to_string()),
            }
        }
        self.socket.set_read_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
        self.send("DONE")?;
        // (Its end waited for as a command's is, no longer, no further:
        // talking of other things for ever, it held the watch for good:
        // Astra's and Neon's reviews.)
        let until = Instant::now() + crate::PATIENCE * 3;
        for _ in 0..MOST_LINES {
            if Instant::now() > until {
                break;
            }
            let l = self.line().map_err(|e| e.to_string())?;
            if l.starts_with(&format!("{tag} ")) {
                return Ok(came);
            }
            came |= news(&l);
        }
        self.broken = true;
        Err("the server didn’t answer in time".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets() {
        assert_eq!(set_of(&[9, 3, 4, 5, 3, 12, 11]), "3:5,9,11:12");
        assert_eq!(set_of(&[]), "");
        assert_eq!(numbers_of("3:5,9", 4), Some(vec![3, 4, 5, 9]));
        assert_eq!(numbers_of("3:5,9", 3), None);
        assert_eq!(copied_uids("o5 OK [COPYUID 1234 4:5,8 101:103] Done", 3), [(4, 101), (5, 102), (8, 103)]);
        assert_eq!(copied_uids("* OK [copyuid 7 3 9]", 1), [(3, 9)]);
        assert!(copied_uids("o5 OK Done", 1).is_empty());
        // (More than was sent, or sets that don't match: nothing made of
        // them, not a range spread out to millions.)
        assert!(copied_uids("o5 OK [COPYUID 1 1:4000000000 1:4000000000] Done", 1).is_empty());
        assert!(copied_uids("o5 OK [COPYUID 1 1:2 7] Done", 2).is_empty());
    }

    /// A FETCH's items read: numbers, flags, a quoted date, a literal's
    /// bytes, Gmail's ids, and a header's name with spaces in brackets.
    #[test]
    fn a_fetch_read() {
        let u = Untagged {
            text: "* 12 FETCH (UID 345 FLAGS (\\Seen \\Flagged $Forwarded) INTERNALDATE \"17-Nov-2026 13:45:02 +0000\" RFC822.SIZE 2345 X-GM-THRID 1784 X-GM-MSGID 99 BODY[HEADER.FIELDS (FROM SUBJECT)]<0> {12} BODY[]<0> {5})".into(),
            literals: vec![b"From: a\r\n\r\n".to_vec(), b"hello".to_vec()],
        };
        let f = fetched(&u, false).unwrap();
        assert_eq!((f.seq, f.uid, f.size, f.thread, f.gm_id), (12, 345, Some(2345), Some(1784), Some(99)));
        assert_eq!(f.flags.unwrap(), ["\\Seen", "\\Flagged", "$Forwarded"]);
        assert_eq!(f.internal, Some(1_794_923_102));
        assert_eq!(f.header.as_deref(), Some(&b"From: a\r\n\r\n"[..]));
        assert_eq!(f.body.as_deref(), Some(&b"hello"[..]));
        let nil_body = Untagged { text: "* 2 FETCH (UID 42 BODY[HEADER.FIELDS (FROM SUBJECT)] {11} BODY[TEXT]<0> NIL)".into(), literals: vec![b"From: a\r\n\r\n".to_vec()] };
        let f = fetched(&nil_body, true).unwrap();
        assert_eq!(f.uid, 42);
        assert_eq!(f.header.as_deref(), Some(&b"From: a\r\n\r\n"[..]));
        assert_eq!(f.body, None);
        let quoted = Untagged { text: "* 4 FETCH (UID 43 BODY[HEADER.FIELDS (FROM)] \"From: b\" BODY[TEXT]<0> \"hi\")".into(), literals: vec![] };
        let f = fetched(&quoted, true).unwrap();
        assert_eq!(f.header.as_deref(), Some(&b"From: b"[..]));
        assert_eq!(f.body.as_deref(), Some(&b"hi"[..]));
        let plain_items = summary_items_for(false);
        assert!(plain_items.contains("BODY.PEEK[HEADER.FIELDS ("));
        assert!(plain_items.contains(&format!(")]<0.{HEADER_READ}>")));
        assert!(plain_items.contains(&format!("BODY.PEEK[TEXT]<0.{TEXT_READ}>")));
        assert!(!plain_items.contains("X-GM-THRID"));
        for &h in crate::mime::Header::ALL {
            assert!(plain_items.contains(h.wire_name()), "missing {} in {plain_items}", h.wire_name());
        }
        let gmail_items = summary_items_for(true);
        assert!(gmail_items.contains("X-GM-THRID X-GM-MSGID"));
        let flags_only = Untagged { text: "* 3 FETCH (FLAGS () UID 7)".into(), literals: vec![] };
        let f = fetched(&flags_only, true).unwrap();
        assert_eq!((f.uid, f.flags), (7, Some(vec![])));
        assert!(fetched(&Untagged { text: "* 3 EXISTS".into(), literals: vec![] }, true).is_none());
    }

    #[test]
    fn nil_header_and_reordered_body_items() {
        let nil_header = Untagged { text: "* 5 FETCH (UID 50 BODY[HEADER.FIELDS (FROM SUBJECT)] NIL BODY[TEXT]<0> {5})".into(), literals: vec![b"hello".to_vec()] };
        let f = fetched(&nil_header, true).unwrap();
        assert_eq!(f.header, None);
        assert_eq!(f.body.as_deref(), Some(&b"hello"[..]));

        let reordered = Untagged { text: "* 6 FETCH (UID 51 BODY[TEXT]<0> {5} BODY[HEADER.FIELDS (FROM SUBJECT)] {11})".into(), literals: vec![b"hello".to_vec(), b"From: a\r\n\r\n".to_vec()] };
        let f = fetched(&reordered, true).unwrap();
        assert_eq!(f.header.as_deref(), Some(&b"From: a\r\n\r\n"[..]));
        assert_eq!(f.body.as_deref(), Some(&b"hello"[..]));
    }

    // Send the replies as bytes. The server's own FETCH parser only
    // sends complete answers, in the order Mail asked for them.
    fn summary_reply(reply: &'static [u8]) -> Result<Vec<Fetched>, String> {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = crate::Server::Plain(listener.local_addr().unwrap().to_string());
        let peer = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(crate::PATIENCE)).unwrap();
            socket.write_all(b"* OK ready\r\n").unwrap();
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            assert!(line.starts_with("o1 UID FETCH "));
            socket.write_all(reply).unwrap();
        });
        let result = Session::greeted(&server).unwrap().summaries("1:4");
        peer.join().unwrap();
        result
    }

    #[test]
    fn only_headers_from_the_start_can_supply_the_sender() {
        let rows = summary_reply(
            concat!(
                "* 1 FETCH (UID 1 BODY[HEADER.FIELDS (FROM)] NIL BODY[TEXT]<0> \"From: wrong\")\r\n",
                "* 1 FETCH (UID 1 BODY[HEADER.FIELDS (FROM)]<0> {13}\r\nFrom: a@b\r\n\r\n)\r\n",
                "* 2 FETCH (UID 2 BODY[HEADER.FIELDS (FROM)]<7> \"From: wrong\" BODY[TEXT] \"words\")\r\n",
                "* 3 FETCH (UID 3 BODY[TEXT]<0> \"From: wrong\")\r\n",
                "* 4 FETCH (UID 4 BODY[TEXT]<9> \"wrong offset\" BODY[HEADER.FIELDS (FROM)] {2}\r\n\r\n)\r\n",
                "o1 OK done\r\n",
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(crate::sync::summary_of(&rows[0]).from.address, "a@b");
        for row in &rows[1..3] {
            assert!(row.header.is_none() && row.body.is_none(), "keep the UID for a retry: {row:?}");
        }
        assert_eq!(rows[3].header.as_deref(), Some(&b"\r\n"[..]));
        assert_eq!(rows[3].body, None);
    }
}
