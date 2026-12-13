//! Calendar: every connected calendar in one (Ben, 2026-11-17: "build a
//! beautiful olo native calendar app … any number of google calendars (eg
//! from multiple google accounts) as well as any number of fastmail
//! calendars … aggregate all the connected calendar sources into one
//! unified calendar view, and also support read and write actions").
//!
//! - model.rs: the calendars kept, read, and their occurrences on the
//!   person's clock; layout.rs: where those go in a month and in a day.
//! - sync.rs: calendars in step with their servers, on workers; the demo.
//! - view.rs: the window (the small month and the calendars down the
//!   left; Day, Week, Month and Agenda); month.rs: the month.
//! - words.rs: days and times in words.
//!
//! The engine is crates/calendar (HACKING.md, "Calendar's engine").
//!
//! `olo-calendar --print [--from YYYY-MM-DD] [--days N]` prints what's on
//! (from what's kept; the demo's, with `OLO_CALENDAR_DEMO=1`) as JSON,
//! for agents and scripts, with no window.

mod agenda;
mod assistant;
mod edit;
mod editor;
mod glance;
mod layout;
mod model;
mod month;
mod preview;
mod service;
mod sync;
mod view;
mod week;
mod words;

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use jiff::{Zoned, civil::Date, tz::TimeZone};
use olo_calendar::{dav, event::{GuestEdit, GuestUndo, When}};
use olo_kit::{
    Cx, Element, ScrollHandle, View, WindowOptions,
    due::Due,
    instance::{self, Launch},
};
use olo_theme::Hue;
use serde::{Deserialize, Serialize};

use crate::{
    model::{Book, Cal, Choices, Shown},
    sync::Source,
};

pub const APP_ID: &str = "olo.calendar";
/// How often the servers are asked what changed, while the window's open.
const SYNC_EVERY: Duration = Duration::from_secs(15 * 60);
/// Coming back to the window after this long asks at once.
const SYNC_ON_RETURN: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Day,
    Week,
    #[default]
    Month,
    Agenda,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Day, Mode::Week, Mode::Month, Mode::Agenda];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Day => "Day",
            Mode::Week => "Week",
            Mode::Month => "Month",
            Mode::Agenda => "Agenda",
        }
    }
}

/// What Calendar keeps (`$XDG_CONFIG_HOME/olo/calendar.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    /// The day weeks start on (0 Monday … 6 Sunday); None: as the
    /// person's region has it.
    pub week_start: Option<u8>,
    pub sidebar: bool,
    /// The assistant shown beside the views.
    pub assistant: bool,
    /// The preview pane under the views (`preview.rs`).
    pub preview: bool,
    pub choices: Choices,
    /// The calendar the last new event went in (its address).
    pub calendar: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { mode: Mode::Month, week_start: None, sidebar: true, assistant: false, preview: true, choices: Choices::default(), calendar: None }
    }
}

pub(crate) fn settings_path() -> std::path::PathBuf {
    olo_kit::config_dir().join("calendar.json")
}

fn month_first() -> bool {
    use olo_kit::widgets::month::{DateOrder, date_order};
    date_order() == DateOrder::MonthDayYear
}

/// Now, on the person's clock (`OLO_CALENDAR_NOW=2026-11-18T10:30`: a
/// test's own now, so its pictures are the same every day).
pub fn now(zone: &TimeZone) -> Zoned {
    if let Ok(fixed) = std::env::var("OLO_CALENDAR_NOW")
        && let Ok(at) = fixed.parse::<jiff::civil::DateTime>()
        && let Ok(z) = at.to_zoned(zone.clone())
    {
        return z;
    }
    Zoned::now().with_time_zone(zone.clone())
}

/// How an account's calendars stand with its server.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    pub syncing: bool,
    pub error: Option<dav::Error>,
    /// When it was last in step.
    pub synced: Option<std::time::SystemTime>,
}

/// What tells one occurrence shown from another.
pub type Key = (usize, Arc<str>, jiff::civil::DateTime);

#[derive(Clone)]
pub enum Msg {
    /// A card's Undo (its change taken back), and a failed card's Try
    /// Again.
    UndoProposal(u64),
    Retry(u64),
    /// The accounts, and what's kept of their calendars, read.
    Loaded(Vec<Source>, Vec<Arc<Cal>>),
    /// An account (by its id) asked what changed: its calendars now, if
    /// anything did.
    Synced(String, Option<Vec<Arc<Cal>>>, Result<(), dav::Error>),
    /// The occurrences from a day to another, worked out (answer `n`).
    Shown(u64, Date, Date, Arc<Vec<Shown>>),
    /// The clock's 12- or 24-hour style.
    Clock(bool),
    Mode(Mode),
    /// Show this day.
    Go(Date),
    /// The small month turned to this year and month.
    Mini(i16, i8),
    /// A calendar (by its place) shown or not.
    Show(usize, bool),
    Select(Option<Key>),
    /// The list of accounts changed (Preferences ▸ Integrations).
    Accounts,
    /// The occurrence opened in the editor (a double-click, Return).
    Open(Key),
    /// A new event, starting then, or all that day (the editor opened
    /// for it).
    New(jiff::civil::DateTime, bool),
    /// The editor's Save, and its Delete.
    Save(Box<editor::Saving>),
    Delete(Box<Deletion>),
    /// The answer to "only this one, or all?" (or "delete it?").
    Asked(Option<usize>),
    /// Something written to a calendar's server (its account, the
    /// calendar as it is now), and how it went.
    Wrote(String, Arc<Cal>, Result<Vec<GuestUndo>, dav::Error>, Option<u64>, Option<ReplyStep>),
    /// Show this occurrence (its event's address, its start on the
    /// person's clock): a reminder's Show.
    Reveal(String, jiff::civil::DateTime),
    /// The occurrence dragged among the hours, let go: it starts then
    /// (the person's clock), as long as it was.
    Move(Key, jiff::civil::DateTime),
    /// Its end dragged, let go: it ends then, starting when it did.
    Stretch(Key, jiff::civil::DateTime),
    SaveGuest(Box<editor::Invitation>, GuestEdit),
    /// What a search found (answer `n`).
    Found(u64, model::Found),
    /// The assistant's answer, as it comes.
    Assistant(assistant::Asked),
    /// One of what an answer proposes (by its id):
    /// opened in the event's window, to save or not.
    Propose(u64),
    /// One of what an answer proposes, approved (written as the editor's
    /// Save or Delete would write it), or cancelled (nothing written).
    ProposalApprove(u64),
    ProposalCancel(u64),
    /// One of what was found chosen (a click), or gone to (twice, Return).
    FoundChoose(usize),
    FoundOpen(usize),
}

/// How far a search looks, from today: back, and on (days).
const FIND_BACK: i32 = 366;
const FIND_ON: i32 = 2 * 366;
/// The most it lists.
pub const FOUND_MOST: usize = 500;

/// What takes a change back (Edit ▸ Undo and Redo: `olo_kit::undo`, as
/// every app's): the event's text as it was before, put back at its
/// address, or an event taken out again.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// The calendar and account changed.
    calendar: String,
    account: String,
    back: Back,
    /// Its own number: a card's Undo takes back its own step, never
    /// another of the same name (Astra's review).
    token: u64,
}

#[derive(Debug, Clone, PartialEq)]
enum Back {
    /// The event at this address, as it was (its whole text).
    Put(String, String),
    /// The event at this address, gone again.
    Remove(String),
    /// The new event with this UID, gone again (its address isn't known
    /// until it's written).
    RemoveNew(String),
    Reply { href: String, statuses: Vec<GuestUndo> },
}

#[derive(Debug, Clone)]
pub struct ReplyStep {
    href: String,
    name: String,
    purpose: olo_kit::undo::Purpose,
}

struct PendingWrite {
    account: String,
    calendar: String,
    job: sync::Job,
    proposal: Option<u64>,
    reply: Option<ReplyStep>,
}

/// An event being dragged among the hours (the week's, the day's).
#[derive(Debug, Clone, PartialEq)]
pub struct Drag {
    pub key: Key,
    /// Where the press was, in the hours' drawing.
    pub from: olo_kit::Point<olo_kit::Pixels>,
    /// How far under the event's top the press was, and how long the
    /// event is (minutes).
    pub grab: f32,
    pub lasts: f32,
    /// Where it is, and where it would go: a day and a start (minutes of
    /// the day, by quarter hours). None until the pointer has gone a few
    /// points: a click selects, it doesn't move.
    pub was: (Date, i32),
    pub to: Option<(Date, i32)>,
    /// Its end is what's dragged (its bottom edge), on this day: `to` is
    /// then that day and when it would end (minutes of it, up to 1440).
    pub end: Option<Date>,
}

/// A question the assistant is answering.
pub struct Asking {
    n: u64,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    pub question: String,
    /// The answer's words as far as they've come, and the model's name.
    pub so_far: String,
    pub model: String,
}

/// An event being dragged among the days (the month's, the week's
/// whole-day strip): it goes by whole days, at the time it has.
#[derive(Debug, Clone, PartialEq)]
pub struct DayDrag {
    pub key: Key,
    /// Where the press was, in the drawing.
    pub from: olo_kit::Point<olo_kit::Pixels>,
    /// How many days after its first the day pressed was.
    pub grab: i32,
    /// Its first day, how many days it's on, and the row it's drawn in
    /// (of its week's, of the strip's).
    pub was: Date,
    pub days: i32,
    pub lane: usize,
    /// The first day it would have. None until the pointer has gone a
    /// few points: a click selects, it doesn't move.
    pub to: Option<Date>,
}

/// `--show HREF START` among a launch's arguments: the occurrence to show.
fn to_reveal(args: &[String]) -> Option<(String, jiff::civil::DateTime)> {
    let at = args.iter().position(|a| a == "--show")?;
    Some((args.get(at + 1)?.clone(), args.get(at + 2)?.parse().ok()?))
}

/// A change waiting for the person's answer: which occurrences of a
/// repeating event it's for, or whether to delete at all; and the
/// assistant's proposal it's for, if it's one (its card done or
/// dismissed by the answer).
enum Waiting {
    /// Its calendar by its address too: the calendars read again while
    /// the question was open, its place was another's, and the answer
    /// wrote there (Astra's review).
    Save(editor::Saving, Option<u64>, String),
    /// A repeating event's occurrence: only it, or all.
    DeleteWhich(Deletion, Option<u64>),
    GuestSave(editor::Invitation, GuestEdit),
}

/// An event to delete, tied to the calendar's account across refreshes.
#[derive(Debug, Clone)]
pub struct Deletion {
    account: String,
    calendar: String,
    href: String,
    id: Option<When>,
    title: String,
    guest: bool,
}

pub struct Calendar {
    pub settings: Settings,
    demo: bool,
    /// The demo's conversation is to come once its events are shown
    /// (`assistant::demo_turns`; not after a reload, which keeps its own).
    demo_due: bool,
    pub zone: TimeZone,
    pub h24: bool,
    pub today: Date,
    /// The day the view is at.
    pub cursor: Date,
    /// The month the small month shows.
    pub mini: (i16, i8),
    pub sources: Vec<Source>,
    pub book: Arc<Book>,
    /// Goes up whenever what's shown could differ: the book, the choices.
    generation: u64,
    /// The occurrences worked out, the days they cover, and for which
    /// generation.
    pub shown: Arc<Vec<Shown>>,
    /// Goes up whenever `shown` is another list.
    pub shown_version: u64,
    covered: Option<(Date, Date, u64)>,
    /// The generation `shown` was worked out for.
    shown_for: u64,
    asking: u64,
    pub selected: Option<Key>,
    /// The preview pane, and what it was last told (`preview.rs`).
    pub preview: olo_kit::Child<preview::Pane>,
    pub preview_told: preview::Told,
    /// An occurrence to select once it's among those shown ([`Msg::Reveal`]).
    reveal: Option<(String, jiff::civil::DateTime)>,
    /// An event pressed among the hours, dragged to another time or day.
    pub drag: Option<Drag>,
    /// An event being dragged among the days.
    pub day_drag: Option<DayDrag>,
    /// The assistant: the field to ask in, the conversation, and the
    /// question being answered.
    pub question: olo_kit::Child<olo_kit::widgets::TextField>,
    pub turns: Vec<assistant::Turn>,
    pub answering: Option<Asking>,
    asks: u64,
    /// A proposal (its id) approved, or opened to edit (`true`), whose
    /// event wasn't among those shown: done once its day is, if it's still
    /// being done (dismissed, or the conversation new, it's let go of).
    /// Approvals (and Edit…s) waiting for their events' days to be shown,
    /// each its own: two at once, the second took the first's place.
    approving: Vec<(u64, bool)>,
    /// The days whose occurrences have come (asked for isn't come: an
    /// event of a day asked for and not yet here was said not to be
    /// there: Astra's and Neon's reviews).
    shown_range: Option<(Date, Date, u64)>,
    /// The proposal the next write is for (its card done once it's
    /// written), and the next proposal's id.
    writing_for: Option<u64>,
    proposals: u64,
    pub chat_scroll: ScrollHandle,
    /// Whether the conversation had its scroll bar when last drawn.
    pub chat_bar: bool,
    /// The conversation to be shown at its end when it next shows.
    pub chat_end_due: bool,
    /// The assistant's column and the calendars': beside the days while
    /// there's room, else giving way, in front alone when asked for (the
    /// kit's SidePane; View ▸ Show Assistant and Show Calendars).
    pub assistant_pane: olo_kit::widgets::SidePane,
    pub sidebar_pane: olo_kit::widgets::SidePane,
    /// The preview has room under the days, as laid out last (View ▸
    /// Show Preview is dimmed where it hasn't).
    pub preview_fits: bool,
    /// The month's weeks, scrolled in a window too short for them.
    pub month_scroll: ScrollHandle,
    /// What the event selected will be, once its move is written.
    moved_to: Option<Key>,
    /// The changes made here, to take back and make again.
    pub history: olo_kit::undo::History<Change>,
    /// Find: the search field, what's being looked for (empty: nothing),
    /// what was found for it, and which of that is chosen.
    pub search: olo_kit::Child<olo_kit::search::SearchField>,
    pub finding: String,
    pub found: Arc<Vec<Shown>>,
    /// How many there were in all (what's listed may be fewer), and
    /// which of the list is the first from today on.
    pub found_total: usize,
    found_upcoming: usize,
    pub found_version: u64,
    /// The search asked last (one overtaken gives up, and its answer is
    /// left), and what the answer showing was for.
    finding_n: Arc<std::sync::atomic::AtomicU64>,
    found_for: String,
    pub found_chosen: Option<usize>,
    pub found_scroll: ScrollHandle,
    /// What the change being made is called and is for, where it isn't
    /// what its job says (a drag's "Move"; an undo's or redo's own step).
    naming: Option<(String, olo_kit::undo::Purpose)>,
    pub standing: HashMap<String, Standing>,
    /// Nothing's been read from disk yet.
    pub loading: bool,
    last_sync: Option<Instant>,
    due: Due,
    pub calendars_scroll: ScrollHandle,
    pub hours_scroll: ScrollHandle,
    hours_placed: bool,
    pub agenda_scroll: ScrollHandle,
    editor: Option<olo_kit::WindowHandle<editor::Editor>>,
    /// The accounts' file followed (kept while the window is).
    _accounts: Option<olo_kit::watch::Watch>,
    waiting: Option<Waiting>,
    /// Repeating events' questions waiting for the one open to be answered
    /// (a card's, the editor's): asked in turn. One asked over another
    /// took its place, and the first's answer wrote the second (Astra's and
    /// Neon's reviews).
    asking_next: std::collections::VecDeque<Waiting>,
    /// The numbers of Edit ▸ Undo's steps as they stand, the last on top,
    /// and the last number given.
    undo_tokens: Vec<u64>,
    redo_tokens: Vec<u64>,
    tokens: u64,
    /// What's to be written, in order: the calendar's account and
    /// address, and the job. One at a time an account, and never while
    /// it's being asked what changed.
    writes: std::collections::VecDeque<PendingWrite>,
    /// How many are being written now.
    pub writing: usize,
}

/// What's kept across an upgrade in place.
#[derive(Serialize, Deserialize)]
struct Saved {
    cursor: String,
    mode: Mode,
    /// What was being looked for (Find).
    #[serde(default)]
    finding: String,
    /// The assistant's conversation: each question, its answer, and
    /// whether that went wrong. (What an answer pointed to isn't kept:
    /// its words are.)
    #[serde(default)]
    turns: Vec<(String, String, bool)>,
}

impl Calendar {
    fn new(cx: &mut Cx<Self>) -> Calendar {
        let demo = sync::demo();
        let mut settings: Settings = if demo { Settings::default() } else { olo_kit::store::load(&settings_path()).unwrap_or_default() };
        let zone = TimeZone::system();
        let today = now(&zone).date();
        let mut cursor = today;
        let mut finding = String::new();
        let mut turns: Vec<assistant::Turn> = Vec::new();
        let mut demo_due = demo;
        if let Some(saved) = olo_kit::restored_state().and_then(|s| serde_json::from_str::<Saved>(&s).ok()) {
            settings.mode = saved.mode;
            cursor = saved.cursor.parse().unwrap_or(today);
            finding = saved.finding;
            turns = saved.turns.into_iter().map(|(question, answer, failed)| assistant::Turn { question, answer, failed, ..Default::default() }).collect();
            demo_due = false;
        }
        // The assistant's field: Return asks.
        let question = olo_kit::widgets::text_field(cx, |f| f.name("Question").hint("Ask about your calendars"));
        cx.subscribe(&question, |v: &mut Calendar, e: &olo_kit::widgets::TextFieldEvent, cx| {
            if matches!(e, olo_kit::widgets::TextFieldEvent::Entered) {
                v.ask_typed(cx);
            }
        });
        let clock = cx.messenger();
        olo_kit::settings::watch(move |s| {
            clock.send(Msg::Clock(s.clock.twenty_four_hour));
        });
        cx.work(move || sync::load(today), |(sources, cals)| Msg::Loaded(sources, cals.into_iter().map(Arc::new).collect()));
        // Find: what's typed is looked for as it's typed; Return goes to
        // the one chosen (the first, with none).
        let search = olo_kit::search::search_field(cx, "Search");
        cx.subscribe(&search, |v: &mut Calendar, e: &olo_kit::search::SearchEvent, cx| match e {
            olo_kit::search::SearchEvent::Changed => {
                let text = v.search.read(cx).text(cx).to_owned();
                v.find(text, cx);
            }
            olo_kit::search::SearchEvent::Entered => {
                // (With none chosen: the first to come, the list's top.)
                if !v.found.is_empty() {
                    cx.send(Msg::FoundOpen(v.found_chosen.unwrap_or(v.found_upcoming.min(v.found.len() - 1))));
                }
            }
        });
        // (A search under way before an upgrade: looked for again as the
        // calendars are read.)
        if !finding.is_empty() {
            let text = finding.clone();
            search.update(cx, |f, cx| f.set_text(text, cx));
        }
        let mut v = Calendar {
            settings,
            demo,
            demo_due,
            zone,
            h24: olo_kit::when::twenty_four_hour(),
            today,
            cursor,
            mini: (cursor.year(), cursor.month()),
            sources: Vec::new(),
            book: Arc::new(Book::default()),
            generation: 0,
            shown: Arc::new(Vec::new()),
            shown_version: 0,
            covered: None,
            shown_for: 0,
            asking: 0,
            selected: None,
            preview: preview::Pane::new(cx),
            preview_told: None,
            reveal: None,
            drag: None,
            day_drag: None,
            question,
            turns,
            answering: None,
            asks: 0,
            approving: Vec::new(),
            shown_range: None,
            writing_for: None,
            proposals: 100,
            chat_scroll: ScrollHandle::new(),
            chat_bar: false,
            chat_end_due: false,
            assistant_pane: olo_kit::widgets::SidePane::new(view::ASSISTANT, view::ASSISTANT_MIN).first(olo_kit::widgets::Front::Rest),
            sidebar_pane: olo_kit::widgets::SidePane::new(view::SIDEBAR, view::SIDEBAR).first(olo_kit::widgets::Front::Rest),
            preview_fits: true,
            month_scroll: ScrollHandle::new(),
            moved_to: None,
            history: Default::default(),
            search,
            finding,
            found: Arc::new(Vec::new()),
            found_total: 0,
            found_upcoming: 0,
            found_version: 0,
            finding_n: Default::default(),
            found_for: String::new(),
            found_chosen: None,
            found_scroll: ScrollHandle::new(),
            naming: None,
            standing: HashMap::new(),
            loading: true,
            last_sync: None,
            due: Due::default(),
            calendars_scroll: ScrollHandle::new(),
            hours_scroll: ScrollHandle::new(),
            hours_placed: false,
            editor: None,
            _accounts: None,
            waiting: None,
            asking_next: Default::default(),
            undo_tokens: Vec::new(),
            redo_tokens: Vec::new(),
            tokens: 0,
            writes: Default::default(),
            writing: 0,
            agenda_scroll: ScrollHandle::new(),
        };
        v.place_hours(cx);
        // An account added or removed in Preferences shows here at once.
        if !demo {
            let changed = cx.messenger();
            v._accounts = olo_kit::watch::watch(olo_calendar::account::watched(), move |_| {
                changed.send(Msg::Accounts);
            });
        }
        v.wake_when_due(cx);
        // Started to show something (a reminder's Show, the window shut).
        if let Some((href, start)) = to_reveal(&std::env::args().skip(1).collect::<Vec<_>>()) {
            v.reveal = Some((href, start));
            v.go(start.date(), cx);
        }
        v
    }

    /// The occurrence asked for is selected, once it's among those
    /// shown; asked for and not there (deleted meanwhile, its calendar
    /// hidden), it's let go when its day has been worked out.
    fn try_reveal(&mut self) {
        let Some((href, start)) = &self.reveal else { return };
        if let Some(s) = self.shown.iter().find(|s| &*s.href == href.as_str() && s.start == *start) {
            self.selected = Some(s.key());
            self.reveal = None;
        } else if !self.loading && self.covered.is_some_and(|(from, to, generation)| generation == self.generation && from <= start.date() && start.date() <= to) && self.shown_for == self.generation {
            self.reveal = None;
        }
    }

    /// The hours, the first time they show, start a little before the
    /// working day (once they're laid out: there's nothing to scroll
    /// before); after that they're where the person left them.
    fn place_hours(&mut self, cx: &mut Cx<Self>) {
        if self.hours_placed || !matches!(self.settings.mode, Mode::Day | Mode::Week) {
            return;
        }
        self.hours_placed = true;
        let t = now(&self.zone);
        self.hours_scroll.set_offset_once_laid_out(cx, olo_kit::point(olo_kit::px(0.0), olo_kit::px(-week::starting_offset(t.hour()))));
        // The hour now too, with the half hour before it, where the hours
        // show too few for both (a window a third of a screen high opened
        // on 7 to 8 AM, now at 10:30 out of sight; Codex, 2026-11-19): it
        // moves only if that isn't in view already.
        let at = (t.hour() as f32 + t.minute() as f32 / 60.0) * week::HOUR;
        self.hours_scroll.reveal(cx, olo_kit::px(at - week::HOUR / 2.0), olo_kit::px(at + week::HOUR));
    }

    /// The calendars a new event can go in: those shown that may be
    /// written to, by their place in the book.
    fn writable(&self) -> Vec<(usize, String)> {
        self.book.cals.iter().enumerate().filter(|(_, c)| c.kept.writable && !self.settings.choices.hidden.contains(&c.kept.href)).map(|(i, c)| (i, c.kept.name.clone())).collect()
    }

    /// The editor, for a new event starting at `start`.
    pub fn open_new(&mut self, start: jiff::civil::DateTime, all_day: bool, cx: &mut Cx<Self>) {
        if let Some(opening) = self.opening_new(start, all_day, cx) {
            self.open_editor(opening, cx);
        }
    }

    /// What the editor is opened with for a new event starting at
    /// `start`; with no calendar to put one in, that's said, and None.
    fn opening_new(&mut self, start: jiff::civil::DateTime, all_day: bool, cx: &mut Cx<Self>) -> Option<editor::Opening> {
        let calendars = self.writable();
        if calendars.is_empty() {
            let why =
                if self.book.cals.is_empty() { "There's no calendar to put it in yet: connect an account in Preferences ▸ Integrations." } else { "None of the calendars shown can be written to." };
            olo_kit::widgets::open_alert(cx, "Calendar", "warning", why, &["OK"], |_, _| {});
            return None;
        }
        // The calendar the last one went in, if it's still there.
        let calendar = self.settings.calendar.as_ref().and_then(|href| calendars.iter().position(|(i, _)| self.book.cals[*i].kept.href == *href)).unwrap_or(0);
        let opening = editor::Opening {
            target: editor::Target::New,
            draft: edit::Draft::new(start, all_day),
            calendars,
            calendar,
            today: self.today,
            h24: self.h24,
            month_first: month_first(),
            clock: None,
            guests: Vec::new(),
            invitation: None,
            deletion: None,
            editable: true,
            invite: Some(Vec::new()),
        };
        Some(opening)
    }

    /// When a new event starts by default: on the day shown, at the next
    /// whole hour if that's today, else at nine.
    pub fn new_start(&self) -> jiff::civil::DateTime {
        let now = now(&self.zone);
        if self.cursor == self.today && now.hour() < 23 { self.cursor.at(now.hour() + 1, 0, 0, 0) } else { self.cursor.at(9, 0, 0, 0) }
    }

    /// The editor, for the occurrence `key`.
    pub fn open_event(&mut self, key: &Key, cx: &mut Cx<Self>) {
        if let Some(opening) = self.opening_of(key) {
            self.open_editor(opening, cx);
        }
    }

    /// Whether the account can edit the organizer’s fields for this occurrence.
    pub fn changeable(&self, key: &Key) -> bool {
        self.shown.iter().find(|s| s.key() == *key).is_some_and(|s| s.editable)
    }

    /// The occurrence moved to start at `start` (the person's clock), as
    /// long as it was: a change as the editor's Save makes it (a
    /// repeating event's asks: only this one, or all).
    fn move_event(&mut self, key: &Key, start: jiff::civil::DateTime, cx: &mut Cx<Self>) {
        let Some(shown) = self.shown.iter().find(|s| s.editable && s.key() == *key).cloned() else { return };
        let Some(opening) = self.opening_of(key) else { return };
        let Ok(by) = start.since(shown.start) else { return };
        if by.is_zero() {
            return;
        }
        let mut draft = opening.draft;
        let (Ok(new_start), Ok(new_end)) = (draft.start.checked_add(by), draft.end.checked_add(by)) else { return };
        (draft.start, draft.end) = (new_start, new_end);
        // (An event by itself is told from others by when it starts: the
        // one selected is this one, when it starts then.)
        self.moved_to = (self.selected.as_ref() == Some(key) && shown.id.is_none()).then(|| (key.0, key.1.clone(), start));
        self.naming = Some(("Move".to_owned(), olo_kit::undo::Purpose::Do));
        cx.send(Msg::Save(Box::new(editor::Saving { target: opening.target, draft, cal: shown.cal })));
    }

    /// Ask what's typed in the assistant's field.
    pub fn ask_typed(&mut self, cx: &mut Cx<Self>) {
        let q = self.question.read(cx).text().trim().to_owned();
        if !q.is_empty() {
            self.question.update(cx, |f, cx| f.set_text("", cx));
            self.ask(q, cx);
        }
    }

    /// Ask the assistant `question` about the calendars shown: it's
    /// given their events from a month back to four months on, worked
    /// out on its own worker.
    pub fn ask(&mut self, question: String, cx: &mut Cx<Self>) {
        self.stop_asking();
        if !self.settings.assistant {
            self.settings.assistant = true;
            self.save();
        }
        // (Asked in a window too narrow for it beside the days: in front.)
        if self.assistant_pane.alone() {
            self.assistant_pane.show_pane();
        }
        self.asks += 1;
        let n = self.asks;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // (Answers that came: not what went wrong, nor one stopped before
        // a word.)
        let history: Vec<olo_ai::Turn> = self.turns.iter().filter(|t| !t.failed && !t.answer.is_empty()).map(|t| olo_ai::Turn { question: t.question.clone(), answer: t.answer.clone() }).collect();
        let (book, zone, choices, h24) = (self.book.clone(), self.zone.clone(), self.settings.choices.clone(), self.h24);
        let me: Vec<_> = self.sources.iter().map(|s| (s.account.id(), s.account.address.clone())).collect();
        let now = now(&zone).datetime();
        let given = move || -> (String, assistant::Reader) {
            let today = now.date();
            let (from, to) = (layout::day_of(layout::day_number(today) - assistant::BACK_DAYS), layout::day_of(layout::day_number(today) + assistant::ON_DAYS));
            let shown = book.shown(from, to, &zone, &me, &choices);
            let name = |s: &Shown| book.cals.get(s.cal).map(|c| c.kept.name.clone()).unwrap_or_default();
            let (events, index) = assistant::listing(&shown, name);
            let calendars: Vec<String> = book.cals.iter().filter(|c| !choices.hidden.contains(&c.kept.href)).map(|c| c.kept.name.clone()).collect();
            let system = assistant::system(now, zone.iana_name().unwrap_or("the system's"), &calendars, &events, h24);
            let calendars: Vec<(String, bool)> = book.cals.iter().map(|c| (c.kept.name.clone(), c.kept.writable)).collect();
            (system, Box::new(move |answer| assistant::read(answer, &index, &shown, &calendars, h24)))
        };
        let send = cx.messenger();
        assistant::ask(n, question.clone(), given, history, cancel.clone(), move |a| {
            send.send(Msg::Assistant(a));
        });
        self.answering = Some(Asking { n, cancel, question, so_far: String::new(), model: String::new() });
        self.chat_scroll.scroll_to_bottom(cx);
        cx.invalidate();
    }

    pub fn stop_asking(&mut self) {
        if let Some(a) = self.answering.take() {
            a.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            // (What was asked stays, with as much as came: none, if it
            // was stopped before anything did.)
            let answer = if a.so_far.is_empty() { String::new() } else { format!("{} …", a.so_far) };
            self.turns.push(assistant::Turn { question: a.question, answer, ..Default::default() });
        }
    }

    pub fn new_conversation(&mut self, cx: &mut Cx<Self>) {
        self.stop_asking();
        self.turns.clear();
        // (Those waiting for their days, let go of: never done for a card
        // that's gone, nor another put in its place.)
        self.approving.clear();
        cx.invalidate();
    }

    /// The proposal of `id`, wherever it is in the conversation.
    pub fn proposal(&self, id: u64) -> Option<&assistant::Proposal> {
        self.turns.iter().flat_map(|t| &t.proposals).find(|p| p.id == id)
    }

    fn set_proposal(&mut self, id: u64, state: assistant::State) {
        if let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id) {
            p.state = state;
        }
    }

    /// The occurrence a change or a deletion is of, if it's shown.
    fn proposal_key(&self, p: &assistant::Proposal) -> Option<Key> {
        let (assistant::Change::Edit { href, from } | assistant::Change::Delete { href, from }) = &p.change else { return None };
        // (By which of a repeating event's it is: Astra's review.)
        self.shown.iter().find(|s| *s.href == **href && s.key().2 == *from).map(|s| s.key())
    }

    /// A repeating event's question answered: written as asked, where its
    /// calendar still is and can still be written (read again meanwhile,
    /// one made read-only was written to all the same: Neon's review).
    fn answered(&mut self, answered: Option<Waiting>, choice: Option<usize>, cx: &mut Cx<Self>) {
        match (answered, choice) {
            (Some(Waiting::Save(mut saving, for_, href)), Some(c @ (1 | 2))) => {
                let Some(cal) = self.book.cals.iter().position(|k| k.kept.href == href) else { return self.gone_meanwhile(for_) };
                if !self.book.cals[cal].kept.writable {
                    return self.read_only_meanwhile(for_, cx);
                }
                saving.cal = cal;
                if let editor::Target::Existing { cal: at, .. } = &mut saving.target {
                    *at = cal;
                }
                self.writing_for = for_;
                self.save_event(saving, c == 2, cx);
            }
            (Some(Waiting::DeleteWhich(target, for_)), Some(c @ (1 | 2))) => {
                self.delete_event(target, c == 2, for_, cx);
            }
            (Some(Waiting::GuestSave(invitation, edit)), Some(scope @ (1 | 2))) => self.write_guest_save(invitation, edit, scope == 2, cx),
            (Some(Waiting::Save(_, Some(id), _) | Waiting::DeleteWhich(_, Some(id))), _) => self.set_proposal(id, assistant::State::Cancelled),
            _ => {}
        }
    }

    /// A write's calendar made read-only meanwhile: nothing written; a
    /// card's said so, the editor's in an alert.
    fn read_only_meanwhile(&mut self, for_: Option<u64>, cx: &mut Cx<Self>) {
        match for_ {
            Some(id) => self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("That event's calendar can't be changed here.").into())),
            None => drop(olo_kit::widgets::open_alert(cx, "Calendar", "warning", "That event's calendar can't be changed here: nothing was written.", &["OK"], |_, _| {})),
        }
    }

    /// A repeating event's question answered, its calendar gone meanwhile:
    /// its card (if one asked) said so; nothing written.
    fn gone_meanwhile(&mut self, for_: Option<u64>) {
        if let Some(id) = for_ {
            self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("Its calendar isn't here any more.").into()));
        }
    }

    /// A time on the person's clock as the event of `key` has it on its
    /// own, converted at that very time (a move across a daylight-saving
    /// change in one zone and not the other was an hour off: Astra's
    /// review).
    fn on_its_clock(&self, key: &Key, t: jiff::civil::DateTime) -> jiff::civil::DateTime {
        let Some(shown) = self.shown.iter().find(|s| s.key() == *key) else { return t };
        let Some(stored) = self.book.stored(shown) else { return t };
        let event = shown.id.as_ref().and_then(|id| stored.overrides.iter().find(|o| o.recurrence_id.as_ref().is_some_and(|r| olo_calendar::event::same(r, id, &self.zone)))).unwrap_or(&stored.event);
        match &event.start {
            olo_calendar::event::When::Zoned(z) => t.to_zoned(self.zone.clone()).map(|v| v.with_time_zone(z.time_zone().clone()).datetime()).unwrap_or(t),
            _ => t,
        }
    }

    /// Proposals just made, said as their cards will say them wherever
    /// their days are: where a new one goes (chosen now, as the card
    /// names it), and what a change's event was.
    fn place(&self, proposals: &mut [assistant::Proposal]) {
        let dest = self.new_destination();
        for p in proposals {
            match &p.change {
                assistant::Change::Create => p.dest = dest.as_ref().map(|(_, _, href)| href.clone()),
                assistant::Change::Edit { href, from } | assistant::Change::Delete { href, from } => {
                    if let Some(s) = self.shown.iter().find(|s| *s.href == **href && s.key().2 == *from) {
                        p.before = Some(assistant::Before {
                            title: s.title.to_string(),
                            start: s.start,
                            end: s.end,
                            all_day: s.all_day,
                            calendar: self.book.cals.get(s.cal).map(|c| c.kept.name.clone()).unwrap_or_default(),
                            read_only: !s.editable,
                        });
                    }
                }
            }
        }
    }

    /// Where a new event goes: the calendar the last one went in, where
    /// it's still shown and can be written, else the first such (as the
    /// editor chooses): its place, name and address.
    fn new_destination(&self) -> Option<(usize, String, String)> {
        let writable = self.writable();
        let at = self.settings.calendar.as_ref().and_then(|href| writable.iter().position(|(i, _)| self.book.cals[*i].kept.href == *href)).unwrap_or(0);
        writable.get(at).map(|(i, name)| (*i, name.clone(), self.book.cals[*i].kept.href.clone()))
    }

    /// `day` shown, to do what waited for it: gone to, or, the day shown
    /// already, its occurrences asked for again (gone to, the day it was
    /// on, nothing was asked, and the card waited for good: Neon's
    /// review).
    fn bring(&mut self, day: jiff::civil::Date, cx: &mut Cx<Self>) {
        if day == self.cursor {
            self.look(cx);
        } else {
            self.go(day, cx);
        }
    }

    /// Whether the day `day` is among the days worked out (its events
    /// shown, those there are).
    fn day_covered(&self, day: jiff::civil::Date) -> bool {
        // (Once its occurrences have come, of this generation; up to the
        // range's end, not on it: the range is half-open.)
        self.shown_for == self.generation && self.shown_range.is_some_and(|(from, to, generation)| generation == self.generation && from <= day && day < to)
    }

    /// One of what an answer proposed, opened in the event's window (its
    /// Edit…): a new event with its words and times, in the calendar new
    /// events go in, or the event it changes, changed; saved only if the
    /// person saves it there. Its card handed to the editor (Approve after
    /// it, an event made twice): it says so. An event not among those
    /// shown is gone to first, and opened once its day is.
    fn open_proposal(&mut self, id: u64, cx: &mut Cx<Self>) {
        let Some(p) = self.proposal(id).cloned() else { return };
        if p.state != assistant::State::Waiting {
            return;
        }
        let opening = match &p.change {
            assistant::Change::Create => self.proposed_new(&p, cx),
            assistant::Change::Edit { .. } => match (self.proposal_key(&p), assistant::day_of(&p)) {
                // (A calendar that can't be written: not opened to change
                // it, whose Save went to the server all the same: Astra's
                // review.)
                (Some(key), _) if !self.changeable(&key) => {
                    self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("That event's calendar can't be changed here.").into()));
                    return;
                }
                (Some(key), _) => self.proposed_edit(&p, &key),
                (None, Some(day)) if !self.day_covered(day) => {
                    self.approving.push((id, true));
                    self.set_proposal(id, assistant::State::Doing);
                    self.bring(day, cx);
                    return;
                }
                (None, _) => {
                    self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("That event isn't there any more.").into()));
                    return;
                }
            },
            assistant::Change::Delete { .. } => None,
        };
        if let Some(opening) = opening {
            self.open_editor(opening, cx);
            self.set_proposal(id, assistant::State::Done(olo_kit::words::tr("Opened in its window: it's written when you save it there.").into()));
        }
    }

    /// What the editor opens with for a proposed new event.
    fn proposed_new(&mut self, p: &assistant::Proposal, cx: &mut Cx<Self>) -> Option<editor::Opening> {
        let mut opening = self.opening_new(p.start, p.all_day, cx)?;
        // (The calendar its card named, or none: another chosen was
        // written to without its card saying so: Astra's review.)
        if let Some(dest) = &p.dest {
            opening.calendar = opening.calendars.iter().position(|(i, _)| self.book.cals[*i].kept.href == *dest)?;
        }
        // (A whole day's ends, as people say it, on its last day.)
        let end = if p.all_day { p.end.date().yesterday().unwrap_or(p.end.date()).max(p.start.date()).at(0, 0, 0, 0) } else { p.end };
        let start = if p.all_day { p.start.date().at(0, 0, 0, 0) } else { p.start };
        opening.draft = edit::Draft { title: p.title.clone(), location: p.location.clone(), notes: p.notes.clone(), all_day: p.all_day, start, end, ..opening.draft };
        Some(opening)
    }

    /// What the editor opens with for a proposed change to the
    /// occurrence `key`: its times moved by as much as the proposal moves
    /// them (on its own clock, which may be another zone's), its title,
    /// place and notes as proposed (kept where none is said); made a
    /// day's (or a time's) where the proposal says, as its card does.
    fn proposed_edit(&self, p: &assistant::Proposal, key: &Key) -> Option<editor::Opening> {
        let mut opening = self.opening_of(key)?;
        let d = &mut opening.draft;
        // (A day's: its days, the last its last, as the editor has them; a
        // time's: the proposal's own times on the event's clock at those
        // times, not its times moved by as much, an hour off across a
        // daylight-saving change in one zone only: Astra's review.)
        d.all_day = p.all_day;
        (d.start, d.end) = if p.all_day {
            (p.start.date().at(0, 0, 0, 0), p.end.date().yesterday().unwrap_or(p.end.date()).max(p.start.date()).at(0, 0, 0, 0))
        } else {
            (self.on_its_clock(key, p.start), self.on_its_clock(key, p.end))
        };
        if !p.title.is_empty() {
            d.title.clone_from(&p.title);
        }
        if !p.location.is_empty() {
            d.location.clone_from(&p.location);
        }
        if !p.notes.is_empty() {
            d.notes.clone_from(&p.notes);
        }
        Some(opening)
    }

    /// One of what an answer proposed, its button pressed by the person
    /// (no agent's command does this): written as the editor's Save or
    /// Delete writes it (a repeating event asks which of it; Edit ▸ Undo
    /// takes it back), its card done once it's written. An event not among
    /// those shown is gone to first, and done once its day is, if it's
    /// still to be done then; one whose day is shown and isn't there,
    /// failed at once (it waited for a day that never came).
    fn approve(&mut self, id: u64, cx: &mut Cx<Self>) {
        let Some(p) = self.proposal(id).cloned() else { return };
        if p.state != assistant::State::Waiting {
            return;
        }
        // (A repeating event's question open: answered first. Another
        // asked meanwhile took its place, and the first's answer wrote
        // the second: Neon's review.)
        if self.waiting.is_some() {
            olo_kit::widgets::open_alert(cx, "Calendar", "warning", "Answer the question that's open first.", &["OK"], |_, _| {});
            return;
        }
        match &p.change {
            assistant::Change::Create => match self.proposed_new(&p, cx) {
                Some(opening) => {
                    let cal = opening.calendars.get(opening.calendar).map_or(0, |(c, _)| *c);
                    self.set_proposal(id, assistant::State::Doing);
                    self.save_asked(editor::Saving { target: editor::Target::New, draft: opening.draft, cal }, Some(id), cx);
                }
                None => self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("There's no calendar to put it in.").into())),
            },
            assistant::Change::Edit { .. } | assistant::Change::Delete { .. } => match (self.proposal_key(&p), assistant::day_of(&p)) {
                (Some(key), _) => {
                    self.set_proposal(id, assistant::State::Doing);
                    let state = self.approve_on(id, &p, &key, cx);
                    if state != assistant::State::Doing {
                        self.set_proposal(id, state);
                    }
                }
                (None, Some(day)) if !self.day_covered(day) => {
                    self.approving.push((id, false));
                    self.set_proposal(id, assistant::State::Doing);
                    self.bring(day, cx);
                }
                (None, _) => self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("That event isn't there any more.").into())),
            },
        }
        cx.invalidate();
    }

    /// A proposed change or deletion of the occurrence `key`, asked to be
    /// written (its card done once it is): Doing; or why it can't be. Its
    /// calendar must be one that can be changed, as the editor's must.
    fn approve_on(&mut self, id: u64, p: &assistant::Proposal, key: &Key, cx: &mut Cx<Self>) -> assistant::State {
        if !self.changeable(key) {
            return assistant::State::Failed(olo_kit::words::tr("That event's calendar can't be changed here.").into());
        }
        match &p.change {
            assistant::Change::Edit { .. } => match (self.proposed_edit(p, key), self.shown.iter().find(|s| s.key() == *key).map(|s| s.cal)) {
                (Some(opening), Some(cal)) => {
                    self.save_asked(editor::Saving { target: opening.target, draft: opening.draft, cal }, Some(id), cx);
                    assistant::State::Doing
                }
                _ => assistant::State::Failed(olo_kit::words::tr("That event can't be changed here.").into()),
            },
            assistant::Change::Delete { .. } => {
                let target = self.opening_of(key).and_then(|opening| opening.deletion);
                match target {
                    Some(target) => {
                        self.ask_delete(target, Some(id), cx);
                        assistant::State::Doing
                    }
                    None => assistant::State::Failed(olo_kit::words::tr("That event can't be deleted here.").into()),
                }
            }
            assistant::Change::Create => assistant::State::Waiting,
        }
    }

    /// A save asked for (the editor's, or an approved proposal's, `for_`):
    /// a repeating event's occurrence asks which of it first (only it, or
    /// all); else written now.
    fn save_asked(&mut self, saving: editor::Saving, for_: Option<u64>, cx: &mut Cx<Self>) {
        match &saving.target {
            editor::Target::Existing { id: Some(_), repeats: true, .. } => {
                let title = if saving.draft.title.trim().is_empty() { olo_kit::words::tr("This event").to_owned() } else { format!("“{}”", saving.draft.title.trim()) };
                let href = self.book.cals.get(saving.cal).map(|c| c.kept.href.clone()).unwrap_or_default();
                // (Another's question open: asked after it.)
                if self.waiting.is_some() {
                    self.asking_next.push_back(Waiting::Save(saving, for_, href));
                    return;
                }
                self.waiting = Some(Waiting::Save(saving, for_, href));
                let asked = cx.msg_with(|choice: &Option<usize>| Msg::Asked(*choice));
                olo_kit::widgets::open_alert(
                    cx,
                    "Calendar",
                    "warning",
                    &olo_kit::tr!("{} repeats. Change only this one, or every one of them?", title),
                    &["Cancel", "All of Them", "Only This One"],
                    asked,
                );
            }
            _ => {
                self.writing_for = for_;
                self.save_event(saving, false, cx);
            }
        }
    }
    fn ask_guest_save(&mut self, invitation: editor::Invitation, edit: GuestEdit, cx: &mut Cx<Self>) {
        if !invitation.ask_scope {
            let only_this = invitation.id.is_some();
            return self.write_guest_save(invitation, edit, only_this, cx);
        }
        let title = if invitation.title.trim().is_empty() { olo_kit::words::tr("This event").to_owned() } else { format!("“{}”", invitation.title.trim()) };
        let asking = Waiting::GuestSave(invitation, edit);
        if self.waiting.is_some() {
            self.asking_next.push_back(asking);
            return;
        }
        self.waiting = Some(asking);
        let chosen = cx.msg_with(|choice: &Option<usize>| Msg::Asked(*choice));
        let question = if edit.answer.is_some() && edit.reminder.is_none() {
            olo_kit::tr!("{} repeats. Reply to only this one, or all of them?", title)
        } else {
            olo_kit::tr!("{} repeats. Change only this one, or every one of them?", title)
        };
        olo_kit::widgets::open_alert(
            cx, "Calendar", "warning", &question,
            &["Cancel", "All of Them", "Only This One"],
            chosen,
        );
    }

    fn write_guest_save(&mut self, invitation: editor::Invitation, edit: GuestEdit, only_this: bool, cx: &mut Cx<Self>) {
        let Some(cal) = self.book.cals.iter().position(|cal| cal.kept.account == invitation.account && cal.kept.href == invitation.calendar) else {
            olo_kit::widgets::open_alert(cx, "Calendar", "stop", "This calendar is no longer available.", &["OK"], |_, _| {});
            return;
        };
        let verb = if edit.answer.is_some() { "Reply to" } else { "Change" };
        self.naming = Some((verb.to_owned(), olo_kit::undo::Purpose::Do));
        self.write(cal, sync::Job::Reply(invitation.href, sync::Reply::Set { id: invitation.id, only_this, edit }), cx);
    }

    fn invitation(&self, shown: &Shown) -> Option<editor::Invitation> {
        let cal = &self.book.cals.get(shown.cal)?.kept;
        let answer = shown.going.filter(|_| cal.writable)?;
        let (id, ask_scope) = self.book.invitation_occurrence(shown);
        Some(editor::Invitation { account: cal.account.clone(), calendar: cal.href.clone(), href: shown.href.to_string(),
            id, ask_scope, title: shown.title.to_string(), answer })
    }

    fn selected_invitation(&self) -> Option<editor::Invitation> {
        let key = self.selected.as_ref()?;
        self.invitation(self.shown.iter().find(|s| s.key() == *key)?)
    }

    /// An event pressed among the days, on `pressed`, where it's drawn in
    /// row `lane`: it may be dragged to other days (one of a calendar
    /// that can be written to).
    pub fn day_drag_start(&mut self, key: &Key, from: olo_kit::Point<olo_kit::Pixels>, pressed: Date, lane: usize) {
        let Some(s) = self.shown.iter().find(|s| s.key() == *key) else { return };
        if !self.changeable(key) {
            return;
        }
        let (first, last) = s.days();
        let days = layout::day_number(last) - layout::day_number(first) + 1;
        let grab = (layout::day_number(pressed) - layout::day_number(first)).clamp(0, days - 1);
        self.day_drag = Some(DayDrag { key: key.clone(), from, grab, was: first, days, lane, to: None });
    }

    /// The pointer moved with it pressed, to `at` in the drawing, over
    /// `day`: where it would go, drawn again only when that changes.
    pub fn day_drag_over(&mut self, at: olo_kit::Point<olo_kit::Pixels>, day: Date, cx: &mut Cx<Self>) {
        let Some(d) = &mut self.day_drag else { return };
        let far = f32::from(at.x - d.from.x).abs().max(f32::from(at.y - d.from.y).abs()) >= week::DRAG_AFTER;
        if d.to.is_none() && !far {
            return;
        }
        let to = layout::day_of(layout::day_number(day) - d.grab);
        if d.to != Some(to) {
            d.to = Some(to);
            cx.invalidate();
        }
    }

    /// The button let go: dragged to other days, it goes there, at the
    /// time it has (a change as a move among the hours is).
    pub fn day_drag_drop(&mut self, cx: &mut Cx<Self>) {
        let Some(d) = self.day_drag.take() else { return };
        let Some(to) = d.to else { return };
        cx.invalidate();
        let by = layout::day_number(to) - layout::day_number(d.was);
        let start = self.shown.iter().find(|s| s.key() == d.key).and_then(|s| s.start.checked_add(jiff::Span::new().days(by as i64)).ok());
        if let (Some(start), true) = (start, by != 0) {
            cx.send(Msg::Move(d.key, start));
        }
    }

    /// The occurrence made to end at `end` (the person's clock), starting
    /// when it did: a change as the editor's Save makes it, as a move is.
    fn stretch_event(&mut self, key: &Key, end: jiff::civil::DateTime, cx: &mut Cx<Self>) {
        let Some(shown) = self.shown.iter().find(|s| s.editable && s.key() == *key).cloned() else { return };
        let Some(opening) = self.opening_of(key) else { return };
        let Ok(by) = end.since(shown.end) else { return };
        if by.is_zero() || end <= shown.start {
            return;
        }
        let mut draft = opening.draft;
        let Ok(new_end) = draft.end.checked_add(by) else { return };
        draft.end = new_end;
        self.naming = Some(("Resize".to_owned(), olo_kit::undo::Purpose::Do));
        cx.send(Msg::Save(Box::new(editor::Saving { target: opening.target, draft, cal: shown.cal })));
    }

    /// What the editor is opened with for the occurrence `key`: what it
    /// is in its calendar, and its words and times as a draft.
    pub(crate) fn opening_of(&self, key: &Key) -> Option<editor::Opening> {
        let shown = self.shown.iter().find(|s| s.key() == *key).cloned()?;
        let stored = self.book.stored(&shown)?;
        // The occurrence's own text, if it was changed by itself; else the event's.
        let event = shown.id.as_ref().and_then(|id| stored.overrides.iter().find(|o| o.recurrence_id.as_ref().is_some_and(|r| olo_calendar::event::same(r, id, &self.zone)))).unwrap_or(&stored.event);
        // Its times on its own clock (another zone's, said).
        let (zone, viewer) = (self.zone.clone(), self.zone.clone());
        let its = |t: jiff::civil::DateTime| match &event.start {
            olo_calendar::event::When::Zoned(z) => t.to_zoned(viewer.clone()).map(|v| v.with_time_zone(z.time_zone().clone()).datetime()).unwrap_or(t),
            _ => t,
        };
        let clock = match &event.start {
            olo_calendar::event::When::Zoned(z) if z.time_zone().iana_name() != zone.iana_name() => z.time_zone().iana_name().map(|n| n.rsplit('/').next().unwrap_or(n).replace('_', " ")),
            _ => None,
        };
        let (start, end) = (its(shown.start), its(shown.end));
        let name = self.book.cals.get(shown.cal).map(|c| c.kept.name.clone()).unwrap_or_default();
        let target = editor::Target::Existing { cal: shown.cal, href: shown.href.to_string(), id: shown.id.clone(), from: start, repeats: shown.repeats };
        // (How it repeats is the event's own, whichever occurrence is opened.)
        let series = edit::Draft::of(&stored.event, start, end);
        let draft = edit::Draft { repeat: series.repeat, until: series.until, ..edit::Draft::of(event, start, end) };
        // Who's asked, and what each has answered: who asks first, then
        // the person, then the others by name.
        let own = &self.book.cals.get(shown.cal)?.kept;
        let owner = self.sources.iter().find(|s| s.account.id() == own.account).map(|s| s.account.address.as_str());
        let is_me = |address: &str| owner.is_some_and(|owner| owner.eq_ignore_ascii_case(address));
        let asks = |address: &str| event.organizer.as_ref().is_some_and(|o| o.address.eq_ignore_ascii_case(address));
        let named = |p: &olo_calendar::event::Person| if p.name.trim().is_empty() { p.address.clone() } else { p.name.trim().to_owned() };
        let mut guests: Vec<editor::Guest> =
            event.attendees.iter().map(|p| editor::Guest { name: named(p), answer: Some(p.answer), organizer: asks(&p.address), optional: p.optional, me: is_me(&p.address) }).collect();
        if let Some(o) = event.organizer.as_ref().filter(|o| !event.attendees.is_empty() && !event.attendees.iter().any(|p| p.address.eq_ignore_ascii_case(&o.address))) {
            guests.push(editor::Guest { name: named(o), answer: None, organizer: true, optional: false, me: is_me(&o.address) });
        }
        guests.sort_by_key(|g| (!g.organizer, !g.me, g.name.to_lowercase()));
        let invitation = self.invitation(&shown);
        // Who's invited is the person's to say where nobody else
        // organizes it (and it can be written): the guests there are,
        // by address, without themselves.
        let editable = shown.editable;
        let deletion = if let Some(guest) = &invitation {
            Some(Deletion { account: guest.account.clone(), calendar: guest.calendar.clone(), href: guest.href.clone(),
                id: guest.id.clone().filter(|_| guest.ask_scope), title: guest.title.clone(), guest: true })
        } else {
            editable.then(|| Deletion { account: own.account.clone(), calendar: own.href.clone(), href: shown.href.to_string(),
                id: shown.id.clone().filter(|_| shown.repeats), title: shown.title.to_string(), guest: false })
        };
        let invite = editable.then(|| event.attendees.iter().filter(|p| !is_me(&p.address)).map(|p| p.address.clone()).collect());
        Some(editor::Opening { target, draft, calendars: vec![(shown.cal, name)], calendar: 0, today: self.today, h24: self.h24, month_first: month_first(), clock, guests, invitation, editable, invite, deletion })
    }

    fn open_editor(&mut self, opening: editor::Opening, cx: &mut Cx<Self>) {
        // (One at a time: another event opened takes its place.)
        if let Some(open) = self.editor.take() {
            open.close();
        }
        self.editor = Some(editor::Editor::open(opening, cx.messenger()));
    }

    /// A job for calendar `cal` put in line, and the line looked at.
    fn write(&mut self, cal: usize, job: sync::Job, cx: &mut Cx<Self>) {
        let Some(c) = self.book.cals.get(cal) else {
            if let Some(id) = self.writing_for.take() {
                self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("Its calendar isn't here any more.").into()));
            }
            return;
        };
        // (A calendar that can't be written: nothing sent to it, whoever
        // asked: Neon's review.)
        if !c.kept.writable {
            let for_ = self.writing_for.take();
            self.naming = None;
            return self.read_only_meanwhile(for_, cx);
        }
        // What would take it back: the event as it is now, before it's
        // written, named for what's done to it ("Delete “Dentist”").
        let was = |href: &String| c.kept.items.get(href).map(|item| item.ics.clone());
        let title = |href: &String| c.events.iter().find(|s| s.href == *href).map(|s| s.event.summary.trim().to_owned()).unwrap_or_default();
        let (verb, about) = match &job {
            sync::Job::Create(event) => ("New Event", event.summary.trim().to_owned()),
            sync::Job::Remove(href) => ("Delete", title(href)),
            sync::Job::Change(href, _) | sync::Job::PutBack(href, _) => ("Change", title(href)),
            sync::Job::Reply(href, _) => ("Reply to", title(href)),
        };
        let back = match &job {
            sync::Job::Create(event) => Some(Back::RemoveNew(event.uid.clone())),
            sync::Job::Change(href, _) | sync::Job::Remove(href) => was(href).map(|ics| Back::Put(href.clone(), ics)),
            sync::Job::PutBack(href, _) => Some(was(href).map_or_else(|| Back::Remove(href.clone()), |ics| Back::Put(href.clone(), ics))),
            sync::Job::Reply(..) => None,
        };
        let (name, purpose) = match self.naming.take() {
            // (A step undone or redone keeps its name.)
            Some((name, purpose)) if purpose != olo_kit::undo::Purpose::Do => (name, purpose),
            named => {
                let verb = named.map_or(verb.to_owned(), |(verb, _)| verb);
                (if about.is_empty() { verb } else { format!("{verb} “{about}”") }, olo_kit::undo::Purpose::Do)
            }
        };
        let mut reply = None;
        if let sync::Job::Reply(href, _) = &job {
            reply = Some(ReplyStep { href: href.clone(), name, purpose });
        } else if let Some(back) = back {
            self.tokens += 1;
            let token = self.tokens;
            let (calendar, account) = (c.kept.href.clone(), c.kept.account.clone());
            self.record(purpose, name, Change { calendar, account, back, token });
            // (A card's change: the step it made, by its number, for its
            // card's Undo; its change taken back, none.)
            if let Some(id) = self.writing_for
                && let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id)
            {
                p.undo = (purpose == olo_kit::undo::Purpose::Do).then_some(token);
            }
        }
        let Some(c) = self.book.cals.get(cal) else { return };
        self.writes.push_back(PendingWrite { account: c.kept.account.clone(), calendar: c.kept.href.clone(), job, proposal: self.writing_for.take(), reply });
        self.run_writes(cx);
    }

    /// The last change taken back (`redo`: one taken back, made again):
    /// what the event was is put where it was, or one that was made is
    /// taken out. Itself a change, written as any is, and recorded as
    /// the step that goes the other way. Not while a change is still
    /// being written (what it would put back is from before that one).
    fn undo(&mut self, redo: bool, cx: &mut Cx<Self>) {
        if self.writing > 0 || !self.writes.is_empty() {
            return;
        }
        let Some(step) = (if redo { self.history.take_redo() } else { self.history.take_undo() }) else { return };
        if redo {
            self.redo_tokens.pop();
        } else {
            self.undo_tokens.pop();
        }
        self.undo_step(step, redo, cx);
    }

    /// A step put on Edit ▸ Undo's lists, its number with it.
    fn record(&mut self, purpose: olo_kit::undo::Purpose, name: String, change: Change) {
        use olo_kit::undo::Purpose;
        match purpose {
            Purpose::Do => {
                self.redo_tokens.clear();
                self.undo_tokens.push(change.token);
            }
            Purpose::Redo => self.undo_tokens.push(change.token),
            Purpose::Undo => self.redo_tokens.push(change.token),
        }
        self.history.record(purpose, name, change);
    }

    /// The number of the step Edit ▸ Undo takes back next.
    pub fn undo_top(&self) -> Option<u64> {
        self.history.can_undo().then(|| self.undo_tokens.last().copied()).flatten()
    }

    /// A step taken back (`redo`: made again): written as a change is.
    fn undo_step(&mut self, step: olo_kit::undo::Step<Change>, redo: bool, cx: &mut Cx<Self>) {
        let Some(cal) = self.book.cals.iter().position(|c| c.kept.href == step.change.calendar && c.kept.account == step.change.account) else { return };
        let job = match step.change.back {
            Back::Put(href, ics) => sync::Job::PutBack(href, ics),
            Back::Remove(href) => sync::Job::Remove(href),
            Back::RemoveNew(uid) => match self.book.cals[cal].events.iter().find(|s| s.event.uid == uid) {
                Some(stored) => sync::Job::Remove(stored.href.clone()),
                None => return,
            },
            Back::Reply { href, statuses } => sync::Job::Reply(href, sync::Reply::Restore(statuses)),
        };
        self.selected = None;
        self.naming = Some((step.name, if redo { olo_kit::undo::Purpose::Redo } else { olo_kit::undo::Purpose::Undo }));
        self.write(cal, job, cx);
    }

    /// The first job in line whose account is free is done, on a worker.
    fn run_writes(&mut self, cx: &mut Cx<Self>) {
        let Some(at) = self.writes.iter().position(|write| !self.standing.get(&write.account).is_some_and(|s| s.syncing)) else { return };
        let Some(PendingWrite { account, calendar, job, proposal, reply }) = self.writes.remove(at) else { return };
        let (Some(source), Some(kept)) = (self.sources.iter().find(|s| s.account.id() == account).cloned(),
            self.book.cals.iter().find(|c| c.kept.href == calendar && c.kept.account == account).map(|c| c.kept.clone())) else {
            if let Some(id) = proposal {
                self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("Its calendar isn't here any more.").into()));
            } else if reply.is_some() {
                olo_kit::widgets::open_alert(cx, "Calendar", "stop", "This calendar is no longer available.", &["OK"], |_, _| {});
            }
            return self.run_writes(cx);
        };
        if reply.is_some() && !kept.writable {
            self.read_only_meanwhile(proposal, cx);
            return self.run_writes(cx);
        }
        self.standing.entry(account.clone()).or_default().syncing = true;
        self.writing += 1;
        let zone = self.zone.clone();
        cx.work(move || sync::write(&source, kept, job, &zone), move |(cal, result)| Msg::Wrote(account, Arc::new(cal), result, proposal, reply));
        cx.invalidate();
    }

    /// A change to an event, done: to every occurrence, or only the one
    /// it was made on.
    fn save_event(&mut self, saving: editor::Saving, only_this: bool, cx: &mut Cx<Self>) {
        let zone = self.zone.clone();
        let mut draft = saving.draft;
        // Who invites: the address its calendar's account is signed in with.
        let cal = match &saving.target {
            editor::Target::New => saving.cal,
            editor::Target::Existing { cal, .. } => *cal,
        };
        if let Some(invite) = draft.invite.as_mut() {
            let account = self.book.cals.get(cal).map(|c| c.kept.account.clone()).unwrap_or_default();
            invite.organizer = self.sources.iter().find(|s| s.account.id() == account).map(|s| s.account.address.clone()).unwrap_or_default();
            invite.guests.retain(|g| !g.eq_ignore_ascii_case(&invite.organizer));
        }
        match saving.target {
            editor::Target::New => {
                // (Its times take their kind from the draft: a day's, or a time in the person's zone.)
                let day = olo_calendar::event::When::Date(draft.start.date());
                let mut event = olo_calendar::event::Event::new(&olo_calendar::event::new_uid(), "", day.clone(), day);
                draft.apply(&mut event, draft.start, draft.end, &zone);
                if let Some(c) = self.book.cals.get(saving.cal) {
                    self.settings.calendar = Some(c.kept.href.clone());
                    self.save();
                }
                self.write(saving.cal, sync::Job::Create(Box::new(event)), cx);
            }
            editor::Target::Existing { cal, href, id, from, .. } => {
                let which = id.clone();
                let job = match id.filter(|_| only_this) {
                    Some(id) => sync::Job::Change(href, Box::new(move |c| edit::change_one(c, &id, &draft, &zone))),
                    None => sync::Job::Change(href, Box::new(move |c| edit::change_all(c, &draft, from, which.as_ref(), &zone))),
                };
                self.write(cal, job, cx);
            }
        }
    }

    fn delete_event(&mut self, target: Deletion, only_this: bool, for_: Option<u64>, cx: &mut Cx<Self>) {
        let Some(cal) = self.book.cals.iter().position(|c| c.kept.href == target.calendar && c.kept.account == target.account) else {
            return self.gone_meanwhile(for_);
        };
        let zone = self.zone.clone();
        let job = match target.id.filter(|_| only_this) {
            Some(id) => {
                let guest = target.guest;
                self.naming = Some(("Delete".to_owned(), olo_kit::undo::Purpose::Do));
                sync::Job::Change(target.href, Box::new(move |c| edit::remove_one(c, &id, &zone, guest)))
            }
            None => sync::Job::Remove(target.href),
        };
        self.selected = None;
        self.writing_for = for_;
        self.write(cal, job, cx);
    }

    fn selected_deletion(&self) -> Option<Deletion> {
        self.opening_of(self.selected.as_ref()?)?.deletion
    }

    /// Delete an occurrence or the whole event as the person chooses.
    fn ask_delete(&mut self, target: Deletion, for_: Option<u64>, cx: &mut Cx<Self>) {
        if target.id.is_none() {
            return self.delete_event(target, false, for_, cx);
        }
        if self.waiting.is_some() {
            self.asking_next.push_back(Waiting::DeleteWhich(target, for_));
            return;
        }
        let title = if target.title.trim().is_empty() { olo_kit::words::tr("this event") } else { &target.title };
        let question = olo_kit::tr!("“{}” repeats. Delete only this one, or every one of them?", title);
        self.waiting = Some(Waiting::DeleteWhich(target, for_));
        let asked = cx.msg_with(|choice: &Option<usize>| Msg::Asked(*choice));
        olo_kit::widgets::open_alert(cx, "Calendar", "warning", &question, &["Cancel", "All of Them", "Only This One"], asked);
    }

    fn save(&self) {
        if !self.demo {
            olo_kit::store::save(settings_path(), &self.settings);
        }
    }

    /// The day weeks start on: 0 Monday … 6 Sunday.
    pub fn week_start(&self) -> u8 {
        self.settings.week_start.unwrap_or_else(olo_kit::widgets::month::week_start) % 7
    }

    /// The days the view shows: the first, and the day after the last.
    pub fn visible(&self) -> (Date, Date) {
        match self.settings.mode {
            Mode::Day => (self.cursor, layout::day_of(layout::day_number(self.cursor) + 1)),
            Mode::Week => {
                let start = layout::week_of(self.cursor, self.week_start());
                (start, layout::day_of(layout::day_number(start) + 7))
            }
            Mode::Month => {
                let (start, weeks) = layout::month_grid(self.cursor.year(), self.cursor.month(), self.week_start());
                (start, layout::day_of(layout::day_number(start) + 7 * weeks as i32))
            }
            Mode::Agenda => (self.cursor, layout::day_of(layout::day_number(self.cursor) + view::AGENDA_DAYS)),
        }
    }

    /// The days the small month shows.
    fn mini_days(&self) -> (Date, Date) {
        let start = layout::week_of(jiff::civil::date(self.mini.0, self.mini.1, 1), self.week_start());
        (start, layout::day_of(layout::day_number(start) + 42))
    }

    /// Have the occurrences for what shows: nothing to do if those worked
    /// out cover it; else worked out on a worker for what shows and as
    /// much again either side (stepping to the next week or month is
    /// there already).
    fn look(&mut self, cx: &mut Cx<Self>) {
        let ((a, b), (ma, mb)) = (self.visible(), self.mini_days());
        let (first, last) = (a.min(ma), b.max(mb));
        if self.covered.is_some_and(|(from, to, generation)| generation == self.generation && from <= first && last <= to) {
            return;
        }
        let pad = (layout::day_number(b) - layout::day_number(a)).max(7);
        let (from, to) = (layout::day_of(layout::day_number(first) - pad), layout::day_of(layout::day_number(last) + pad));
        self.asking += 1;
        let n = self.asking;
        // (Taken as covered now, so that nothing asks twice; the answer
        // says which asking it's for.)
        self.covered = Some((from, to, self.generation));
        let (book, zone, choices) = (self.book.clone(), self.zone.clone(), self.settings.choices.clone());
        let me: Vec<_> = self.sources.iter().map(|s| (s.account.id(), s.account.address.clone())).collect();
        cx.work(move || Arc::new(book.shown(from, to, &zone, &me, &choices)), move |shown| Msg::Shown(n, from, to, shown));
    }

    /// What's shown may differ now: worked out again.
    fn changed(&mut self, cx: &mut Cx<Self>) {
        self.generation += 1;
        self.look(cx);
        self.look_for(cx);
    }

    /// Find: `text` looked for from now on (nothing: the search is over).
    pub fn find(&mut self, text: String, cx: &mut Cx<Self>) {
        let text = text.trim().to_owned();
        if text == self.finding {
            return;
        }
        self.finding = text;
        self.found_chosen = None;
        if self.finding.is_empty() {
            // (An answer still on its way is for nothing now.)
            self.finding_n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.found = Arc::new(Vec::new());
            (self.found_total, self.found_for) = (0, String::new());
            self.found_version += 1;
            cx.invalidate();
        } else {
            self.look_for(cx);
        }
    }

    /// What's being looked for, looked for (on a worker: every calendar
    /// shown, from a year back to two years on), again whenever what's
    /// kept or shown changes.
    fn look_for(&mut self, cx: &mut Cx<Self>) {
        if self.finding.is_empty() {
            return;
        }
        use std::sync::atomic::Ordering::Relaxed;
        let n = self.finding_n.fetch_add(1, Relaxed) + 1;
        let (latest, today) = (self.finding_n.clone(), self.today);
        let (book, zone, choices, text) = (self.book.clone(), self.zone.clone(), self.settings.choices.clone(), self.finding.clone());
        let me: Vec<_> = self.sources.iter().map(|s| (s.account.id(), s.account.address.clone())).collect();
        let (from, to) = (layout::day_of(layout::day_number(self.today) - FIND_BACK), layout::day_of(layout::day_number(self.today) + FIND_ON));
        cx.work(
            move || {
                let query = olo_kit::search::Query::parse(&text, &[]);
                book.find(&query, (from, to), today, &zone, &me, &choices, FOUND_MOST, || latest.load(Relaxed) != n)
            },
            move |found| Msg::Found(n, found),
        );
    }

    /// The next of what was found chosen (or the one before, `up`), from
    /// the keyboard; with none chosen, the first to come (the last there
    /// was, where nothing is to come); brought into view.
    pub fn step_found(&mut self, up: bool, cx: &mut Cx<Self>) {
        if self.found.is_empty() {
            return;
        }
        let last = self.found.len() - 1;
        let to = match self.found_chosen {
            None => self.found_upcoming.min(last),
            Some(i) if up => i.saturating_sub(1),
            Some(i) => (i + 1).min(last),
        };
        if self.found_chosen != Some(to) {
            self.found_chosen = Some(to);
            cx.invalidate();
        }
        if let Some((top, bottom)) = agenda::found_span(self, to) {
            self.found_scroll.reveal_span(olo_kit::px(top), olo_kit::px(bottom));
            cx.invalidate();
        }
    }

    /// One of what was found gone to: the search is over, and the view
    /// goes to its day with it chosen.
    fn open_found(&mut self, i: usize, cx: &mut Cx<Self>) {
        let Some(s) = self.found.get(i).cloned() else { return };
        self.search.update(cx, |f, cx| f.set_text("", cx));
        self.find(String::new(), cx);
        cx.send(Msg::Reveal(s.href.to_string(), s.start));
    }

    /// Ask an account's server what changed, on a worker (one asking an
    /// account at a time).
    fn sync(&mut self, id: &str, cx: &mut Cx<Self>) {
        let Some(source) = self.sources.iter().find(|s| s.account.id() == id).cloned() else { return };
        let standing = self.standing.entry(id.to_owned()).or_default();
        if standing.syncing {
            return;
        }
        standing.syncing = true;
        let known: Vec<olo_calendar::store::Kept> = self.book.cals.iter().filter(|c| c.kept.account == id).map(|c| c.kept.clone()).collect();
        let id = id.to_owned();
        cx.work(move || sync::sync(&source, known), move |(cals, result)| Msg::Synced(id, cals.map(|c| c.into_iter().map(Arc::new).collect()), result));
        cx.invalidate();
    }

    pub fn sync_all(&mut self, cx: &mut Cx<Self>) {
        self.last_sync = Some(Instant::now());
        for id in self.sources.iter().map(|s| s.account.id()).collect::<Vec<_>>() {
            self.sync(&id, cx);
        }
        self.wake_when_due(cx);
    }

    /// One timer for what's next: the day turning, or the servers asked
    /// again.
    fn wake_when_due(&mut self, cx: &mut Cx<Self>) {
        let now = now(&self.zone);
        let midnight = now.date().tomorrow().ok().and_then(|d| d.at(0, 0, 1, 0).to_zoned(self.zone.clone()).ok());
        let to_midnight = midnight.and_then(|m| m.duration_since(&now).try_into().ok()).unwrap_or(Duration::from_secs(3600));
        let to_sync = self.last_sync.map_or(SYNC_EVERY, |at| SYNC_EVERY.saturating_sub(at.elapsed())).max(Duration::from_secs(1));
        self.due.at(Some(Instant::now() + to_midnight.min(to_sync)), cx, |v: &mut Calendar, cx| v.woken(cx));
    }

    /// The timer's, and the window's coming forward: the day may have
    /// turned, the servers may be due.
    fn woken(&mut self, cx: &mut Cx<Self>) {
        let today = now(&self.zone).date();
        if today != self.today {
            // (Still on today: today it stays.)
            if self.cursor == self.today {
                self.cursor = today;
                self.mini = (today.year(), today.month());
            }
            self.today = today;
            self.look(cx);
            cx.invalidate();
        }
        if !self.loading && self.last_sync.is_none_or(|at| at.elapsed() >= SYNC_EVERY) {
            self.sync_all(cx);
        }
        self.wake_when_due(cx);
    }

    pub fn go(&mut self, day: Date, cx: &mut Cx<Self>) {
        if day != self.cursor {
            self.cursor = day;
            self.mini = (day.year(), day.month());
            self.look(cx);
            cx.invalidate();
        }
    }

    /// A step on (or back, negative) by what the view shows: a day, a
    /// week, a month.
    pub fn step(&mut self, by: i32, cx: &mut Cx<Self>) {
        let to = match self.settings.mode {
            Mode::Day => layout::day_of(layout::day_number(self.cursor) + by),
            Mode::Week | Mode::Agenda => layout::day_of(layout::day_number(self.cursor) + 7 * by),
            Mode::Month => {
                let (y, m) = olo_kit::widgets::month::turned(self.cursor.year() as i32, self.cursor.month() as u8, by);
                let first = jiff::civil::date(y as i16, m as i8, 1);
                first.with().day(self.cursor.day().min(first.days_in_month())).build().unwrap_or(first)
            }
        };
        self.go(to, cx);
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Cx<Self>) {
        if mode != self.settings.mode {
            self.settings.mode = mode;
            self.save();
            self.place_hours(cx);
            self.look(cx);
            cx.invalidate();
        }
    }

    /// What's being done with the servers, or what went wrong, in words;
    /// and whether it's something wrong.
    pub fn status(&self) -> (String, bool) {
        if self.loading {
            return (olo_kit::words::tr("Opening…").into(), false);
        }
        if self.writing > 0 || !self.writes.is_empty() {
            return (olo_kit::words::tr("Saving…").into(), false);
        }
        if self.standing.values().any(|s| s.syncing) {
            return (olo_kit::words::tr("Updating…").into(), false);
        }
        let wrong: Vec<String> = self
            .sources
            .iter()
            .filter_map(|s| {
                let e = self.standing.get(&s.account.id())?.error.as_ref()?;
                Some(match e {
                    dav::Error::SignIn => olo_kit::tr!("{} needs signing in again", s.account.address),
                    e => format!("{}: {e}", s.account.address),
                })
            })
            .collect();
        if !wrong.is_empty() {
            return (wrong.join(" · "), true);
        }
        match self.standing.values().filter_map(|s| s.synced).min() {
            // (Said by the minute: a status that counts seconds draws a
            // frame a second for a minute after every asking.)
            Some(at) => (
                olo_kit::tr!(
                    "Updated {}",
                    olo_kit::ago::ago(at, |age| match age.as_secs() {
                        s if s < 60 => olo_kit::words::tr("just now").into(),
                        s if s < 120 => olo_kit::words::tr("a minute ago").into(),
                        s if s < 3600 => olo_kit::tr!("{} minutes ago", s / 60),
                        s if s < 7200 => olo_kit::words::tr("an hour ago").into(),
                        s => olo_kit::tr!("{} hours ago", s / 3600),
                    })
                ),
                false,
            ),
            None => (String::new(), false),
        }
    }

    pub fn menus(&self) -> Vec<olo_kit::Menu> {
        use olo_calendar::event::Answer;
        use olo_kit::Menu;
        let mode = self.settings.mode;
        let start = self.week_start();
        let going = self.selected_invitation().map(|invitation| invitation.answer);
        let mut week = Menu::new("Week Starts On");
        for (day, name) in [(0u8, "Monday"), (6, "Sunday"), (5, "Saturday")] {
            week = week
                .item(
                    name,
                    match day {
                        0 => "week-start:0",
                        6 => "week-start:6",
                        _ => "week-start:5",
                    },
                )
                .checked(start == day);
        }
        let (step, back, on) = match mode {
            Mode::Day => ("Day", "Previous Day", "Next Day"),
            Mode::Week | Mode::Agenda => ("Week", "Previous Week", "Next Week"),
            Mode::Month => ("Month", "Previous Month", "Next Month"),
        };
        let _ = step;
        let undo = self.history.next_undo().map(|step| olo_kit::words::of_said(&step.name));
        let redo = self.history.next_redo().map(|step| olo_kit::words::of_said(&step.name));
        vec![
            Menu::new("File")
                .app_items(Some("calendar"))
                .item("New Event…", "new-event")
                .key("n")
                .enabled(!self.loading)
                .item("Refresh", "refresh")
                .key("r")
                .enabled(!self.sources.is_empty())
                .close_quit(),
            olo_kit::undo::edit_items_named(Menu::new("Edit"), undo.as_deref(), redo.as_deref())
                .separator()
                // (Find… alone: ⌘F puts the caret in the search field,
                // and what's found is a list, with no next to go to.)
                .item("Find…", "find")
                .key("f")
                .separator()
                .item("Edit Event…", "edit-event")
                .key("e")
                .enabled(self.selected.is_some())
                .item("Delete Event", "delete-event")
                .key("backspace")
                .enabled(self.selected.is_some())
                .separator()
                // An invitation selected: what the person answers.
                .submenu(
                    Menu::new("Reply")
                        .item("Yes", "answer:yes")
                        .checked(going == Some(Answer::Yes))
                        .enabled(going.is_some())
                        .item("Maybe", "answer:maybe")
                        .checked(going == Some(Answer::Maybe))
                        .enabled(going.is_some())
                        .item("No", "answer:no")
                        .checked(going == Some(Answer::No))
                        .enabled(going.is_some()),
                ),
            Menu::new("View")
                .item("Day", "mode:day")
                .key("1")
                .checked(mode == Mode::Day)
                .item("Week", "mode:week")
                .key("2")
                .checked(mode == Mode::Week)
                .item("Month", "mode:month")
                .key("3")
                .checked(mode == Mode::Month)
                .item("Agenda", "mode:agenda")
                .key("4")
                .checked(mode == Mode::Agenda)
                .separator()
                .item("Today", "today")
                .key("t")
                .item(back, "previous")
                .key("[")
                .item(on, "next")
                .key("]")
                .separator()
                .item("Show Calendars", "sidebar")
                .checked(self.sidebar_pane.showing())
                .item("Show Assistant", "assistant")
                .checked(self.assistant_pane.showing())
                .item("Show Preview", "preview")
                .checked(self.settings.preview)
                .enabled(self.preview_fits)
                .submenu(week),
        ]
    }
}

impl View for Calendar {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Loaded(sources, cals) => {
                self.sources = sources;
                self.loading = false;
                let order: Vec<String> = self.sources.iter().map(|s| s.account.id()).collect();
                self.book = Arc::new(Book::new(cals, &order));
                self.changed(cx);
                self.sync_all(cx);
            }
            Msg::Synced(id, cals, result) => {
                let order: Vec<String> = self.sources.iter().map(|s| s.account.id()).collect();
                let standing = self.standing.entry(id.clone()).or_default();
                standing.syncing = false;
                match &result {
                    Ok(()) => {
                        standing.error = None;
                        standing.synced = Some(std::time::SystemTime::now());
                    }
                    Err(e) => {
                        tracing::warn!("calendar: {id}: {e}");
                        standing.error = Some(e.clone());
                    }
                }
                if let Some(cals) = cals {
                    let others = self.book.cals.iter().filter(|c| c.kept.account != id).cloned();
                    self.book = Arc::new(Book::new(others.chain(cals).collect(), &order));
                    self.changed(cx);
                }
                // (What waited for the asking to end.)
                self.run_writes(cx);
            }
            Msg::Shown(n, from, to, shown) => {
                if n != self.asking {
                    return;
                }
                self.covered = Some((from, to, self.generation));
                self.shown = shown;
                self.shown_version += 1;
                self.shown_for = self.generation;
                // (The demo's conversation, once its events are here.)
                if self.demo_due {
                    self.turns = assistant::demo_turns(&self.shown, self.today, self.h24);
                    let mut placed: Vec<assistant::Proposal> = self.turns.iter().flat_map(|t| t.proposals.clone()).collect();
                    self.place(&mut placed);
                    for (p, placed) in self.turns.iter_mut().flat_map(|t| &mut t.proposals).zip(placed) {
                        *p = placed;
                    }
                    self.proposals = self.proposals.max(4);
                    // (Every state a card can be in, for pictures:
                    // "settled-end", the conversation at its end; lunch
                    // added as its button adds it.)
                    if let Ok(how) = std::env::var("OLO_CALENDAR_DEMO_CARDS")
                        && how.starts_with("settled")
                    {
                        assistant::settle_demo(&mut self.turns);
                        let mut placed: Vec<assistant::Proposal> = self.turns.iter().flat_map(|t| t.proposals.clone()).collect();
                        self.place(&mut placed);
                        for (p, placed) in self.turns.iter_mut().flat_map(|t| &mut t.proposals).zip(placed) {
                            *p = placed;
                        }
                        // (Once the conversation shows: opened later,
                        // the end asked for now would be nowhere.)
                        self.chat_end_due = how == "settled-end";
                        self.demo_due = false;
                        self.approve(1, cx);
                    }
                    self.demo_due = self.turns.is_empty();
                }
                // (What was selected and is no longer there isn't selected.)
                // (One moved while selected: it's selected where it went.)
                if let Some(key) = &self.selected
                    && !self.shown.iter().any(|s| s.key() == *key)
                {
                    self.selected = self.moved_to.take().filter(|to| self.shown.iter().any(|s| s.key() == *to));
                }
                self.try_reveal();
                // (A proposal approved, or opened to edit, whose event wasn't
                // shown: done now its day is, if it's still being done (by
                // its id: dismissed, or the conversation new, it's not); or
                // said not to be there.)
                self.shown_range = Some((from, to, self.generation));
                let (generation, range) = (self.generation, self.shown_range);
                let here = move |day: jiff::civil::Date| range.is_some_and(|(f, t, g)| g == generation && f <= day && day < t);
                let (due, left) = assistant::due(&self.turns, &mut self.approving, here);
                // (Its day not among the latest look's (the person went
                // elsewhere before it came): said so, to be tried again,
                // not "Working…" for good.)
                for (id, open) in left {
                    if let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id) {
                        p.state = assistant::State::Failed(olo_kit::words::tr("Its day was left before its events came: nothing was changed.").into());
                        p.retry = true;
                        p.reopen = open;
                    }
                }
                for (p, open) in due {
                    let id = p.id;
                    match self.proposal_key(&p) {
                        Some(key) if open => match self.proposed_edit(&p, &key).filter(|_| self.changeable(&key)) {
                            Some(opening) => {
                                self.open_editor(opening, cx);
                                self.set_proposal(id, assistant::State::Done(olo_kit::words::tr("Opened in its window: it's written when you save it there").into()));
                            }
                            // (Not to be opened: said, not left "Working…".)
                            None => self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("That event can't be changed here.").into())),
                        },
                        Some(key) => {
                            let state = self.approve_on(id, &p, &key, cx);
                            if state != assistant::State::Doing {
                                self.set_proposal(id, state);
                            }
                        }
                        None => self.set_proposal(id, assistant::State::Failed(olo_kit::words::tr("That event isn't there any more.").into())),
                    }
                }
            }
            Msg::Move(key, start) => return self.move_event(&key, start, cx),
            Msg::Stretch(key, end) => return self.stretch_event(&key, end, cx),
            Msg::SaveGuest(invitation, edit) => return self.ask_guest_save(*invitation, edit, cx),
            Msg::Assistant(a) => match a {
                assistant::Asked::Model(n, model) => match &mut self.answering {
                    Some(asking) if asking.n == n => asking.model = model,
                    _ => return,
                },
                assistant::Asked::SoFar(n, words) => match &mut self.answering {
                    Some(asking) if asking.n == n => {
                        asking.so_far = words;
                        self.chat_scroll.scroll_to_bottom(cx);
                    }
                    _ => return,
                },
                assistant::Asked::Done(n, result) => {
                    let Some(asking) = self.answering.take_if(|a| a.n == n) else { return };
                    let turn = match result {
                        Ok((answer, events, mut proposals)) => {
                            // (Each its own number, never another's; what
                            // each was, and where a new one goes, as its
                            // card will say them, wherever its day is.)
                            for p in &mut proposals {
                                self.proposals += 1;
                                p.id = self.proposals;
                            }
                            self.place(&mut proposals);
                            assistant::Turn { question: asking.question, answer, events, proposals, failed: false }
                        }
                        Err(e) => assistant::Turn { question: asking.question, answer: e, failed: true, ..Default::default() },
                    };
                    self.turns.push(turn);
                    self.chat_scroll.scroll_to_bottom(cx);
                }
            },
            Msg::Propose(id) => return self.open_proposal(id, cx),
            Msg::ProposalApprove(id) => return self.approve(id, cx),
            // (Only one still waiting: one being written isn't said to be
            // dismissed; one waiting for its day is let go of.)
            Msg::ProposalCancel(id) => assistant::dismiss(&mut self.turns, &mut self.approving, id),
            // (A card's Undo, while its change is still the step Edit ▸
            // Undo takes back; a failed card's Try Again.)
            Msg::UndoProposal(id) => {
                // (Its own step, by its number, checked on the step itself
                // (two "Dentist"s, the first card's Undo took back the
                // second's: Astra's review); its card told by the write that
                // takes it back. Not while a change is being written: Edit ▸
                // Undo waits too.)
                let Some(token) = self.proposal(id).and_then(|p| p.undo) else { return };
                if self.writing > 0 || !self.writes.is_empty() || self.undo_top() != Some(token) {
                    return;
                }
                let Some(step) = self.history.take_undo() else { return };
                self.undo_tokens.pop();
                if step.change.token != token {
                    self.record(olo_kit::undo::Purpose::Redo, step.name, step.change);
                    return;
                }
                if let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id) {
                    p.state = assistant::State::Doing;
                    p.undo = None;
                    p.undoing = true;
                }
                self.writing_for = Some(id);
                self.undo_step(step, false, cx);
                // (Nothing written (its event gone): the card as it was.)
                if self.writing_for.take().is_some()
                    && let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id && p.undoing)
                {
                    p.undoing = false;
                    p.state = assistant::State::Failed(olo_kit::words::tr("It couldn’t be taken back: the event isn’t there any more.").into());
                }
            }
            Msg::Retry(id) => {
                if let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id && p.retry && matches!(p.state, assistant::State::Failed(_))) {
                    p.state = assistant::State::Waiting;
                    p.retry = false;
                    let again = assistant::again(p);
                    p.reopen = false;
                    // (As it was asked: an Edit… opens the window again,
                    // never writes.)
                    return match again {
                        assistant::Again::Open => self.open_proposal(id, cx),
                        assistant::Again::Approve => self.approve(id, cx),
                    };
                }
            }
            Msg::Found(n, found) => {
                if n != self.finding_n.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                // (The one chosen, if it's still among them.)
                let chosen = self.found_chosen.and_then(|i| self.found.get(i)).map(|s| s.key());
                self.found_chosen = chosen.and_then(|key| found.list.iter().position(|s| s.key() == key));
                (self.found, self.found_total, self.found_upcoming) = (found.list, found.total, found.upcoming);
                self.found_version += 1;
                // What's found for other words starts at today: the first
                // to come at the top, what's been above it. (The same
                // words found again, as the calendars change, stay put.)
                if self.found_for != self.finding {
                    self.found_for = self.finding.clone();
                    let top = match agenda::found_span(self, found.upcoming) {
                        Some((top, _)) => top,
                        None => f32::MAX,
                    };
                    self.found_scroll.set_offset_once_laid_out(cx, olo_kit::point(olo_kit::px(0.0), olo_kit::px(-top)));
                }
            }
            Msg::FoundChoose(i) => {
                if self.found_chosen == Some(i) {
                    return;
                }
                self.found_chosen = Some(i);
            }
            Msg::FoundOpen(i) => return self.open_found(i, cx),
            Msg::Reveal(href, start) => {
                // (From the assistant in front of the days: the days.)
                self.assistant_pane.show_rest();
                self.reveal = Some((href, start));
                self.go(start.date(), cx);
                self.try_reveal();
            }
            Msg::Clock(h24) => {
                if self.h24 == h24 {
                    return;
                }
                self.h24 = h24;
            }
            Msg::Mode(mode) => return self.set_mode(mode, cx),
            Msg::Go(day) => {
                // (A day picked in the small month in front of the days:
                // the days.)
                self.sidebar_pane.show_rest();
                return self.go(day, cx);
            }
            Msg::Mini(year, month) => {
                self.mini = (year, month);
                self.look(cx);
            }
            Msg::Show(i, on) => {
                let Some(href) = self.book.cals.get(i).map(|c| c.kept.href.clone()) else { return };
                let changed = if on { self.settings.choices.hidden.remove(&href) } else { self.settings.choices.hidden.insert(href) };
                if !changed {
                    return;
                }
                self.save();
                self.changed(cx);
            }
            Msg::Select(key) => {
                if self.selected == key {
                    return;
                }
                self.selected = key;
            }
            Msg::Accounts => {
                // Read again, as when the window opened (what's kept of
                // an account that went is let go there; a new one's
                // calendars come with the asking that follows).
                let today = self.today;
                cx.work(move || sync::load(today), |(sources, cals)| Msg::Loaded(sources, cals.into_iter().map(Arc::new).collect()));
                return;
            }
            Msg::Open(key) => {
                self.selected = Some(key.clone());
                self.open_event(&key, cx);
            }
            Msg::New(start, all_day) => self.open_new(start, all_day, cx),
            // (A repeating event's occurrence asks which of it first.)
            Msg::Save(saving) => self.save_asked(*saving, None, cx),
            Msg::Delete(target) => self.ask_delete(*target, None, cx),
            // (Only This One is Return's: the smaller change. A proposal's
            // write carries its card; Cancel there dismisses its card, its
            // change not made: it said "Changed" before the person had
            // answered.)
            Msg::Asked(choice) => {
                let answered = self.waiting.take();
                self.answered(answered, choice, cx);
                // (The next question waiting, asked now.)
                if self.waiting.is_none()
                    && let Some(next) = self.asking_next.pop_front()
                {
                    match next {
                        Waiting::Save(saving, for_, _) => self.save_asked(saving, for_, cx),
                        Waiting::GuestSave(invitation, edit) => self.ask_guest_save(invitation, edit, cx),
                        Waiting::DeleteWhich(target, for_) => self.ask_delete(target, for_, cx),
                    }
                }
            }
            Msg::Wrote(account, cal, result, for_, reply) => {
                // (A proposal's write, done: its card says so, or why not.)
                if let Some(id) = for_ {
                    let undoing = self.proposal(id).is_some_and(|p| p.undoing);
                    let done = match self.proposal(id).map(|p| &p.change) {
                        _ if undoing => olo_kit::words::tr("Taken back"),
                        Some(assistant::Change::Create) => olo_kit::words::tr("Added"),
                        Some(assistant::Change::Delete { .. }) => olo_kit::words::tr("Deleted"),
                        _ => olo_kit::words::tr("Changed"),
                    };
                    let state = match &result {
                        Ok(_) => assistant::State::Done(done.into()),
                        Err(e) if undoing => assistant::State::Failed(olo_kit::tr!("It couldn’t be taken back: {}.", e)),
                        Err(e) => assistant::State::Failed(olo_kit::tr!("It couldn’t be written: {}.", e)),
                    };
                    // (Refused: a change or deletion may be tried again; a
                    // new event not, made twice were the first written.)
                    let retry = !undoing && result.is_err() && !matches!(self.proposal(id).map(|p| &p.change), Some(assistant::Change::Create) | None);
                    if let Some(p) = self.turns.iter_mut().flat_map(|t| &mut t.proposals).find(|p| p.id == id) {
                        p.state = state;
                        p.retry = retry;
                        p.undoing = false;
                    }
                }
                let order: Vec<String> = self.sources.iter().map(|s| s.account.id()).collect();
                self.standing.entry(account.clone()).or_default().syncing = false;
                self.writing = self.writing.saturating_sub(1);
                if let (Some(step), Ok(statuses)) = (reply, &result)
                    && !statuses.is_empty()
                {
                    self.tokens += 1;
                    self.record(step.purpose, step.name, Change {
                        calendar: cal.kept.href.clone(),
                        account: account.clone(),
                        back: Back::Reply { href: step.href, statuses: statuses.clone() },
                        token: self.tokens,
                    });
                }
                // The calendar as it is now: with the change, or, changed
                // somewhere else meanwhile, with that one.
                let mut cals: Vec<Arc<Cal>> = self.book.cals.iter().filter(|c| c.kept.href != cal.kept.href || c.kept.account != account).cloned().collect();
                cals.push(cal);
                self.book = Arc::new(Book::new(cals, &order));
                self.changed(cx);
                // (A change that didn't go through: what the steps would
                // put back is no longer what's there.)
                if result.is_err() {
                    self.history.clear();
                }
                match result {
                    Ok(_) => {}
                    Err(dav::Error::ReplyUnavailable(why)) => {
                        olo_kit::widgets::open_alert(cx, "Calendar", "stop", olo_kit::words::tr(why), &["OK"], |_, _| {});
                    }
                    Err(dav::Error::ReplyUnconfirmed) => {
                        self.sync(&account, cx);
                        olo_kit::widgets::open_alert(cx, "Calendar", "warning", "The server accepted the change. Calendar will refresh to confirm it.", &["OK"], |_, _| {});
                    }
                    Err(dav::Error::Changed) => {
                        olo_kit::widgets::open_alert(
                            cx,
                            "Calendar",
                            "warning",
                            "That event was changed somewhere else meanwhile, so nothing was written over it. It shows now as it is there: make your change again if it’s still wanted.",
                            &["OK"],
                            |_, _| {},
                        );
                    }
                    Err(e) => {
                        tracing::warn!("calendar: a change couldn't be made: {e}");
                        olo_kit::widgets::open_alert(cx, "Calendar", "stop", &olo_kit::tr!("The change couldn’t be made: {}.", e), &["OK"], |_, _| {});
                    }
                }
                self.run_writes(cx);
            }
        }
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        match command {
            "refresh" => self.sync_all(cx),
            "new-event" => {
                let start = self.new_start();
                self.open_new(start, false, cx);
            }
            "edit-event" => {
                let Some(key) = self.selected.clone() else { return false };
                self.open_event(&key, cx);
            }
            "delete-event" => {
                let Some(target) = self.selected_deletion() else { return false };
                self.ask_delete(target, None, cx);
            }
            // (⌘F: the caret in the search field.)
            "find" => self.search.update(cx, |f, cx| f.focus(cx)),
            "undo" => self.undo(false, cx),
            "redo" => self.undo(true, cx),
            // (An agent's: a new event at a time, as 2026-11-20T14:00.)
            c if c.starts_with("new-event:") => match c[10..].parse::<jiff::civil::DateTime>() {
                Ok(start) => self.open_new(start, false, cx),
                Err(_) => return false,
            },
            "today" => {
                let today = self.today;
                self.go(today, cx);
            }
            "previous" => self.step(-1, cx),
            "next" => self.step(1, cx),
            "sidebar" => {
                // (Too narrow for it beside the days: in front of them,
                // or back to them; shown so, it's on.)
                if self.sidebar_pane.alone() {
                    self.sidebar_pane.toggle();
                    // (One in front at a time: the assistant goes back.)
                    self.assistant_pane.show_rest();
                    if self.sidebar_pane.showing() && !self.settings.sidebar {
                        self.settings.sidebar = true;
                        self.save();
                    }
                } else {
                    self.settings.sidebar = !self.settings.sidebar;
                    self.save();
                }
                cx.invalidate();
            }
            "preview" => {
                self.settings.preview = !self.settings.preview;
                self.save();
                cx.invalidate();
            }
            "assistant" => {
                if self.assistant_pane.alone() {
                    self.assistant_pane.toggle();
                    self.sidebar_pane.show_rest();
                    if self.assistant_pane.showing() && !self.settings.assistant {
                        self.settings.assistant = true;
                        self.save();
                    }
                } else {
                    self.settings.assistant = !self.settings.assistant;
                    self.save();
                }
                if self.assistant_pane.showing() || (!self.assistant_pane.alone() && self.settings.assistant) {
                    self.question.focus(cx);
                }
                cx.invalidate();
            }
            // (An agent's way to ask: `ask:What's on today?`.)
            c if c.starts_with("ask:") => {
                let q = c[4..].trim().to_owned();
                if q.is_empty() {
                    return false;
                }
                self.ask(q, cx);
            }
            // (`dismiss:ID`: one of what was proposed, by its card's id
            // (its buttons' `dismiss-ID`), let go of. There's no command
            // that approves one: an agent that asked for a change can't
            // make it itself; the person's click does: Astra's review.)
            c if c.starts_with("dismiss:") || c.starts_with("cancel:") => {
                let Some(id) = c.split_once(':').and_then(|(_, n)| n.parse::<u64>().ok()) else { return false };
                cx.send(Msg::ProposalCancel(id));
            }
            "close" | "quit" => olo_kit::quit(),
            c if c.starts_with("answer:") => {
                use olo_calendar::event::Answer;
                let answer = match &c[7..] {
                    "yes" => Answer::Yes,
                    "maybe" => Answer::Maybe,
                    "no" => Answer::No,
                    _ => return false,
                };
                let Some(invitation) = self.selected_invitation() else { return false };
                if invitation.answer != answer {
                    self.ask_guest_save(invitation, GuestEdit { answer: Some(answer), reminder: None }, cx);
                }
            }
            c if c.starts_with("mode:") => match Mode::ALL.into_iter().find(|m| m.name().eq_ignore_ascii_case(&c[5..])) {
                Some(mode) => self.set_mode(mode, cx),
                None => return false,
            },
            c if c.starts_with("week-start:") => {
                let Ok(day) = c[11..].parse::<u8>() else { return false };
                self.settings.week_start = Some(day % 7);
                self.save();
                self.covered = None;
                self.look(cx);
                cx.invalidate();
            }
            // (An agent's: a day, as 2026-11-20.)
            c if c.starts_with("go:") => match c[3..].parse::<Date>() {
                Ok(day) => self.go(day, cx),
                Err(_) => return false,
            },
            // (An agent's: a calendar by its name, shown or not.)
            c if c.starts_with("show:") || c.starts_with("hide:") => {
                let Some(i) = self.book.cals.iter().position(|cal| cal.kept.name.eq_ignore_ascii_case(&c[5..])) else { return false };
                cx.send(Msg::Show(i, c.starts_with("show:")));
            }
            _ => return false,
        }
        true
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        view::body(self, cx)
    }

    fn window_activated(&mut self, active: bool, cx: &mut Cx<Self>) {
        if !active {
            return;
        }
        if !self.loading && self.last_sync.is_some_and(|at| at.elapsed() >= SYNC_ON_RETURN) {
            self.sync_all(cx);
        }
        self.woken(cx);
    }

    fn save_state(&mut self, _: &mut Cx<Self>) -> Option<String> {
        let turns = self.turns.iter().map(|t| (t.question.clone(), t.answer.clone(), t.failed)).collect();
        serde_json::to_string(&Saved { cursor: self.cursor.to_string(), mode: self.settings.mode, finding: self.finding.clone(), turns }).ok()
    }
}

/// A calendar's colour in the look in force, by its place in the book.
pub fn hue_of(v: &Calendar, i: usize) -> Hue {
    v.book.hue(i, &v.settings.choices)
}

/// `olo-calendar --print [--from YYYY-MM-DD] [--days N]`: what's on, as
/// JSON, from what's kept (the demo's own, in the demo), with no window.
fn print(args: &[String]) -> std::process::ExitCode {
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1));
    let zone = TimeZone::system();
    let from = value("--from").and_then(|d| d.parse::<Date>().ok()).unwrap_or_else(|| now(&zone).date());
    let days = value("--days").and_then(|n| n.parse::<i32>().ok()).unwrap_or(7).clamp(1, 3660);
    let (sources, mut cals) = sync::load(from);
    if sync::demo() {
        cals = sources.iter().flat_map(|s| sync::sync(s, Vec::new()).0.unwrap_or_default()).collect();
    }
    let order: Vec<String> = sources.iter().map(|s| s.account.id()).collect();
    let settings: Settings = if sync::demo() { Settings::default() } else { olo_kit::store::load(&settings_path()).unwrap_or_default() };
    let book = Book::new(cals.into_iter().map(Arc::new).collect(), &order);
    let me: Vec<_> = sources.iter().map(|s| (s.account.id(), s.account.address.clone())).collect();
    let shown = book.shown(from, layout::day_of(layout::day_number(from) + days), &zone, &me, &settings.choices);
    let out: Vec<serde_json::Value> = shown
        .iter()
        .map(|s| {
            serde_json::json!({
                "title": &*s.title,
                "calendar": book.cals.get(s.cal).map(|c| c.kept.name.clone()),
                "start": if s.all_day { s.start.date().to_string() } else { s.start.to_string() },
                "end": if s.all_day { s.end.date().to_string() } else { s.end.to_string() },
                "all_day": s.all_day,
                "location": &*s.location,
                "repeats": s.repeats,
                // (An invitation: what the person has answered.)
                "going": s.going.map(|a| match a {
                    olo_calendar::event::Answer::NotYet => "not answered",
                    olo_calendar::event::Answer::Yes => "yes",
                    olo_calendar::event::Answer::No => "no",
                    olo_calendar::event::Answer::Maybe => "maybe",
                }),
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    std::process::ExitCode::SUCCESS
}

fn main() -> std::process::ExitCode {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--print") {
        return print(&args);
    }
    // The reminders service (the session's; no window).
    // Deskbar's widgets (no window).
    if args.first().is_some_and(|a| a == "--glance") {
        return glance::serve();
    }
    if args.first().is_some_and(|a| a == "--service") {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).try_init();
        return service::run();
    }
    if instance::forward(APP_ID, &args) {
        return std::process::ExitCode::SUCCESS;
    }
    olo_kit::run(APP_ID, |app| {
        let window = olo_kit::open_window(WindowOptions::new("Calendar", 1080.0, 720.0).min_size(view::MIN_WIDTH, view::MIN_HEIGHT).keep_size("main"), Calendar::new);
        instance::listen(APP_ID, olo_kit::proxy());
        olo_kit::message_handler(app, move |message, _| {
            if let Ok(launch) = message.downcast::<Launch>() {
                olo_kit::raise(Some(&window));
                if let Some((href, start)) = to_reveal(&launch.args) {
                    window.messenger().send(Msg::Reveal(href, start));
                }
            }
        });
    });
    std::process::ExitCode::SUCCESS
}
