//! Calendar's assistant (the TODO's "the assistant", as Weather's is): a
//! question about what's on is answered from the events themselves.
//!
//! A question goes to Preferences ▸ AI's Calendar model
//! (`AiSettings::calendar`: Astra 6 at Medium by default, through the
//! Token Pool) on a worker, with the day and hour it is, the person's
//! zone, and the events of the calendars shown from a month back to
//! four months on, one a line ([`listing`]). The answer is JSON: its
//! words, told as they come; the events it points to (by their number
//! in the listing: a click goes to each); and the changes it proposes:
//! an event to add (a title, when, where), one to change (moved to
//! another time, renamed, moved somewhere else) or one to delete (Ben,
//! 2026-11-17: "make changes but should always ask for approval before
//! making a change or taking a non-read-only action"). Each is a card
//! saying exactly what it would do, with Approve and Cancel (and Open
//! in Editor…, to adjust it first): nothing is written until the person
//! approves that card, and an approved change is written as the editor's
//! Save or Delete would write it (a repeating event asks which of it;
//! Edit ▸ Undo takes it back). A follow-up carries the conversation
//! before it. Escape or Stop lets go of the answer where it is.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use jiff::civil::DateTime;
use olo_calendar::event::Answer;
use olo_kit::{
    Cx, Element, IntoElement as _, ParentElement as _, Styled as _, canvas, div, metrics as m, px, style, theme,
    widgets::{Button, LinkButton, StringView, button_width},
};
use olo_protocol::{Client, Reply, Request};
use serde_json::{Value, json};

use crate::{Calendar, Msg, model::Shown, words};

/// How far back and on the events it's given go (days), and the most
/// of them.
pub const BACK_DAYS: i32 = 31;
pub const ON_DAYS: i32 = 124;
pub const MOST: usize = 2000;

/// An event the answer points to: which (its address and its start, as
/// `Msg::Reveal` takes them) and how it's said.
#[derive(Clone, Debug, PartialEq)]
pub struct Pointed {
    pub href: String,
    pub start: DateTime,
    pub said: String,
}

/// What a proposal changes.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A new event, of the proposal's title and times.
    Create,
    /// The occurrence at `href` starting `from` (the person's clock)
    /// made the proposal's title, times, place and notes.
    Edit { href: String, from: DateTime },
    /// The occurrence at `href` starting `from`, deleted.
    Delete { href: String, from: DateTime },
}

/// How a proposal stands.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Waiting,
    /// Approved, being written (or waiting for its day, or for the
    /// person to say which of a repeating event).
    Doing,
    Done(String),
    Cancelled,
    Failed(String),
}

/// A change the answer proposes: written only once approved.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    /// Its own number, never another's (in this window's life): what its
    /// buttons and its write name it by (an answer coming late, or a new
    /// conversation in its place, never lands on another).
    pub id: u64,
    pub change: Change,
    pub title: String,
    pub start: DateTime,
    pub end: DateTime,
    pub all_day: bool,
    pub location: String,
    pub notes: String,
    pub state: State,
    /// The occurrence a change or deletion is of, as it was when it was
    /// proposed (its title, times, calendar): said on the card wherever
    /// its day is (off screen, its calendar and what it was went
    /// unsaid), and a rename names what's renamed (Astra's review).
    pub before: Option<Before>,
    /// Where a new event goes (its calendar's address), chosen when it's
    /// proposed as the card says it, and written there or not at all (the
    /// card named one calendar and the write chose another: Astra's
    /// review).
    pub dest: Option<String>,
    /// Done: the undo step it made (its number).
    pub undo: Option<u64>,
    /// Failed where trying again can help (a change or deletion the
    /// server refused): Try Again on its card. Never a new event's (made
    /// twice, were the first written after all).
    pub retry: bool,
    /// Its Try Again opens the event's window (it was Edit… that failed),
    /// never writes: tried again as Approve, an Edit… left behind wrote
    /// the change unasked (Astra's review).
    pub reopen: bool,
    /// Its change being taken back (its Undo): its card says how that went.
    pub undoing: bool,
}

/// What a failed card's Try Again does: opens the event's window again
/// (an Edit… that failed), or approves its change again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    Open,
    Approve,
}

/// What `p`'s Try Again does: as it was asked the first time.
pub fn again(p: &Proposal) -> Again {
    if p.reopen { Again::Open } else { Again::Approve }
}

/// An occurrence as it was when a change to it was proposed.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Before {
    pub title: String,
    pub start: DateTime,
    pub end: DateTime,
    pub all_day: bool,
    pub calendar: String,
    pub read_only: bool,
}

/// One question and its answer.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Turn {
    pub question: String,
    /// Empty when it was stopped before a word came.
    pub answer: String,
    pub events: Vec<Pointed>,
    pub proposals: Vec<Proposal>,
    /// The answer went wrong: `answer` says why.
    pub failed: bool,
}

/// What the answer was: its words, what it points to, what it proposes.
pub type Answered = (String, Vec<Pointed>, Vec<Proposal>);

/// What the worker tells the window, by the question's number.
#[derive(Clone)]
pub enum Asked {
    /// The model's name and effort, as it starts.
    Model(u64, String),
    /// The words as far as they've come.
    SoFar(u64, String),
    /// The answer, or why not.
    Done(u64, Result<Answered, String>),
}

/// The questions offered before any is asked: what people ask of a
/// calendar most, none assuming what theirs holds. After five in the
/// evening the day's are tomorrow's. (One line each in the column.)
pub fn suggestions(hour: i8) -> Vec<String> {
    // (Each said whole: "today" sits differently in each language.)
    let tomorrow = hour >= 17;
    vec![
        (if tomorrow { olo_kit::words::tr("What’s on tomorrow?") } else { olo_kit::words::tr("What’s on today?") }).to_owned(),
        olo_kit::words::tr("What’s next?").to_owned(),
        (if tomorrow { olo_kit::words::tr("When am I free tomorrow?") } else { olo_kit::words::tr("When am I free today?") }).to_owned(),
        olo_kit::words::tr("What does my week look like?").to_owned(),
        olo_kit::words::tr("What’s on this weekend?").to_owned(),
        olo_kit::words::tr("Which invitations haven’t I answered?").to_owned(),
        olo_kit::words::tr("Find a free hour this week").to_owned(),
        olo_kit::words::tr("What’s coming up next week?").to_owned(),
        olo_kit::words::tr("Add lunch tomorrow at noon").to_owned(),
    ]
}

/// The events as the model is given them, one a line, numbered from 1,
/// and which occurrence each number is (its address, its start). In
/// order; `calendar` names an event's calendar.
pub fn listing(shown: &[Shown], calendar: impl Fn(&Shown) -> String) -> (String, Vec<(String, DateTime)>) {
    let mut lines = String::new();
    let mut index = Vec::new();
    for s in shown.iter().take(MOST) {
        // (Which of a repeating event's it is, not only its start: one
        // moved onto another's time shared both, and the other was
        // changed: Astra's review.)
        index.push((s.href.to_string(), s.key().2));
        let when = if s.all_day {
            let (first, last) = s.days();
            if first == last { format!("{first} all day") } else { format!("{first} to {last} all day") }
        } else {
            format!(
                "{} {:02}:{:02} to {}{:02}:{:02}",
                s.start.date(),
                s.start.hour(),
                s.start.minute(),
                if s.end.date() == s.start.date() { String::new() } else { format!("{} ", s.end.date()) },
                s.end.hour(),
                s.end.minute()
            )
        };
        let mut more = Vec::new();
        if !s.location.is_empty() {
            more.push(format!("at {}", s.location.replace(['|', '\n'], " ")));
        }
        if s.repeats {
            more.push("repeats".to_owned());
        }
        match s.going {
            Some(Answer::NotYet) => more.push("invitation not answered".to_owned()),
            Some(Answer::No) => more.push("invitation declined".to_owned()),
            Some(Answer::Maybe) => more.push("answered maybe".to_owned()),
            Some(Answer::Yes) => more.push("invitation accepted".to_owned()),
            None => {}
        }
        if s.free {
            more.push("takes no time".to_owned());
        }
        lines.push_str(&format!(
            "{} | {} ({}) | {} | {}{}\n",
            index.len(),
            when,
            &words::WEEKDAYS[s.start.date().weekday().to_monday_zero_offset() as usize][..3],
            s.title.replace(['|', '\n'], " "),
            calendar(s).replace(['|', '\n'], " "),
            if more.is_empty() { String::new() } else { format!(" | {}", more.join(", ")) }
        ));
    }
    (lines, index)
}

/// The answer's shape: its words, the events it points to, the changes
/// it proposes.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "answer": {"type": "string"},
            "events": {"type": "array", "items": {"type": "integer"}},
            "changes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": ["create", "edit", "delete"]},
                        "event": {"type": "integer"},
                        "title": {"type": "string"},
                        "start": {"type": "string"},
                        "end": {"type": "string"},
                        "all_day": {"type": "boolean"},
                        "location": {"type": "string"},
                        "notes": {"type": "string"}
                    },
                    "required": ["kind", "event", "title", "start", "end", "all_day", "location", "notes"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["answer", "events", "changes"],
        "additionalProperties": false
    })
}

/// The instructions, with the day and hour it is (`now`, on the
/// person's clock), their zone, their calendars and the events.
pub fn system(now: DateTime, zone: &str, calendars: &[String], events: &str, h24: bool) -> String {
    format!(
        "You are the assistant in Olo Calendar, a desktop calendar app. You answer questions about the person's calendars and \
help them plan. It is now {day}, {date} {hour:02}:{minute:02} for them (time zone {zone}). Their calendars: {calendars}.\n\n\
Below are their events from {back} days back to {on} days on, one a line, every time on their own clock: \
number | when (weekday) | title | calendar | more (where it is, whether it repeats: then each line is one occurrence, \
an invitation and its answer, an event that takes no time). Days with no line have nothing on. A declined invitation \
isn't something they're going to.\n\n\
Answer from these events: be direct and specific, with days and times as people say them ({clock}; \"today\", \
\"tomorrow\", \"Friday\", a date further off). Free time is what no event that takes time covers, within an ordinary day \
(9:00 to 18:00) unless they say otherwise. If the events can't tell, say what's missing. Keep it short: a sentence or two, \
then a few short lines if they help. Plain text: no Markdown headings, tables or emphasis; lines starting with \"• \" are \
fine.\n\n\
In \"events\", give the numbers of the events your answer is about (the next one, the ones on that day, the ones that \
clash), at most 8, in order; none when it's about none in particular.\n\n\
In \"changes\", only when they ask for something to be added, moved, changed or removed: \"create\" for a new event \
(\"event\" 0) with its title, its start and end as YYYY-MM-DDTHH:MM on their clock (for a whole day: all_day true, the \
start that day at 00:00 and the end the day after its last at 00:00), where (or \"\") and notes (or \"\"); choose a free \
time when they leave it to you, and an hour's length unless they say. \"edit\" for one of the events above (\"event\" its \
number), with everything it is to be: its title, start, end, all_day, where and notes, the same as now where they don't \
change (moving it keeps its length unless they say). \"delete\" for one of the events above (\"event\" its number; the \
rest as it is). You can't change anything yourself: each change is shown to them with Approve and Cancel, and nothing is \
written until they approve it, so say \"I can\" or \"I've drafted\", never \"I've added\", \"I've moved\" or \"I've \
deleted\".\n\n\
Events:\n{events}",
        day = words::WEEKDAYS[now.date().weekday().to_monday_zero_offset() as usize],
        date = now.date(),
        hour = now.hour(),
        minute = now.minute(),
        calendars = if calendars.is_empty() { "none shown".to_owned() } else { calendars.join(", ") },
        back = BACK_DAYS,
        on = ON_DAYS,
        clock = if h24 { "24-hour times, \"14:00\"" } else { "12-hour times, \"2 PM\", \"9:30 AM\"" },
    )
}

/// The answer's words, the events it points to (by `index`, the
/// listing's: a number that names none is passed over) with how each
/// is said, and the changes it proposes (one that isn't a time, ends
/// before it starts, or names no event, passed over).
pub fn read(answer: &Value, index: &[(String, DateTime)], shown: &[Shown], calendars: &[(String, bool)], h24: bool) -> Answered {
    let text = answer["answer"].as_str().unwrap_or("").trim().to_owned();
    let at = |n: u64| -> Option<&Shown> {
        let (href, which) = (n as usize).checked_sub(1).and_then(|i| index.get(i))?;
        shown.iter().find(|s| *s.href == **href && s.key().2 == *which)
    };
    let mut events: Vec<Pointed> = Vec::new();
    for n in answer["events"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
        let Some(s) = at(n) else { continue };
        let said = format!("{} · {}", s.title, words::when(s.start, s.end, s.all_day, h24));
        if !events.iter().any(|e| *e.href == *s.href && e.start == s.start) {
            events.push(Pointed { href: s.href.to_string(), start: s.start, said });
        }
    }
    events.truncate(8);
    let time = |v: &Value| -> Option<DateTime> {
        let text = v.as_str()?.trim();
        text.parse::<DateTime>().ok().or_else(|| text.parse::<jiff::civil::Date>().ok().map(|d| d.at(0, 0, 0, 0)))
    };
    let mut proposals = Vec::new();
    for p in answer["changes"].as_array().into_iter().flatten().take(24) {
        if proposals.len() == 6 {
            break;
        }
        let words = |k: &str| p[k].as_str().unwrap_or("").trim().to_owned();
        let all_day = p["all_day"].as_bool().unwrap_or(false);
        let made = match p["kind"].as_str().unwrap_or("") {
            "create" => (|| {
                let (start, end) = (time(&p["start"])?, time(&p["end"])?);
                let title = words("title");
                (end > start && !title.is_empty()).then(|| Proposal {
                    id: 0,
                    change: Change::Create,
                    title,
                    start,
                    end,
                    all_day,
                    location: words("location"),
                    notes: words("notes"),
                    state: State::Waiting,
                    before: None,
                    dest: None,
                    undo: None,
                    retry: false,
                    reopen: false,
                    undoing: false,
                })
            })(),
            kind @ ("edit" | "delete") => (|| {
                let s = at(p["event"].as_u64()?)?;
                let target = (s.href.to_string(), s.key().2);
                // (The event as it is, from the months the model was given,
                // not the days on screen: its title, its times (where a
                // repeating one's moved occurrence is), its calendar and
                // whether that can be written; off screen it was none of
                // them, and a read-only one's buttons stayed: Astra's and
                // Neon's reviews.)
                let (calendar, writable) = calendars.get(s.cal).cloned().unwrap_or_default();
                let before = Some(Before { title: s.title.to_string(), start: s.start, end: s.end, all_day: s.all_day, calendar, read_only: !writable });
                if kind == "delete" {
                    return Some(Proposal {
                        id: 0,
                        change: Change::Delete { href: target.0, from: target.1 },
                        title: s.title.to_string(),
                        start: s.start,
                        end: s.end,
                        all_day: s.all_day,
                        location: s.location.to_string(),
                        notes: String::new(),
                        state: State::Waiting,
                        before,
                        dest: None,
                        undo: None,
                        retry: false,
                        reopen: false,
                        undoing: false,
                    });
                }
                // (What isn't said stays as it is.)
                let start = time(&p["start"]).unwrap_or(s.start);
                let end = time(&p["end"]).unwrap_or(s.end);
                let title = Some(words("title")).filter(|t| !t.is_empty()).unwrap_or_else(|| s.title.to_string());
                (end > start).then(|| Proposal {
                    id: 0,
                    change: Change::Edit { href: target.0, from: target.1 },
                    title,
                    start,
                    end,
                    all_day,
                    location: words("location"),
                    notes: words("notes"),
                    state: State::Waiting,
                    before,
                    dest: None,
                    undo: None,
                    retry: false,
                    reopen: false,
                    undoing: false,
                })
            })(),
            _ => None,
        };
        proposals.extend(made);
    }
    (text, events, proposals)
}

/// How a proposal's time is said: "Thu, Nov 19, 12 PM – 1 PM".
fn when_said(p: &Proposal, h24: bool) -> String {
    let day = words::named_day(p.start.date(), true, false);
    if p.all_day { day } else { olo_kit::when::with_time(&day, &words::when(p.start, p.end, false, h24)) }
}

/// How a proposal is said on its card's title: what it would do, and to
/// which event ("Add “Lunch”", "Change “Dinner with Dana”", "Delete
/// “Dentist”"), nothing of when, which its When line says (said twice,
/// each title wrapped to two heavy lines: Opus's look). A change names
/// the event as it is, `was` (its title now, or when it was proposed): a
/// rename's new title is a line of its own (it said only the new one, and
/// which event it renamed went unsaid: Astra's review).
pub fn proposal_said(p: &Proposal, was: Option<&str>) -> String {
    let title = was.filter(|w| !w.is_empty()).unwrap_or(&p.title);
    match &p.change {
        Change::Create => olo_kit::tr!("Add “{}”", p.title),
        Change::Edit { .. } => olo_kit::tr!("Change “{}”", title),
        Change::Delete { .. } => olo_kit::tr!("Delete “{}”", title),
    }
}

/// What a change changes its event from (`start` to `end`, a day's or
/// not), said only as far as it differs from what it would be: its
/// times alone where its days stay ("7:30 PM – 10 PM"), its day and times
/// where they move, nothing where they don't (a rename). (The day said
/// again, the line was the When line's twin: Opus's look.)
pub fn was_said(start: DateTime, end: DateTime, all_day: bool, p: &Proposal, h24: bool) -> Option<String> {
    if (start, end, all_day) == (p.start, p.end, p.all_day) {
        return None;
    }
    if !all_day && !p.all_day && start.date() == p.start.date() && end.date() == p.end.date() {
        return Some(words::when(start, end, false, h24));
    }
    Some(when_whole(&Proposal { start, end, all_day, ..p.clone() }, h24))
}

/// The day a change's event is on, to be shown before it's done: where it
/// was when proposed (a repeating event's occurrence moved off its own
/// day is there, not on the day it's named by); else the day it's named
/// by.
pub fn day_of(p: &Proposal) -> Option<jiff::civil::Date> {
    match &p.change {
        Change::Edit { from, .. } | Change::Delete { from, .. } => Some(p.before.as_ref().map_or(from.date(), |b| b.start.date())),
        Change::Create => None,
    }
}

/// What reads the model's answer into what the window shows.
pub type Reader = Box<dyn Fn(&Value) -> Answered>;

/// Ask `question` (after `history`) on a worker, telling `send` as it
/// comes; stops once `cancel` is set. `given` makes what the model is
/// given, on the worker (the events worked out over five months: not
/// the window's to wait for): the instructions, and what reads its
/// answer.
pub fn ask(n: u64, question: String, given: impl FnOnce() -> (String, Reader) + Send + 'static, history: Vec<olo_ai::Turn>, cancel: Arc<AtomicBool>, send: impl Fn(Asked) + Send + 'static) {
    let _ = std::thread::Builder::new().name("calendar-ask".into()).spawn(move || {
        let done = |r: Result<Answered, String>| send(Asked::Done(n, r));
        let (system, read) = given();
        let settings = match Client::connect().map_err(|e| e.to_string()).and_then(|mut c| c.request(&Request::GetSettings).map_err(|e| e.to_string())) {
            Ok(Reply::Settings { settings }) => settings,
            Ok(_) => return done(Err(olo_kit::words::tr("The window server didn’t give its settings.").into())),
            Err(e) => return done(Err(e)),
        };
        let feature = settings.ai.calendar.clone();
        if !feature.enabled {
            return done(Err(olo_kit::words::tr("The assistant is off in Preferences ▸ AI ▸ Calendar.").into()));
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
        done(result.map(|v| read(&v)).map_err(|e| e.to_string()));
    });
}

/// What a card says beside its title: the event's title as it is (a
/// change's), the calendar it's in (or goes in), what a change changes
/// it from, and whether its calendar can't be written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Beside {
    pub title: Option<String>,
    pub calendar: String,
    pub was: Option<String>,
    /// Its calendar can't be written (the change would be refused).
    pub read_only: bool,
}

/// A card's lines: each this far below the one before (Mail's: the
/// same pitch, every line of every card).
pub const CARD_LINE: f32 = 22.0;

/// A proposal's card (Mail's: the same look). What it would do (a verb
/// and which event); a rename's new title, When, what a change changes
/// it from, Where, its calendar, its notes, a line each; then:
/// - waiting: lifted off the ground, its edge raised; Edit… (to adjust
///   it first, in the event's window) a link under the details, and
///   Dismiss and its change's button a pair at its right, none of them
///   the window's default (Return in the question field is the
///   question's: an Approve that was took Return);
/// - done: on the ground, a hairline round it, "✓ Added", and Undo
///   while it's the latest change made;
/// - dismissed: as done, all of it quiet;
/// - failed: lifted still, why in the failure's colour (lighter in dark),
///   Dismiss, and Try Again where trying again can help.
pub fn card(p: &Proposal, beside: &Beside, wrap: f32, h24: bool, can_undo: bool, cx: &mut Cx<Calendar>) -> Element {
    let pal = theme::palette();
    let lifted = matches!(p.state, State::Waiting | State::Doing | State::Failed(_));
    let quiet = p.state == State::Cancelled;
    let note = |text: String| -> Element { StringView::new(text).dim(true).wrap(true).line(CARD_LINE).into_element() };
    let detail = |label: &str, value: String| note(olo_kit::tr!("{}: {}", label, value));
    let mut inner = div().flex().flex_col().px(px(m::SPACING)).py(px(m::SPACING - (CARD_LINE - 16.0) / 2.0));
    inner = inner.child(StringView::new(proposal_said(p, beside.title.as_deref())).bold(true).dim(quiet).wrap(true).line(CARD_LINE));
    let renamed = matches!(p.change, Change::Edit { .. }) && !p.title.is_empty() && beside.title.as_deref().is_some_and(|was| !was.is_empty() && was != p.title);
    if renamed {
        inner = inner.child(detail(olo_kit::words::tr("New title"), p.title.clone()));
    }
    inner = inner.child(detail(olo_kit::words::tr("When"), when_whole(p, h24)));
    if let Some(was) = &beside.was {
        inner = inner.child(detail(olo_kit::words::tr("Was"), was.clone()));
    }
    if !p.location.is_empty() {
        inner = inner.child(detail(olo_kit::words::tr("Where"), p.location.clone()));
    }
    if !beside.calendar.is_empty() {
        inner = inner.child(detail(olo_kit::words::tr("Calendar"), beside.calendar.clone()));
    }
    if !p.notes.is_empty() {
        inner = inner.child(detail(olo_kit::words::tr("Notes"), p.notes.clone()));
    }
    let room = wrap - 2.0 * m::SPACING;
    // (The pair at the right, 8 points apart, as wide as each other where
    // they fit so, each as wide as its words where they don't.)
    let pair = |row: Element, buttons: Vec<CardButton>, on: &dyn Fn(&CardButton) -> bool, cx: &mut Cx<Calendar>| {
        let natural = |b: &CardButton| button_width(b.words, false);
        let wide = buttons.iter().map(natural).fold(0.0, f32::max);
        let matched = buttons.len() as f32 * wide + buttons.len().saturating_sub(1) as f32 * BUTTON_GAP <= room;
        let mut row = row.child(div().flex_1());
        for b in buttons {
            let w = if matched { wide } else { natural(&b) };
            let enabled = on(&b);
            row = row.child(Button::new(b.words).id(b.id).min_width(w).default(b.returns).enabled(enabled).on_click(cx.msg(b.does)));
        }
        row
    };
    // (As far under the last line as the card's edge is under them: it sat
    // tight against "…in time." and Edit…: Neon's look.)
    let row = || div().flex().flex_row().items_center().gap(px(BUTTON_GAP)).mt(px(m::TIGHT + 4.0));
    match &p.state {
        State::Waiting | State::Doing => {
            let doing = p.state == State::Doing;
            let (links, buttons): (Vec<CardButton>, Vec<CardButton>) = card_buttons(p).into_iter().partition(|b| !b.wide);
            // (Edit… a link under the details, their edge its: a button
            // alone on a row of its own read as the layout given up: Opus's
            // look. Not to be pressed on a calendar that can't be written:
            // its Save went to the server all the same: Astra's review.)
            for b in links {
                inner =
                    inner.child(div().flex().items_center().h(px(CARD_LINE)).child(LinkButton::new(b.words).line(CARD_LINE).id(b.id).enabled(!doing && !beside.read_only).on_click(cx.msg(b.does))));
            }
            if beside.read_only {
                inner = inner.child(note(olo_kit::words::tr("Its calendar can’t be changed here.").to_owned()));
            }
            let mut r = row();
            if doing {
                r = r.child(StringView::new(olo_kit::words::tr("Working…")).dim(true));
            }
            let read_only = beside.read_only;
            inner = inner.child(pair(r.into_element(), buttons, &|b| !doing && !(read_only && matches!(b.does, Msg::ProposalApprove(_))), cx));
        }
        State::Done(said) => {
            let mut r = div().flex().flex_row().items_center().gap(px(BUTTON_GAP)).child(div().flex_1().min_w_0().child(note(olo_kit::tr!("✓ {}", said))));
            if can_undo {
                // (On the line's own pitch, "✓ Added"'s baseline.)
                r = r.child(LinkButton::new("Undo").line(CARD_LINE).id(format!("undo-{}", p.id)).on_click(cx.msg(Msg::UndoProposal(p.id))));
            }
            inner = inner.child(r);
        }
        State::Cancelled => inner = inner.child(note(olo_kit::words::tr("Dismissed: nothing was changed.").to_owned())),
        State::Failed(why) => {
            let ground = pal.panel_background;
            let red = olo_theme::readable(pal.failure, ground, 4.5);
            inner = inner.child(StringView::new(why.clone()).color(style::c(red)).wrap(true).line(CARD_LINE));
            let mut buttons = vec![CardButton { words: "Dismiss", id: format!("dismiss-{}", p.id), does: Msg::ProposalCancel(p.id), returns: false, wide: true }];
            if p.retry {
                buttons.push(CardButton { words: "Try Again", id: format!("retry-{}", p.id), does: Msg::Retry(p.id), returns: false, wide: true });
            }
            inner = inner.child(pair(row().into_element(), buttons, &|_| true, cx));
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
            // (A line between rows on the document's ground: Mail's.)
            style::frame_rect(g, b, style::c(olo_theme::mix(p.document_background, p.panel_text, if p.mode == olo_theme::ThemeMode::Light { 0.10 } else { 0.18 })));
        }
    })
    .paint_key(style::key(("card", lifted)))
    .absolute()
    .inset_0();
    div().relative().w(px(wrap)).child(back).child(inner).into_element()
}

/// Between a card's Dismiss and its change: a pair (8 points, as Lead had
/// it; a whole gap read as two things apart).
const BUTTON_GAP: f32 = 8.0;

/// A card's button: its words, its id (agents read it), what pressing
/// it does, whether Return presses it (the window's default), and
/// whether it's one of the pair at the right (Dismiss, the action), as
/// wide as each other (else a link under the details: Edit…).
pub struct CardButton {
    pub words: &'static str,
    pub id: String,
    pub does: Msg,
    pub returns: bool,
    pub wide: bool,
}

/// A waiting card's buttons, as the card draws them: Edit… (not a
/// deletion's), Dismiss and its action's (Add Event…). None is the
/// window's default: Return in the question field asks the question,
/// and only that (an Approve that was took Return typed after a
/// question, with nothing else to take it: it wrote the change).
pub fn card_buttons(p: &Proposal) -> Vec<CardButton> {
    let verb = match p.change {
        Change::Create => "Add Event",
        Change::Edit { .. } => "Change Event",
        Change::Delete { .. } => "Delete Event",
    };
    let mut out = Vec::new();
    if !matches!(p.change, Change::Delete { .. }) {
        out.push(CardButton { words: "Edit…", id: format!("edit-{}", p.id), does: Msg::Propose(p.id), returns: false, wide: false });
    }
    out.push(CardButton { words: "Dismiss", id: format!("dismiss-{}", p.id), does: Msg::ProposalCancel(p.id), returns: false, wide: true });
    out.push(CardButton { words: verb, id: format!("approve-{}", p.id), does: Msg::ProposalApprove(p.id), returns: false, wide: true });
    out
}

/// A question asked, as the conversation shows it (Mail's: the same): in
/// a block (in dark a quiet one: the saturated blue was the loudest thing
/// in the column, over the cards that want an answer), its words as the
/// answer's are, not bold (bold, the column read as a stack of headings:
/// Opus's look).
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

/// A proposal's time said whole: its day and times, or its days (a
/// day's run ends on its last day: "Fri, Nov 20 – Sun, Nov 22"), all day.
pub fn when_whole(p: &Proposal, h24: bool) -> String {
    let day = |d: jiff::civil::Date| words::named_day(d, true, false);
    if !p.all_day {
        return when_said(p, h24);
    }
    let last = p.end.date().yesterday().unwrap_or(p.end.date()).max(p.start.date());
    if last == p.start.date() { olo_kit::tr!("{}, all day", day(last)) } else { olo_kit::tr!("{} – {}, all day", day(p.start.date()), day(last)) }
}

/// The demo's conversation (`OLO_CALENDAR_DEMO`: pictures, the layout
/// lint, a look at the cards with no model to ask): lunch with Kim
/// tomorrow at noon, and the demo's dinner with Dana (its Friday) half
/// an hour later, each a card waiting for Approve. Made from the demo's
/// own events as `shown` has them: none while the dinner isn't there
/// after `today`.
pub fn demo_turns(shown: &[Shown], today: jiff::civil::Date, h24: bool) -> Vec<Turn> {
    let Some(dinner) = shown.iter().filter(|s| &*s.title == "Dinner with Dana" && s.start.date() > today).min_by_key(|s| s.start) else { return Vec::new() };
    let half = jiff::SignedDuration::from_mins(30);
    let (Ok(tomorrow), Ok(start), Ok(end)) = (today.tomorrow(), dinner.start.checked_add(half), dinner.end.checked_add(half)) else { return Vec::new() };
    let said = format!("{} · {}", dinner.title, words::when(dinner.start, dinner.end, dinner.all_day, h24));
    vec![Turn {
        question: olo_kit::words::tr("Can I fit lunch with Kim in tomorrow? And move dinner with Dana half an hour later.").into(),
        answer: olo_kit::tr!("Tomorrow is free over lunch, so noon works. Nothing follows dinner with Dana on {}, so it can start half an hour later.", words::weekday_name(dinner.start.date())),
        events: vec![Pointed { href: dinner.href.to_string(), start: dinner.start, said }],
        proposals: vec![
            Proposal {
                id: 1,
                change: Change::Create,
                title: olo_kit::words::tr("Lunch with Kim").into(),
                start: tomorrow.at(12, 0, 0, 0),
                end: tomorrow.at(13, 0, 0, 0),
                all_day: false,
                location: String::new(),
                notes: String::new(),
                state: State::Waiting,
                before: None,
                dest: None,
                undo: None,
                retry: false,
                reopen: false,
                undoing: false,
            },
            Proposal {
                id: 2,
                change: Change::Edit { href: dinner.href.to_string(), from: dinner.start },
                title: dinner.title.to_string(),
                start,
                end,
                all_day: false,
                location: dinner.location.to_string(),
                notes: String::new(),
                state: State::Waiting,
                before: None,
                dest: None,
                undo: None,
                retry: false,
                reopen: false,
                undoing: false,
            },
        ],
        failed: false,
    }]
}

/// A card dismissed: one waiting, or one approved and waiting for its
/// event's day to be shown (`deferred`), whose approval is let go of then,
/// never done after. (Dismissed while it waited, it was said to be
/// dismissed only if it was still waiting: one waiting for its day stayed
/// "Working…" for good.)
pub fn dismiss(turns: &mut [Turn], deferred: &mut Vec<(u64, bool)>, id: u64) {
    let waited = deferred.iter().any(|(a, _)| *a == id);
    deferred.retain(|(a, _)| *a != id);
    if let Some(p) = turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id)
        && (matches!(p.state, State::Waiting | State::Failed(_)) || waited && p.state == State::Doing)
    {
        p.state = State::Cancelled;
    }
}

/// The approvals that waited for their events' days, as the latest look's
/// events come (`shown`: the days they're of): each card whose day is
/// among them, and whether it's to be opened in the editor; and the ids
/// of those whose day isn't, left behind (the person went elsewhere
/// before it came: never "Working…" for good). Only those still being
/// done (by their ids: dismissed, or the conversation a new one, they're
/// not, nor is another card's in their place). Each waits its own (two at
/// once, the second took the first's place: Astra's and Neon's reviews).
pub fn due(turns: &[Turn], deferred: &mut Vec<(u64, bool)>, shown: impl Fn(jiff::civil::Date) -> bool) -> Due {
    let card = |id: u64| turns.iter().flat_map(|t| &t.proposals).find(|p| p.id == id && p.state == State::Doing);
    let (mut here, mut left) = (Vec::new(), Vec::new());
    for (id, open) in std::mem::take(deferred) {
        let Some(p) = card(id) else { continue };
        match day_of(p) {
            Some(day) if shown(day) => here.push((p.clone(), open)),
            // (Left behind with what it was: opened, or approved.)
            _ => left.push((id, open)),
        }
    }
    (here, left)
}

/// What [`due`] finds: the cards whose days are here (each, and whether
/// it's to be opened), and those left behind (each id, and whether it was
/// to be opened).
pub type Due = (Vec<(Proposal, bool)>, Vec<(u64, bool)>);

/// The demo's conversation with a card in each state a card can be in,
/// for pictures of them (`OLO_CALENDAR_DEMO_CARDS=settled`): dinner's
/// move still waiting (lunch is added by the window, as its button would:
/// its Undo a real step), and a turn after whose move the server refused
/// (to be tried again) and whose deletion was dismissed.
pub fn settle_demo(turns: &mut Vec<Turn>) {
    let Some(first) = turns.first_mut() else { return };
    let [_, dinner] = &mut first.proposals[..] else { return };
    let mut moved = dinner.clone();
    moved.id = 3;
    moved.state = State::Failed(olo_kit::tr!("It couldn’t be written: {}.", "the server didn’t answer in time"));
    moved.retry = true;
    let mut gone = dinner.clone();
    gone.id = 4;
    if let Change::Edit { href, from } = &dinner.change {
        gone.change = Change::Delete { href: href.clone(), from: *from };
    }
    gone.state = State::Cancelled;
    turns.push(Turn {
        question: olo_kit::words::tr("Or would it be better to cancel dinner?").into(),
        answer: olo_kit::words::tr("Either works: moving it, or cancelling it.").into(),
        events: Vec::new(),
        proposals: vec![moved, gone],
        failed: false,
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc as A;

    use olo_theme::Hue;

    use super::*;

    /// A card dismissed while its approval waits for its event's day:
    /// nothing is done when the day shows, and the card says it was
    /// dismissed; one still waiting for its day is done then, and only it.
    /// Two waiting at once each wait for their own day (the second took
    /// the first's place, and the first said "Working…" for good: Astra's
    /// and Neon's reviews).
    #[test]
    fn a_dismissed_card_is_never_done() {
        let at = |d: i8, h: i8| jiff::civil::date(2026, 11, d).at(h, 0, 0, 0);
        let card = |id: u64, day: i8, state: State| Proposal {
            id,
            change: Change::Edit { href: "https://x/dinner.ics".into(), from: at(day, 19) },
            title: "Dinner with Dana".into(),
            start: at(day, 20),
            end: at(day, 22),
            all_day: false,
            location: String::new(),
            notes: String::new(),
            state,
            before: None,
            dest: None,
            undo: None,
            retry: false,
            reopen: false,
            undoing: false,
        };
        let any = |_: jiff::civil::Date| true;
        let due = |turns: &[Turn], deferred: &mut Vec<(u64, bool)>, shown: &dyn Fn(jiff::civil::Date) -> bool| due(turns, deferred, shown).0;
        let state = |turns: &[Turn], id: u64| turns[0].proposals.iter().find(|p| p.id == id).map(|p| p.state.clone());
        let mut turns = vec![Turn { proposals: vec![card(1, 20, State::Waiting), card(2, 20, State::Doing)], ..Turn::default() }];
        let mut deferred = vec![(2, false)];
        dismiss(&mut turns, &mut deferred, 2);
        assert_eq!((deferred.clone(), state(&turns, 2)), (Vec::new(), Some(State::Cancelled)), "dismissed while it waited for its day");
        assert!(due(&turns, &mut deferred, &any).is_empty(), "nothing done when the day shows");
        // A card waiting (not approved) dismissed: the one waiting for its
        // day is still done when its day shows, and no other.
        turns[0].proposals[0].state = State::Doing;
        let mut deferred = vec![(1, true)];
        dismiss(&mut turns, &mut deferred, 2);
        assert_eq!(due(&turns, &mut deferred, &any).iter().map(|(p, open)| (p.id, *open)).collect::<Vec<_>>(), [(1, true)]);
        assert!(deferred.is_empty(), "done once");
        // Its card gone (a new conversation): nothing.
        let mut deferred = vec![(1, false)];
        assert!(due(&[], &mut deferred, &any).is_empty());
        assert!(deferred.is_empty());
        // Two at once, on two days, both brought into one look: each done
        // as its day comes, neither in the other's place.
        let mut turns = vec![Turn { proposals: vec![card(3, 20, State::Doing), card(4, 27, State::Doing)], ..Turn::default() }];
        let mut deferred = vec![(3, false), (4, true)];
        let both = |d: jiff::civil::Date| d >= jiff::civil::date(2026, 11, 16) && d < jiff::civil::date(2026, 11, 30);
        assert_eq!(due(&turns, &mut deferred, &both).iter().map(|(p, open)| (p.id, *open)).collect::<Vec<_>>(), [(3, false), (4, true)]);
        assert!(deferred.is_empty(), "each done once");
        // One whose day the latest look doesn't have (the person went
        // elsewhere first): said left behind, not waiting for good.
        let mut deferred = vec![(3, false), (4, true)];
        let week = |d: jiff::civil::Date| d >= jiff::civil::date(2026, 11, 16) && d < jiff::civil::date(2026, 11, 23);
        let (here, left) = super::due(&turns, &mut deferred, week);
        assert_eq!((here.iter().map(|(p, _)| p.id).collect::<Vec<_>>(), left), (vec![3], vec![(4, true)]));
        // (Left behind as an Edit…: its Try Again opens the window again,
        // never writes; an approval's approves.)
        let edit = Proposal { reopen: true, ..card(4, 27, State::Failed("left".into())) };
        assert_eq!((again(&edit), again(&card(3, 20, State::Failed("left".into())))), (Again::Open, Again::Approve));
        assert!(deferred.is_empty());
        // A failed card dismissed: dismissed.
        turns[0].proposals[0].state = State::Failed("refused".into());
        dismiss(&mut turns, &mut Vec::new(), 3);
        assert_eq!(state(&turns, 3), Some(State::Cancelled));
    }

    /// A change's card says what it changes its event from only as far as
    /// it differs: the times where the day stays, day and times where it
    /// moves, nothing for a rename; its title says what's done to which
    /// event, a rename by its old title, with no time (the When line has
    /// it); a change's event is shown on the day it was on when proposed.
    #[test]
    fn a_card_says_each_thing_once() {
        let friday = jiff::civil::date(2026, 11, 20);
        let p = Proposal {
            id: 1,
            change: Change::Edit { href: "https://x/dinner.ics".into(), from: friday.at(19, 30, 0, 0) },
            title: "Dinner with Dana".into(),
            start: friday.at(20, 0, 0, 0),
            end: friday.at(22, 30, 0, 0),
            all_day: false,
            location: String::new(),
            notes: String::new(),
            state: State::Waiting,
            before: None,
            dest: None,
            undo: None,
            retry: false,
            reopen: false,
            undoing: false,
        };
        assert_eq!(was_said(friday.at(19, 30, 0, 0), friday.at(22, 0, 0, 0), false, &p, false).as_deref(), Some("7:30 PM – 10 PM"));
        let thursday = jiff::civil::date(2026, 11, 19);
        assert_eq!(was_said(thursday.at(19, 30, 0, 0), thursday.at(22, 0, 0, 0), false, &p, false).as_deref(), Some("Thu, Nov 19, 7:30 PM – 10 PM"));
        assert_eq!(was_said(p.start, p.end, false, &p, false), None, "a rename keeps its times: no Was");
        assert_eq!(proposal_said(&p, Some("Dentist")), "Change “Dentist”");
        assert_eq!(proposal_said(&p, None), "Change “Dinner with Dana”");
        let delete = Proposal { change: Change::Delete { href: "x".into(), from: friday.at(19, 30, 0, 0) }, title: String::new(), ..p.clone() };
        assert_eq!(proposal_said(&delete, Some("Dentist")), "Delete “Dentist”");
        assert_eq!(proposal_said(&Proposal { change: Change::Create, ..p.clone() }, Some("Dentist")), "Add “Dinner with Dana”");
        // (A repeating event's occurrence moved to Thursday: shown there.)
        assert_eq!(day_of(&p), Some(friday));
        let moved = Proposal { before: Some(Before { start: thursday.at(19, 30, 0, 0), end: thursday.at(22, 0, 0, 0), ..Before::default() }), ..p.clone() };
        assert_eq!(day_of(&moved), Some(thursday));
        assert_eq!(day_of(&Proposal { change: Change::Create, ..p }), None);
    }

    fn shown(title: &str, start: DateTime, end: DateTime) -> Shown {
        Shown {
            cal: 0,
            href: A::from(format!("https://x/{title}.ics").as_str()),
            title: A::from(title),
            location: A::from(""),
            start,
            end,
            all_day: false,
            hue: Hue::Blue,
            id: None,
            repeats: false,
            tentative: false,
            going: None,
            editable: true,
            free: false,
        }
    }

    /// About ten, each asked once and short enough for one line; the
    /// day's become tomorrow's after five in the evening.
    #[test]
    fn suggestions_follow_the_day() {
        let morning = suggestions(9);
        assert!((8..=12).contains(&morning.len()));
        let mut seen = morning.clone();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), morning.len(), "none twice");
        assert_eq!(morning[0], "What’s on today?");
        for q in morning.iter().chain(&suggestions(19)) {
            assert!(q.chars().count() <= 40, "too long for one line: {q}");
        }
        assert_eq!(suggestions(19)[0], "What’s on tomorrow?");
        assert!(suggestions(19).contains(&"When am I free tomorrow?".to_owned()));
    }

    /// The demo's conversation: made from its own events, each change a
    /// card waiting for Approve; none once its dinner has gone by.
    #[test]
    fn the_demo_proposes_and_waits() {
        let (wednesday, friday) = (jiff::civil::date(2026, 11, 18), jiff::civil::date(2026, 11, 20));
        let events = vec![shown("Standup", wednesday.at(9, 30, 0, 0), wednesday.at(9, 45, 0, 0)), shown("Dinner with Dana", friday.at(19, 30, 0, 0), friday.at(22, 0, 0, 0))];
        let turns = demo_turns(&events, wednesday, false);
        assert_eq!(turns.len(), 1);
        let (t, p) = (&turns[0], &turns[0].proposals);
        assert!(p.iter().all(|p| p.state == State::Waiting), "nothing is written until approved");
        assert_eq!((p[0].change.clone(), proposal_said(&p[0], None), when_whole(&p[0], false)), (Change::Create, "Add “Lunch with Kim”".to_owned(), "Thu, Nov 19, 12 PM – 1 PM".to_owned()));
        assert_eq!(p[1].change, Change::Edit { href: "https://x/Dinner with Dana.ics".into(), from: friday.at(19, 30, 0, 0) });
        assert_eq!((proposal_said(&p[1], Some("Dinner with Dana")), when_whole(&p[1], false)), ("Change “Dinner with Dana”".to_owned(), "Fri, Nov 20, 8 PM – 10:30 PM".to_owned()));
        assert!(t.answer.contains("on Friday"), "{}", t.answer);
        assert_eq!((t.events.len(), t.events[0].start), (1, friday.at(19, 30, 0, 0)));
        assert!(demo_turns(&events, friday, false).is_empty());
        // No card's button is the window's default: Return in the question
        // field asks the question and writes nothing. Each card has one
        // button that approves it, by its own id; a deletion no Edit….
        for c in p {
            let buttons = card_buttons(c);
            assert!(buttons.iter().all(|b| !b.returns), "{}", proposal_said(c, None));
            assert_eq!(buttons.iter().filter(|b| matches!(b.does, Msg::ProposalApprove(id) if id == c.id)).count(), 1);
        }
        let delete = Proposal { change: Change::Delete { href: "x".into(), from: friday.at(19, 30, 0, 0) }, ..p[1].clone() };
        assert_eq!(card_buttons(&delete).iter().map(|b| b.words).collect::<Vec<_>>(), ["Dismiss", "Delete Event"]);
        // (Its time said whole: a run of days to its last day.)
        let away = Proposal { all_day: true, start: friday.at(0, 0, 0, 0), end: jiff::civil::date(2026, 11, 23).at(0, 0, 0, 0), ..p[0].clone() };
        assert_eq!(when_whole(&away, false), "Fri, Nov 20 – Sun, Nov 22, all day");
    }

    /// The events as the model has them: numbered, each with when, its
    /// weekday, its title and calendar, and what else matters; and the
    /// model is told the day, the zone and that it only proposes.
    #[test]
    fn the_events_as_the_model_is_given_them() {
        let day = jiff::civil::date(2026, 11, 18);
        let mut review = shown("Design review", day.at(14, 0, 0, 0), day.at(15, 30, 0, 0));
        review.location = A::from("Room 2");
        review.going = Some(Answer::NotYet);
        let mut release = shown("Release 2.4", day.tomorrow().unwrap().at(0, 0, 0, 0), jiff::civil::date(2026, 11, 21).at(0, 0, 0, 0));
        release.all_day = true;
        let mut standup = shown("Stand|up", day.tomorrow().unwrap().at(9, 30, 0, 0), day.tomorrow().unwrap().at(9, 45, 0, 0));
        standup.repeats = true;
        let (lines, index) = listing(&[review.clone(), release, standup], |_| "Work".to_owned());
        assert_eq!(
            lines,
            "1 | 2026-11-18 14:00 to 15:30 (Wed) | Design review | Work | at Room 2, invitation not answered\n\
2 | 2026-11-19 to 2026-11-20 all day (Thu) | Release 2.4 | Work\n\
3 | 2026-11-19 09:30 to 09:45 (Thu) | Stand up | Work | repeats\n"
        );
        assert_eq!(index[0], ("https://x/Design review.ics".to_owned(), day.at(14, 0, 0, 0)));
        let s = system(day.at(10, 30, 0, 0), "Europe/Amsterdam", &["Work".to_owned(), "Home".to_owned()], &lines, false);
        assert!(s.contains("It is now Wednesday, 2026-11-18 10:30") && s.contains("Europe/Amsterdam") && s.contains("Their calendars: Work, Home."));
        assert!(s.contains("never \"I've added\"") && s.contains("nothing is written until they approve it") && s.ends_with(&lines) && s.contains("12-hour times"));
        assert_eq!(schema()["required"], json!(["answer", "events", "changes"]));
    }

    /// An answer read: its words; the events it points to, by number
    /// (one twice, or that names none, passed over); what it proposes, of
    /// each kind, every one waiting for the person (a date alone is its
    /// midnight; one that ends before it starts, has no title, or names
    /// no event, passed over; an edit keeps what it doesn't say).
    #[test]
    fn an_answer_is_read_and_nothing_is_written() {
        let day = jiff::civil::date(2026, 11, 18);
        let all = [shown("Design review", day.at(14, 0, 0, 0), day.at(15, 30, 0, 0)), shown("Interview", day.at(15, 0, 0, 0), day.at(15, 45, 0, 0))];
        let (_, index) = listing(&all, |_| "Work".to_owned());
        let v = json!({
            "answer": " Two things, and they overlap. I can move the interview. ",
            "events": [2, 1, 2, 9, 0],
            "changes": [
                {"kind": "create", "event": 0, "title": "Lunch", "start": "2026-11-19T12:00", "end": "2026-11-19T13:00", "all_day": false, "location": "", "notes": ""},
                {"kind": "create", "event": 0, "title": "Day off", "start": "2026-11-20", "end": "2026-11-21", "all_day": true, "location": "", "notes": "Booked"},
                {"kind": "create", "event": 0, "title": "Backwards", "start": "2026-11-19T13:00", "end": "2026-11-19T12:00", "all_day": false, "location": "", "notes": ""},
                {"kind": "create", "event": 0, "title": " ", "start": "2026-11-19T12:00", "end": "2026-11-19T13:00", "all_day": false, "location": "", "notes": ""},
                {"kind": "edit", "event": 2, "title": "", "start": "2026-11-18T16:00", "end": "2026-11-18T16:45", "all_day": false, "location": "Room 4", "notes": ""},
                {"kind": "edit", "event": 9, "title": "Nothing", "start": "", "end": "", "all_day": false, "location": "", "notes": ""},
                {"kind": "delete", "event": 1, "title": "", "start": "", "end": "", "all_day": false, "location": "", "notes": ""}
            ]
        });
        // (Work can be written; Home not.)
        let calendars = [("Work".to_owned(), true)];
        let (words, events, proposals) = read(&v, &index, &all, &calendars, false);
        assert_eq!(words, "Two things, and they overlap. I can move the interview.");
        assert_eq!(events.iter().map(|e| e.said.as_str()).collect::<Vec<_>>(), ["Interview · 3 PM – 3:45 PM", "Design review · 2 PM – 3:30 PM"]);
        assert_eq!(events[0].start, day.at(15, 0, 0, 0));
        assert_eq!(proposals.len(), 4);
        assert!(proposals.iter().all(|p| p.state == State::Waiting), "each waits for the person");
        assert_eq!((proposal_said(&proposals[0], None), when_whole(&proposals[0], false)), ("Add “Lunch”".to_owned(), "Thu, Nov 19, 12 PM – 1 PM".to_owned()));
        assert_eq!(
            (proposal_said(&proposals[1], None), when_whole(&proposals[1], true), proposals[1].all_day, proposals[1].notes.as_str()),
            ("Add “Day off”".to_owned(), "Fri, Nov 20, all day".to_owned(), true, "Booked")
        );
        assert_eq!(proposals[2].change, Change::Edit { href: "https://x/Interview.ics".into(), from: day.at(15, 0, 0, 0) });
        assert_eq!(
            (proposal_said(&proposals[2], Some("Interview")), when_whole(&proposals[2], false), proposals[2].location.as_str()),
            ("Change “Interview”".to_owned(), "Wed, Nov 18, 4 PM – 4:45 PM".to_owned(), "Room 4")
        );
        assert_eq!(proposals[3].change, Change::Delete { href: "https://x/Design review.ics".into(), from: day.at(14, 0, 0, 0) });
        assert_eq!((proposal_said(&proposals[3], Some("Design review")), when_whole(&proposals[3], false)), ("Delete “Design review”".to_owned(), "Wed, Nov 18, 2 PM – 3:30 PM".to_owned()));
        // (Nothing there to read: nothing.)
        // (Each change's event as it is, from the listing itself, wherever
        // its day is: its title, times and calendar, and whether that can
        // be written.)
        let interview = proposals[2].before.as_ref().unwrap();
        assert_eq!((interview.title.as_str(), interview.start, interview.calendar.as_str(), interview.read_only), ("Interview", day.at(15, 0, 0, 0), "Work", false));
        assert!(read(&v, &index, &all, &[("Home".to_owned(), false)], false).2[3].before.as_ref().is_some_and(|b| b.read_only && b.calendar == "Home"));
        assert_eq!(read(&json!({}), &index, &all, &calendars, false), (String::new(), Vec::new(), Vec::new()));
    }
}
