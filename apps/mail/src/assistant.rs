//! Mail's assistant (Weather's and Calendar's, Ben, 2026-11-17: "the ai
//! should be able to take actions like moving you to specific
//! events/emails, and it should also be able to be multi-turn and make
//! changes but should always ask for approval before making a change or
//! taking a non-read-only action").
//!
//! A question goes to Preferences ▸ AI's Mail model (`AiSettings::mail`,
//! through the Token Pool) on a worker, with the day and hour it is, the
//! accounts, the place shown, the conversations kept (the newest
//! [`MOST`], one a line: [`listing`]) and the words of the one open. A
//! follow-up carries the conversation before it. The answer is JSON:
//! its words, told as they come; the conversations it's about (by their
//! number: a click opens each, read only: nothing's marked read by it);
//! and what it proposes doing (a reply, an archive, a move, a snooze,
//! marking read or starred, the trash), each shown as a card saying
//! exactly what it would do, with a button that does it (Send,
//! Archive…) and Dismiss. Nothing is changed or sent until the person
//! clicks that button: no default ring is on it (Return in the question
//! field asks the question, and only that), and agents can't press it
//! (they ask and dismiss: Astra's review, 2026-11-28). An approved
//! change is done as the person would do it (Edit ▸ Undo takes it back),
//! the card done once the server's said so; an approved reply goes to
//! the very message, account and people the card names, frozen when it
//! was made, its words the card's. Escape or Stop lets go of an answer
//! where it is.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use olo_kit::{
    ClickEvent, Cx, Element, IntoElement as _, ParentElement as _, Styled as _, canvas, div, metrics as m, px, style, theme,
    widgets::{ArrowButton, Button, LinkButton, ScrollView, StringView, TextControl, button_width},
};
use olo_mail::{
    Account, Role,
    book::{Book, Place},
    compose::{self, Outgoing},
    mime::{Mail as Message, Person},
    store::{Store, key_of},
};
use olo_protocol::{Client, Reply, Request};
use serde_json::{Value, json};

use crate::{Mail, Msg, words};

/// The most conversations the model is given.
pub const MOST: usize = 300;
/// The most of the open conversation's words it's given.
const OPEN_MOST: usize = 8000;

/// A conversation an answer points to: which (its key), and how it's said.
#[derive(Clone, Debug, PartialEq)]
pub struct Pointed {
    pub thread: String,
    pub said: String,
}

/// A reply as its card has it, all of it fixed as the card was made:
/// its words; the message it answers (its key, its account's id, where
/// it's kept: the mailbox, that mailbox's UIDVALIDITY then, its UID);
/// who it goes to (the card says them); what it's called.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Replying {
    pub text: String,
    pub all: bool,
    pub letter: String,
    pub account: String,
    pub folder: String,
    pub validity: u32,
    pub uid: u32,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub subject: String,
    /// Its account as the card names it (its provider beside where two
    /// accounts share the address: Astra's review).
    pub from_named: String,
    /// The saved version of the account the message was read from
    /// ([`olo_mail::servers::reach`]): sent only through that one.
    pub reach: Option<String>,
}

/// What a proposal would do.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Reply(Box<Replying>),
    Archive,
    Trash,
    Read(bool),
    Star(bool),
    /// Snoozed until then (Unix seconds).
    Snooze(i64),
    /// To one of its account's mailboxes (by name).
    Move(String),
}

impl Kind {
    /// Its button's words: what it does.
    /// What it says once it's done ("Starred"): a reply's says to whom.
    pub fn done(&self) -> &'static str {
        match self {
            Kind::Reply(_) => "Sent",
            Kind::Archive => "Archived",
            Kind::Trash => "Moved to the Trash",
            Kind::Read(true) => "Marked as read",
            Kind::Read(false) => "Marked as unread",
            Kind::Star(true) => "Starred",
            Kind::Star(false) => "Unstarred",
            Kind::Snooze(_) => "Snoozed",
            Kind::Move(_) => "Moved",
        }
    }

    pub fn verb(&self) -> &'static str {
        match self {
            Kind::Reply(_) => "Send",
            Kind::Archive => "Archive",
            Kind::Trash => "Move to Trash",
            Kind::Read(true) => "Mark Read",
            Kind::Read(false) => "Mark Unread",
            Kind::Star(true) => "Star",
            Kind::Star(false) => "Unstar",
            Kind::Snooze(_) => "Snooze",
            Kind::Move(_) => "Move",
        }
    }
}

/// How a proposal stands.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Waiting,
    Doing,
    Done(String),
    /// Dismissed: nothing done.
    Cancelled,
    Failed(String),
}

/// A change the assistant proposes: done only once approved.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    /// Its own number, never another's (in this window's life): what its
    /// buttons and its job's answer name it by, so an answer that comes
    /// late, or a new conversation in its place, never lands on another.
    pub id: u64,
    pub thread: String,
    pub kind: Kind,
    /// What it would do, a line ("Reply to Charles Babbage").
    pub said: String,
    /// The conversation it's about, a line of what its title doesn't say
    /// ("Acme Books · Wed").
    pub about: String,
    pub state: State,
    /// Done: the undo step it made (its number): Undo on the card while
    /// that's still the step Edit ▸ Undo would take back.
    pub undo: Option<u64>,
    /// Failed where trying again can help (a server's job that failed, a
    /// reply surely not sent): Try Again on its card. Never a reply that
    /// may have gone (sent twice).
    pub retry: bool,
    /// The account the conversation was read in (its id) and the saved
    /// version of it ([`olo_mail::servers::reach`]): done only while the
    /// account is still that version.
    pub origin: (String, Option<String>),
}

/// The account conversation `ti` was read in, and its saved version.
pub fn origin(book: &Book, ti: usize) -> (String, Option<String>) {
    let a = &book.accounts[book.threads[ti].account];
    (a.account.id(), a.reach.clone())
}

/// One question and its answer.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Turn {
    pub question: String,
    pub answer: String,
    pub threads: Vec<Pointed>,
    pub proposals: Vec<Proposal>,
    pub failed: bool,
}

pub type Answered = (String, Vec<Pointed>, Vec<Proposal>);

/// What the worker tells the window, by the question's number.
#[derive(Clone)]
pub enum Asked {
    Model(u64, String),
    SoFar(u64, String),
    Done(u64, Result<Answered, String>),
}

/// What the model is given, made on the worker.
pub struct Given {
    pub book: Arc<Book>,
    pub place: Place,
    /// The conversation open: its key, and its messages' words read so far.
    pub open: Option<(String, Vec<String>)>,
    pub now: i64,
    pub h24: bool,
}

/// The questions offered before any is asked.
pub fn suggestions() -> Vec<String> {
    [
        "What needs my attention today?",
        "Summarize this conversation",
        "What's unread, in short?",
        "Who's waiting for a reply from me?",
        "Find my flight booking",
        "Draft a reply to this",
        "Archive what's been dealt with",
        "Snooze the newsletters until the weekend",
    ]
    .into_iter()
    .map(|s| olo_kit::words::tr(s).to_owned())
    .collect()
}

/// A conversation's place, said for the model.
fn where_said(book: &Book, t: &olo_mail::book::Thread) -> &'static str {
    if book.in_role(t, Role::Trash) {
        "trash"
    } else if t.snoozed.is_some() {
        "snoozed"
    } else if book.in_role(t, Role::Inbox) {
        "inbox"
    } else if book.in_role(t, Role::Drafts) {
        "drafts"
    } else if book.in_role(t, Role::Sent) && !book.in_role(t, Role::Archive) {
        "sent"
    } else {
        "archived"
    }
}

/// The conversations as the model is given them, one a line, numbered
/// from 1, and which conversation each number is (its key).
pub fn listing(book: &Book) -> (String, Vec<String>) {
    let mut lines = String::new();
    let mut index = Vec::new();
    let clean = |s: &str| s.replace(['|', '\n', '\r'], " ");
    for t in book.threads.iter().filter(|t| !book.in_role(t, Role::Junk) || book.in_role(t, Role::Inbox)).take(MOST) {
        index.push(t.key.clone());
        let when = words::zoned(t.latest).map(|z| z.strftime("%Y-%m-%d %H:%M (%a)").to_string()).unwrap_or_default();
        let who: Vec<String> = book.people(t).iter().map(|p| if p.name.is_empty() || p.name == "me" { p.address.clone() } else { format!("{} <{}>", p.name, p.address) }).collect();
        let mut more = vec![olo_kit::words::count(t.letters.len() as u64, "1 message", "{n} messages")];
        if t.unread > 0 {
            more.push(format!("{} unread", t.unread));
        }
        if t.flagged {
            more.push("starred".into());
        }
        if t.attachments {
            more.push("attachments".into());
        }
        if let Some(until) = t.snoozed {
            more.push(format!("snoozed until {}", words::zoned(until).map(|z| z.strftime("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()));
        }
        let newest = book.newest(t);
        lines.push_str(&format!(
            "{} | {} | {} | {} | {} | {} | {} | {}\n",
            index.len(),
            when,
            clean(&who.join(", ")),
            clean(&t.subject),
            more.join(", "),
            where_said(book, t),
            book.accounts[t.account].account.address,
            clean(&newest.s.snippet)
        ));
    }
    (lines, index)
}

/// The answer's shape: its words, the conversations it points to, what
/// it proposes.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "answer": {"type": "string"},
            "threads": {"type": "array", "items": {"type": "integer"}},
            "propose": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["reply", "reply_all", "archive", "trash", "read", "unread", "star", "unstar", "snooze", "move"]},
                        "thread": {"type": "integer"},
                        "text": {"type": "string"},
                        "until": {"type": "string"},
                        "folder": {"type": "string"}
                    },
                    "required": ["action", "thread", "text", "until", "folder"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["answer", "threads", "propose"],
        "additionalProperties": false
    })
}

/// The instructions: when it is, the accounts and their mailboxes, the
/// place shown, the conversations, the open one's words.
pub fn system(book: &Book, place: &Place, listing: &str, open: Option<(usize, String)>, now: i64, h24: bool) -> String {
    let z = words::zoned(now);
    let day = z.as_ref().map(|z| z.strftime("%A, %Y-%m-%d %H:%M").to_string()).unwrap_or_default();
    let zone = z.as_ref().and_then(|z| z.time_zone().iana_name().map(str::to_owned)).unwrap_or_else(|| "local".into());
    let accounts: Vec<String> = book
        .accounts
        .iter()
        .enumerate()
        .map(|(i, a)| format!("{} (mailboxes: {})", a.account.address, book.folders_of(i).iter().map(|&f| a.folders[f].shown()).collect::<Vec<_>>().join(", ")))
        .collect();
    let shown = match place {
        Place::All { of } => of.name().to_owned(),
        Place::Folder { account, folder } => format!("{folder} of {account}"),
    };
    let open = match open {
        Some((n, text)) => format!("\n\nThe conversation open is number {n}. Its messages' words, oldest first:\n{text}"),
        None => String::new(),
    };
    format!(
        "You are the assistant in Olo Mail, a desktop mail app. You answer questions about the person's mail and help them deal with it. It is now {day} for them (time zone {zone}). Their accounts: {accounts}. They are looking at {shown}.\n\n\
Below are their conversations, the newest first, one a line: number | when its newest message came (weekday) | who wrote (\"me\" is them) | subject | how many messages, unread, starred, attachments, snoozed | where it is (inbox, archived, sent, drafts, snoozed, trash) | the account | the newest message's first words.\n\n\
Answer from this mail: be direct and specific, with days and times as people say them ({clock}; \"today\", \"yesterday\", \"Monday\"). If the mail can't tell, say what's missing. Keep it short: a sentence or two, then a few short lines if they help. Plain text: no Markdown headings, tables or emphasis; lines starting with \"• \" are fine.\n\n\
In \"threads\", give the numbers of the conversations your answer is about, at most 8, in order; none when it's about none in particular.\n\n\
In \"propose\", only when they ask for something to be done: each action with its conversation's number. \"reply\" or \"reply_all\" with \"text\" the whole reply to send (its words only: no subject, no quote of the message, signed as they'd sign); \"archive\"; \"trash\"; \"read\" or \"unread\"; \"star\" or \"unstar\"; \"snooze\" with \"until\" as YYYY-MM-DDTHH:MM on their clock; \"move\" with \"folder\" one of that account's mailboxes as listed. Give \"\" for what an action doesn't take. You can't do anything yourself: each proposal is shown to them as a card with a button that does it and Dismiss, and nothing happens until they press that button, so say \"I can\" or \"I've drafted\", never \"I've sent\", \"I've archived\" or \"done\".\n\n\
Conversations:\n{listing}{open}",
        accounts = if accounts.is_empty() { "none".into() } else { accounts.join("; ") },
        clock = if h24 { "24-hour times, \"14:00\"" } else { "12-hour times, \"2 PM\", \"9:30 AM\"" },
    )
}

/// What a card says of the conversation it's about, past its title
/// (which names its subject already: said twice, and cut short the second
/// time: Opus's look): who, and when ("Acme Books · Wed").
fn card_about(book: &Book, ti: usize, now: i64, h24: bool) -> String {
    let t = &book.threads[ti];
    let who = book.people(t).iter().map(|p| p.shown().to_owned()).find(|n| n != "me").unwrap_or_else(|| "me".into());
    format!("{who} · {}", words::short(t.latest, now, h24))
}

/// How a conversation is said on a link: "Charles Babbage · Design review".
fn thread_said(book: &Book, ti: usize) -> String {
    let t = &book.threads[ti];
    let who = book.people(t).iter().map(|p| p.shown().to_owned()).find(|n| n != "me").unwrap_or_else(|| "me".into());
    format!("{who} · {}", if t.subject.is_empty() { olo_kit::words::tr("(No Subject)") } else { &t.subject })
}

/// The answer's words, what it points to (by `index`, the listing's: a
/// number that names none passed over), and what it proposes (one that
/// can't be done passed over).
pub fn read(answer: &Value, index: &[String], book: &Book, now: i64, h24: bool) -> Answered {
    let text = answer["answer"].as_str().unwrap_or("").trim().to_owned();
    let thread_at = |n: u64| -> Option<(usize, String)> {
        let key = (n as usize).checked_sub(1).and_then(|i| index.get(i))?;
        Some((book.thread(key)?, key.clone()))
    };
    let mut threads: Vec<Pointed> = Vec::new();
    for n in answer["threads"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
        let Some((ti, key)) = thread_at(n) else { continue };
        if !threads.iter().any(|p| p.thread == key) {
            threads.push(Pointed { thread: key, said: thread_said(book, ti) });
        }
    }
    threads.truncate(8);
    let mut proposals = Vec::new();
    for p in answer["propose"].as_array().into_iter().flatten().take(8) {
        let Some((ti, key)) = p["thread"].as_u64().and_then(thread_at) else { continue };
        let t = &book.threads[ti];
        let subject = if t.subject.is_empty() { olo_kit::words::tr("(No Subject)").to_owned() } else { t.subject.clone() };
        let s = |k: &str| p[k].as_str().unwrap_or("").trim().to_owned();
        let (kind, said) = match s("action").as_str() {
            a @ ("reply" | "reply_all") => {
                let text = s("text");
                let Some(reply) = Some(text).filter(|t| !t.is_empty()).and_then(|text| reply_of(book, ti, text, a == "reply_all")) else { continue };
                let names = reply.to.iter().map(|p| p.shown().to_owned()).collect::<Vec<_>>().join(", ");
                let said = if reply.cc.is_empty() { olo_kit::tr!("Reply to {}", names) } else { olo_kit::tr!("Reply to all on “{}”", subject) };
                (Kind::Reply(Box::new(reply)), said)
            }
            "archive" => {
                if !book.in_role(t, Role::Inbox) {
                    continue;
                }
                (Kind::Archive, olo_kit::tr!("Archive “{}”", subject))
            }
            "trash" => (Kind::Trash, olo_kit::tr!("Move “{}” to the Trash", subject)),
            "read" => (Kind::Read(true), olo_kit::tr!("Mark “{}” as read", subject)),
            "unread" => (Kind::Read(false), olo_kit::tr!("Mark “{}” as unread", subject)),
            "star" => (Kind::Star(true), olo_kit::tr!("Star “{}”", subject)),
            "unstar" => (Kind::Star(false), olo_kit::tr!("Unstar “{}”", subject)),
            "snooze" => {
                let Some(until) = s("until").parse::<jiff::civil::DateTime>().ok().and_then(|d| d.to_zoned(jiff::tz::TimeZone::system()).ok()).map(|z| z.timestamp().as_second()).filter(|u| *u > now)
                else {
                    continue;
                };
                (Kind::Snooze(until), olo_kit::tr!("Snooze “{}”", subject))
            }
            "move" => {
                let want = s("folder");
                let a = &book.accounts[t.account];
                let Some(f) = a.folders.iter().find(|f| f.shown().eq_ignore_ascii_case(&want) || f.name.eq_ignore_ascii_case(&want)) else { continue };
                (Kind::Move(f.name.clone()), olo_kit::tr!("Move “{}” to {}", subject, f.shown()))
            }
            _ => continue,
        };
        proposals.push(Proposal { id: 0, thread: key, kind, said, about: card_about(book, ti, now, h24), state: State::Waiting, undo: None, retry: false, origin: origin(book, ti) });
    }
    (text, threads, proposals)
}

/// A reply to conversation `ti` as a card fixes it: to its newest
/// message that isn't a draft (a draft of the person's own isn't
/// answered), from that message's account, to the people a reply (or a
/// reply to all) goes to as that message says them (its Reply-To, its
/// To and Cc), none of the person's own accounts among them. None:
/// there's no such message kept on its server.
pub fn reply_of(book: &Book, ti: usize, text: String, all: bool) -> Option<Replying> {
    let t = &book.threads[ti];
    let letter = t.letters.iter().rev().map(|&l| &book.letters[l]).find(|l| !l.s.flags.draft)?;
    let a = &book.accounts[letter.account];
    let copy = letter.copies.iter().find(|c| c.uid > 0)?;
    let folder = a.folders.get(copy.folder)?;
    let me: Vec<String> = book.accounts.iter().map(|x| x.account.address.clone()).collect();
    let m = Message { from: letter.s.from.clone(), to: letter.s.to.clone(), cc: letter.s.cc.clone(), reply_to: letter.s.reply_to.clone(), ..Message::default() };
    let (to, cc) = compose::reply_to(&m, &me, all);
    if to.is_empty() {
        return None;
    }
    Some(Replying {
        text,
        all,
        letter: letter.key.clone(),
        account: a.account.id(),
        folder: folder.name.clone(),
        validity: folder.validity,
        uid: copy.uid,
        to,
        cc,
        subject: compose::reply_subject(&letter.s.subject),
        from_named: crate::account_named(&book.accounts.iter().map(|m| m.account.clone()).collect::<Vec<_>>(), &a.account),
        reach: a.reach.clone(),
    })
}

/// Ask `question` (after `history`) on a worker, telling `send` as it
/// comes; stops once `cancel` is set.
pub fn ask(n: u64, question: String, given: Given, history: Vec<olo_ai::Turn>, cancel: Arc<AtomicBool>, send: impl Fn(Asked) + Send + 'static) {
    let _ = std::thread::Builder::new().name("mail-ask".into()).spawn(move || {
        let done = |r: Result<Answered, String>| send(Asked::Done(n, r));
        let (list, index) = listing(&given.book);
        let open = given.open.as_ref().and_then(|(key, texts)| {
            let n = index.iter().position(|k| k == key)? + 1;
            let mut text = texts.join("\n---\n");
            if text.len() > OPEN_MOST {
                let mut at = OPEN_MOST;
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                text.truncate(at);
            }
            Some((n, text))
        });
        let system = system(&given.book, &given.place, &list, open, given.now, given.h24);
        let settings = match Client::connect().map_err(|e| e.to_string()).and_then(|mut c| c.request(&Request::GetSettings).map_err(|e| e.to_string())) {
            Ok(Reply::Settings { settings }) => settings,
            Ok(_) => return done(Err(olo_kit::words::tr("The window server didn’t give its settings.").into())),
            Err(e) => return done(Err(e)),
        };
        let feature = settings.ai.mail.clone();
        if !feature.enabled {
            return done(Err(olo_kit::words::tr("The assistant is off in Preferences ▸ AI ▸ Mail.").into()));
        }
        let effort = olo_protocol::AI_EFFORTS.iter().find(|(id, _)| *id == feature.effort).map_or(feature.effort.as_str(), |(_, name)| name);
        send(Asked::Model(n, format!("{} · {effort}", feature.model_name())));
        let ask = olo_ai::Ask { system, content: vec![olo_ai::text_block(question)], schema: schema(), max_tokens: 8000, history };
        let mut told = String::new();
        let result = olo_ai::ask_streaming(&settings.ai, &feature, &ask, &cancel, |so_far| {
            if let Some(words) = olo_ai::partial_string(so_far, "answer")
                && words.len() > told.len()
            {
                told.clone_from(&words);
                send(Asked::SoFar(n, words));
            }
        });
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        done(result.map(|v| read(&v, &index, &given.book, given.now, given.h24)).map_err(|e| e.to_string()));
    });
}

/// An approved reply sent, as its card fixed it: to the people it names,
/// answering the message it names (read whole from that message's own
/// account, by its mailbox's numbering then: renumbered since, it's not
/// sent), its words the card's, that message quoted under them, from that
/// account. Sent, it's filed (Sent where the server doesn't keep a copy
/// itself, the message marked answered); filing going wrong doesn't make
/// it unsent: it's said beside "Sent". Err: not sent (why). Blocking: a
/// worker's.
pub fn send_reply(account: &Account, store: &Store, r: &Replying, now: i64, h24: bool, set_up: impl Fn(&Account) -> bool) -> Result<String, String> {
    // (Still set up for mail, `set_up` asked as it's sent: turned off
    // since the window last read the accounts, its sign-in kept for
    // Calendar sent it all the same: Astra's review.)
    if !set_up(account) {
        return Err(olo_kit::words::tr("this account isn’t set up for mail any more: nothing was sent").into());
    }
    let auth = olo_mail::auth_of(account)?;
    let mut s = olo_mail::Session::open(account, &auth)?;
    // (Only through the saved version of the account the message was read
    // from: on another, its numbers may be another message's.)
    if s.reach() != r.reach.as_deref() {
        s.close();
        return Err(olo_kit::words::tr("the account was saved again since this was suggested: nothing was sent").into());
    }
    let raw = olo_mail::sync::whole_in(&mut s, account, store, &r.folder, r.validity, r.uid, &r.letter, false)?;
    let m = olo_mail::mime::read(&raw);
    let when = m.date.map(|d| words::written(d, h24)).unwrap_or_default();
    let said = if when.is_empty() { olo_kit::tr!("{} wrote:", m.from.shown()) } else { olo_kit::tr!("On {}, {} wrote:", when, m.from.shown()) };
    let o = Outgoing {
        from: Person::new(std::env::var("OLO_MAIL_NAME").unwrap_or_else(|_| if crate::demo() { "Ada Lovelace".into() } else { String::new() }), account.address.clone()),
        to: r.to.clone(),
        cc: r.cc.clone(),
        bcc: Vec::new(),
        subject: r.subject.clone(),
        text: format!("{}{}", r.text.trim_end(), compose::quoted(&m.text, &said)),
        in_reply_to: m.id.clone(),
        references: compose::references_after(&m),
        attachments: Vec::new(),
        id: compose::new_id(&account.address),
        date: now,
        zone: jiff::Zoned::now().offset().seconds() / 60,
    };
    let bytes = compose::message(&o);
    olo_mail::smtp::send(account, &auth, &account.address, &o.recipients(), &bytes)?;
    // (Said after its card's ✓, as "Starred" is: no stop.)
    let sent = olo_kit::tr!("Sent to {}", r.to.iter().chain(&r.cc).map(|p| p.shown().to_owned()).collect::<Vec<_>>().join(", "));
    let mut filing = Ok(());
    if !account.provider.keeps_sent() {
        filing = olo_mail::sync::append_in(&mut s, account, store, Role::Sent, &bytes, &["\\Seen"], None).map(|_| ());
    }
    let answered =
        olo_mail::sync::act_in(&mut s, account, store, &olo_mail::sync::Act::Flag { folder: r.folder.clone(), validity: r.validity, uids: vec![r.uid], flag: "\\Answered".into(), on: true });
    s.close();
    Ok(match filing.and(answered.map(|_| ())) {
        Ok(()) => sent,
        Err(e) => olo_kit::tr!("{}, but it couldn’t be filed in Sent: {}", sent, e),
    })
}

/// The demo's conversation with the assistant: a question about the
/// day, its answer pointing to three conversations, and two proposals
/// waiting (a reply, an archive), made from the demo's own mail (`book`).
pub fn demo_turns(book: &Book) -> Vec<Turn> {
    use olo_mail::demo::{FASTMAIL_ID, GMAIL_ID};
    let key = |a: &str, id: &str| key_of(a, id, "", 0, 0);
    let thread = |a: &str, id: &str| book.thread(&key(a, id));
    let (Some(review), Some(order)) = (thread(GMAIL_ID, "review-1@engine.example"), thread(GMAIL_ID, "order-48213@acme-books.example")) else { return Vec::new() };
    let text = "Dear Charles,\n\nI'll send the diagrams by Wednesday evening, so they can be printed in time.\n\nAda".to_owned();
    let Some(reply) = reply_of(book, review, text, false) else { return Vec::new() };
    let mut threads = vec![Pointed { thread: book.threads[review].key.clone(), said: thread_said(book, review) }];
    if let Some(set) = thread(FASTMAIL_ID, "set-12@logic.example") {
        threads.push(Pointed { thread: book.threads[set].key.clone(), said: thread_said(book, set) });
    }
    threads.push(Pointed { thread: book.threads[order].key.clone(), said: thread_said(book, order) });
    let said = olo_kit::tr!("Reply to {}", reply.to.iter().map(|p| p.shown().to_owned()).collect::<Vec<_>>().join(", "));
    vec![Turn {
        question: olo_kit::words::tr("What needs my attention today?").into(),
        answer: "Two things are waiting on you. Charles would like the latest diagrams before Thursday's design review, and Augustus sent the twelfth set of exercises. Your Acme Books order has shipped; it needs nothing from you.".into(),
        threads,
        proposals: vec![
            Proposal { id: 1, thread: book.threads[review].key.clone(), kind: Kind::Reply(Box::new(reply)), said, about: card_about(book, review, book.now, false), state: State::Waiting, undo: None, retry: false, origin: origin(book, review) },
            Proposal { id: 2, thread: book.threads[order].key.clone(), kind: Kind::Archive, said: "Archive “Your order has shipped”".into(), about: card_about(book, order, book.now, false), state: State::Waiting, undo: None, retry: false, origin: origin(book, order) },
        ],
        failed: false,
    }]
}

/// The demo's conversation with a card in each state a card can be in,
/// for pictures of them (`OLO_MAIL_DEMO_CARDS=settled`): the reply still
/// waiting, the archive dismissed, and a turn after whose star the window
/// makes as its button would (its Undo a real step) and whose snooze
/// failed.
pub fn settle_demo(turns: &mut Vec<Turn>, book: &Book, now: i64, h24: bool) {
    let Some(first) = turns.first_mut() else { return };
    let [reply, archive] = &mut first.proposals[..] else { return };
    archive.state = State::Cancelled;
    let (review, about) = (reply.thread.clone(), reply.about.clone());
    let order = archive.thread.clone();
    let Some(until) = words::snooze_times(now).last().map(|(_, at)| *at) else { return };
    let subject = |key: &str| book.thread(key).map(|t| book.threads[t].subject.clone()).unwrap_or_default();
    turns.push(Turn {
        question: olo_kit::words::tr("Star Charles’s review, and put the shipping notice off until next week.").into(),
        answer: olo_kit::words::tr("Here’s both. The notice comes back on Monday morning.").into(),
        threads: Vec::new(),
        proposals: vec![
            Proposal {
                id: 3,
                thread: review.clone(),
                kind: Kind::Star(true),
                said: olo_kit::tr!("Star “{}”", subject(&review)),
                about,
                // (Starred by the window, as its button stars it: its
                // Undo a real step.)
                state: State::Waiting,
                undo: None,
                retry: false,
                origin: book.thread(&review).map(|t| origin(book, t)).unwrap_or_default(),
            },
            Proposal {
                id: 4,
                thread: order.clone(),
                kind: Kind::Snooze(until),
                said: olo_kit::tr!("Snooze “{}”", subject(&order)),
                about: first_about(book, &order, now, h24),
                state: State::Failed(olo_kit::tr!("It couldn’t be done: {}", "the server didn’t answer in time")),
                undo: None,
                retry: true,
                origin: book.thread(&order).map(|t| origin(book, t)).unwrap_or_default(),
            },
        ],
        failed: false,
    });
}

fn first_about(book: &Book, key: &str, now: i64, h24: bool) -> String {
    book.thread(key).map(|t| card_about(book, t, now, h24)).unwrap_or_default()
}

/// A card's lines: each this far below the one before (one pitch for
/// every line of every card, in Mail and Calendar alike: they were 26
/// here and 22 there, and a dismissed card's status sat lower: Opus's
/// look).
pub const CARD_LINE: f32 = 22.0;

/// A proposal's card. What it would do (a verb and what to, nothing
/// more), what it's about (who and when, which the title doesn't say; a
/// reply: from which account, to whom, their addresses, its words whole
/// in a well), and what's to be done about it:
/// - waiting: lifted off the ground, its edge raised, Dismiss and its
///   change's button (Send, Archive…) a pair at its right, neither the
///   window's default (Return in the question field is the question's);
/// - done: on the ground, a hairline round it, "✓ Starred", and Undo
///   while it's the latest change made;
/// - dismissed: as done, all of it quiet, receding;
/// - failed: lifted still (it wants an answer), why in the failure's
///   colour (lighter in dark, to read on the lifted ground), Try Again
///   and Dismiss.
///
/// (Every state looked alike, its state a line at its foot: which still
/// wanted a decision couldn't be told at a glance: Opus's look.)
fn card(p: &Proposal, wrap: f32, can_undo: bool, now: i64, h24: bool, cx: &mut Cx<Mail>) -> Element {
    let pal = theme::palette();
    let lifted = matches!(p.state, State::Waiting | State::Doing | State::Failed(_));
    let quiet = p.state == State::Cancelled;
    let line = |text: String| StringView::new(text).dim(true).wrap(true).line(CARD_LINE);
    let mut inner = div().flex().flex_col().px(px(m::SPACING)).py(px(m::SPACING - (CARD_LINE - 16.0) / 2.0));
    inner = inner.child(StringView::new(p.said.clone()).bold(true).dim(quiet).wrap(true).line(CARD_LINE));
    match &p.kind {
        Kind::Reply(r) => {
            // (From, on a line; to whom by name, on the next; their
            // addresses under: what's approved, never a name broken over
            // two lines: Opus's look.)
            inner = inner.child(line(olo_kit::tr!("From {}", r.from_named)));
            let names = |people: &[Person]| people.iter().map(|x| if x.name.is_empty() { x.address.clone() } else { x.name.clone() }).collect::<Vec<_>>().join(", ");
            let addresses = |people: &[Person]| people.iter().filter(|x| !x.name.is_empty()).map(|x| x.address.clone()).collect::<Vec<_>>().join(", ");
            inner = inner.child(line(olo_kit::tr!("To {}", names(&r.to))));
            if !addresses(&r.to).is_empty() {
                inner = inner.child(StringView::new(addresses(&r.to)).dim(true).small(true).wrap(true).line(CARD_LINE - 4.0));
            }
            if !r.cc.is_empty() {
                inner = inner.child(line(olo_kit::tr!("Cc {}", names(&r.cc))));
            }
            let words = StringView::new(r.text.clone()).wrap(true);
            let well = canvas(move |g, b| {
                let p = theme::palette();
                let b = style::snap(g, b);
                style::fill_rect(g, b, style::c(p.document_background));
                style::sunken(g, b, &p, false);
            })
            .paint_key(5)
            .absolute()
            .inset_0();
            inner = inner.child(div().relative().w_full().mt(px(m::TIGHT)).child(well).child(div().p(px(m::TIGHT + 2.0)).child(words)));
        }
        Kind::Snooze(until) => {
            inner = inner.child(line(p.about.clone()));
            inner = inner.child(line(olo_kit::tr!("Until {}", words::until(*until, now, h24))));
        }
        _ => inner = inner.child(line(p.about.clone())),
    }
    // (The pair at the right, as wide as each other; whether Return
    // presses one is the card's buttons' own word: none does.)
    let pair = |row: Element, buttons: Vec<(&'static str, String, Msg, bool, bool)>, cx: &mut Cx<Mail>| {
        let wide = buttons.iter().map(|b| button_width(b.0, false)).fold(0.0, f32::max);
        let mut row = row.child(div().flex_1());
        for (words, id, does, on, returns) in buttons {
            row = row.child(Button::new(words).id(id).min_width(wide).default(returns).enabled(on).on_click(cx.msg(does)));
        }
        row
    };
    // (As far under the last line as the card's edge is under them: it sat
    // tight against "…in time." and Edit…: Neon's look.)
    let row = || div().flex().flex_row().items_center().gap(px(8.0)).mt(px(m::TIGHT + 4.0));
    match &p.state {
        State::Waiting | State::Doing => {
            let doing = p.state == State::Doing;
            let mut r = row();
            if doing {
                r = r.child(StringView::new(if matches!(p.kind, Kind::Reply(_)) { "Sending…" } else { "Working…" }).dim(true));
            }
            let buttons = card_buttons(p).into_iter().map(|b| (b.words, b.id, b.does, !doing, b.returns)).collect();
            inner = inner.child(pair(r, buttons, cx));
        }
        State::Done(said) => {
            let mut r = div().flex().flex_row().items_center().gap(px(8.0)).h(px(CARD_LINE)).child(div().flex_1().min_w_0().child(StringView::new(olo_kit::tr!("✓ {}", said)).dim(true).cut(true)));
            if can_undo {
                // (On the line's own pitch: centred apart, it sat a point
                // over "✓ Starred"'s baseline.)
                r = r.child(LinkButton::new("Undo").line(CARD_LINE).id(format!("undo-{}", p.id)).on_click(cx.msg(Msg::UndoProposal(p.id))));
            }
            inner = inner.child(r);
        }
        State::Cancelled => inner = inner.child(line(olo_kit::words::tr("Dismissed: nothing was done.").to_owned())),
        State::Failed(why) => {
            let ground = pal.panel_background;
            let red = olo_theme::readable(pal.failure, ground, 4.5);
            let why = if why.ends_with(['.', '!', '?']) { why.clone() } else { format!("{why}.") };
            inner = inner.child(StringView::new(why).color(style::c(red)).wrap(true).line(CARD_LINE));
            let mut buttons = vec![("Dismiss", format!("dismiss-{}", p.id), Msg::Dismiss(p.id), true, false)];
            if p.retry {
                buttons.push(("Try Again", format!("retry-{}", p.id), Msg::Retry(p.id), true, false));
            }
            inner = inner.child(pair(row(), buttons, cx));
        }
    }
    let back = canvas(move |g, b| {
        let p = theme::palette();
        let b = style::snap(g, b);
        if lifted {
            // (The panel's own colour in dark as in light, the sidebar's and
            // the band's: lifted a tint, it was the transcript's, and a card
            // waiting looked like one done: Opus's look.)
            let ground = style::c(p.panel_background);
            style::fill_rect(g, b, ground);
            style::raised(g, b, &p);
        } else {
            style::frame_rect(g, b, crate::view::rule(&p));
        }
    })
    .paint_key(style::key(("card", lifted)))
    .absolute()
    .inset_0();
    div().relative().w(px(wrap)).child(back).child(inner).into_element()
}

/// A card's button: its words, its id (agents read it), what pressing
/// it does, and whether Return presses it (the window's default).
pub struct CardButton {
    pub words: &'static str,
    pub id: String,
    pub does: Msg,
    pub returns: bool,
}

/// A waiting card's buttons, Dismiss and its action's (Send, Archive…),
/// as the card draws them. None is the window's default: Return in the
/// question field asks the question, and only that (an Approve that was
/// the default took Return typed after a question: it sent the reply).
pub fn card_buttons(p: &Proposal) -> [CardButton; 2] {
    [
        CardButton { words: "Dismiss", id: format!("dismiss-{}", p.id), does: Msg::Dismiss(p.id), returns: false },
        CardButton { words: p.kind.verb(), id: format!("approve-{}", p.id), does: Msg::Approve(p.id), returns: false },
    ]
}

/// A question asked, as the conversation shows it: in a block (in dark a
/// quiet one: the saturated blue was the loudest thing in the column,
/// over the cards that want an answer), its words as the answer's are,
/// not bold (bold, the column read as a stack of headings: Opus's look),
/// their edge the answer's and the cards'.
pub fn question(text: String, wrap: f32) -> Element {
    let back = canvas(move |g, b| {
        let p = theme::palette();
        let b = style::snap(g, b);
        // (In dark, the selection's blue far toward the ground: a tint.)
        let ground = if p.is_dark() { style::c(olo_theme::mix(p.list_selected_background, p.document_background, 0.72)) } else { style::c(style::selection_ground(&p, p.document_background, false)) };
        style::fill_rect(g, b, ground);
    })
    .paint_key(7)
    .absolute()
    .inset_0();
    div().relative().w(px(wrap)).child(back).child(div().px(px(m::SPACING)).py(px(m::TIGHT + 2.0)).child(StringView::new(text).wrap(true))).into_element()
}

/// The assistant's column: its band (a name, New Conversation) over the
/// conversation (each question in its block, each answer with the
/// conversations it points to, a line each, and the cards of what it
/// proposes), suggestions before any, full width as the list and the
/// reader are, inset as they are (16 points; it was 12); the field to ask
/// in on a band under it.
pub fn pane(v: &mut Mail, column: f32, alone: bool, cx: &mut Cx<Mail>) -> Element {
    let p = theme::palette();
    // (The scroll bar come or gone, every line wraps again, the whole
    // taller or shorter: a conversation at its end kept at its end. Asked
    // for at its first layout, the end was the shorter one's, and the
    // newest card's last line was left under the edge.)
    let has_bar = v.chat_scroll.max_offset().height > px(0.5);
    if has_bar != v.chat_bar {
        v.chat_bar = has_bar;
        if v.chat_scroll.offset().y <= -(v.chat_scroll.max_offset().height - px(1.0)) {
            v.chat_scroll.scroll_to_bottom(cx);
        }
    }
    let bar = if has_bar { olo_kit::widgets::scroll::SCROLL_BAR } else { 0.0 };
    let inset = m::WINDOW_INSET;
    let wrap = (column - 2.0 * inset - bar).max(120.0);
    // (Words on the ground as wide as the blocks, their edge the blocks'
    // edge, Calendar's too.)
    let prose = |e: Element| div().w(px(wrap)).child(e).into_element();
    // (Undo on a done card while its change is the step Edit ▸ Undo takes
    // back, by its number: none to take back, none.)
    let undo = v.undo_top();
    let (now, h24) = (crate::now(), v.h24);
    let mut conv = div().w_full().flex().flex_col().gap(px(m::SPACING)).p(px(inset));
    for (i, t) in v.turns.iter().enumerate() {
        conv = conv.child(question(t.question.clone(), wrap));
        let answer = if t.answer.is_empty() { StringView::new("Stopped.").dim(true) } else { StringView::new(t.answer.clone()).wrap(true) };
        conv = conv.child(prose(if t.failed { answer.color(style::c(p.failure)).into_element() } else { answer.into_element() }));
        if !t.threads.is_empty() {
            let mut list = div().flex().flex_col().gap(px(m::TIGHT)).mt(px(-(m::SPACING - m::TIGHT)));
            for (j, th) in t.threads.iter().enumerate() {
                let key = th.thread.clone();
                // (Opened to look at: nothing marked read by it.)
                list = list.child(prose(
                    div().flex().child(LinkButton::new(th.said.clone()).cut().id(format!("thread-{i}-{j}")).on_click(cx.msg_with(move |_: &ClickEvent| Msg::Look(key.clone())))).into_element(),
                ));
            }
            conv = conv.child(list);
        }
        for pr in &t.proposals {
            let can_undo = pr.undo.is_some() && pr.undo == undo;
            conv = conv.child(card(pr, wrap, can_undo, now, h24, cx));
        }
    }
    if let Some(a) = &v.answering {
        conv = conv.child(question(a.question.clone(), wrap));
        let words = match (a.so_far.is_empty(), a.model.is_empty()) {
            (true, true) => olo_kit::words::tr("Thinking…").to_owned(),
            (true, false) => olo_kit::tr!("Thinking ({})…", a.model),
            (false, _) => a.so_far.clone(),
        };
        conv = conv.child(prose(StringView::new(words).wrap(true).dim(a.so_far.is_empty()).into_element()));
    }
    if v.turns.is_empty() && v.answering.is_none() {
        conv = conv.child(prose(
            StringView::new("Ask about your mail here: the assistant is given what's kept of your accounts and the conversation open. It can draft replies and propose changes; nothing is sent or changed until you press the button on its card.")
                .dim(true)
                .wrap(true)
                .into_element(),
        ));
        for (i, s) in suggestions().into_iter().enumerate() {
            let q = s.clone();
            conv = conv.child(prose(
                div().flex().child(LinkButton::new(s).wrap_at(wrap).id(format!("suggestion-{i}")).on_click(cx.listener(move |v: &mut Mail, _: &ClickEvent, cx| v.ask(q.clone(), cx)))).into_element(),
            ));
        }
    }
    let scroller = ScrollView::new(&v.chat_scroll).border(false).auto_hide(true).background(p.document_background).child(conv);
    let answering = v.answering.is_some();
    let button = if answering {
        Button::new("Stop").id("stop-asking").on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| {
            v.stop_asking();
            cx.invalidate();
        }))
    } else {
        Button::new("Ask").id("ask").on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| v.ask_typed(cx)))
    };
    let mut title = div().flex().flex_row().items_center().gap(px(m::TIGHT)).h(px(crate::view::HEADER)).flex_shrink_0().px(px(inset));
    if alone {
        title = title.child(ArrowButton::back("Back to the Mail").on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| {
            v.assistant_pane.show_rest();
            cx.invalidate();
        })));
    }
    // (New Conversation the band's other buttons' size: it was smaller,
    // beside Reply and Trash: Opus's and Neon's looks.)
    title = title
        .child(StringView::new("Assistant").bold(true))
        .child(div().flex_1())
        .child(Button::new("New Conversation").id("new-conversation").enabled(!v.turns.is_empty() || answering).on_click(cx.listener(|v: &mut Mail, _: &ClickEvent, cx| v.new_conversation(cx))));
    let scale = cx.scale_factor();
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(crate::view::rule_under(title.into_element(), scale))
        .child(div().flex_1().min_h_0().bg(style::c(p.document_background)).child(scroller))
        .child(crate::view::rule_over(
            div()
                .flex()
                .flex_row()
                .gap(px(m::TIGHT))
                .items_center()
                .px(px(inset))
                .py(px(m::SPACING))
                .child(div().flex_1().min_w_0().child(TextControl::new(cx, &v.question)))
                .child(button)
                .into_element(),
            scale,
        ))
        .into_element()
}
#[cfg(test)]
mod tests {
    use super::*;
    use olo_mail::book::Gathered;

    fn book() -> (Book, i64) {
        // (Wednesday, November 18, 2026, 10:30 UTC.)
        let now = 1_794_997_800;
        (Book::new(olo_mail::demo::kept(now), &olo_mail::demo::snoozed(now), now), now)
    }

    /// The conversations as the model has them, numbered; and the model
    /// is told it only proposes.
    #[test]
    fn the_mail_as_the_model_is_given_it() {
        let (b, now) = book();
        let (lines, index) = listing(&b);
        assert_eq!(index.len(), lines.lines().count());
        let first = lines.lines().next().unwrap();
        assert!(first.starts_with("1 | ") && first.contains("Design review on Thursday") && first.contains("1 unread") && first.contains("inbox"), "{first}");
        assert!(lines.contains("snoozed until"), "the invoice's snooze is said");
        let s = system(&b, &Place::All { of: Gathered::Inboxes }, &lines, None, now, false);
        assert!(s.contains("never \"I've sent\"") && s.contains("ada@example.com (mailboxes: Inbox") && s.ends_with(&lines));
        assert_eq!(schema()["required"], json!(["answer", "threads", "propose"]));
    }

    /// An answer read: its words, the conversations it points to (a
    /// number that names none passed over), and what it proposes, each
    /// waiting: one that can't be done (no words to reply with, a
    /// mailbox that isn't there, a time gone by) passed over.
    #[test]
    fn an_answer_is_read_and_nothing_is_done() {
        let (b, now) = book();
        let (_, index) = listing(&b);
        let n = |subject: &str| index.iter().position(|k| b.threads[b.thread(k).unwrap()].subject == subject).unwrap() as u64 + 1;
        let v = json!({
            "answer": " Charles is waiting on you. ",
            "threads": [n("Design review on Thursday"), 999, n("Design review on Thursday")],
            "propose": [
                {"action": "reply", "thread": n("Design review on Thursday"), "text": "Dear Charles, by Wednesday. Ada", "until": "", "folder": ""},
                {"action": "reply", "thread": n("Design review on Thursday"), "text": " ", "until": "", "folder": ""},
                {"action": "archive", "thread": n("Your order has shipped"), "text": "", "until": "", "folder": ""},
                {"action": "move", "thread": n("Your order has shipped"), "text": "", "until": "", "folder": "Travel"},
                {"action": "move", "thread": n("Your order has shipped"), "text": "", "until": "", "folder": "Nowhere"},
                {"action": "snooze", "thread": n("November at the Analytical Society"), "text": "", "until": "2026-11-21T09:00", "folder": ""},
                {"action": "snooze", "thread": n("November at the Analytical Society"), "text": "", "until": "2020-01-01T09:00", "folder": ""},
                {"action": "dance", "thread": 1, "text": "", "until": "", "folder": ""}
            ]
        });
        let (words, threads, proposals) = read(&v, &index, &b, now, false);
        assert_eq!(words, "Charles is waiting on you.");
        assert_eq!(threads.iter().map(|t| t.said.as_str()).collect::<Vec<_>>(), ["Charles Babbage · Design review on Thursday"]);
        assert_eq!(
            proposals.iter().map(|p| p.said.as_str()).collect::<Vec<_>>(),
            ["Reply to Charles Babbage", "Archive “Your order has shipped”", "Move “Your order has shipped” to Travel", "Snooze “November at the Analytical Society”",]
        );
        // (The title says what's done to which; the line under says what
        // it doesn't: who and when, and how long a snooze is for.)
        assert!(matches!(proposals[3].kind, Kind::Snooze(until) if words::until(until, now, false) == "Saturday at 9:00 AM"));
        assert!(proposals[1].about.starts_with("Acme Books · ") && !proposals[1].about.contains("Your order"), "{}", proposals[1].about);
        assert!(proposals.iter().all(|p| p.state == State::Waiting), "each waits for the person");
        assert!(matches!(&proposals[0].kind, Kind::Reply(r) if r.text == "Dear Charles, by Wednesday. Ada" && !r.all && r.to.iter().map(|p| p.address.as_str()).eq(["charles@engine.example"])));
        assert_eq!(read(&json!({}), &index, &b, now, false), (String::new(), Vec::new(), Vec::new()));
    }

    /// No card's button is the window's default: Return typed in the
    /// question field (a follow-up, with a reply waiting) asks the
    /// question, and approves nothing. Each card has one button that
    /// approves it, its action's, by its own id.
    #[test]
    fn return_never_approves() {
        let (b, _) = book();
        let turns = demo_turns(&b);
        let cards: Vec<&Proposal> = turns.iter().flat_map(|t| &t.proposals).collect();
        assert_eq!(cards.len(), 2);
        for p in cards {
            let buttons = card_buttons(p);
            assert!(buttons.iter().all(|x| !x.returns), "{}: a button Return presses", p.said);
            let approving: Vec<&CardButton> = buttons.iter().filter(|x| matches!(x.does, Msg::Approve(id) if id == p.id)).collect();
            assert_eq!(approving.len(), 1);
            assert_eq!((approving[0].words, approving[0].id.clone()), (p.kind.verb(), format!("approve-{}", p.id)));
        }
    }

    /// A reply's card is fixed as it's made: to the newest message that
    /// isn't the person's own draft (the dinner's has Ada's draft newest:
    /// Mary's is answered), from that message's account, to whom it says
    /// (its Reply-To, where it has one, before who wrote it).
    #[test]
    fn a_reply_is_fixed_as_its_card_says() {
        let (b, _) = book();
        let dinner = b.thread(&key_of(olo_mail::demo::GMAIL_ID, "dinner-1@somerville.example", "", 0, 0)).unwrap();
        let r = reply_of(&b, dinner, "Yes, we'll come.".into(), false).unwrap();
        let answered = &b.letters[b.letter(&r.letter).unwrap()];
        assert!(!answered.s.flags.draft, "not the draft");
        assert_eq!((r.account.as_str(), r.to.iter().map(|p| p.address.as_str()).collect::<Vec<_>>()), (olo_mail::demo::GMAIL_ID, vec!["mary@somerville.example"]));
        assert!(r.uid > 0 && r.validity > 0 && !r.folder.is_empty());
        // (A Reply-To: the reply goes there, and the card says so.)
        let now = 1_794_997_800;
        let mut kept = olo_mail::demo::kept(now);
        for (_, list) in &mut kept[0].folders {
            for s in list.iter_mut().filter(|s| s.id == "order-48213@acme-books.example") {
                s.reply_to = vec![Person::new("Acme Help", "help@acme-books.example")];
            }
        }
        let b = Book::new(kept, &[], now);
        let order = b.thread(&key_of(olo_mail::demo::GMAIL_ID, "order-48213@acme-books.example", "", 0, 0)).unwrap();
        let r = reply_of(&b, order, "Thank you.".into(), false).unwrap();
        assert_eq!(r.to.iter().map(|p| p.address.as_str()).collect::<Vec<_>>(), ["help@acme-books.example"]);
    }
}
