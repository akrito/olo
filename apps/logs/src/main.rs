//! Log Viewer: every Olo program's log in one place, from the user's
//! journal (read natively, journal.rs, on a worker thread, reader.rs),
//! live as it is written. One search (the kit's query language: words,
//! "phrases", -words, and `program:` several or `all`, `-program:`,
//! `level:`, `since:`, `pid:`) with the filters as menus beside it; a
//! line's full text below the list, and Show in Context for the lines
//! around one. On Olo's own kit (olo-kit): one view on its window's
//! looper, told each batch of lines by the reader's thread.
//!
//! For agents the same query prints from the command line:
//! `olo-logs --print [--query TEXT] [--since 10m|2h|today|boot|all]
//! [--level info|warning|error] [--program NAME | --all-programs]
//! [--find TEXT] [--json] [--follow]`.

mod highlight;
mod journal;
mod model;
mod reader;

use std::{
    collections::BTreeMap,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use model::{Level, Line, Now, Query, Since};
use olo_kit::{
    Child, ClickEvent, ClipboardItem, Cx, Element, Font, FontWeight, Hsla, IntoElement as _, Menu, MenuBar, ParentElement as _, Pixels, Point, SharedString, Styled as _, TextRun, View, WindowHandle,
    WindowOptions, agent, canvas, clipboard, div,
    file_panel::{self, FilePanel, PanelResult},
    instance::{self, Launch},
    menu, metrics as m, px,
    search::{self, Facet, SearchEvent, SearchField, search_field},
    style::{self, c},
    theme,
    widgets::{Button, CheckBox, Column, ColumnListView, ListModel, TextView, text_view},
};
use olo_kit_base::list::ListState;
use olo_theme::Palette;
use reader::Update;
use serde::{Deserialize, Serialize};

const APP_ID: &str = "olo.logs";
const TITLE: &str = "Log Viewer";

const LEVELS: [(Level, &str); 4] = [(Level::Debug, "Everything"), (Level::Info, "Info and Above"), (Level::Warning, "Warnings and Errors"), (Level::Error, "Errors Only")];
const LEVEL_CODES: [&str; 4] = ["debug", "info", "warning", "error"];
const TIMES: [(Since, &str); 5] = [(Since::Minutes(10), "Last 10 Minutes"), (Since::Minutes(60), "Last Hour"), (Since::Today, "Today"), (Since::Boot, "Since Startup"), (Since::All, "Everything")];

/// The height of the pane under the list with the selected line in full.
const DETAIL: f32 = 112.0;
/// That pane shows in a window at least this tall; in a shorter one (a
/// quarter of a screen, a half or a third of its height) it gives way and
/// the list has the room: it showed one row in a quarter, none in a third
/// (CLAUDE.md, "Every tiling layout"). The line is still the list's, and
/// Show in Context's.
const DETAIL_ROOM: f32 = 480.0;
/// The window's least: a third of the smallest screen, either way, as
/// tiling has it beside Deskbar (349 points of content across).
const MIN_WIDTH: f32 = 346.0;
const MIN_HEIGHT: f32 = 220.0;
/// The least the Message column is given (the last: it fills the rest).
const MESSAGE_LEAST: f32 = 200.0;

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// The search's text: its filters stay from one run to the next.
    search: String,
    live: bool,
    /// From before the search was one text: read once, then `search`.
    #[serde(skip_serializing)]
    query: Option<OldQuery>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { search: String::new(), live: true, query: None }
    }
}

/// The filters as they were kept before (a menu each).
#[derive(Deserialize, Default)]
#[serde(default)]
struct OldQuery {
    since: Option<Since>,
    level: Option<Level>,
    program: Option<String>,
    all_programs: bool,
}

impl OldQuery {
    fn text(&self) -> String {
        let mut t = String::new();
        let mut set = |key: &str, values: &[&str]| search::set_filter(&mut t, model::KEYS, key, values);
        if let Some(p) = &self.program {
            set("program", &[p]);
        } else if self.all_programs {
            set("program", &["all"]);
        }
        if let Some(l) = self.level.filter(|&l| l != Level::Info) {
            set("level", &[LEVEL_CODES[LEVELS.iter().position(|(x, _)| *x == l).unwrap_or(1)]]);
        }
        if let Some(s) = self.since.filter(|&s| s != Since::Boot) {
            set("since", &[&s.code()]);
        }
        t
    }
}

fn settings_path() -> std::path::PathBuf {
    olo_xdg::config_dir().join("logs.json")
}

struct Logs {
    settings: Settings,
    lines: Vec<Line>,
    /// The lines shown (indices into `lines`).
    view: Vec<usize>,
    warnings: usize,
    errors: usize,
    /// The query the search's text asks for.
    query: Query,
    /// The programs in the query's time, and how many lines each has
    /// there.
    programs: BTreeMap<Arc<str>, usize>,
    /// The time `programs` are of (words and the level don't change them).
    programs_since: Option<Since>,
    /// The search's filters (their values and counts), made again when
    /// the programs change, and in another language.
    facets: Option<(&'static str, Rc<Vec<Facet>>)>,
    /// Lines being chosen again, a slice at a time (`refilter`); the
    /// count tells a slice asked for by an earlier filter from this one's.
    filter: Option<Filter>,
    filters: u64,
    /// A sliding window of time ("Last 10 Minutes") moving on: the count
    /// of the tick that's waited for.
    ticks: u64,
    ticking: bool,
    now: Now,
    /// The search from before Show in Context, to go back to.
    before_context: Option<String>,
    list: ListModel,
    search: Child<SearchField>,
    detail: Child<TextView>,
    detail_clock: (&'static str, bool),
    /// The selected line (an index into `lines`).
    selected: Option<usize>,
    /// Whether the list showed its last row (live lines keep it there).
    at_end: bool,
    loaded: bool,
    failed: Option<String>,
    /// What the lines are of: the journal, or a log file an app writes
    /// beside it (an Agent Screen's).
    source: Option<PathBuf>,
    /// Bumped when the source changes: the reader of the one before stops,
    /// and what it sent is dropped.
    generation: Arc<AtomicU64>,
    /// File ▸ Open Log File's panel, while it's open.
    panel: Option<WindowHandle<file_panel::PanelView>>,
    /// The Agent Screens' logs, as last looked for (File ▸ Agent Screen
    /// Logs), and when.
    screen_logs: (Option<Instant>, Vec<(String, PathBuf)>),
    /// Each message's highlighting as its row shows it, by its line (an
    /// index into `lines`) and the message's length (a message only
    /// grows, by lines that continue it, so the two say what it holds):
    /// worked out once, not again for every frame a row is painted (a
    /// live resize paints every row it shows each step: a tenth of its
    /// work was this). Let go of when it holds more than `SPANS_KEPT`,
    /// and with the lines.
    spans: std::cell::RefCell<std::collections::HashMap<(usize, usize), Rc<[(Range<usize>, highlight::Kind)]>>>,
}

/// The most messages' highlighting `Logs::spans` keeps (a few screens'
/// worth: a list shows its rows, not its lines).
const SPANS_KEPT: usize = 4096;

/// What the window is told.
enum Msg {
    /// An update from the reader of source `generation` ([`Logs::start`]).
    Read(u64, Update),
    /// The next slice of filter number this.
    FilterOn(u64),
    /// Tick number this: time moved on.
    Tick(u64),
    /// The search's text changed.
    Searched,
    /// The list's selection changed.
    Selected,
    Context(usize, Point<Pixels>),
    Command(String),
    /// The Open Log File panel's answer.
    Opened(Option<PathBuf>),
    /// Launched again: the search to show and the log to read.
    Launch(Option<String>, Option<PathBuf>),
}

/// Log Viewer's commands: its menus', its list's context menu's and its
/// buttons'. Anything else isn't one, and `View::command` says so: an
/// agent's `invoke` of a command it hasn't, or of a menu's label
/// ("Live"), was taken and nothing done, said done (QA, 2026-11-28),
/// where a label is looked up and an unknown command refused.
#[derive(Debug, PartialEq)]
enum Command {
    Copy,
    SelectAll,
    Find,
    Live,
    Context,
    Back,
    OnlyProgram,
    End,
    Journal,
    OpenFile,
    Close,
    Quit,
    /// A log to read (`file:PATH`: an Agent Screen's, from its menu).
    File(PathBuf),
}

impl Command {
    fn parse(command: &str) -> Option<Command> {
        Some(match command {
            "copy" => Command::Copy,
            "select-all" => Command::SelectAll,
            "find" => Command::Find,
            "live" => Command::Live,
            "context" => Command::Context,
            "back" => Command::Back,
            "only-program" => Command::OnlyProgram,
            "end" => Command::End,
            "journal" => Command::Journal,
            "open-file" => Command::OpenFile,
            "close" => Command::Close,
            "quit" => Command::Quit,
            c => Command::File(PathBuf::from(c.strip_prefix("file:").filter(|p| !p.is_empty())?)),
        })
    }
}

/// The Agent Screens' logs (`$XDG_RUNTIME_DIR/olo-screens/logs`, and
/// beside the screens from before they had a folder of their own: a
/// screen's own, `NAME.log`, and each program run there,
/// `NAME-PROGRAM.log`), the latest written first.
fn screen_logs() -> Vec<(String, PathBuf)> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from).join("olo-screens");
    let mut logs: Vec<(std::time::SystemTime, String, PathBuf)> = [dir.join("logs"), dir]
        .into_iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
        .filter_map(|e| {
            let at = e.metadata().ok()?.modified().ok()?;
            Some((at, e.path().file_stem()?.to_string_lossy().into_owned(), e.path()))
        })
        .collect();
    logs.sort_by_key(|l| std::cmp::Reverse(l.0));
    logs.into_iter().take(24).map(|(_, name, path)| (name, path)).collect()
}

/// The lines being chosen again for a new query (`Logs::refilter`), a
/// slice of them at a time: a day's journal is hundreds of thousands of
/// lines, and a keystroke in the search must not hold a frame up. The
/// lines shown change once it has been through them all.
struct Filter {
    query: Query,
    now: Now,
    /// The next line to look at.
    next: usize,
    view: Vec<usize>,
    warnings: usize,
    errors: usize,
    /// The programs in the query's time, when they are found again.
    programs: Option<BTreeMap<Arc<str>, usize>>,
    /// The line to select and show when done (Show in Context), else
    /// the selected one stays selected if it's still there.
    select: Option<usize>,
}

/// How long a slice of filtering goes on for before frames get their
/// turn (`Filter`).
const FILTER_SLICE: Duration = Duration::from_millis(2);

/// `[u8; 4]` of a colour, for mixing.
fn rgba(h: Hsla) -> [u8; 4] {
    let r = olo_kit::Rgba::from(h);
    [(r.r * 255.0).round() as u8, (r.g * 255.0).round() as u8, (r.b * 255.0).round() as u8, (r.a * 255.0).round() as u8]
}

/// `text` highlighted in the palette's colours (highlight.rs), on `base`,
/// what `query`'s words find marked.
fn highlighted(text: &str, font: &Font, base: Hsla, p: &Palette, query: &search::Query) -> Vec<TextRun> {
    highlighted_as(text, &highlight::spans(text), font, base, p, query)
}

/// [`highlighted`] with `text`'s highlighting worked out already.
fn highlighted_as(text: &str, kinds: &[(Range<usize>, highlight::Kind)], font: &Font, base: Hsla, p: &Palette, query: &search::Query) -> Vec<TextRun> {
    use highlight::Kind;
    use olo_theme::mix;
    let bg = p.document_background;
    let text_rgba = rgba(base);
    let color = |k: Kind| match k {
        Kind::Plain => base,
        Kind::Target => c(mix(text_rgba, bg, 0.45)),
        Kind::Punct => c(mix(text_rgba, bg, 0.3)),
        Kind::Key => c(p.keyboard_navigation),
        Kind::Str => c(p.success),
        Kind::Number => c(mix(p.failure, p.keyboard_navigation, 0.5)),
        Kind::Path => c(mix(p.success, p.keyboard_navigation, 0.5)),
        Kind::Type => c(mix(p.failure, p.tab_focused, 0.5)),
        Kind::Bad => c(p.failure),
    };
    let spans: Vec<(Range<usize>, Hsla)> = kinds.iter().map(|(r, k)| (r.clone(), color(*k))).collect();
    search::runs(text, font, base, &spans, &search::found(text, query), search::mark_color(p))
}

/// A line's message as its row shows it: its first line, and an
/// ellipsis if there is more.
/// A line's Message cell: its first line, "…" after it when there's
/// more. (Made shared at once: copied once, not into a `String` and then
/// again.)
fn message_text(l: &Line) -> SharedString {
    let first = l.first_line();
    if l.message.len() > first.len() { format!("{first} …").into() } else { SharedString::new(first) }
}

fn clock_key() -> (&'static str, bool) {
    (olo_kit::words::current().code, olo_kit::clock::twenty_four_hour())
}

fn line_text(l: &Line, when: String) -> String {
    let pid = if l.pid != 0 { format!("[{}]", l.pid) } else { String::new() };
    format!("{when} {}{pid} {}: {}", l.program, l.level.name(), l.message)
}

impl Logs {
    fn new(settings: Settings, source: Option<PathBuf>, cx: &mut Cx<Self>) -> Logs {
        let query = Query::from_text(&settings.search);
        let search = search_field(cx, "Search: words, program:, level:, since:");
        let text = settings.search.clone();
        search.update(cx, |s, cx| s.set_text(text, cx));
        cx.subscribe(&search, |_: &mut Logs, e: &SearchEvent, cx| {
            if let SearchEvent::Changed = e {
                cx.send(Msg::Searched);
            }
        });
        let detail = text_view(cx, |v| v.mono(true).empty_text("Select a line to read it whole."));
        let mut logs = Logs {
            settings,
            lines: Vec::new(),
            view: Vec::new(),
            warnings: 0,
            errors: 0,
            query,
            programs: BTreeMap::new(),
            programs_since: None,
            facets: None,
            filter: None,
            filters: 0,
            ticks: 0,
            ticking: false,
            now: Now::get(),
            before_context: None,
            list: ListModel::new(true),
            search,
            detail,
            detail_clock: clock_key(),
            selected: None,
            at_end: true,
            loaded: false,
            failed: None,
            source,
            generation: Arc::new(AtomicU64::new(0)),
            panel: None,
            screen_logs: (None, Vec::new()),
            spans: Default::default(),
        };
        logs.start(cx);
        logs.tick(cx);
        logs
    }

    fn store(&self) {
        olo_kit::store::save(settings_path(), &self.settings);
    }

    fn title(&self) -> String {
        title_of(self.source.as_deref())
    }

    /// Read the source from the start, on a worker (the one before's
    /// reader stopping).
    fn start(&mut self, cx: &mut Cx<Self>) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.lines.clear();
        // (Their messages' highlighting goes with them: kept by the
        // line's index, which a new source's lines take again.)
        self.spans.borrow_mut().clear();
        self.view.clear();
        (self.warnings, self.errors) = (0, 0);
        self.programs.clear();
        self.programs_since = None;
        self.facets = None;
        self.filter = None;
        self.before_context = None;
        *self.list.state_mut() = ListState { multiple: true, ..ListState::default() };
        self.selected = None;
        self.at_end = true;
        self.loaded = false;
        self.failed = None;
        self.show_detail(cx);
        let (to, current, source) = (cx.messenger(), self.generation.clone(), self.source.clone());
        std::thread::Builder::new()
            .name("journal".into())
            .spawn(move || {
                let mut on = |u: Update| {
                    if current.load(Ordering::SeqCst) != generation {
                        return false;
                    }
                    // Nothing new: nothing to send.
                    if !matches!(&u, Update::Lines { new, more } if new.is_empty() && more.is_empty()) {
                        return to.send(Msg::Read(generation, u));
                    }
                    true
                };
                match &source {
                    Some(path) => reader::run_file(path, true, &mut on),
                    None => reader::run(true, None, &mut on),
                }
            })
            .expect("thread");
        cx.set_window_title(self.title());
        cx.invalidate();
    }

    /// Read `source` (None: the journal) instead.
    fn read(&mut self, source: Option<PathBuf>, cx: &mut Cx<Self>) {
        if source != self.source {
            self.source = source;
            self.start(cx);
        }
    }

    fn count(&mut self, i: usize) {
        match self.lines[i].level {
            Level::Warning => self.warnings += 1,
            Level::Error => self.errors += 1,
            _ => {}
        }
    }

    /// Choose the lines shown again (the query changed, or time moved
    /// on), a slice at a time from now (`Filter`); then select line
    /// `select`.
    fn refilter(&mut self, select: Option<usize>, cx: &mut Cx<Self>) {
        self.now = Now::get();
        let since = self.query.since;
        let programs = (self.programs_since != Some(since) || matches!(since, Since::Minutes(_) | Since::Seconds(_))).then(BTreeMap::new);
        self.programs_since = Some(since);
        self.filter = Some(Filter { query: self.query.clone(), now: self.now, next: 0, view: Vec::new(), warnings: 0, errors: 0, programs, select });
        // A slice, then frames' turn, until done.
        self.filters += 1;
        cx.send(Msg::FilterOn(self.filters));
        self.tick(cx);
        cx.invalidate();
    }

    /// A sliding window of time ("Last 10 Minutes") is chosen again every
    /// five seconds while it's asked for (nothing ticks otherwise).
    fn tick(&mut self, cx: &mut Cx<Self>) {
        self.ticks += 1;
        self.ticking = matches!(self.query.since, Since::Minutes(_) | Since::Seconds(_));
        if self.ticking {
            cx.after(Duration::from_secs(5), Msg::Tick(self.ticks));
        }
    }

    /// Go through lines for the filter under way, for a slice; whether
    /// it's done.
    fn filter_on(&mut self, cx: &mut Cx<Self>) -> bool {
        let Some(f) = self.filter.as_mut() else { return true };
        let start = Instant::now();
        while f.next < self.lines.len() {
            let end = (f.next + 4096).min(self.lines.len());
            for (i, l) in self.lines[f.next..end].iter().enumerate() {
                if let Some(programs) = &mut f.programs
                    && f.query.in_time(l, &f.now)
                {
                    match programs.get_mut(&l.program) {
                        Some(n) => *n += 1,
                        None => {
                            programs.insert(l.program.clone(), 1);
                        }
                    }
                }
                if f.query.matches(l, &f.now) {
                    f.view.push(f.next + i);
                    match l.level {
                        Level::Warning => f.warnings += 1,
                        Level::Error => f.errors += 1,
                        _ => {}
                    }
                }
            }
            f.next = end;
            if start.elapsed() > FILTER_SLICE {
                return false;
            }
        }
        let f = self.filter.take().expect("a filter");
        (self.view, self.warnings, self.errors) = (f.view, f.warnings, f.errors);
        if let Some(programs) = f.programs {
            self.programs = programs;
            self.facets = None;
        }
        if let Some(line) = f.select {
            self.selected = Some(line);
        }
        if let Some(sel) = self.selected
            && self.view.binary_search(&sel).is_err()
        {
            self.selected = None;
        }
        // The rows were of the lines shown before.
        let row = self.selected.and_then(|s| self.view.binary_search(&s).ok());
        {
            let mut state = self.list.state_mut();
            state.selected = row.into_iter().collect();
            state.anchor = row;
            state.cursor = row;
        }
        // (The last row, where the list was following: once the rows it
        // has now are laid out.)
        match row {
            Some(r) => self.list.reveal(cx, r),
            None if self.at_end => self.list.scroll_to_end(cx),
            None => {}
        }
        self.show_detail(cx);
        cx.invalidate();
        true
    }

    fn query_changed(&mut self, cx: &mut Cx<Self>) {
        self.before_context = None;
        self.query = Query::from_text(&self.settings.search);
        self.refilter(None, cx);
        self.store();
    }

    /// The search's text set from elsewhere (a filter's menu, Show in
    /// Context, Back): the field shows it.
    fn set_search(&mut self, text: String, cx: &mut Cx<Self>) {
        self.settings.search = text.clone();
        self.search.update(cx, |s, cx| s.set_text(text, cx));
    }

    fn take(&mut self, new: Vec<Line>, more: Vec<(usize, String)>, cx: &mut Cx<Self>) {
        let following = self.list.at_end();
        let mut detail = false;
        for (index, text) in more {
            if let Some(l) = self.lines.get_mut(index) {
                l.message.push('\n');
                l.message.push_str(&text);
                detail |= self.selected == Some(index);
            }
        }
        for l in new {
            if self.query.in_time(&l, &self.now) {
                if !self.programs.contains_key(&l.program) {
                    self.facets = None;
                }
                *self.programs.entry(l.program.clone()).or_default() += 1;
            }
            let i = self.lines.len();
            self.lines.push(l);
            if self.query.matches(&self.lines[i], &self.now) {
                self.view.push(i);
                self.count(i);
            }
        }
        if detail {
            self.show_detail(cx);
        }
        self.at_end = following;
        if following && self.settings.live && !self.view.is_empty() {
            self.list.scroll_to_end(cx);
        }
        cx.invalidate();
    }

    /// The selected line, whole, in the pane under the list.
    fn show_detail(&mut self, cx: &mut Cx<Self>) {
        self.detail_clock = clock_key();
        let text = self
            .selected
            .and_then(|i| self.lines.get(i))
            .map(|l| {
                let pid = if l.pid != 0 { format!(" (process {})", l.pid) } else { String::new() };
                let when = model::display_time(l.time, None);
                format!("{when} · {}{pid} · {}\n\n{}", l.program, l.level.name(), l.message)
            })
            .unwrap_or_default();
        let p = theme::palette();
        let words = self.query.words.clone();
        self.detail.update(cx, |d, cx| {
            let runs = (!text.is_empty()).then(|| highlighted(&text, &d.font(), c(p.document_text), &p, &words));
            d.set_text(text, runs, cx);
        });
    }

    /// The list's selection changed.
    fn selection_changed(&mut self, cx: &mut Cx<Self>) {
        let line = self.list.state().single().and_then(|r| self.view.get(r).copied());
        self.selected = line;
        self.show_detail(cx);
        cx.invalidate();
    }

    /// The selected lines, as text.
    fn selected_text(&self) -> String {
        self.list
            .state()
            .selected
            .iter()
            .filter_map(|&r| self.view.get(r))
            .map(|&i| {
                let line = &self.lines[i];
                line_text(line, model::display_time(line.time, None))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Show every line from the selected one's time range, all programs
    /// and levels, around it.
    fn show_in_context(&mut self, cx: &mut Cx<Self>) {
        let Some(sel) = self.selected else { return };
        let saved = std::mem::take(&mut self.settings.search);
        self.set_search("program:all level:debug since:all".into(), cx);
        self.query = Query::from_text(&self.settings.search);
        self.before_context = Some(saved);
        self.refilter(Some(sel), cx);
    }

    fn back_from_context(&mut self, cx: &mut Cx<Self>) {
        if let Some(q) = self.before_context.take() {
            self.set_search(q, cx);
            self.query = Query::from_text(&self.settings.search);
            self.refilter(None, cx);
        }
    }

    /// Does menu command `command`; whether it is one of Log Viewer's
    /// ([`Command`]).
    fn do_command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        let Some(command) = Command::parse(command) else { return false };
        match command {
            Command::Copy => {
                let text = self.selected_text();
                if !text.is_empty() {
                    clipboard::write(ClipboardItem::new_string(text));
                }
            }
            Command::SelectAll => {
                let n = self.view.len();
                self.list.state_mut().select_all(n);
                cx.invalidate();
            }
            Command::Find => self.search.update(cx, |s, cx| s.focus(cx)),
            Command::Live => {
                self.settings.live = !self.settings.live;
                if self.settings.live {
                    self.at_end = true;
                    if !self.view.is_empty() {
                        self.list.scroll_to_end(cx);
                    }
                }
                self.store();
                cx.invalidate();
            }
            Command::Context => self.show_in_context(cx),
            Command::Back => self.back_from_context(cx),
            Command::OnlyProgram => {
                if let Some(sel) = self.selected {
                    let program = self.lines[sel].program.to_string();
                    let mut text = self.settings.search.clone();
                    search::set_filter(&mut text, model::KEYS, "program", &[&program]);
                    self.set_search(text, cx);
                    self.query_changed(cx);
                }
            }
            Command::End => {
                self.at_end = true;
                if !self.view.is_empty() {
                    self.list.scroll_to_end(cx);
                }
                cx.invalidate();
            }
            Command::Journal => self.read(None, cx),
            Command::OpenFile => {
                if olo_kit::raise(self.panel.as_ref()) {
                    return true;
                }
                let dir = self.source.as_ref().and_then(|p| p.parent()).map_or_else(|| std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from), PathBuf::from);
                let panel = FilePanel::open(dir).filters(vec![file_panel::Filter::new("Log Files").glob("*.log").glob("*.txt").glob("*.out"), file_panel::Filter::new("All Files").glob("*")], 0);
                // (The panel answers on its own looper: it tells this
                // window.)
                let to = cx.messenger();
                self.panel = Some(file_panel::show("Open Log File", panel, move |a| {
                    to.send(Msg::Opened(match a.result {
                        PanelResult::Chosen(path) => Some(path),
                        _ => None,
                    }));
                }));
            }
            Command::Close => {
                self.store();
                cx.close_window();
            }
            Command::Quit => {
                self.store();
                olo_kit::quit();
            }
            Command::File(path) => self.read(Some(path), cx),
        }
        true
    }

    /// The search's filters: Program (Olo's first, each with its lines in
    /// the query's time), Level and Time in the bar; `pid:` typed.
    fn facets(&mut self, cx: &mut Cx<Self>) -> Rc<Vec<Facet>> {
        use olo_kit::words::tr;
        let language = olo_kit::words::current().code;
        if let Some((made_in, f)) = &self.facets
            && *made_in == language
        {
            return f.clone();
        }
        let mut program = Facet::new("program", tr("Program")).any(tr("Olo Programs")).multiple().value("all", tr("All Programs"), None);
        let mut names: Vec<(&Arc<str>, &usize)> = self.programs.iter().collect();
        names.sort_by_key(|(n, _)| (!model::is_olo(n), n.to_lowercase()));
        for (name, n) in names {
            program = program.value(name.to_string(), name.to_string(), Some(*n));
        }
        // ("Level" and "Time" are English in every language: the catalogs' are a sound's
        // level and a clock's time.)
        let mut level = Facet::new("level", "Level").any(tr(LEVELS[1].1));
        for ((_, label), code) in LEVELS.iter().zip(LEVEL_CODES) {
            level = level.value(code, tr(label), None);
        }
        let mut time = Facet::new("since", "Time").any(tr("Since Startup"));
        for (since, label) in TIMES {
            time = time.value(since.code(), tr(label), None);
        }
        let facets = Rc::new(vec![program, level, time, Facet::new("pid", tr("Process")).typed_only()]);
        self.facets = Some((language, facets.clone()));
        let shown = facets.clone();
        self.search.update(cx, |s, cx| s.set_facets(shown, cx));
        facets
    }

    fn menus(&mut self) -> Vec<Menu> {
        // (Looked for again at most every two seconds.)
        if self.screen_logs.0.is_none_or(|t| t.elapsed().as_secs() >= 2) {
            self.screen_logs = (Some(Instant::now()), screen_logs());
        }
        let mut screens = Menu::new("Agent Screen Logs");
        for (name, path) in &self.screen_logs.1 {
            screens = screens.item(name.clone(), format!("file:{}", path.display())).checked(self.source.as_ref() == Some(path));
        }
        if self.screen_logs.1.is_empty() {
            screens = screens.item("No Agent Screens", "").enabled(false);
        }
        vec![
            Menu::new("File").app_items(None).item("Journal", "journal").checked(self.source.is_none()).item("Open Log File…", "open-file").key("o").submenu(screens).close_quit(),
            Menu::new("Edit").item("Copy", "copy").key("c").enabled(self.selected.is_some()).item("Select All", "select-all").key("a").separator().item("Find…", "find").key("f"),
            Menu::new("View")
                .item("Live", "live")
                .key("l")
                .checked(self.settings.live)
                .item("Go to End", "end")
                .key("e")
                .separator()
                .item("Show in Context", "context")
                .key("k")
                .enabled(self.selected.is_some())
                .item("Back", "back")
                .key("[")
                .enabled(self.before_context.is_some()),
        ]
    }

    /// What the bar under the list says: the counts, and how it's going.
    fn status(&self) -> String {
        let n = self.view.len();
        let mut status = format!("{n} {}", if n == 1 { "line" } else { "lines" });
        if self.warnings > 0 {
            status += &format!(", {} {}", self.warnings, if self.warnings == 1 { "warning" } else { "warnings" });
        }
        if self.errors > 0 {
            status += &format!(", {} {}", self.errors, if self.errors == 1 { "error" } else { "errors" });
        }
        if !self.loaded && self.failed.is_none() {
            status += if self.source.is_some() { " (reading…)" } else { " (reading the journal…)" };
        } else if self.filter.is_some() {
            status += " (finding…)";
        }
        if self.before_context.is_some() {
            status = olo_kit::tr!("All lines around the selected one. {}", status);
        }
        status
    }

    fn list_view(&mut self, cx: &mut Cx<Self>) -> Element {
        // The message as wide as the rest of the list allows: the last
        // column fills what the others leave, and the list scrolls
        // sideways only when the window is too narrow for 200 points of
        // it. (Not worked out from the window's width: a live resize then
        // lays the window out again without making it again.)
        // A live file can stay open past midnight without a filter change.
        let today = olo_kit::when::local_day(olo_kit::when::now());
        let format = clock_key();
        let columns = vec![Column::new("Time", 194.0), Column::new("Program", 132.0), Column::new("Level", 70.0), Column::new("Message", MESSAGE_LEAST)];
        let empty = match (self.loaded, &self.source) {
            (true, _) => "No lines match.",
            (false, None) => "Reading the journal…",
            (false, Some(_)) => "Reading…",
        };
        ColumnListView::new(cx, "logs-lines", &self.list, columns, self.view.len(), move |logs: &Logs, cell, g| {
            let Some((i, l)) = logs.view.get(cell.row).and_then(|&i| Some((i, logs.lines.get(i)?))) else { return };
            // (The program's name is shared already and the level's is
            // fixed: neither is copied for a cell.)
            let text: SharedString = match cell.column {
                0 => model::display_time(l.time, Some(today)).into(),
                1 => SharedString::new(l.program.clone()),
                2 => SharedString::new_static(l.level.name()),
                _ => message_text(l),
            };
            let p = theme::palette();
            match cell.column {
                2 => {
                    let color = match l.level {
                        _ if cell.selected => cell.text_color,
                        Level::Error => c(p.failure),
                        Level::Warning => c(p.warning),
                        _ => cell.text_color,
                    };
                    cell.text_with(g, text, style::ui_font(FontWeight::NORMAL), color);
                }
                3 if !cell.selected => {
                    let kinds = {
                        let mut kept = logs.spans.borrow_mut();
                        if kept.len() > SPANS_KEPT {
                            kept.clear();
                        }
                        kept.entry((i, l.message.len())).or_insert_with(|| highlight::spans(&text).into()).clone()
                    };
                    let runs = highlighted_as(&text, &kinds, &style::ui_font(FontWeight::NORMAL), cell.text_color, &p, &logs.query.words);
                    cell.text_runs(g, text, &runs);
                }
                _ => cell.text(g, text),
            }
        })
        .empty_text(empty)
        // A line is as it was read: drawn again only when what the search
        // marks in it, or the day it's counted from, changes (typing in
        // the search redraws only the lines it marks).
        .row_key(move |logs: &Logs, row| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            if let Some(&i) = logs.view.get(row)
                && let Some(l) = logs.lines.get(i)
            {
                let marked = search::found(l.first_line(), &logs.query.words);
                (i, l.time, l.pid, l.message.as_ptr() as usize, l.message.len(), today, format, marked).hash(&mut h);
            }
            h.finish()
        })
        .on_select(cx.msg_with(|_: &()| Msg::Selected))
        .on_context(cx.msg_with(|(row, at): &(usize, Point<Pixels>)| Msg::Context(*row, *at)))
        .into_element()
    }
}

/// The window's title for what it reads.
fn title_of(source: Option<&std::path::Path>) -> String {
    match source {
        Some(path) => format!("{} — {TITLE}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        None => TITLE.into(),
    }
}

/// One line of words in the panel's colour, cut to its width, said to
/// agents as a label.
fn said(text: String, centred: bool) -> Element {
    let look = style::key((&text, centred));
    canvas(move |g, b| {
        let p = theme::palette();
        let (x, align) = if centred { (b.center().x, style::Align::Center) } else { (b.left(), style::Align::Left) };
        style::label_fit(g, x, b.center().y, align, text.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), c(p.panel_text), b.size.width);
        agent::record(g, agent::Node::label(text.clone(), b));
    })
    .paint_key(look)
}

impl View for Logs {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Read(generation, update) => {
                if generation != self.generation.load(Ordering::SeqCst) {
                    return;
                }
                match update {
                    Update::Lines { new, more } => self.take(new, more, cx),
                    Update::Loaded => {
                        self.loaded = true;
                        self.at_end = true;
                        if !self.view.is_empty() {
                            self.list.scroll_to_end(cx);
                        }
                        cx.invalidate();
                    }
                    Update::Failed(why) => {
                        self.failed = Some(why);
                        cx.invalidate();
                    }
                }
            }
            // A slice, then everything else's turn (the looper's queue),
            // until done.
            Msg::FilterOn(n) => {
                if n == self.filters && !self.filter_on(cx) {
                    cx.send(Msg::FilterOn(n));
                }
            }
            Msg::Tick(n) => {
                if n != self.ticks || !self.ticking {
                    return;
                }
                if self.filter.is_none() {
                    self.refilter(None, cx);
                } else {
                    self.tick(cx);
                }
            }
            Msg::Searched => {
                self.settings.search = self.search.read(cx).text(cx).to_owned();
                self.query_changed(cx);
            }
            Msg::Selected => self.selection_changed(cx),
            Msg::Context(row, at) => {
                if !self.list.state().selected.contains(&row) {
                    self.list.state_mut().select(row);
                }
                self.selection_changed(cx);
                let program = self.view.get(row).map(|&i| self.lines[i].program.to_string()).unwrap_or_default();
                let menu = Menu::new("").item("Copy", "copy").item("Show in Context", "context").item(olo_kit::tr!("Show Only {}", program), "only-program");
                let chose = cx.msg_with(|command: &str| Msg::Command(command.to_owned()));
                menu::context_menu(cx, menu, at, chose);
            }
            Msg::Command(command) => {
                self.do_command(&command, cx);
            }
            Msg::Opened(path) => {
                self.panel = None;
                if let Some(path) = path {
                    self.read(Some(path), cx);
                }
            }
            Msg::Launch(query, file) => {
                // A log file to read (from Tracker, or `olo-logs FILE`).
                if let Some(path) = file {
                    self.read(Some(path), cx);
                }
                // A search to show (Olo Doctor's "Viewer crashed").
                if let Some(q) = query {
                    self.set_search(q, cx);
                    self.query_changed(cx);
                }
                cx.activate_window();
            }
        }
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        self.do_command(command, cx)
    }

    /// Its settings kept as it ends, by hand or for an upgrade.
    fn window_closing(&mut self, _: &mut Cx<Self>) {
        self.store();
    }

    fn save_state(&mut self, _: &mut Cx<Self>) -> Option<String> {
        self.store();
        Some(String::new())
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        if self.detail_clock != clock_key() {
            self.show_detail(cx);
        }
        let bar = MenuBar::of(self, cx, |v, _| v.menus());

        // The search and the filters' menus: in one row when there's
        // room, else the menus under the search (the kit's search header).
        let facets = self.facets(cx);
        // (The width it was laid out at: the window's only until it was.)
        let width = search::header_width(cx, "logs").unwrap_or_else(|| f32::from(cx.viewport_size().width) - 2.0 * m::WINDOW_INSET);
        let controls = search::header(cx, &self.search, "logs", facets, width).min_field(260.0).indent(search::list_indent(cx));

        let list = match &self.failed {
            Some(why) => div().flex_1().min_h_0().child(said(why.clone(), true).size_full()),
            None => {
                let list = self.list_view(cx);
                div().flex_1().min_h_0().child(list)
            }
        };

        // The counts, and Live; Back after Show in Context.
        let mut foot = div().flex().flex_row().items_center().gap(px(m::SPACING)).h(px(m::CONTROL_HEIGHT));
        if self.before_context.is_some() {
            foot = foot.child(div().w(px(80.0)).child(Button::new("Back").on_click(cx.msg_with(|_: &ClickEvent| Msg::Command("back".into())))));
        }
        foot = foot.child(said(self.status(), false).flex_1().h_full());
        // (At least 64 points, as wide as its words: Spanish's "En
        // directo" ran within 11 points of the window's edge.)
        foot = foot.child(div().min_w(px(64.0)).flex().justify_center().child(CheckBox::new("Live", self.settings.live).on_toggle(cx.msg_with(|_: &bool| Msg::Command("live".into())))));

        let detail = (f32::from(cx.viewport_size().height) >= DETAIL_ROOM).then(|| div().h(px(DETAIL)).child(&self.detail));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(div().flex_1().min_h_0().p(px(m::WINDOW_INSET)).flex().flex_col().gap(px(m::SPACING)).child(controls).child(list).children(detail).child(foot))
    }
}

/// `--print`: the query's lines on standard output, for agents and scripts.
/// The window's arguments: `--query TEXT` (the search to show) and a
/// log file to read.
fn window_args(args: &[String]) -> (Option<String>, Option<String>) {
    let (mut query, mut file) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--query" => query = it.next().cloned(),
            a if !a.starts_with('-') && file.is_none() => file = Some(a.to_owned()),
            _ => {}
        }
    }
    (query, file)
}

fn print(args: &[String]) -> i32 {
    // The flags say it as filters, and --query as typed in the search.
    let mut text = String::new();
    let (mut json, mut follow) = (false, false);
    let mut file: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().unwrap_or_default();
        match a.as_str() {
            "--print" => {}
            "--json" => json = true,
            "--follow" => follow = true,
            "--file" => file = Some(PathBuf::from(value())),
            "--all-programs" => search::set_filter(&mut text, model::KEYS, "program", &["all"]),
            "--since" => match Since::parse(&value()) {
                Some(s) => search::set_filter(&mut text, model::KEYS, "since", &[&s.code()]),
                None => return usage(),
            },
            "--level" => match Level::parse(&value()) {
                Some(l) => search::set_filter(&mut text, model::KEYS, "level", &[LEVEL_CODES[LEVELS.iter().position(|(x, _)| *x == l).unwrap_or(1)]]),
                None => return usage(),
            },
            "--program" => search::set_filter(&mut text, model::KEYS, "program", &[&value()]),
            "--find" => text = format!("{text} {}", search::quote(&value())),
            "--query" => text = format!("{text} {}", value()),
            _ => return usage(),
        }
    }
    let now = Now::get();
    let q = Query::from_text(&text);
    // (Nothing from before what is asked for is read: `--since 10m` of a
    // journal of gigabytes read all of it first, a minute before a line.)
    let from = q.since.from(&now);
    let mut printer = Printer { out: std::io::stdout().lock(), query: q, now, json, follow, lines: Vec::new(), gone: 0, loaded: false };
    let mut status = 0;
    let mut on = |u: Update| match u {
        Update::Failed(why) => {
            eprintln!("olo-logs: {why}");
            status = 1;
            false
        }
        u => printer.take(u),
    };
    match &file {
        Some(path) => reader::run_file(path, follow, &mut on),
        None => reader::run(follow, from, &mut on),
    }
    status
}

/// `--print`'s lines, written as they can be: a line's continuations come
/// after it, so a line is written once nothing more can be added to it.
/// Read once (no `--follow`), that is when all is read, and every line is
/// whole. Followed, lines go out as they are read, the newest held back
/// until a look finds nothing more: what is there already isn't kept
/// waiting for the whole journal to be read (a script that followed saw
/// nothing for a minute, BUG-13), and what has gone out is let go of (a
/// follower's memory doesn't grow with the journal).
struct Printer<W: std::io::Write> {
    out: W,
    query: Query,
    now: Now,
    json: bool,
    follow: bool,
    /// The lines not written yet; the journal's first `gone` have been.
    lines: Vec<Line>,
    gone: usize,
    loaded: bool,
}

impl<W: std::io::Write> Printer<W> {
    /// False once nothing reads what is written (or the journal failed).
    fn take(&mut self, update: Update) -> bool {
        match update {
            Update::Lines { new, more } => {
                let idle = new.is_empty() && more.is_empty();
                for (i, text) in more {
                    if let Some(l) = i.checked_sub(self.gone).and_then(|i| self.lines.get_mut(i)) {
                        l.message.push('\n');
                        l.message.push_str(&text);
                    }
                }
                self.lines.extend(new);
                if !self.follow && !self.loaded {
                    return true;
                }
                let held = usize::from(!idle);
                self.write(self.lines.len().saturating_sub(held))
            }
            Update::Loaded => {
                self.loaded = true;
                // (Followed, the newest waits for the next look, as ever.)
                let held = usize::from(self.follow && !self.lines.is_empty());
                self.write(self.lines.len() - held)
            }
            Update::Failed(_) => false,
        }
    }

    /// Writes the first `count` lines it holds (those the query lets
    /// through) and lets go of them.
    fn write(&mut self, count: usize) -> bool {
        for l in self.lines.drain(..count) {
            if !self.query.matches(&l, &self.now) {
                continue;
            }
            let text = if self.json {
                serde_json::json!({ "time": iso_time(l.time), "program": &*l.program, "pid": l.pid, "level": l.level, "message": l.message }).to_string()
            } else {
                line_text(&l, model::format_time(l.time, self.now.midnight))
            };
            if writeln!(self.out, "{text}").is_err() {
                return false;
            }
        }
        self.gone += count;
        self.out.flush().is_ok()
    }
}

fn usage() -> i32 {
    eprintln!(
        "usage: olo-logs --print [--query TEXT] [--since 30s|10m|2h|1d|today|boot|all] [--level debug|info|warning|error]\n                    [--program NAME | --all-programs] [--find TEXT] [--json] [--follow] [--file LOG]\n       olo-logs [--query TEXT] [LOG]   (the journal, or a log file such as an Agent Screen's)\n  TEXT as in the search: words, \"phrases\", -word, program:a,b (or all), -program:x, level:, since:, pid:"
    );
    2
}

/// `micros` as UTC, ISO 8601 with milliseconds.
fn iso_time(micros: u64) -> String {
    let t = (micros / 1_000_000) as libc::time_t;
    // SAFETY: gmtime_r writes into the zeroed tm we own.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&t, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, (micros / 1000) % 1000)
}

fn main() {
    olo_crash::install();
    // A session or install from before the rename (Tabula) carries on.
    olo_xdg::legacy::adopt();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--print") {
        std::process::exit(print(&args));
    }
    if instance::forward(APP_ID, &args) {
        return;
    }
    olo_kit::run(APP_ID, move |app| {
        instance::listen(APP_ID, olo_kit::proxy());
        let mut settings: Settings = olo_kit::store::load(&settings_path()).unwrap_or_default();
        // From before the search was one text.
        if let Some(old) = settings.query.take() {
            settings.search = old.text();
        }
        // A search's words are for now; its filters stay.
        settings.search = search::filters_only(&settings.search, model::KEYS);
        let (query, file) = window_args(&args);
        if let Some(q) = query {
            settings.search = q;
        }
        // A log file named on the command line, else the journal.
        let source = file.map(PathBuf::from).map(|p| std::fs::canonicalize(&p).unwrap_or(p));
        let title = title_of(source.as_deref());
        let window = olo_kit::open_window(WindowOptions::new(title, 820.0, 520.0).min_size(MIN_WIDTH, MIN_HEIGHT).keep_size("main"), move |cx| Logs::new(settings, source, cx));
        // Launched again: the window comes forward, with the search and
        // the log asked for.
        olo_kit::message_handler(app, move |message, _| {
            if let Ok(launch) = message.downcast::<Launch>() {
                let (query, file) = window_args(&launch.args);
                let file = file.map(|a| launch.cwd.as_ref().map_or_else(|| PathBuf::from(&a), |c| c.join(&a)));
                window.messenger().send(Msg::Launch(query, file));
            }
        });
    });
}

#[cfg(test)]
#[path = "../../../tools/dev/test_language.rs"]
mod test_language;

#[cfg(test)]
mod tests {
    #[test]
    fn local_panels_print_keeps_the_same_bytes_after_a_language_change() {
        use super::{Level, Line, Now, Printer, Query};
        crate::test_language::in_language("en", || {
            let report = |json| {
                let line = Line { time: 1_794_669_660_007_000, program: "olo-tracker".into(), pid: 7, level: Level::Warning, message: "Amber".into(), olo: true, boot: [0; 16] };
                let now = Now { time: 1_794_710_000_000_000, midnight: 1_794_700_800_000_000, boot: None };
                let mut printer = Printer { out: Vec::new(), query: Query::from_text("since:all"), now, json, follow: false, lines: vec![line], gone: 0, loaded: false };
                assert!(printer.write(1));
                printer.out
            };
            let (plain, json) = (report(false), report(true));
            assert_eq!(plain, b"Nov 14 15:21:00.007 olo-tracker[7] Warning: Amber\n");
            olo_kit::words::set("ja");
            olo_kit::clock::set_twenty_four_hour(true);
            assert_eq!(report(false), plain);
            assert_eq!(report(true), json);
        });
    }

    #[test]
    fn local_panels_logs_keep_milliseconds_on_short_and_long_days() {
        crate::test_language::in_zone("de", "America/New_York", || {
            // New York, March 8 and November 1, 2026. The last minute
            // before midnight belongs to today even on a 25-hour day.
            let stamp = |then: u64, now: u64| super::model::display_time(then * 1_000_000u64 + 7_000u64, Some(olo_kit::when::local_day(now as i64)));
            olo_kit::clock::set_twenty_four_hour(false);
            assert_eq!(stamp(1_793_595_540, 1_793_505_600), "11:59:00.007 PM");
            assert_eq!(stamp(1_773_030_600, 1_772_946_000), "9. März, 12:30:00.007 AM");
            olo_kit::words::set("ja");
            assert_eq!(stamp(1_793_595_540, 1_793_595_600), "11月1日 午後11:59:00.007");
            olo_kit::clock::set_twenty_four_hour(true);
            assert_eq!(stamp(1_793_595_540, 1_793_595_600), "11月1日 23:59:00.007");
            assert_eq!(super::model::display_time(1_793_595_540_007_000, None), "2026年11月1日 23:59:00.007");
        });
    }

    /// `--print --follow`, as a script reads it from a pipe: what the
    /// journal held goes out as it is read, before the whole journal has
    /// been (it waited for all of it); the newest line waits for a look
    /// that finds nothing more, and has what continued it; `--since 10s` is
    /// a time. Read once, nothing goes out until all is read, each line
    /// whole. (BUG-13.)
    #[test]
    fn followed_lines_go_out_as_they_are_read() {
        use super::{Level, Line, Now, Printer, Query, Since, Update};
        let line = |time: u64, message: &str| Line { time, program: "olo-app-server".into(), pid: 7, level: Level::Warning, message: message.to_owned(), olo: true, boot: [0; 16] };
        let now = Now { time: 100_000_000, midnight: 0, boot: None };
        let printer = |follow: bool| Printer { out: Vec::new(), query: Query::from_text("since:10s level:warning"), now, json: false, follow, lines: Vec::new(), gone: 0, loaded: false };
        let written = |p: &Printer<Vec<u8>>| String::from_utf8(p.out.clone()).unwrap().lines().map(|l| l.rsplit("Warning: ").next().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(Since::parse("10s"), Some(Since::Seconds(10)));

        let mut p = printer(true);
        // (The journal as it loads: one from before the ten seconds, two within.)
        assert!(p.take(Update::Lines { new: vec![line(80_000_000, "long ago"), line(95_000_000, "a frame dropped"), line(96_000_000, "a second")], more: Vec::new() }));
        assert_eq!(written(&p), ["a frame dropped"], "out before all is read, the newest held");
        assert!(p.take(Update::Loaded));
        assert_eq!(written(&p), ["a frame dropped"]);
        // (More of the newest line, then a look that finds nothing.)
        assert!(p.take(Update::Lines { new: Vec::new(), more: vec![(2, "    at render.rs:12".into())] }));
        assert!(p.take(Update::Lines { new: Vec::new(), more: Vec::new() }));
        assert_eq!(written(&p), ["a frame dropped", "a second", "    at render.rs:12"]);
        // (One written while it follows: out at the next quiet look.)
        assert!(p.take(Update::Lines { new: vec![line(101_000_000, "a third")], more: Vec::new() }));
        assert!(p.take(Update::Lines { new: Vec::new(), more: Vec::new() }));
        assert_eq!(written(&p).last().map(String::as_str), Some("a third"));
        assert!(p.lines.is_empty(), "what has gone out isn't kept");

        let mut once = printer(false);
        assert!(once.take(Update::Lines { new: vec![line(95_000_000, "a frame dropped")], more: Vec::new() }));
        assert!(once.take(Update::Lines { new: vec![line(96_000_000, "a second")], more: vec![(0, "    at render.rs:12".into())] }));
        assert_eq!(written(&once), Vec::<String>::new(), "read once: nothing until all is read");
        assert!(once.take(Update::Loaded));
        assert_eq!(written(&once), ["a frame dropped", "    at render.rs:12", "a second"]);
    }

    #[test]
    #[ignore = "reads this machine's journal"]
    fn every_real_line_highlights() {
        let mut n = 0;
        super::reader::run(false, None, &mut |u| {
            if let super::Update::Lines { new, more } = u {
                for l in &new {
                    let s = super::highlight::spans(&l.message);
                    assert_eq!(s.last().map_or(0, |(r, _)| r.end), l.message.len());
                    n += 1;
                }
                for (_, t) in &more {
                    super::highlight::spans(t);
                }
            }
            true
        });
        assert!(n > 0);
    }

    #[test]
    fn iso_times() {
        assert_eq!(super::iso_time(1_793_085_657_797_247), "2026-10-27T07:20:57.797Z");
    }

    /// Its commands are taken; a menu's label, an unknown command or an
    /// empty one isn't, so `invoke` looks a label up and refuses the
    /// rest rather than saying it did them.
    #[test]
    fn only_its_commands_are_taken() {
        use super::Command;
        for c in ["copy", "select-all", "find", "live", "context", "back", "only-program", "end", "journal", "open-file", "close", "quit"] {
            assert!(Command::parse(c).is_some(), "{c}");
        }
        assert_eq!(Command::parse("file:/var/tmp/screens/qa.log"), Some(Command::File("/var/tmp/screens/qa.log".into())));
        for c in ["Live", "qa-no-such-menu", "", "file:", "about"] {
            assert_eq!(Command::parse(c), None, "{c:?}");
        }
    }

    /// A log file is read whole, then followed as it grows.
    #[test]
    fn reads_and_follows_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-olo-chrome.log");
        std::fs::write(&path, "2026-10-30T10:00:00Z  INFO olo: one\npanicked at src/main.rs:3\n    a backtrace line\n").unwrap();
        let mut lines: Vec<super::Line> = Vec::new();
        let mut appended = false;
        super::reader::run_file(&path, true, &mut |u| match u {
            super::Update::Lines { new, more } => {
                for (i, t) in more {
                    lines[i].message.push('\n');
                    lines[i].message.push_str(&t);
                }
                lines.extend(new);
                // Stop once the appended line has come.
                lines.len() < 3
            }
            super::Update::Loaded => {
                assert_eq!(lines.len(), 2);
                assert!(lines[1].message.ends_with("a backtrace line"));
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
                f.write_all(b"two\n").unwrap();
                appended = true;
                true
            }
            super::Update::Failed(why) => panic!("{why}"),
        });
        assert!(appended);
        assert_eq!(&*lines[0].program, "agent-olo-chrome");
        assert_eq!((lines[1].level, lines[2].message.as_str()), (super::Level::Error, "two"));
    }

    /// The bar's filters read in the person's language: Program's name and what it says
    /// with nothing chosen, and what the level and the time say (Fault: every filter in the
    /// bar was English in every language, the bar's Live and the list around it German.)
    /// Run alone, in a process of its own, in German, on a log of its own, with a folder of
    /// its own for the settings Logs keeps.
    #[test]
    fn the_bar_reads_in_german() {
        use std::time::{Duration, Instant};
        const CASE: &str = "OLO_LOGS_TEST_BAR_IN_GERMAN";
        let Some(dir) = std::env::var_os(CASE).map(std::path::PathBuf::from) else {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("olo-pool.log"), "2026-12-09T10:00:00Z  INFO olo: ready\n2026-12-09T10:00:01Z  WARN olo: an account paused\n").unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::the_bar_reads_in_german", "--nocapture", "--test-threads", "1"])
                .env(CASE, dir.path())
                .env("OLO_LANGUAGE", "de")
                .env("XDG_CONFIG_HOME", dir.path().join("config"))
                .output()
                .unwrap();
            let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(out.status.success() && said.contains("1 passed"), "in German: {said}");
            return;
        };
        let _lint = olo_kit::lint::Lint::new();
        assert_eq!(olo_kit::words::tr("Program"), "Programm", "not in German: no German catalog in Olo's data?");
        let log = dir.join("olo-pool.log");
        let window = olo_kit::open_window(super::WindowOptions::new("Logs", 1100.0, 520.0), move |cx| super::Logs::new(super::Settings::default(), Some(log), cx));
        // (The bar as an agent reads it: each filter's name, and what it says.)
        let until = Instant::now() + Duration::from_secs(20);
        let bar = loop {
            let bar: Vec<(String, String)> = olo_kit::lint::nodes(&window).into_iter().filter(|n| n.role == "ComboBox").map(|n| (n.name.unwrap_or_default(), n.value.unwrap_or_default())).collect();
            if bar.len() >= 3 || Instant::now() > until {
                break bar;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        for (name, says) in [("Programm", "Programm: Olo-Programme"), ("Level", "Level: Info und höher"), ("Time", "Time: Seit dem Start")] {
            assert!(bar.iter().any(|(n, v)| n == name && v == says), "“{says}” isn't in the bar: {bar:?}");
        }
    }
}
