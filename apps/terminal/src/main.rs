//! Terminal: a shell in a window, BeOS style (one process, any number of
//! windows), on alacritty's terminal emulator. Drawn with olo-kit (ui.rs, view.rs),
//! with the look's own light and dark colour schemes and BeOS's
//! (colors.rs), one for each appearance. A window can hold
//! several shells as tabs, and be a named, coloured group of them that
//! can be saved and opened again (groups.rs). Tabs running a coding agent
//! show what it's doing, and say when it needs you (agent.rs).
//!
//! The shells run in olo-termd (termd.rs), so they outlive Terminal:
//! quit it, or have it crash or upgrade, and the next Terminal opens a
//! window on each shell as it was, scrollback and all.

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

mod agent;
mod agent_context;
mod agent_title;
mod client;
mod colors;
mod daemon;
mod find;
mod git;
mod graphics;
mod groups;
mod io;
mod links;
mod repos;
mod said;
mod session;
mod sudo;
mod sudo_wire;
mod title_service;
mod titles;
mod ui;
mod undo;
mod view;
#[allow(dead_code)]
mod wire;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use alacritty_terminal::grid::Dimensions;
use olo_kit::{FontWeight, Menu, menu, style, widgets};
use olo_kit_base::{
    instance::{self, Launch},
    metrics as m,
    notify::{Note, NoteEvent, NoteId, NoteKind, Notifier},
};
use olo_theme::{Palette, ThemeMode, looks};

use agent::{Agent, State};
use colors::Scheme;
use groups::Group;
use olo_protocol::notifications::Waits;
use session::{Message, Session, Size, Start, TermEvent};
use ui::{Cx, FieldSpec, Timer, WindowId, WindowOptions, terminal};
use view::{Metrics, Mouse};

pub(crate) const APP_ID: &str = "olo.terminal";
/// BeOS Terminal opened at 80×25; wider is more useful on today's screens.
const DEFAULT_SIZE: (usize, usize) = (120, 25);
/// The sizes Bigger and Smaller step through, and the one the text comes
/// at: its pane's own (Preferences ▸ Terminal ▸ Appearance).
pub const TEXT_SIZES: [f32; 9] = olo_protocol::TERMINAL_TEXT_SIZES;
const DEFAULT_TEXT_SIZE: f32 = olo_protocol::TERMINAL_TEXT_SIZE;
/// How long after the look was last changed from Terminal itself (the
/// View menu's Bigger and Smaller, a strip's menu, Undo) it is written
/// to the desktop's settings: what those say from before that write isn't
/// taken for a change of it (`Terminal::keep_look`, `follow_look`).
const LOOK_SETTLES: std::time::Duration = std::time::Duration::from_millis(300);
/// The tab strip, shown once a window has more than one tab.
const STRIP: f32 = widgets::STRIP_HEIGHT;
/// A group's menu (its chip's, in the strip, and its row's divider in
/// Tile All Tabs).
/// Move Group to Window ▸ for group `g` (none: greyed), to `others`
/// (`Terminal::other_windows`).
pub(crate) fn group_to_window_menu(g: Option<usize>, others: Vec<(String, u64)>) -> Menu {
    match g {
        Some(g) => Menu::move_to_window("Move Group to Window", others.into_iter().map(|(title, target)| (title, format!("group-to:{g}:{target}")))),
        None => Menu::new("Move Group to Window").item("No Group", "none").enabled(false),
    }
}

pub(crate) fn group_menu(g: usize, t: &TermWin, to_window: Menu) -> Menu {
    Menu::new("")
        .item("Rename Group…", format!("group-rename:{g}"))
        .item("New Tab in Group", format!("group-new-tab:{g}"))
        .separator()
        .item("Save Group", format!("group-save:{g}"))
        .item("Move Group to New Window", format!("group-window:{g}"))
        .enabled(t.tabs.iter().any(|x| x.group != Some(g)))
        .submenu(to_window)
        .separator()
        .item("Ungroup", format!("group-ungroup:{g}"))
        .item("Close Group", format!("group-close:{g}"))
        .separator()
        .item("Tile All Tabs", "tile-tabs")
        .checked(t.tiled)
}

/// Show `t`'s title on its window, and its folder, if it changed.
fn retitle(cx: &mut Cx, win: WindowId, t: &mut TermWin) {
    if let Some(title) = t.retitle() {
        cx.set_title(win, title);
        // Shells retitle at each prompt, so after a `cd` too.
        cx.set_path(win, tab_folder(t.tab()));
    }
}

/// The most of a selection a question asked from a tab carries.
const ABOUT_SELECTION: usize = 4000;

impl Terminal {
    /// What a question asked from window `win` carries (the palette's
    /// /ask; `olo_kit::agent::about_from`): that it's a terminal, the
    /// showing tab's shell and folder, what's running in it, and what's
    /// selected there, if anything (what's merely on screen stays here:
    /// it may hold what the person wouldn't think to be sending).
    pub(crate) fn about(&self, win: WindowId) -> Option<String> {
        let Some(Win::Term(t)) = self.windows.get(&win) else { return None };
        let tab = t.tab();
        let shared = &tab.session.shared;
        let comm = |pid: libc::pid_t| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let selected = tab.session.term.lock().selection_to_string().filter(|s| !s.trim().is_empty());
        Some(about_text(shared.shell().and_then(comm).as_deref(), tab_folder(tab).as_deref(), tab.session.foreground().as_deref(), selected.as_deref()))
    }
}

/// [`Terminal::about`]'s words.
fn about_text(shell: Option<&str>, folder: Option<&std::path::Path>, running: Option<&str>, selected: Option<&str>) -> String {
    let mut lines = vec!["Asked from Olo's Terminal: a command in the answer will be run in this tab, so write it for this shell and folder.".to_owned()];
    if let Some(shell) = shell {
        lines.push(format!("Shell: {shell}"));
    }
    if let Some(folder) = folder {
        lines.push(format!("Working directory: {}", folder.display()));
    }
    if let Some(running) = running {
        lines.push(format!("Running in the tab now (not the shell's prompt): {running}"));
    }
    if let Some(selected) = selected {
        let cut = selected.char_indices().nth(ABOUT_SELECTION).map_or(selected, |(at, _)| &selected[..at]);
        lines.push(format!("Selected in the terminal{}:\n{cut}", if cut.len() < selected.len() { " (its start)" } else { "" }));
    }
    lines.join("\n")
}

/// The folder a tab works in: its foreground program's, else its shell's.
fn tab_folder(tab: &Tab) -> Option<PathBuf> {
    tab.session.foreground_cwd()
}

/// The tab's folder (what its program, else its shell, is in, as its
/// title shows) in Tracker.
fn open_in_tracker(tab: &Tab) {
    if let Some(folder) = tab_folder(tab)
        && let Err(e) = olo_kit_base::tracker::open(&folder)
    {
        tracing::warn!("couldn't open {} in Tracker: {e}", folder.display());
    }
}

/// Which of the two schemes (`Settings::light_colors`, `dark_colors`)
/// Terminal draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
enum SchemeChoice {
    /// Follow the desktop's light/dark appearance.
    #[default]
    Auto,
    /// Always the light-mode one.
    Light,
    /// Always the dark-mode one.
    Dark,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Settings {
    text_size: f32,
    #[serde(default)]
    font_family: String,
    #[serde(default)]
    font_weight: olo_protocol::TermFontWeight,
    #[serde(default)]
    font_style: String,
    scheme: SchemeChoice,
    cols: usize,
    rows: usize,
    /// The colours in light mode, and in dark mode: a terminal's id
    /// (`looks::terminal`), or none for the look's own. Choosing another
    /// look in Preferences puts both back to its own.
    #[serde(default)]
    light_colors: Option<String>,
    #[serde(default)]
    dark_colors: Option<String>,
    /// The look (its theme, and what tells the person's changes to its
    /// colours: `Palette::custom`) they last followed.
    #[serde(default)]
    look: Option<(String, String)>,
    /// Tabs down the left side rather than along the top, and how wide
    /// that strip is.
    #[serde(default)]
    side_tabs: bool,
    #[serde(default = "side_width")]
    side_width: f32,
    /// sudo typed at a shell asks for its password in a window too (a
    /// command with no terminal, as an agent's, always does).
    #[serde(default = "yes")]
    sudo_window: bool,
    /// The look (the text's size, the colours, where the tabs are) and
    /// the sudo window were carried into the desktop's settings, once
    /// (Preferences ▸ Terminal, the one place for them): this file's
    /// copy of them follows those since, so Terminal starts with them.
    #[serde(default)]
    carried_look: bool,
}

fn yes() -> bool {
    true
}

fn side_width() -> f32 {
    widgets::STRIP_SIDE_WIDTH
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            text_size: DEFAULT_TEXT_SIZE,
            font_family: String::new(),
            font_weight: olo_protocol::TermFontWeight::Normal,
            font_style: String::new(),
            scheme: SchemeChoice::Auto,
            cols: DEFAULT_SIZE.0,
            rows: DEFAULT_SIZE.1,
            light_colors: None,
            dark_colors: None,
            look: None,
            side_tabs: false,
            side_width: side_width(),
            sudo_window: true,
            carried_look: false,
        }
    }
}

fn settings_path() -> PathBuf {
    olo_xdg::config_dir().join("terminal.json")
}

impl Settings {
    fn load() -> Settings {
        std::fs::read_to_string(settings_path()).ok().map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    fn parse(text: &str) -> Settings {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return Settings::default() };
        // From before there was a choice for each appearance, Light and
        // Dark were Olo Light and Olo Dark (now BeOS's), always: still so.
        let before = value.get("light_colors").is_none() && value.get("dark_colors").is_none();
        let mut s: Settings = serde_json::from_value(value).unwrap_or_default();
        if before {
            match s.scheme {
                SchemeChoice::Light => s.light_colors = Some("beos-light".into()),
                SchemeChoice::Dark => s.dark_colors = Some("beos-dark".into()),
                SchemeChoice::Auto => {}
            }
        }
        for c in [&mut s.light_colors, &mut s.dark_colors] {
            if let Some(id) = c.as_mut()
                && let Some(mode) = id.strip_prefix("olo-")
            {
                *id = format!("beos-{mode}");
            }
        }
        s
    }

    fn save(&self) {
        // Off the UI thread: the disk can be slow.
        olo_kit::store::save(settings_path(), self);
    }
}

/// One shell, in a tab of a window.
pub(crate) struct Tab {
    session: Session,
    mouse: Mouse,
    /// What drawing its screen keeps between frames.
    pane: Arc<Mutex<view::Pane>>,
    /// What its tab says: the name the person gave it, else its agent's
    /// title, the program's own, or what's running.
    title: String,
    /// The name the person gave it (its menu's Rename Tab…), over every
    /// title a program or an agent sets; None: those.
    own_title: Option<String>,
    /// A visual bell: when it rang.
    bell: Option<Instant>,
    /// The bell rang while another tab was showing.
    rang: bool,
    /// The coding agent running in it, and what it's doing.
    agent: Option<(Agent, State)>,
    /// What its agent says it's working on (agent_title.rs): its title,
    /// ahead of the program's own, until the agent leaves.
    agent_title: Option<String>,
    /// A title back from before Terminal restarted: kept if its agent is
    /// seen by then, else let go.
    agent_title_until: Option<Instant>,
    /// Its agent stopped (done, or asking) while no one was looking.
    attention: bool,
    /// For what, and since when: its agent and how it stood then (what
    /// Terminal says waits in it, `say_waiting`).
    attention_for: Option<(Agent, State, Instant)>,
    /// When it was looked at after it wanted attention: its tab's red dot
    /// fades from then (`strip::dot_fade`).
    attention_seen: Option<Instant>,
    /// The git repository its folder is in (repos.rs).
    repo: Option<git::Repo>,
    /// The group it's in (into its window's `groups`).
    group: Option<usize>,
    /// The person grouped it (Add to Group, dragged into a group, a New
    /// Group of it, ⌘T in a group) or took it out of one: where it is is
    /// theirs, and repositories don't move it (repos.rs).
    own_grouping: bool,
    /// Left out of Tile All Tabs (its menu's Hide When Tiled), its tab
    /// faded in the strip.
    hidden_tiled: bool,
    /// Keep It Going (its menu): its agent told "please continue" when it
    /// has stopped.
    keep_going: Option<KeepGoing>,
    /// What Keep It Going says to this tab's agent, the person's own (its
    /// menu's Keep It Going ▸ Custom Message…), over Preferences' for
    /// every tab; None: Preferences'. Kept whether Keep It Going is on.
    keep_going_own: Option<String>,
    /// Auto Approve (its menu): its agent's "Do you want to proceed?"
    /// answered Yes after a while.
    pub(crate) auto_approve: Option<AutoApprove>,
}

/// Auto Approve (Ben, 2026-11-09: "like the keep going option add one
/// that is "Auto Approve" and when a "Do you want to proceed?" question
/// like this comes up have it auto approve / select yes after 30s"): a
/// coding agent's question asking leave to go on (`agent::approvable`:
/// "1. Yes" chosen) answered Yes `AUTO_APPROVE_AFTER` after it shows,
/// unless the person types in the tab meanwhile (then it's theirs) or
/// presses Stop. The pane shows it counting down. Turned on by the
/// person: asked for through the commands socket (`olo_kit::agent::
/// invoking`: an agent, the palette), it asks them first, so an agent
/// can't answer its own questions.
pub(crate) struct AutoApprove {
    /// The question it will answer.
    pub(crate) pending: Option<Pending>,
    /// How many it has answered.
    pub(crate) approved: u32,
    /// The question the person stopped before Terminal restarted (its
    /// key, at least 1): still theirs when it's seen again.
    theirs: Option<u64>,
}

impl AutoApprove {
    /// As kept: 0, or the key of the question the person stopped.
    fn saved(&self) -> u64 {
        match &self.pending {
            Some(p) if p.stopped => p.key.max(1),
            Some(_) => 0,
            None => self.theirs.unwrap_or(0),
        }
    }
}

pub(crate) struct Pending {
    /// Which question (`agent::Ask::key`).
    key: u64,
    /// The key it had before a box with no command of its own was keyed
    /// by what it asks about (`agent::Ask::was`): what a Stop holds by,
    /// while the box stands.
    was: u64,
    question: String,
    /// When it answers.
    pub(crate) due: Instant,
    /// The person typed, or pressed Stop: it's theirs.
    pub(crate) stopped: bool,
    /// Looks once due that didn't find it (a screen read as it's drawn).
    misses: u32,
    /// Its mark was moved down to its yes for this once (a question
    /// whose yes isn't the first answer): Return follows only once the
    /// mark is seen to stand there.
    moved: bool,
    _timer: Timer,
}

/// How long a question shows before it's answered ("after 30s").
const AUTO_APPROVE_AFTER: std::time::Duration = olo_agent_screen::AUTO_APPROVE_AFTER;

/// `AUTO_APPROVE_AFTER`, or in a test `OLO_TERMINAL_AUTO_APPROVE_SECS`.
fn auto_approve_after() -> std::time::Duration {
    std::env::var("OLO_TERMINAL_AUTO_APPROVE_SECS").ok().and_then(|v| v.parse().ok()).map_or(AUTO_APPROVE_AFTER, std::time::Duration::from_secs)
}

/// Keep It Going (Ben, 2026-11-06): a coding agent in the tab told
/// "please continue" once it has been quiet `KEEP_GOING_QUIET` (nothing
/// at all on its screen changed but a clock that counts by itself,
/// `agent::fingerprint`, and nothing typed) and its turn is over (not
/// working, not asking a question), at most once in `KEEP_GOING_EVERY`.
/// A timer of its own wakes when the quiet would be long enough, and
/// nothing else runs for it.
pub(crate) struct KeepGoing {
    /// When something last happened: the screen changed, or someone typed.
    since: Instant,
    /// When it last said so (seconds since the epoch: kept across an
    /// upgrade).
    said: Option<u64>,
    _timer: Timer,
}

/// How long it waits with nothing happening (Ben: "change it from 60s to
/// 120s without activity").
const KEEP_GOING_QUIET: std::time::Duration = olo_agent_screen::KEEP_GOING_QUIET;
/// At most once in this long ("limit it to sending up to one "please
/// continue" per hour").
const KEEP_GOING_EVERY: std::time::Duration = olo_agent_screen::KEEP_GOING_EVERY;
/// What it says, as Preferences ▸ Terminal ▸ Coding Agents has it now
/// (followed live; kept on Terminal's state, `keep_going_says`).
struct KeepGoingSays(String);
/// Whether a group's chosen tab is filled with the group's colour, as
/// Preferences ▸ Terminal ▸ Appearance has it now (`tint_tabs`).
struct TintTabs(bool);

/// Under the Keep It Going window's field: what it says left empty
/// (`default`, Preferences').
pub(crate) fn keep_going_note(default: &str) -> String {
    format!("Left empty, it says what Preferences \u{25b8} Terminal has for every tab: \u{201c}{default}\u{201d}.")
}

/// How much of a message its menu shows (then "…").
const KEEP_GOING_SHOWN: usize = 40;
/// The Keep It Going window's width.
const KEEP_GOING_W: u32 = 420;
/// Under Rename Tab's field.
pub(crate) const RENAME_TAB_NOTE: &str = "Left empty, the tab shows what runs in it again: its program’s or coding agent’s title.";

/// The quiet it waits for: `KEEP_GOING_QUIET`, or in a test
/// `OLO_TERMINAL_KEEP_GOING_SECS` (seconds).
fn keep_going_quiet() -> std::time::Duration {
    std::env::var("OLO_TERMINAL_KEEP_GOING_SECS").ok().and_then(|v| v.parse().ok()).map_or(KEEP_GOING_QUIET, std::time::Duration::from_secs)
}

fn epoch_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Tab {
    /// Looked at: what it wanted attention for is seen, its red dot
    /// fading from now.
    fn look_at(&mut self) {
        if self.attention {
            self.attention = false;
            self.attention_seen = Some(Instant::now());
        }
    }

    /// Its red dot for the strip (`StripTab::unread`): while it wants
    /// attention, and fading for a while after it's looked at.
    pub(crate) fn dot(&self) -> Option<Option<Instant>> {
        if self.attention {
            return Some(None);
        }
        self.attention_seen.filter(|t| t.elapsed() < olo_kit::widgets::strip::dot_fade()).map(Some)
    }

    fn new(session: Session) -> Tab {
        Tab {
            session,
            mouse: Mouse::default(),
            pane: Arc::default(),
            title: "Terminal".into(),
            bell: None,
            rang: false,
            agent: None,
            own_title: None,
            agent_title: None,
            agent_title_until: None,
            attention: false,
            attention_for: None,
            attention_seen: None,
            repo: None,
            group: None,
            own_grouping: false,
            hidden_tiled: false,
            keep_going: None,
            keep_going_own: None,
            auto_approve: None,
        }
    }

    /// What Keep It Going says to its agent: its own message, else
    /// `default` (Preferences').
    pub(crate) fn keep_going_says<'a>(&'a self, default: &'a str) -> &'a str {
        self.keep_going_own.as_deref().unwrap_or(default)
    }

    /// What it's doing, for its tab's name to screen readers and agents
    /// (`says`: what Keep It Going says, unless it has its own).
    fn status(&self, says: &str) -> Option<String> {
        let says = self.keep_going_says(says);
        let keep = self.keep_going.as_ref().map(|_| format!("kept going (\u{201c}{says}\u{201d} after two quiet minutes, at most hourly)"));
        let approve = self.auto_approve.as_ref().map(|a| match &a.pending {
            Some(p) if !p.stopped => format!("auto approving: Yes to \u{201c}{}\u{201d} in {} s", p.question, p.due.saturating_duration_since(Instant::now()).as_secs_f32().ceil()),
            _ => olo_kit::tr!("auto approving (Yes after {} s; {} answered)", auto_approve_after().as_secs(), a.approved),
        });
        let what = match self.agent {
            Some((agent, state)) => Some(format!("{}: {}", agent.name(), state.describe())),
            None => self.rang.then(|| olo_kit::words::tr("bell rang").into()),
        };
        let parts: Vec<String> = [what, keep, approve].into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// The agent in its foreground, if one is.
    fn agent(&self) -> Option<agent::Agent> {
        let shared = &self.session.shared;
        shared.foreground().filter(|&p| Some(p) != shared.shell()).and_then(agent::which)
    }

    /// (The program's own without what turns in it: titles.rs.)
    fn current_title(&self) -> String {
        self.own_title.clone().unwrap_or_else(|| self.auto_title())
    }

    /// What its tab says without a name of the person's: its agent's
    /// title, the program's own, or what's running.
    fn auto_title(&self) -> String {
        self.agent_title
            .clone()
            .or_else(|| self.session.title.as_deref().map(titles::steady).filter(|s| !s.trim().is_empty()))
            .or_else(|| self.session.foreground())
            .unwrap_or_else(|| "Terminal".into())
    }

    /// Tell the program whether it has the keyboard, if it asked to know.
    fn report_focus(&self, focused: bool) {
        let mut term = self.session.term.lock();
        term.is_focused = focused;
        if term.mode().contains(alacritty_terminal::term::TermMode::FOCUS_IN_OUT) {
            drop(term);
            self.session.write(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
        }
    }
}

pub(crate) struct TermWin {
    /// What app_server knows the window by when Terminal comes back (an
    /// upgrade, a restart): a number of its own (`new_window_key`), kept
    /// with it (`SavedWindow::key`) whatever its tabs are since, so its
    /// place, its tab's in its group and its tile come back to it and not
    /// to another of the same title.
    key: u64,
    tabs: Vec<Tab>,
    active: usize,
    /// Text an input method is composing, at the cursor.
    preedit: Option<String>,
    /// Tile All Tabs' divider being dragged (`ui::DividerDrag`).
    dragging: Option<ui::DividerDrag>,
    /// Size to snap the window to once real font metrics are known.
    snap_to: Option<(usize, usize)>,
    shown_title: String,
    /// When a program's title was last shown here, and whether one that
    /// came sooner after it than `titles::EVERY` waits to be.
    titled: Option<Instant>,
    title_due: bool,
    focused: bool,
    /// Its tabs' groups (`Tab::group`): each one's tabs side by side,
    /// in the order they first come (`tidy`).
    groups: Vec<Group>,
    /// Tile All Tabs: every tab at once, tiled in the window, a row for
    /// each group (`tile_rows`).
    tiled: bool,
    /// The groups chosen in Tile All Tabs (by name: groups renumber),
    /// the only ones tiled; none (or all): every tab.
    tile_groups: Vec<String>,
    /// Each row's share of the height in Tile All Tabs, as the person
    /// dragged it, by its group's name ("" for tabs in none); 1 if not.
    tile_heights: std::collections::BTreeMap<String, f32>,
    /// Each row's panes' shares of its width, as dragged, by the row's
    /// key; even if not (or if the row has a pane more or fewer since).
    tile_widths: std::collections::BTreeMap<String, Vec<f32>>,
    /// Whether its tab's red dot was last said to be on (a tab of it
    /// wanting attention): said again only when that changes.
    pub(crate) unread_said: bool,
}

impl TermWin {
    /// A window of `tabs` (each saying its group in `groups`).
    fn new(tabs: Vec<Tab>, active: usize, snap_to: Option<(usize, usize)>, groups: Vec<Group>) -> TermWin {
        let active = active.min(tabs.len().saturating_sub(1));
        let mut t = TermWin {
            key: new_window_key(),
            active,
            tabs,
            preedit: None,
            dragging: None,
            snap_to,
            shown_title: String::new(),
            titled: None,
            title_due: false,
            focused: true,
            groups,
            tiled: false,
            tile_groups: Vec::new(),
            tile_heights: Default::default(),
            tile_widths: Default::default(),
            unread_said: false,
        };
        t.tidy();
        t
    }

    /// The group of the tab showing.
    fn group(&self) -> Option<&Group> {
        self.tab().group.and_then(|g| self.groups.get(g))
    }

    /// Each group's tabs side by side (where its first is), groups no tab
    /// is in gone, the rest in the order they come; the same tab showing.
    fn tidy(&mut self) {
        let Some(shown) = self.tabs.get(self.active).map(|t| t.session.id) else { return };
        let mut rest: Vec<Option<Tab>> = std::mem::take(&mut self.tabs).into_iter().map(Some).collect();
        let mut order = Vec::with_capacity(rest.len());
        for i in 0..rest.len() {
            let Some(tab) = rest[i].take() else { continue };
            let g = tab.group;
            order.push(tab);
            if g.is_some() {
                for later in rest.iter_mut().skip(i + 1) {
                    if later.as_ref().is_some_and(|t| t.group == g) {
                        order.extend(later.take());
                    }
                }
            }
        }
        let mut new_index: Vec<Option<usize>> = vec![None; self.groups.len()];
        let mut groups = Vec::new();
        for t in order.iter_mut() {
            t.group = t.group.filter(|&g| g < new_index.len()).map(|g| {
                *new_index[g].get_or_insert_with(|| {
                    groups.push(self.groups[g].clone());
                    groups.len() - 1
                })
            });
        }
        self.groups = groups;
        self.tabs = order;
        self.active = self.position(shown).unwrap_or(0);
    }

    /// Group `g`'s tabs (their places).
    fn members(&self, g: usize) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| self.tabs[i].group == Some(g)).collect()
    }

    /// Tile All Tabs' rows: each group's tabs (in the strip's order), and
    /// the tabs in none together where the first of them is; only the
    /// chosen groups' if some are (not all); never a tab hidden when
    /// tiled.
    fn tile_rows(&self) -> Vec<Vec<usize>> {
        let chosen: Vec<usize> = (0..self.groups.len()).filter(|&g| self.tile_groups.contains(&self.groups[g].name)).collect();
        let tabs: Vec<(Option<usize>, bool)> = self.tabs.iter().map(|t| (t.group, t.hidden_tiled)).collect();
        tile_rows_of(&tabs, &chosen, self.groups.len())
    }

    /// A Tile All Tabs row's name for its share of the height: its
    /// group's, or "" for the tabs in none.
    fn row_key(&self, row: &[usize]) -> String {
        row.first().and_then(|&i| self.tabs.get(i)).and_then(|t| t.group).and_then(|g| self.groups.get(g)).map(|g| g.name.clone()).unwrap_or_default()
    }

    /// Whether the rows' heights or the panes' widths were dragged from
    /// even.
    fn sizes_changed(&self) -> bool {
        self.tile_heights.values().any(|w| (w - 1.0).abs() > 0.01) || self.tile_widths.values().flatten().any(|w| (w - 1.0).abs() > 0.01)
    }

    /// Whether group `g` is tiled now: every group is while none is
    /// chosen (Tile All Tabs' first state), else the chosen ones.
    fn tile_group_shown(&self, g: usize) -> bool {
        self.tile_groups.is_empty() || self.groups.get(g).is_some_and(|x| self.tile_groups.contains(&x.name))
    }

    /// Take group `g` out of Tile All Tabs, or put it back (its header is
    /// drawn selected while it's tiled: all of them at first, Ben,
    /// 2026-11-03: "they should be all selected by default and then i can
    /// deselect/reselect as i want"); the last one tiled stays; all
    /// chosen is none. The tab typed into stays one that shows.
    fn toggle_tile_group(&mut self, g: usize) {
        let Some(name) = self.groups.get(g).map(|x| x.name.clone()) else { return };
        let all: Vec<String> = self.groups.iter().map(|x| x.name.clone()).collect();
        self.tile_groups = tile_groups_toggled(&self.tile_groups, &all, &name);
        self.type_into_a_tile();
    }

    /// Whether its tabs are tiled now: Tile All Tabs is on, there are
    /// tiles to share the window (a lone one has it all, without a head)
    /// and the tab typed into is one of them (one they leave out, picked
    /// in the strip, shows on its own till a tiled one is picked).
    fn tiling(&self) -> bool {
        self.tiled && self.tabs.len() > 1 && self.tiling_in(&self.tile_rows())
    }

    /// [`TermWin::tiling`] with its rows already laid out.
    /// Whether tab `i` is drawn now: the active one, or one of the tiles
    /// while the window's tabs are tiled.
    fn drawn(&self, i: usize) -> bool {
        if i == self.active {
            return true;
        }
        if !self.tiled {
            return false;
        }
        let rows = self.tile_rows();
        self.tiling_in(&rows) && rows.iter().flatten().any(|&j| j == i)
    }

    fn tiling_in(&self, rows: &[Vec<usize>]) -> bool {
        self.tiled && rows.iter().map(Vec::len).sum::<usize>() > 1 && rows.iter().flatten().any(|&i| i == self.active)
    }

    /// While tiled, the tab typed into one of the tiles (the first, if
    /// it was left out).
    fn type_into_a_tile(&mut self) {
        if !self.tiled {
            return;
        }
        let shown: Vec<usize> = self.tile_rows().concat();
        if !shown.contains(&self.active)
            && let Some(&first) = shown.first()
        {
            self.select(first);
        }
    }

    /// Tab `i` left out of Tile All Tabs, or back in it (Ben, 2026-11-03:
    /// "hide a specific tab in tile mode ... by right clicking on it and
    /// choosing hide when tiled").
    fn toggle_hidden_tiled(&mut self, i: usize) {
        let Some(tab) = self.tabs.get_mut(i) else { return };
        tab.hidden_tiled = !tab.hidden_tiled;
        self.type_into_a_tile();
    }

    /// Each tab's title, and the window's (the one showing, after its
    /// group's name) if that changed.
    fn retitle(&mut self) -> Option<String> {
        for tab in self.tabs.iter_mut() {
            tab.title = tab.current_title();
        }
        let title = match self.group() {
            Some(g) => format!("{} — {}", g.name, self.tab().title),
            None => self.tab().title.clone(),
        };
        (title != self.shown_title).then(|| {
            self.shown_title = title.clone();
            title
        })
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn grid(&self) -> (usize, usize) {
        let s = self.tab().session.size;
        (s.cols, s.rows)
    }

    fn position(&self, shell: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.session.id == shell)
    }

    fn select(&mut self, i: usize) {
        if i >= self.tabs.len() || i == self.active {
            return;
        }
        if self.focused {
            self.tab().report_focus(false);
        }
        self.active = i;
        self.tabs[i].rang = false;
        self.tabs[i].look_at();
        if self.focused {
            self.tabs[i].report_focus(true);
        }
    }

    /// Take tab `i` out; the one after it (or else before) shows.
    fn take(&mut self, i: usize) -> Tab {
        let was_active = i == self.active;
        let tab = self.tabs.remove(i);
        if self.active > i {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if was_active && let Some(t) = self.tabs.get_mut(self.active) {
            t.rang = false;
            if self.focused {
                t.report_focus(true);
            }
        }
        // The strip can go with the second tab; the window stays as it is.
        tab
    }
}

pub(crate) enum Win {
    Term(Box<TermWin>),
    /// "Close this tab (or window)?" for one still running something.
    ConfirmClose {
        target: WindowId,
        shell: Option<u64>,
        message: String,
    },
    /// The Find window for a terminal window.
    Find {
        target: WindowId,
    },
    /// Terminal ▸ Terminal Daemon…
    Daemon(Box<daemon::DaemonWin>),
    /// "Start olo-termd over?" for the Terminal Daemon window.
    ConfirmStartOver {
        target: WindowId,
    },
    /// Auto Approve asked for through the commands socket: the person
    /// says whether (`shell`'s tab).
    ConfirmAutoApprove {
        shell: u64,
        message: String,
    },
    /// Keep It Going ▸ Custom Message…: what Keep It Going says to `shell`'s
    /// agent (`Tab::keep_going_own`), `about` saying whose.
    KeepGoingMessage {
        shell: u64,
        about: String,
    },
    /// Rename Tab…: the name `shell`'s tab goes by (`Tab::own_title`),
    /// `about` saying which tab and what it is called now.
    RenameTab {
        shell: u64,
        initial: String,
        about: String,
    },
    /// Name (or rename) a group of a window's (`group`), or make one of
    /// its tab `tab`, and choose its colour.
    NameGroup {
        target: WindowId,
        group: Option<usize>,
        tab: u64,
        color: usize,
    },
    /// sudo asks for its password (sudo.rs).
    Sudo(Box<sudo::Request>),
    /// New Worktree… or Rename Worktree… (repos.rs).
    Worktree(Box<repos::Dialog>),
    /// "Remove the worktree?"
    ConfirmRemove {
        main: PathBuf,
        path: PathBuf,
        message: String,
    },
    /// What went wrong, with OK.
    Failed {
        message: String,
    },
}

pub(crate) struct Terminal {
    link: client::Link,
    windows: HashMap<WindowId, Win>,
    /// Edit ▸ Undo and Redo (undo.rs): tabs moved and closed, settings.
    history: undo::Steps,
    /// Tabs whose close an Undo or Redo asked for (asked first if busy):
    /// what their step is when they close.
    closing_as: HashMap<u64, olo_kit::undo::Purpose>,
    /// A Redo moving a tab into a window of its own: its step's purpose.
    detaching_as: Option<olo_kit::undo::Purpose>,
    settings: Settings,
    font: view::Fonts,
    metrics: Option<Metrics>,
    /// The desktop's palette now (its look, its mode).
    look: Arc<Palette>,
    search: find::Search,
    /// olo-termd was started over: when its shells' windows have all
    /// closed, open a new one rather than quitting.
    respawn: bool,
    /// The terminal window last in front, for new tabs from outside.
    front: Option<WindowId>,
    /// Groups saved to open again (groups.rs).
    saved_groups: Vec<groups::Saved>,
    agents: agent::Watcher,
    /// Each tab's repository, its worktrees and pull requests (git.rs).
    git: git::Watcher,
    worktrees: HashMap<PathBuf, Vec<git::Worktree>>,
    branches: HashMap<PathBuf, Vec<String>>,
    prs: HashMap<git::PrKey, git::Pr>,
    /// Preferences ▸ Terminal: where new worktrees go.
    worktrees_at: String,
    /// Preferences ▸ Terminal: what Keep It Going says.
    pub(crate) keep_going_says: String,
    /// A group's chosen tab in a dimmed shade of the group's colour
    /// (`TabStrip::tint_chosen`; followed live, `TintTabs`).
    pub(crate) tint_tabs: bool,
    /// When the look was last changed from Terminal itself, and which
    /// change that was (`keep_look`).
    look_chosen: Option<Instant>,
    look_changes: u64,
    /// What the desktop's settings last said of the look while a change
    /// of Terminal's own was on its way there (`follow_look`).
    look_waiting: Option<(olo_protocol::TermLook, bool)>,
    notifier: Notifier,
    /// What waits for the person, as last said (`say_waiting`), and the
    /// hash of what it was made of.
    waiting_said: Vec<Waits>,
    waiting_made_of: u64,
    /// The notification each shell's agent last put up.
    notes: HashMap<u64, NoteId>,
    /// The windows as last kept on disk (`remember`).
    remembered: Option<String>,
    /// A `remember` is due soon (changes come in bursts).
    remembering: bool,
    /// The titles are to be looked at again soon (after typing: a program
    /// may have started without writing anything).
    retitling: bool,
    /// Preferences ▸ Terminal: coding agents told about their tab's group
    /// (agent_context.rs), keeping its title (agent_title.rs) and told
    /// to use Agent Screens (None: not heard yet), and what was last kept
    /// for their hook and tool.
    agent_context: Option<AgentContext>,
    agent_snapshot: Option<agent_context::Snapshot>,
    /// sudo requests approved without asking, by connection, with the
    /// window they came from (a window asks if the password doesn't do).
    sudo_approved: HashMap<u64, (Box<sudo::Request>, Option<WindowId>)>,
}

/// Preferences ▸ Terminal's Appearance and its sudo window, as the
/// desktop's settings have them now (`Terminal::follow_look`).
#[derive(Clone)]
struct FontChoice {
    family: String,
    style: String,
    weight: olo_protocol::TermFontWeight,
    fonts: view::Fonts,
}

struct LookSaid(olo_protocol::TermLook, bool, FontChoice);

/// Preferences ▸ Terminal's coding agent settings, as they change: told
/// about their tab's group (agent_context.rs), keeping their tab's title
/// current (agent_title.rs), and told to use Agent Screens
/// (agent_context.rs, `SCREENS`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct AgentContext {
    groups: bool,
    titles: bool,
    screens: bool,
}

impl AgentContext {
    /// Any of them: the hook is in, and its file kept.
    fn any(self) -> bool {
        self.groups || self.titles || self.screens
    }
}

/// How soon a tab's agent must be seen again after a restart to keep
/// its title.
const AGENT_SEEN_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// How soon after a change the windows are kept (changes come in
/// bursts), besides when Terminal quits.
const REMEMBER_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// How soon after typing the tabs' titles are looked at again: a program
/// started may write nothing (its name is the title).
const RETITLE_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

/// Where Terminal keeps its windows for the next time it starts, beside
/// the shells olo-termd keeps (only for us: folders say what you work on).
fn layout_path() -> PathBuf {
    olo_xdg::state_dir().join("terminal").join("windows.json")
}

/// The windows as Terminal last kept them.
fn remembered() -> Option<Saved> {
    serde_json::from_str(&std::fs::read_to_string(layout_path()).ok()?).ok()
}

/// Room beside and above the grid: the menu bar, and the tab strip (down
/// the side or along the top), which shows with one tab too.
pub(crate) fn chrome(settings: &Settings) -> (u32, u32) {
    if settings.side_tabs { (settings.side_width as u32, menu::BAR_HEIGHT as u32) } else { (0, (menu::BAR_HEIGHT + STRIP) as u32) }
}

/// Estimated content size for `cols`×`rows` before fonts are loaded
/// (corrected after the first frame).
fn estimate(settings: &Settings, cols: usize, rows: usize) -> (u32, u32) {
    let s = settings.text_size;
    let cell_w = (s * 0.6 * 2.0).ceil() / 2.0;
    let cell_h = (s * 1.32 * 2.0).ceil() / 2.0;
    let (w, h) = chrome(settings);
    ((cols as f32 * cell_w + 2.0 * view::PAD.0).ceil() as u32 + w, (rows as f32 * cell_h + 2.0 * view::PAD.1).ceil() as u32 + h)
}

/// Compare with the field as it opened. A program can change its title
/// while Rename Tab is open without turning the old title into a name.
fn tab_name(typed: &str, initial: &str, named: bool) -> Option<String> {
    let name = typed.trim();
    (!name.is_empty() && (named || name != initial.trim())).then(|| name.to_owned())
}

/// What an upgraded Terminal gets from its previous self, and what the
/// next Terminal starts with (`layout_path`): which shells were in each
/// window, and where (olo-termd has the rest, or keeps it when the
/// session ends).
#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    windows: Vec<SavedWindow>,
    /// Windows moved here from another Terminal (an agent screen's, or
    /// back from one): their shells are taken from it (olo-termd detaches
    /// them there), and no others are opened.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    moved: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedWindow {
    /// What app_server knows it by (`TermWin::key`; 0 from before).
    #[serde(default, skip_serializing_if = "is_zero")]
    key: u64,
    /// The shell showing (all there was before tabs).
    shell: u64,
    /// Every tab's shell, in order.
    #[serde(default)]
    tabs: Vec<u64>,
    #[serde(default)]
    active: usize,
    size: (u32, u32),
    /// The window's group, before tabs had groups of their own: every
    /// tab in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<Group>,
    #[serde(default)]
    tiled: bool,
    /// The groups chosen in Tile All Tabs (`TermWin::tile_groups`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tile_groups: Vec<String>,
    /// Its rows' shares of the height (`TermWin::tile_heights`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    tile_heights: std::collections::BTreeMap<String, f32>,
    /// Its rows' panes' shares of the width (`TermWin::tile_widths`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    tile_widths: std::collections::BTreeMap<String, Vec<f32>>,
    /// Each tab's folder, for a shell in its place if it has gone.
    #[serde(default)]
    cwds: Vec<Option<PathBuf>>,
    /// Likewise, from before: every tab taken out of its group.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    own_grouping: bool,
    /// Its groups, and each tab's (into them), and which tabs the person
    /// took out of a group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<Group>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tab_groups: Vec<Option<usize>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own: Vec<bool>,
    /// Each tab's coding agent's title (`Tab::agent_title`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agent_titles: Vec<Option<String>>,
    /// Which tabs are hidden when tiled (`Tab::hidden_tiled`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hidden_tiled: Vec<bool>,
    /// Which tabs keep their agent going, and when each last said so
    /// (`Tab::keep_going`: Some(0) on, never said).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keep_going: Vec<Option<u64>>,
    /// Each tab's own Keep It Going message (`Tab::keep_going_own`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keep_going_own: Vec<Option<String>>,
    /// The name the person gave each tab (`Tab::own_title`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_titles: Vec<Option<String>>,
    /// Which tabs answer their agent's questions (`Tab::auto_approve`:
    /// Some(0) on; Some(key) on, with that question the person's, stopped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    auto_approve: Vec<Option<u64>>,
}

/// Which of a window's kept tabs (`ids`: their shells then) the `k`th
/// tab opened for it is, its shell now `shell`: the one with that shell;
/// or, the shell being a new one in a gone one's place, the one it was
/// opened for (`kept_as`: each opened tab's place among the kept), when
/// all that were asked for opened (`opened` of them).
fn kept_index(ids: &[u64], kept_as: &[usize], opened: usize, k: usize, shell: u64) -> Option<usize> {
    ids.iter().position(|&s| s == shell).or_else(|| (opened == kept_as.len()).then(|| kept_as.get(k).copied()).flatten())
}

impl SavedWindow {
    /// Its groups (the window's one, from before).
    fn all_groups(&self) -> Vec<Group> {
        if self.groups.is_empty() { self.group.clone().into_iter().collect() } else { self.groups.clone() }
    }

    /// Tab `i`'s group, and whether the person took it out of one.
    fn tab_group(&self, i: usize) -> (Option<usize>, bool) {
        let group = if self.groups.is_empty() { self.group.as_ref().map(|_| 0) } else { self.tab_groups.get(i).copied().flatten() };
        (group, self.own.get(i).copied().unwrap_or(self.own_grouping))
    }
}

/// A new window's groups, and each tab's (into them), whether the
/// person took it out of one (`Tab::own_grouping`) and whether it's
/// hidden when tiled (`Tab::hidden_tiled`).
type Grouping = (Vec<Group>, Vec<(Option<usize>, bool, bool)>);

/// What a Terminal from before olo-termd handed on: the shells
/// themselves, which go to olo-termd now.
#[derive(serde::Deserialize)]
struct Legacy {
    windows: Vec<LegacyWindow>,
}

#[derive(serde::Deserialize)]
struct LegacyWindow {
    fd: i32,
    pid: i32,
    size: (u32, u32),
    cols: usize,
    rows: usize,
    title: Option<String>,
    contents: String,
}

impl Terminal {
    fn scheme(&self) -> Scheme {
        let mode = match self.settings.scheme {
            SchemeChoice::Auto => self.look.mode,
            SchemeChoice::Light => ThemeMode::Light,
            SchemeChoice::Dark => ThemeMode::Dark,
        };
        Scheme::from(&self.colors_for(mode))
    }

    /// The colours for `mode`: the ones chosen, else the look's own.
    fn colors_for(&self, mode: ThemeMode) -> olo_theme::Terminal {
        let chosen = match mode {
            ThemeMode::Light => &self.settings.light_colors,
            ThemeMode::Dark => &self.settings.dark_colors,
        };
        chosen.as_deref().and_then(looks::terminal).unwrap_or_else(|| self.look.terminal_in(mode).clone())
    }

    /// Follow the desktop's look: Terminal's colours are the look's own
    /// (the theme chosen in Preferences ▸ Themes, as the person has it)
    /// wherever none was chosen here. Colours chosen here stay
    /// through a change of look (Ben, 2026-11-17: "we want to support
    /// the terminal being set independently as well b/c some users have
    /// strong preferences for terminal colors"; a new look used to put
    /// both back to its own).
    fn follow(&mut self, palette: &Arc<Palette>) {
        let look = (palette.theme.clone(), palette.custom.clone());
        if self.settings.look.as_ref() != Some(&look) {
            self.settings.look = Some(look);
            self.settings.save();
        }
        self.look = palette.clone();
    }

    /// The look and the sudo window as the desktop's settings keep them
    /// (`olo_protocol::TermLook`: no size set where it is the one the
    /// text comes at).
    fn look_now(&self) -> (olo_protocol::TermLook, bool) {
        let s = &self.settings;
        let look = olo_protocol::TermLook {
            text_size: if s.text_size == DEFAULT_TEXT_SIZE { 0.0 } else { s.text_size },
            scheme: match s.scheme {
                SchemeChoice::Auto => olo_protocol::TermScheme::Auto,
                SchemeChoice::Light => olo_protocol::TermScheme::Light,
                SchemeChoice::Dark => olo_protocol::TermScheme::Dark,
            },
            light_colors: s.light_colors.clone(),
            dark_colors: s.dark_colors.clone(),
            side_tabs: s.side_tabs,
        };
        (look, s.sudo_window)
    }

    /// The look or the sudo window changed from Terminal itself (the
    /// View menu's Bigger and Smaller, a strip's menu, a command, Undo):
    /// written to the desktop's settings, where the pane has them, once
    /// the choosing has stopped a moment. Bigger pressed five times is
    /// one write, of the last size (a write a press is a thread each, and
    /// one that arrived late would put an earlier size back).
    pub(crate) fn keep_look(&mut self, cx: &mut Cx) {
        self.look_changes += 1;
        self.look_chosen = Some(Instant::now());
        let n = self.look_changes;
        cx.later(LOOK_SETTLES, move |t, _| {
            if t.look_changes != n {
                return;
            }
            t.look_chosen = Some(Instant::now());
            let (look, sudo_window) = t.look_now();
            olo_kit::settings::update(move |d| {
                d.terminal.look = look;
                d.terminal.sudo_window = sudo_window;
            });
        });
    }

    /// The look and the sudo window as the desktop's settings have them
    /// now (Preferences ▸ Terminal): what Terminal's own file had of them
    /// is carried there once (where the desktop's still say what they
    /// come with), then what the desktop's say is in force here, and kept
    /// in Terminal's file so it starts with them. Not while a change made
    /// in Terminal a moment ago is on its way there: what the desktop's
    /// say then is its echo, or the settings from before it. The last
    /// said in that moment is kept and taken when it is over, so a change
    /// made in the pane just then isn't lost (it was, until some other
    /// setting changed: sudo's window turned off in the pane a second
    /// after Default Text Size stayed on in Terminal, tried live).
    fn follow_look(&mut self, cx: &mut Cx, look: olo_protocol::TermLook, sudo_window: bool) {
        if let Some(left) = self.look_chosen.and_then(|at| (LOOK_SETTLES * 4).checked_sub(at.elapsed())) {
            if self.look_waiting.replace((look, sudo_window)).is_none() {
                cx.later(left + std::time::Duration::from_millis(20), |t, cx| {
                    if let Some((look, sudo_window)) = t.look_waiting.take() {
                        t.follow_look(cx, look, sudo_window);
                    }
                });
            }
            return;
        }
        let ours = self.look_now();
        if !std::mem::replace(&mut self.settings.carried_look, true) {
            self.settings.save();
            let fresh = (olo_protocol::TermLook::default(), olo_protocol::TerminalSettings::default().sudo_window);
            if (&look, sudo_window) == (&fresh.0, fresh.1) && ours != fresh {
                self.look_chosen = Some(Instant::now());
                olo_kit::settings::update(move |d| {
                    d.terminal.look = ours.0;
                    d.terminal.sudo_window = ours.1;
                });
                return;
            }
        }
        // (A size none of the pane's: the nearest Terminal draws.)
        let size = look.size(DEFAULT_TEXT_SIZE).clamp(TEXT_SIZES[0], TEXT_SIZES[TEXT_SIZES.len() - 1]);
        let scheme = match look.scheme {
            olo_protocol::TermScheme::Auto => SchemeChoice::Auto,
            olo_protocol::TermScheme::Light => SchemeChoice::Light,
            olo_protocol::TermScheme::Dark => SchemeChoice::Dark,
        };
        let s = &self.settings;
        if (size, scheme, &look.light_colors, &look.dark_colors, look.side_tabs, sudo_window) == (s.text_size, s.scheme, &s.light_colors, &s.dark_colors, s.side_tabs, s.sudo_window) {
            return;
        }
        if size != self.settings.text_size {
            self.set_text_size(cx, size);
        }
        let s = &mut self.settings;
        (s.scheme, s.light_colors, s.dark_colors, s.side_tabs, s.sudo_window) = (scheme, look.light_colors, look.dark_colors, look.side_tabs, sudo_window);
        sudo::WINDOW_FOR_TYPED.store(sudo_window, std::sync::atomic::Ordering::Relaxed);
        s.save();
        cx.redraw_all();
    }

    fn open(&mut self, cx: &mut Cx, cwd: Option<PathBuf>, command: Option<Vec<String>>) {
        let (cols, rows) = (self.settings.cols, self.settings.rows);
        let options = self.window_options(cols, rows);
        self.add(cx, options, Size { cols, rows }, Some((cols, rows)), vec![Start::Spawn { command, cwd }], 0, Default::default(), None);
    }

    /// A window on shells olo-termd already has (sized as it was, if
    /// we know), one tab each.
    /// A window of `starts`, at the grid of `like` (a shell olo-termd
    /// has; else the usual one).
    fn reopen(&mut self, cx: &mut Cx, starts: Vec<Start>, like: Option<&wire::ShellInfo>, size: Option<(u32, u32)>, active: usize, groups: Grouping, key: Option<u64>) -> WindowId {
        let active = active.min(starts.len().saturating_sub(1));
        let (cols, rows) = like.map_or((self.settings.cols, self.settings.rows), |s| (s.grid.cols.max(1) as usize, s.grid.rows.max(1) as usize));
        let mut options = self.window_options(cols, rows);
        if let Some(size) = size {
            options.size = size;
        }
        if let Some(t) = like.and_then(|s| s.title.as_ref()) {
            options.title = t.clone();
        }
        let snap = size.is_none().then_some((cols, rows));
        self.add(cx, options, Size { cols, rows }, snap, starts, active, groups, key)
    }

    fn start(&self, cx: &Cx, size: Size, start: Start) -> Tab {
        let cell = self.metrics.map(|m| m.device_cell()).unwrap_or((15, 36));
        let session = Session::start(cx.proxy(), &self.link, size, cell, self.scheme(), start);
        self.agents.watch(session.id, &session.term, &session.shared);
        self.git.watch(session.id, &session.shared);
        Tab::new(session)
    }

    /// A window of `starts`, known to app_server by `key` (one it had
    /// before: `SavedWindow::key`), else by its first shell.
    #[allow(clippy::too_many_arguments)]
    fn add(&mut self, cx: &mut Cx, mut options: WindowOptions, size: Size, snap_to: Option<(usize, usize)>, starts: Vec<Start>, active: usize, (groups, of): Grouping, key: Option<u64>) -> WindowId {
        let key = key.filter(|&k| k != 0).unwrap_or_else(new_window_key);
        options.restore_key = Some(restore_key(key));
        let id = cx.open_window(options);
        let tabs = starts
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let mut tab = self.start(cx, size, s);
                (tab.group, tab.own_grouping, tab.hidden_tiled) = of.get(i).copied().unwrap_or_default();
                tab
            })
            .collect();
        let mut win = TermWin::new(tabs, active, snap_to, groups);
        win.key = key;
        self.windows.insert(id, Win::Term(Box::new(win)));
        id
    }

    /// A new tab in `win`, after the one showing (in its group, if it's
    /// in one, as a browser's), and show it.
    fn add_tab(&mut self, cx: &mut Cx, win: WindowId, start: Start) {
        self.add_tab_at(cx, win, start, None);
    }

    /// `add_tab`, or with `into`, at the end of that group, in it.
    fn add_tab_at(&mut self, cx: &mut Cx, win: WindowId, start: Start, into: Option<usize>) {
        let Some(Win::Term(t)) = self.windows.get(&win) else { return };
        let (cols, rows) = t.grid();
        let mut tab = self.start(cx, Size { cols, rows }, start);
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let tab_groups: Vec<Option<usize>> = t.tabs.iter().map(|tab| tab.group).collect();
        let (at, group) = new_tab_placement(&tab_groups, t.active, t.groups.len(), into);
        // Made in a group by the person (⌘T there): theirs; one put in its
        // repository's group (`into`) joined it on its own.
        tab.own_grouping = into.is_none() && group.is_some();
        tab.group = group;
        t.tabs.insert(at, tab);
        t.select(at);
        cx.redraw(win);
    }

    fn window_options(&self, cols: usize, rows: usize) -> WindowOptions {
        let (w, h) = match self.metrics {
            Some(m) => {
                let (w, h) = m.content_size(cols, rows);
                let (cw, ch) = chrome(&self.settings);
                (w as u32 + cw, h as u32 + ch)
            }
            None => estimate(&self.settings, cols, rows),
        };
        WindowOptions::new("Terminal", w, h).min_size(200, 120)
    }

    /// The window and the tab `shell` is in, brought forward (a
    /// notification about it clicked): false if it has gone.
    fn show_shell(&mut self, cx: &mut Cx, shell: u64, token: Option<String>) -> bool {
        let Some((win, i)) = self.find_shell(shell) else { return false };
        if let Some(Win::Term(t)) = self.windows.get_mut(&win) {
            t.select(i);
            // (Its window says the tab now shown: it said the one before
            // until the shell next printed.)
            retitle(cx, win, t);
        }
        cx.activate_with(win, token);
        cx.redraw(win);
        true
    }

    fn handle_launch(&mut self, cx: &mut Cx, launch: Launch) {
        // A notification about a tab, clicked once it was no longer open
        // here: that window and tab (its shell gone: Terminal, as it is).
        if launch.args.first().map(String::as_str) == Some(SHOW_SHELL) {
            let shown = launch.args.get(1).and_then(|s| s.parse().ok()).is_some_and(|shell| self.show_shell(cx, shell, None));
            if !shown {
                match self.front.or_else(|| self.windows.iter().find(|(_, w)| matches!(w, Win::Term(_))).map(|(id, _)| *id)) {
                    Some(win) => cx.activate(win),
                    // (Started for it, with nothing to come back to.)
                    None => self.open(cx, launch.cwd, None),
                }
            }
            return;
        }
        // A coding agent's tab title (agent_title.rs), not a window.
        if launch.args.first().map(String::as_str) == Some(agent_title::SET_FLAG) {
            if let Some(pid) = launch.args.get(1).and_then(|p| p.parse().ok()) {
                self.set_agent_title(cx, pid, launch.args.get(2).map_or("", String::as_str));
            }
            return;
        }
        let mut cwd = launch.cwd;
        let mut command = None;
        let mut tab = false;
        let mut args = launch.args.into_iter();
        while let Some(a) = args.next() {
            match a.as_str() {
                "-w" | "--working-directory" => cwd = args.next().map(PathBuf::from),
                "--tab" => tab = true,
                "-e" | "--" => {
                    command = Some(args.by_ref().collect::<Vec<_>>());
                }
                _ => {}
            }
        }
        let command = command.filter(|c: &Vec<String>| !c.is_empty());
        // `--tab`: in the window last in front on this workspace, if
        // there is one (else a new window here).
        let here = |w: &WindowId| matches!(self.windows.get(w), Some(Win::Term(_))) && cx.on_this_workspace(*w);
        // A folder in a repository: at the end of its group, if one is here.
        let real = cwd.as_ref().and_then(|d| d.canonicalize().ok());
        let in_repo = |main: &PathBuf| real.as_ref().is_some_and(|d| d.starts_with(main) || self.worktrees.get(main).is_some_and(|l| l.iter().any(|w| d.starts_with(&w.path))));
        let repo_group = self.windows.iter().filter(|(w, _)| here(w)).find_map(|(&id, w)| match w {
            Win::Term(t) => t.groups.iter().position(|g| g.repo.as_ref().is_some_and(in_repo)).map(|g| (id, g)),
            _ => None,
        });
        let front = repo_group.map(|(id, _)| id).or(self.front.filter(here)).or_else(|| {
            let mut terms: Vec<WindowId> = self.windows.keys().copied().filter(here).collect();
            terms.sort();
            terms.last().copied()
        });
        match front.filter(|_| tab) {
            Some(win) => {
                self.add_tab_at(cx, win, Start::Spawn { command, cwd }, repo_group.map(|(_, g)| g));
                cx.activate(win);
            }
            None => self.open(cx, cwd, command),
        }
    }

    /// Open windows on the shells left in olo-termd: those this
    /// Terminal had before it upgraded (`saved`, with their tabs as they
    /// were), and any no other Terminal is showing. True if there were any.
    /// Open windows on olo-termd's `shells` as `saved` had them (the rest
    /// a window each). `restore`: a shell that has gone (the session it
    /// ran in ended) gets a new one in its place, in its folder, with what
    /// it showed (olo-termd kept it).
    fn reattach(&mut self, cx: &mut Cx, shells: Vec<wire::ShellInfo>, saved: Option<&Saved>, restore: bool) -> bool {
        let ours = std::process::id() as i32;
        // SAFETY: signal 0 only checks the process exists.
        let moved = saved.filter(|s| s.moved).map(|s| s.windows.iter().flat_map(|w| w.tabs.iter().copied().chain([w.shell])).collect::<std::collections::HashSet<u64>>()).unwrap_or_default();
        let free = |s: &wire::ShellInfo| moved.contains(&s.id) || s.client.is_none_or(|p| p == ours || unsafe { libc::kill(p, 0) } != 0);
        let free: Vec<&wire::ShellInfo> = shells.iter().filter(|s| free(s)).collect();
        let mut used = std::collections::HashSet::new();
        let mut any = false;
        for w in saved.map(|s| s.windows.as_slice()).unwrap_or_default() {
            let ids = if w.tabs.is_empty() { vec![w.shell] } else { w.tabs.clone() };
            let shown = ids.get(w.active).copied();
            let (mut starts, mut active, mut grid) = (Vec::new(), 0, None);
            let mut grouping = Vec::new();
            // Which of the window's kept tabs each one opened is (a tab
            // whose shell had gone has a new shell, and a new id).
            let mut kept_as: Vec<usize> = Vec::new();
            for (i, &id) in ids.iter().enumerate() {
                let start = match free.iter().find(|s| s.id == id && !used.contains(&id)) {
                    Some(s) => {
                        used.insert(id);
                        if grid.is_none() || Some(id) == shown {
                            grid = Some(*s);
                        }
                        Start::Attach { id, pid: (s.pid > 0).then_some(s.pid), cwd: w.cwds.get(i).cloned().flatten() }
                    }
                    None if restore && !shells.iter().any(|s| s.id == id) => Start::Restore { cwd: w.cwds.get(i).cloned().flatten(), from: id },
                    None => continue,
                };
                if Some(id) == shown {
                    active = starts.len();
                }
                starts.push(start);
                kept_as.push(i);
                let (group, own) = w.tab_group(i);
                grouping.push((group, own, w.hidden_tiled.get(i).copied().unwrap_or(false)));
            }
            if starts.is_empty() {
                continue;
            }
            any = true;
            let id = self.reopen(cx, starts, grid, Some(w.size), active, (w.all_groups(), grouping), Some(w.key));
            // Keep It Going, back on where it was (when it last said so kept).
            let keep: Vec<(u64, Option<u64>)> = match self.windows.get(&id) {
                Some(Win::Term(t)) => t
                    .tabs
                    .iter()
                    .filter_map(|tab| {
                        let i = ids.iter().position(|&s| s == tab.session.id)?;
                        let said = w.keep_going.get(i).copied().flatten()?;
                        Some((tab.session.id, (said > 0).then_some(said)))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for (shell, said) in keep {
                self.set_keep_going(cx, shell, Some(said));
            }
            // Each tab's own message, on or off: the tab's, whether its
            // shell is the one it had or a new one in its place (after a
            // restart: found by its place among the tabs opened, since
            // its shell's id is new. By the id alone, a tab reopened
            // after a restart had lost its message: Ben, 2026-11-16).
            if let Some(Win::Term(t)) = self.windows.get_mut(&id) {
                let opened = t.tabs.len();
                for (k, tab) in t.tabs.iter_mut().enumerate() {
                    if let Some(i) = kept_index(&ids, &kept_as, opened, k, tab.session.id) {
                        tab.keep_going_own = w.keep_going_own.get(i).cloned().flatten();
                        tab.own_title = w.own_titles.get(i).cloned().flatten();
                    }
                }
            }
            // Auto Approve too (the person turned it on before), a question
            // they'd stopped still theirs.
            let approve: Vec<(u64, u64)> = match self.windows.get(&id) {
                Some(Win::Term(t)) => t
                    .tabs
                    .iter()
                    .filter_map(|tab| {
                        let i = ids.iter().position(|&s| s == tab.session.id)?;
                        Some((tab.session.id, w.auto_approve.get(i).copied().flatten()?))
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for (shell, stopped) in approve {
                self.set_auto_approve_from(cx, shell, true, (stopped != 0).then_some(stopped));
            }
            if let Some(Win::Term(t)) = self.windows.get_mut(&id) {
                t.tiled = w.tiled;
                t.tile_groups = w.tile_groups.clone();
                t.tile_heights = w.tile_heights.clone();
                t.tile_widths = w.tile_widths.clone();
                // Agents' titles, back with their shells (each let go if
                // its agent isn't seen there soon: `expire_agent_titles`).
                for tab in t.tabs.iter_mut() {
                    let i = ids.iter().position(|&s| s == tab.session.id);
                    tab.agent_title = i.and_then(|i| w.agent_titles.get(i).cloned().flatten());
                    tab.agent_title_until = tab.agent_title.as_ref().map(|_| Instant::now() + AGENT_SEEN_WITHIN);
                }
                retitle(cx, id, t);
            }
        }
        // (A window moved here brings its own shells, no others.)
        let rest: Vec<&wire::ShellInfo> = if moved.is_empty() { free.iter().filter(|s| !used.contains(&s.id)).copied().collect() } else { Vec::new() };
        for shell in &rest {
            self.reopen(cx, vec![Start::Attach { id: shell.id, pid: (shell.pid > 0).then_some(shell.pid), cwd: None }], Some(shell), None, 0, Default::default(), None);
        }
        any || !rest.is_empty()
    }

    /// Hand the shells a Terminal from before olo-termd left us over
    /// to it, each in its window as before.
    fn adopt(&mut self, cx: &mut Cx, legacy: Legacy) -> bool {
        let mut any = false;
        for w in legacy.windows {
            // SAFETY: our previous self passed this descriptor to us alone.
            if unsafe { libc::fcntl(w.fd, libc::F_GETFD) } < 0 {
                continue;
            }
            // SAFETY: as above; it's ours now.
            let pty = unsafe { std::os::fd::FromRawFd::from_raw_fd(w.fd) };
            let mut options = self.window_options(w.cols, w.rows);
            options.size = w.size;
            let size = Size { cols: w.cols.max(1), rows: w.rows.max(1) };
            self.add(cx, options, size, None, vec![Start::Adopt { pty, pid: w.pid, title: w.title, replay: w.contents }], 0, Default::default(), None);
            any = true;
        }
        any
    }

    fn set_text_size(&mut self, cx: &mut Cx, size: f32) {
        self.settings.text_size = size;
        self.settings.save();
        self.refit_grid(cx);
    }

    fn refit_grid(&mut self, cx: &mut Cx) {
        self.metrics = None;
        // Keep each window's grid size: resize the windows to fit. Not
        // those away (another workspace, hidden): they draw nothing till
        // they are back, and would jump then; they keep their size, and
        // their grid fits it.
        for (id, w) in &mut self.windows {
            if let Win::Term(t) = w {
                t.snap_to = cx.is_shown(*id).then(|| t.grid());
                cx.redraw(*id);
            }
        }
    }

    fn set_font(&mut self, cx: &mut Cx, choice: FontChoice) {
        let FontChoice { family, weight, style, fonts: font } = choice;
        let changed = self.settings.font_family != family || self.settings.font_weight != weight || self.settings.font_style != style;
        if changed {
            self.settings.font_family = family;
            self.settings.font_weight = weight;
            self.settings.font_style = style;
            self.settings.save();
        }
        if self.font != font {
            self.font = font;
            self.refit_grid(cx);
        }
    }

    fn set_grid(&mut self, cx: &mut Cx, win: WindowId, cols: usize, rows: usize) {
        if let Some(Win::Term(t)) = self.windows.get_mut(&win) {
            t.snap_to = Some((cols, rows));
            cx.redraw(win);
        }
        self.settings.cols = cols;
        self.settings.rows = rows;
        self.settings.save();
    }

    /// The window and place of the tab running `shell`.
    fn find_shell(&self, shell: u64) -> Option<(WindowId, usize)> {
        self.windows.iter().find_map(|(&id, w)| match w {
            Win::Term(t) => t.position(shell).map(|i| (id, i)),
            _ => None,
        })
    }

    fn close(&mut self, cx: &mut Cx, win: WindowId) {
        if let Some(Win::Term(t)) = self.windows.remove(&win) {
            for tab in &t.tabs {
                tab.session.hang_up();
            }
        }
        cx.close_window(win);
        let finds: Vec<WindowId> = self.windows.iter().filter(|(_, w)| matches!(w, Win::Find { target, .. } if *target == win)).map(|(&id, _)| id).collect();
        for id in finds {
            self.windows.remove(&id);
            cx.close_window(id);
        }
        if !self.windows.values().any(|w| matches!(w, Win::Term(_))) {
            if std::mem::take(&mut self.respawn) {
                self.open(cx, None, None);
                return;
            }
            // Nothing to come back to.
            self.remember(true);
            self.link.bye();
            cx.quit();
        }
    }

    /// Close the tab running `shell` (hanging it up); the window goes
    /// with its last tab.
    fn close_tab(&mut self, cx: &mut Cx, win: WindowId, shell: u64) {
        let step = self.closing(win, shell);
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let Some(i) = t.position(shell) else { return };
        if t.tabs.len() == 1 {
            return self.close(cx, win);
        }
        t.take(i).session.hang_up();
        // Its group goes with its last tab.
        t.tidy();
        cx.redraw(win);
        // (Undo brings a new shell there.)
        if let Some(step) = step {
            self.closed(shell, step);
        }
    }

    /// Close a tab, asking first if something is running in it. `why`
    /// (what asked for it) goes in the log with the question.
    fn close_tab_requested(&mut self, cx: &mut Cx, win: WindowId, shell: u64, why: &str) {
        let Some(Win::Term(t)) = self.windows.get(&win) else { return };
        let Some(i) = t.position(shell) else { return };
        let session = &t.tabs[i].session;
        match session.foreground().filter(|_| session.busy()) {
            Some(program) => {
                // (Each said whole: "this tab" and "this window" differ by
                // more than a word in some languages.)
                let message = if t.tabs.len() > 1 {
                    olo_kit::tr!("“{}” is still running in this tab. Close it anyway?", program)
                } else {
                    olo_kit::tr!("“{}” is still running in this window. Close it anyway?", program)
                };
                self.confirm_close(cx, win, Some(shell), message, why);
            }
            None => self.close_tab(cx, win, shell),
        }
    }

    /// Ask "Close it anyway?" about tab `shell` of `win` (None: the whole
    /// window), unless that's already being asked: then the question
    /// comes to the front again rather than another one over it.
    fn confirm_close(&mut self, cx: &mut Cx, win: WindowId, shell: Option<u64>, message: String, why: &str) {
        let asking = self.windows.iter().find_map(|(&id, w)| match w {
            Win::ConfirmClose { target, shell: s, .. } if *target == win && *s == shell => Some(id),
            _ => None,
        });
        if let Some(id) = asking {
            // Nobody asks twice on purpose: say where it came from.
            tracing::warn!(?shell, why, "asked again to close while asking already");
            return cx.activate(id);
        }
        tracing::info!(?shell, why, ask = %message, "asking before closing");
        let id = cx.open_window(WindowOptions::alert("Terminal", &message));
        self.windows.insert(id, Win::ConfirmClose { target: win, shell, message });
    }

    /// Close `window`, asking first if something is running in it.
    fn close_window_requested(&mut self, cx: &mut Cx, window: WindowId, why: &str) {
        match self.windows.get(&window) {
            Some(Win::Term(t)) => {
                let busy: Vec<String> = t.tabs.iter().filter(|x| x.session.busy()).filter_map(|x| x.session.foreground()).collect();
                let message = match busy.as_slice() {
                    [] => return self.close(cx, window),
                    [one] => olo_kit::tr!("“{}” is still running in this window. Close it anyway?", one),
                    [first, rest @ ..] => olo_kit::words::fill(
                        &olo_kit::words::count(
                            rest.len() as u64,
                            "“{}” and 1 other program are still running in this window. Close it anyway?",
                            "“{}” and {n} other programs are still running in this window. Close it anyway?",
                        ),
                        &[first],
                    ),
                };
                self.confirm_close(cx, window, None, message, why);
            }
            Some(
                Win::ConfirmClose { .. }
                | Win::Find { .. }
                | Win::Daemon(_)
                | Win::ConfirmStartOver { .. }
                | Win::ConfirmAutoApprove { .. }
                | Win::KeepGoingMessage { .. }
                | Win::RenameTab { .. }
                | Win::NameGroup { .. }
                | Win::ConfirmRemove { .. }
                | Win::Failed { .. },
            ) => {
                self.windows.remove(&window);
                cx.close_window(window);
            }
            Some(Win::Worktree(d)) => {
                d.stop();
                self.windows.remove(&window);
                cx.close_window(window);
            }
            Some(Win::Sudo(_)) => self.sudo_done(cx, window, Some(sudo_wire::Reply::Cancel)),
            None => cx.close_window(window),
        }
    }

    /// A tab's Add to Group menu: one of its window's groups (and first,
    /// in the tab's own menu, a new one: the menu bar has New Group…).
    fn add_to_group_menu(&self, win: WindowId, shell: u64, own: bool) -> Menu {
        let mut menu = Menu::new(if own { "Add to Group" } else { "Add Tab to Group" });
        if own {
            menu = menu.item("New Group…", format!("tab-new-group:{shell}"));
        }
        let Some(Win::Term(t)) = self.windows.get(&win) else { return menu };
        if t.groups.is_empty() {
            return if own { menu } else { menu.item("No Groups", "none").enabled(false) };
        }
        let current = t.position(shell).and_then(|i| t.tabs[i].group);
        if own {
            menu = menu.separator();
        }
        for (g, group) in t.groups.iter().enumerate() {
            menu = menu.item(&group.name, format!("tab-group:{shell}:{g}")).checked(current == Some(g));
        }
        menu
    }

    /// A tab's Move to Window menu: Terminal's other windows, by title.
    fn move_to_window_menu(&self, win: WindowId, shell: u64, own: bool) -> Menu {
        Menu::move_to_window(if own { "Move to Window" } else { "Move Tab to Window" }, self.other_windows(win).into_iter().map(|(title, target)| (title, format!("tab-to:{shell}:{target}"))))
    }

    /// Move Group to Window ▸, for group `g` of `win` (none: greyed).
    fn move_group_menu(&self, win: WindowId, g: Option<usize>) -> Menu {
        group_to_window_menu(g, self.other_windows(win))
    }

    /// The other Terminal windows, by title, each by its first tab's shell
    /// (what `tab-to` and `group-to` name it by).
    fn other_windows(&self, win: WindowId) -> Vec<(String, u64)> {
        self.windows
            .iter()
            .filter(|(id, _)| **id != win)
            .filter_map(|(_, w)| match w {
                // (A new window, not titled yet: its tab's, else Terminal.)
                Win::Term(t) => t.tabs.first().map(|x| {
                    let title = [&t.shown_title, &t.tab().title].into_iter().find(|s| !s.trim().is_empty()).cloned().unwrap_or_else(|| "Terminal".to_owned());
                    (title, x.session.id)
                }),
                _ => None,
            })
            .collect()
    }

    /// Group `g` of `win`, still a group, to the end of the window with
    /// tab `target`, the tab it showed (or its first) showing there;
    /// `win` goes if they were all it had.
    fn move_group_to(&mut self, cx: &mut Cx, win: WindowId, g: usize, target: u64) {
        let Some(to) = self.find_shell(target).map(|(w, _)| w).filter(|&w| w != win) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let Some(group) = t.groups.get(g).cloned() else { return };
        let shown = t.tab().session.id;
        let tabs = if t.tabs.iter().all(|x| x.group == Some(g)) {
            // Its window goes, its shells with the tabs.
            let Some(Win::Term(t)) = self.windows.remove(&win) else { return };
            cx.close_window(win);
            t.tabs
        } else {
            let mut tabs = Vec::new();
            while let Some(i) = t.tabs.iter().position(|x| x.group == Some(g)) {
                tabs.push(t.take(i));
            }
            t.tidy();
            cx.redraw(win);
            tabs
        };
        let Some(Win::Term(t)) = self.windows.get_mut(&to) else { return };
        if t.focused {
            t.tab().report_focus(false);
        }
        let (at, into) = (t.tabs.len(), t.groups.len());
        t.groups.push(group);
        for mut tab in tabs {
            tab.group = Some(into);
            tab.rang = false;
            t.tabs.push(tab);
        }
        t.active = t.position(shown).filter(|&i| i >= at).unwrap_or(at);
        if t.focused {
            t.tab().report_focus(true);
        }
        t.tidy();
        self.auto_group(cx, to);
        cx.redraw(to);
        cx.activate(to);
    }

    /// Group `g` of `win` into a window of its own, its tabs in it
    /// (`torn` off the strip: under the pointer).
    fn group_to_window(&mut self, cx: &mut Cx, win: WindowId, g: usize, torn: bool) -> Option<WindowId> {
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return None };
        let group = t.groups.get(g).cloned()?;
        if t.tabs.iter().all(|x| x.group == Some(g)) {
            return None;
        }
        let shown = t.tab().session.id;
        let (cols, rows) = t.grid();
        let mut tabs = Vec::new();
        while let Some(i) = t.tabs.iter().position(|x| x.group == Some(g)) {
            let mut tab = t.take(i);
            tab.group = Some(0);
            tabs.push(tab);
        }
        t.tidy();
        cx.redraw(win);
        let active = tabs.iter().position(|x| x.session.id == shown).unwrap_or(0);
        let mut options = self.window_options(cols, rows);
        options.under_pointer = torn;
        options.title = format!("{} — {}", group.name, tabs[active].title);
        let win = TermWin::new(tabs, active, Some((cols, rows)), vec![group]);
        options.restore_key = Some(restore_key(win.key));
        let id = cx.open_window(options);
        self.windows.insert(id, Win::Term(Box::new(win)));
        Some(id)
    }

    /// Window `window` let go on `onto`'s tab strip, at `place`: its tabs
    /// (and their groups) go in there, the one it showed showing, and it
    /// goes. Not inside one of `onto`'s groups unless it is that group.
    fn merge(&mut self, cx: &mut Cx, window: WindowId, onto: WindowId, place: usize) {
        if window == onto || !matches!(self.windows.get(&onto), Some(Win::Term(_))) {
            return;
        }
        let Some(Win::Term(from)) = self.windows.remove(&window) else { return };
        cx.close_window(window);
        let TermWin { tabs, groups, active, .. } = *from;
        let shown = tabs.get(active).map(|x| x.session.id);
        let Some(Win::Term(t)) = self.windows.get_mut(&onto) else { return };
        if t.focused {
            t.tab().report_focus(false);
        }
        let base = t.groups.len();
        t.groups.extend(groups);
        let mut at = place.min(t.tabs.len());
        // Not into the middle of a group of `onto`'s: after it.
        while at > 0 && at < t.tabs.len() && t.tabs[at].group.is_some() && t.tabs[at].group == t.tabs[at - 1].group {
            at += 1;
        }
        let n = tabs.len();
        for (k, mut tab) in tabs.into_iter().enumerate() {
            tab.group = tab.group.map(|g| g + base);
            tab.rang = false;
            t.tabs.insert(at + k, tab);
        }
        t.active = shown.and_then(|s| t.position(s)).unwrap_or(at.min(t.tabs.len() - n));
        if t.focused {
            t.tab().report_focus(true);
        }
        t.tidy();
        self.auto_group(cx, onto);
        cx.redraw(onto);
        cx.activate(onto);
    }

    /// Tab `shell` of `win` to the end of the window with tab `target`
    /// (out of its group: it may join its repository's there); `win`
    /// goes with its last tab.
    fn move_tab_to(&mut self, cx: &mut Cx, win: WindowId, shell: u64, target: u64) {
        let Some(to) = self.find_shell(target).map(|(w, _)| w).filter(|&w| w != win) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let Some(i) = t.position(shell) else { return };
        let mut tab = if t.tabs.len() == 1 {
            // Its window goes, the shell with the tab.
            let Some(Win::Term(mut t)) = self.windows.remove(&win) else { return };
            cx.close_window(win);
            t.tabs.remove(0)
        } else {
            let tab = t.take(i);
            t.tidy();
            cx.redraw(win);
            tab
        };
        tab.group = None;
        tab.rang = false;
        let Some(Win::Term(t)) = self.windows.get_mut(&to) else { return };
        if t.focused {
            t.tab().report_focus(false);
        }
        t.tabs.push(tab);
        t.active = t.tabs.len() - 1;
        self.auto_group(cx, to);
        cx.redraw(to);
        cx.activate(to);
    }

    /// Tabs ▸ Group's commands, a group chip's and a tab's (`…:GROUP`,
    /// `…:SHELL`); true if `command` was one. `name-group`, `ungroup` and
    /// `save-group` are for the group of the tab showing.
    fn group_command(&mut self, cx: &mut Cx, win: WindowId, command: &str) -> bool {
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return false };
        let (verb, arg) = command.split_once(':').unwrap_or((command, ""));
        let number = |s: &str| s.parse::<u64>().ok();
        let showing = t.tab().group;
        let g = match verb {
            "name-group" | "ungroup" | "save-group" => showing,
            _ => number(arg).map(|g| g as usize),
        }
        .filter(|&g| g < t.groups.len());
        match verb {
            "name-group" => {
                let shell = t.tab().session.id;
                self.name_group(cx, win, g, shell);
            }
            "group-rename" if g.is_some() => self.name_group(cx, win, g, 0),
            "tab-new-group" => {
                if let Some(shell) = number(arg) {
                    self.name_group(cx, win, None, shell);
                }
            }
            "group-new-tab" => {
                let Some(g) = g else { return true };
                let cwd = t.members(g).last().and_then(|&i| t.tabs[i].session.foreground_cwd());
                self.add_tab_at(cx, win, Start::Spawn { command: None, cwd }, Some(g));
            }
            "save-group" | "group-save" => {
                let Some(g) = g else { return true };
                let members = t.members(g);
                let tabs = members.iter().map(|&i| groups::SavedTab { cwd: t.tabs[i].session.cwd(), title: t.tabs[i].title.clone() }).collect();
                let active = members.iter().position(|&i| i == t.active).unwrap_or(0);
                let saved = groups::Saved { group: t.groups[g].clone(), tabs, active };
                match self.saved_groups.iter_mut().find(|x| x.group.name == saved.group.name) {
                    Some(x) => *x = saved,
                    None => self.saved_groups.push(saved),
                }
                self.saved_groups.sort_by_key(|x| x.group.name.to_lowercase());
                groups::store(&self.saved_groups);
            }
            "ungroup" | "group-ungroup" => {
                let Some(g) = g else { return true };
                for tab in t.tabs.iter_mut().filter(|x| x.group == Some(g)) {
                    tab.group = None;
                    tab.own_grouping = true;
                }
                t.tidy();
                cx.redraw(win);
            }
            "group-close" => {
                let Some(g) = g else { return true };
                let shells: Vec<u64> = t.members(g).into_iter().map(|i| t.tabs[i].session.id).collect();
                for shell in shells {
                    self.close_tab_requested(cx, win, shell, "the group's menu ▸ Close Group");
                }
            }
            "group-window" => {
                if let Some(g) = g {
                    self.group_to_window(cx, win, g, false);
                }
            }
            "tab-group" => {
                let Some((shell, g)) = arg.split_once(':').and_then(|(a, b)| Some((number(a)?, number(b)? as usize))) else { return true };
                if let Some(i) = t.position(shell).filter(|_| g < t.groups.len()) {
                    t.tabs[i].group = Some(g);
                    t.tabs[i].own_grouping = true;
                    t.tidy();
                    cx.redraw(win);
                }
            }
            "tab-ungroup" => {
                if let Some(i) = number(arg).and_then(|shell| t.position(shell)) {
                    t.tabs[i].group = None;
                    t.tabs[i].own_grouping = true;
                    t.tidy();
                    cx.redraw(win);
                }
            }
            "tab-tile-hide" => {
                if let Some(i) = number(arg).and_then(|shell| t.position(shell)) {
                    t.toggle_hidden_tiled(i);
                    cx.redraw(win);
                }
            }
            "tab-keep-going" => {
                if let Some(shell) = number(arg)
                    && let Some(i) = t.position(shell)
                {
                    let on = t.tabs[i].keep_going.is_none();
                    self.set_keep_going(cx, shell, on.then_some(None));
                    self.remember_soon(cx);
                }
            }
            "tab-keep-going-default" => {
                if let Some(i) = number(arg).and_then(|shell| t.position(shell))
                    && t.tabs[i].keep_going_own.take().is_some()
                {
                    tracing::info!(shell = t.tabs[i].session.id, "keep it going: Preferences' message");
                    cx.redraw(win);
                    self.remember_soon(cx);
                }
            }
            "tab-keep-going-message" => {
                if let Some(shell) = number(arg).filter(|&shell| t.position(shell).is_some()) {
                    self.ask_keep_going_message(cx, shell);
                }
            }
            "tab-rename" => {
                if let Some(shell) = number(arg).filter(|&shell| t.position(shell).is_some()) {
                    self.ask_tab_name(cx, shell);
                }
            }
            "tab-auto-approve" => {
                if let Some(shell) = number(arg)
                    && let Some(i) = t.position(shell)
                {
                    let on = t.tabs[i].auto_approve.is_none();
                    if on && olo_kit::agent::invoking() {
                        // Not a hand on this display: the person says.
                        let message = olo_kit::tr!(
                            "Turn on Auto Approve for \u{201c}{}\u{201d}?\n\nAnother program asked for it, not you. When the coding agent in this tab asks to go on (\u{201c}Do you want to proceed?\u{201d}), Terminal will answer Yes after {}\u{a0}seconds, unless you type in the tab or press Stop.",
                            t.tabs[i].title,
                            auto_approve_after().as_secs()
                        );
                        tracing::info!(shell, "auto approve: asked for through the commands socket; asking the person");
                        let id = cx.open_window(WindowOptions::alert("Terminal", &message));
                        self.windows.insert(id, Win::ConfirmAutoApprove { shell, message });
                    } else {
                        self.set_auto_approve(cx, shell, on);
                        self.remember_soon(cx);
                    }
                }
            }
            "tab-auto-approve-stop" => {
                if let Some(shell) = number(arg) {
                    self.auto_approve_stop(cx, shell);
                }
            }
            "tab-to" => {
                if let Some((shell, target)) = arg.split_once(':').and_then(|(a, b)| Some((number(a)?, number(b)?))) {
                    self.move_tab_to(cx, win, shell, target);
                }
            }
            "group-to" => {
                if let Some((g, target)) = arg.split_once(':').and_then(|(a, b)| Some((number(a)?, number(b)?))) {
                    self.move_group_to(cx, win, g as usize, target);
                }
            }
            _ => return false,
        }
        true
    }

    /// Tab `shell` into a window of its own (`torn` off the strip: under
    /// the pointer).
    fn detach(&mut self, cx: &mut Cx, win: WindowId, shell: u64, torn: bool) -> Option<WindowId> {
        // (Undo puts it back where it was.)
        let step = self.detaching(win, shell).filter(|_| matches!(self.windows.get(&win), Some(Win::Term(t)) if t.tabs.len() > 1));
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return None };
        let i = t.position(shell).filter(|_| t.tabs.len() > 1)?;
        let mut tab = t.take(i);
        cx.redraw(win);
        t.tidy();
        let (cols, rows) = (tab.session.size.cols, tab.session.size.rows);
        let mut options = self.window_options(cols, rows);
        options.under_pointer = torn;
        options.title = tab.title.clone();
        tab.rang = false;
        // Out of its group: it may join its repository's in its new window.
        tab.group = None;
        let win = TermWin::new(vec![tab], 0, Some((cols, rows)), Vec::new());
        options.restore_key = Some(restore_key(win.key));
        let id = cx.open_window(options);
        self.windows.insert(id, Win::Term(Box::new(win)));
        self.auto_group(cx, id);
        if let Some(step) = step {
            self.detached(step);
        }
        Some(id)
    }
}

pub(crate) const START_OVER: &str = "Starting olo-termd over ends every shell in it, and whatever is running in them. Start over?";

const FIND_W: f32 = 340.0;
const FIND_H: f32 = 2.0 * m::WINDOW_INSET + m::CONTROL_HEIGHT + m::SPACING + 4.0 * m::MARK_ROW + 3.0 * m::TIGHT + m::SPACING + m::CONTROL_HEIGHT;

impl Terminal {
    fn open_find(&mut self, cx: &mut Cx, target: WindowId) {
        if let Some((&id, _)) = self.windows.iter().find(|(_, w)| matches!(w, Win::Find { target: t, .. } if *t == target)) {
            cx.activate(id);
            return;
        }
        let (w, h) = (FIND_W as u32, FIND_H as u32);
        let field = FieldSpec { text: self.search.text.clone(), entered: Some(|t, cx, id| t.find_done(cx, id, true)), ..Default::default() };
        let id = cx.open_window(WindowOptions::new("Find", w, h).min_size(w, h).max_size(900, h).field(field));
        self.windows.insert(id, Win::Find { target });
    }

    /// Search `win`'s scrollback (its tab showing); the visual bell says
    /// there's no match.
    fn find_in(&mut self, cx: &mut Cx, win: WindowId) {
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let found = find::find(&mut t.tab().session.term.lock(), &self.search);
        if !found {
            t.tab_mut().bell = Some(Instant::now());
        }
        cx.redraw(win);
    }
}

impl Terminal {
    /// Keep It Going on for `shell`'s tab (`Some`: when it last said so,
    /// if ever) or off.
    pub(crate) fn set_keep_going(&mut self, cx: &mut Cx, shell: u64, on: Option<Option<u64>>) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let tab = &mut t.tabs[i];
        tab.keep_going = on.map(|said| {
            let timer = cx.repeating(keep_going_quiet(), move |t, cx| t.keep_going_turn(cx, shell));
            KeepGoing { since: Instant::now(), said, _timer: timer }
        });
        tracing::info!(shell, on = tab.keep_going.is_some(), "keep it going");
        cx.redraw(win);
    }

    /// Keep It Going's menu for `tab` (its own message, if it has one,
    /// over Preferences'): on or off, and what it says.
    pub(crate) fn keep_going_menu(&self, tab: &Tab) -> Menu {
        let shell = tab.session.id;
        let short = |s: &str| match s.char_indices().nth(KEEP_GOING_SHOWN) {
            Some((at, _)) => {
                // (At a word's end, if one isn't far back.)
                let cut = &s[..at];
                let cut = match cut.rfind(char::is_whitespace) {
                    Some(w) if !s[at..].starts_with(char::is_whitespace) && cut[..w].chars().count() > KEEP_GOING_SHOWN / 2 => &cut[..w],
                    _ => cut,
                };
                format!("\u{201c}{}\u{2026}\u{201d}", cut.trim_end_matches(|c: char| c.is_whitespace() || c == ','))
            }
            None => format!("\u{201c}{s}\u{201d}"),
        };
        let menu = Menu::new("Keep It Going")
            .item("On", format!("tab-keep-going:{shell}"))
            .checked(tab.keep_going.is_some())
            .enabled(tab.agent.is_some() || tab.keep_going.is_some())
            .separator()
            .item(olo_kit::tr!("Default Message ({})", short(&self.keep_going_says)), format!("tab-keep-going-default:{shell}"))
            .checked(tab.keep_going_own.is_none());
        let menu = match &tab.keep_going_own {
            Some(own) => menu.item(short(own), format!("tab-keep-going-message:{shell}")).checked(true),
            None => menu,
        };
        menu.item("Custom Message\u{2026}", format!("tab-keep-going-message:{shell}"))
    }

    /// Keep It Going ▸ Custom Message… for `shell`'s tab: the window asking
    /// what it says, its own message (or Preferences') in it, selected.
    fn ask_keep_going_message(&mut self, cx: &mut Cx, shell: u64) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get(&win) else { return };
        let tab = &t.tabs[i];
        let agent = tab.agent.map_or("the coding agent", |(a, _)| a.name());
        let about = format!("What Terminal types to {agent} in \u{201c}{}\u{201d} once it has stopped:", tab.title);
        let says = tab.keep_going_says(&self.keep_going_says).to_owned();
        if let Some((&id, _)) = self.windows.iter().find(|(_, w)| matches!(w, Win::KeepGoingMessage { shell: s, .. } if *s == shell)) {
            cx.activate(id);
            return;
        }
        let field = FieldSpec {
            text: says,
            hint: Some(self.keep_going_says.clone()),
            name: Some(olo_kit::words::tr("Keep It Going says").into()),
            select_all: true,
            entered: Some(|t, cx, id| t.keep_going_message_done(cx, id, true)),
            ..Default::default()
        };
        // (As tall as what it says: its frame lays its column out over
        // the window, as an alert's.)
        let text_w = KEEP_GOING_W as f32 - widgets::alert::ALERT_TEXT_X - m::WINDOW_INSET;
        let words = widgets::alert::paragraph_height(&about, text_w) + widgets::alert::paragraph_height(&keep_going_note(&self.keep_going_says), text_w);
        let h = 2.0 * m::WINDOW_INSET + m::LABEL_ROW + 2.0 * m::TIGHT + 2.0 * m::SPACING + 2.0 * m::CONTROL_HEIGHT + words;
        let id = cx.open_window(WindowOptions::dialog("Keep It Going", KEEP_GOING_W, h.ceil() as u32).field(field));
        self.windows.insert(id, Win::KeepGoingMessage { shell, about });
    }

    /// The Keep It Going window answered: the tab's own message (none, if
    /// left empty or as Preferences has it), Keep It Going on; or not.
    pub(crate) fn keep_going_message_done(&mut self, cx: &mut Cx, window: WindowId, ok: bool) {
        let Some(Win::KeepGoingMessage { shell, .. }) = self.windows.remove(&window) else { return };
        // (What its field says, before the window goes.)
        let says = cx.field_text(window).trim().to_owned();
        cx.close_window(window);
        if !ok {
            return;
        }
        let own = (!says.is_empty() && says != self.keep_going_says).then_some(says);
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let tab = &mut t.tabs[i];
        tracing::info!(shell, own = own.is_some(), "keep it going: its own message");
        tab.keep_going_own = own;
        let off = tab.keep_going.is_none();
        cx.redraw(win);
        if off {
            self.set_keep_going(cx, shell, Some(None));
        }
        self.remember_soon(cx);
    }

    /// Rename Tab… for `shell`'s tab: the window asking its name, the one
    /// it goes by now in it, selected; the title it would have without
    /// one as the field's hint.
    fn ask_tab_name(&mut self, cx: &mut Cx, shell: u64) {
        if let Some((&id, _)) = self.windows.iter().find(|(_, w)| matches!(w, Win::RenameTab { shell: s, .. } if *s == shell)) {
            cx.activate(id);
            return;
        }
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get(&win) else { return };
        let tab = &t.tabs[i];
        let initial = tab.title.clone();
        let auto = tab.auto_title();
        let about = olo_kit::tr!("The name the tab “{}” goes by, whatever runs in it:", tab.title).to_string();
        let field = FieldSpec {
            text: initial.clone(),
            hint: Some(auto),
            name: Some(olo_kit::words::tr("Tab name").into()),
            select_all: true,
            entered: Some(|t, cx, id| t.tab_name_done(cx, id, true)),
            ..Default::default()
        };
        let id = cx.open_window(WindowOptions::dialog("Rename Tab", KEEP_GOING_W, 1).field(field));
        self.windows.insert(id, Win::RenameTab { shell, about, initial });
    }

    /// Clearing the name lets the program set the title again.
    pub(crate) fn tab_name_done(&mut self, cx: &mut Cx, window: WindowId, ok: bool) {
        let Some(Win::RenameTab { shell, initial, .. }) = self.windows.remove(&window) else { return };
        let name = cx.field_text(window);
        cx.close_window(window);
        if !ok {
            return;
        }
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let tab = &mut t.tabs[i];
        tab.own_title = tab_name(&name, &initial, tab.own_title.is_some());
        tracing::info!(shell, own = tab.own_title.is_some(), "tab renamed");
        retitle(cx, win, t);
        cx.redraw(win);
        cx.activate(win);
        self.remember_soon(cx);
    }

    /// Something happened in `shell`'s tab: its quiet starts again.
    fn keep_going_activity(&mut self, shell: u64) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        if let Some(Win::Term(t)) = self.windows.get_mut(&win)
            && let Some(k) = t.tabs[i].keep_going.as_mut()
        {
            k.since = Instant::now();
        }
    }

    /// Keep It Going's timer for `shell`: says "please continue" if the
    /// tab has been quiet long enough, its agent's turn is over and it
    /// hasn't said so within the hour. How long till it looks again
    /// (None: off, or the tab gone).
    fn keep_going_turn(&mut self, cx: &mut Cx, shell: u64) -> Option<std::time::Duration> {
        let (win, i) = self.find_shell(shell)?;
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return None };
        let tab = &mut t.tabs[i];
        let says = tab.keep_going_says(&self.keep_going_says).to_owned();
        let idle = matches!(tab.agent, Some((_, State::Idle)));
        let k = tab.keep_going.as_mut()?;
        let (quiet, enough) = (k.since.elapsed(), keep_going_quiet());
        if quiet < enough {
            return Some(enough - quiet);
        }
        let now = epoch_secs();
        if let Some(said) = k.said
            && now.saturating_sub(said) < KEEP_GOING_EVERY.as_secs()
        {
            return Some(std::time::Duration::from_secs(KEEP_GOING_EVERY.as_secs() - now.saturating_sub(said)));
        }
        // Working, asking a question (its answer is the person's), or no
        // agent at all: not now. Nor anything but its own prompt showing
        // (read now): a chooser would take the Return as a choice.
        let at_prompt = match tab.agent {
            Some((agent, State::Idle)) => agent::at_prompt(agent, &agent::screen_text(&tab.session.term.lock())),
            _ => false,
        };
        if !at_prompt {
            if idle {
                tracing::info!(shell, "keep it going: not at its prompt (a chooser?); not now");
            }
            return Some(enough);
        }
        let k = tab.keep_going.as_mut()?;
        k.said = Some(now);
        k.since = Instant::now();
        tab.session.write(says.as_bytes().to_vec());
        tracing::info!(shell, "keep it going: said \"{says}\"");
        // Its Return a moment after, as a person types it (all at once, a
        // TUI may take it as pasted text, the Return a new line in it).
        cx.later(std::time::Duration::from_millis(150), move |t, _| {
            if let Some((win, i)) = t.find_shell(shell)
                && let Some(Win::Term(w)) = t.windows.get(&win)
            {
                w.tabs[i].session.write(b"\r".to_vec());
            }
        });
        self.remember_soon(cx);
        Some(enough)
    }

    /// Auto Approve on for `shell`'s tab, or off. On, a question already
    /// showing is answered as one that has just come.
    pub(crate) fn set_auto_approve(&mut self, cx: &mut Cx, shell: u64, on: bool) {
        self.set_auto_approve_from(cx, shell, on, None);
    }

    /// The same, `stopped` the question the person had stopped before
    /// Terminal restarted (still theirs, if it's still asked).
    fn set_auto_approve_from(&mut self, cx: &mut Cx, shell: u64, on: bool, stopped: Option<u64>) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let tab = &mut t.tabs[i];
        if on == tab.auto_approve.is_some() {
            return;
        }
        tab.auto_approve = on.then_some(AutoApprove { pending: None, approved: 0, theirs: stopped });
        tracing::info!(shell, on, "auto approve");
        // (Read now, whether or not the agent's been seen yet: after a
        // restart it hasn't.)
        let ask = if on { tab.agent().and_then(|a| agent::approvable_for(a, &agent::screen_text(&tab.session.term.lock()))) } else { None };
        cx.redraw(win);
        if let Some(ask) = ask {
            self.auto_approve_asking(cx, agent::Asking(shell, Some(ask)));
        }
    }

    /// `shell`'s agent asks a question Auto Approve may answer (or none
    /// now): it's waited on, a new one from the start.
    fn auto_approve_asking(&mut self, cx: &mut Cx, agent::Asking(shell, ask): agent::Asking) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let Some(a) = t.tabs[i].auto_approve.as_mut() else { return };
        match ask {
            None => {
                if a.pending.take().is_some() {
                    cx.redraw(win);
                }
            }
            Some(ask) if a.pending.as_ref().is_some_and(|p| p.key == ask.key) => {}
            // A question the person stopped stays theirs for as long as what stands is the same by the key
            // it had before (its newer key is of the rows read of it, which change with the pane's size): the
            // countdown goes by the newer key, a Stop is never lost to it.
            Some(ask) if a.pending.as_ref().is_some_and(|p| p.stopped && p.was == ask.was) => {
                if let Some(p) = a.pending.as_mut() {
                    p.key = ask.key;
                }
            }
            // Stopped before Terminal restarted: still theirs.
            // (By the key it has now, or the one a build before this one's saved: `Ask::was`.)
            Some(ask) if a.theirs == Some(ask.key.max(1)) || a.theirs == Some(ask.was.max(1)) => {
                tracing::info!(shell, question = ask.question, "auto approve: stopped before the restart; still the person's");
                a.pending = Some(Pending { key: ask.key, was: ask.was, question: ask.question, due: Instant::now(), stopped: true, misses: 0, moved: false, _timer: Timer::none() });
            }
            Some(ask) => {
                a.theirs = None;
                let key = ask.key;
                // (Looked at once now, then as often as it says.)
                let timer = cx.repeating(std::time::Duration::ZERO, move |t, cx| t.auto_approve_tick(cx, shell, key));
                tracing::info!(shell, question = ask.question, "auto approve: waiting {} s to answer Yes", auto_approve_after().as_secs());
                a.pending = Some(Pending { key, was: ask.was, question: ask.question, due: Instant::now() + auto_approve_after(), stopped: false, misses: 0, moved: false, _timer: timer });
                cx.redraw(win);
            }
        }
    }

    /// Auto Approve's timer for question `key` in `shell`'s tab: its pane
    /// counts down each second, and once it's due the question (still
    /// there, still with Yes chosen) is answered. How long till it looks
    /// again (None: done, stopped, or another question).
    fn auto_approve_tick(&mut self, cx: &mut Cx, shell: u64, key: u64) -> Option<std::time::Duration> {
        let (win, i) = self.find_shell(shell)?;
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return None };
        let title = t.tabs[i].title.clone();
        let tab = &mut t.tabs[i];
        let p = tab.auto_approve.as_ref()?.pending.as_ref().filter(|p| p.key == key && !p.stopped)?;
        let left = p.due.saturating_duration_since(Instant::now());
        cx.redraw(win);
        if !left.is_zero() {
            // (To the next whole second shown.)
            let frac = left.as_secs_f32().fract();
            return Some(std::time::Duration::from_secs_f32(if frac > 0.0 { frac } else { 1.0 }));
        }
        // Looked at again now: the same question, its agent still there
        // (a few looks, a moment apart: the screen may be read as it's
        // drawn), and its yes for this once under the mark. Where that
        // yes is further down (Claude Code's read outside the working
        // directories: the fourth), the mark is moved there first, once,
        // and Return is only for a mark seen to stand on it.
        let now = tab.agent().and_then(|a| agent::approvable_for(a, &agent::screen_text(&tab.session.term.lock())));
        let a = tab.auto_approve.as_mut()?;
        if let Some(ask) = now.as_ref().filter(|n| n.key == key && n.down > 0) {
            let p = a.pending.as_mut()?;
            if !p.moved {
                p.moved = true;
                tracing::info!(shell, question = p.question, answers = ask.down, "auto approve: its yes for this once is further down; the mark moved to it");
                tab.session.write("\x1b[B".repeat(ask.down).into_bytes());
                return Some(std::time::Duration::from_millis(350));
            }
        }
        if !now.as_ref().is_some_and(|n| n.key == key && n.down == 0) {
            let p = a.pending.as_mut()?;
            p.misses += 1;
            if p.misses < 5 {
                return Some(std::time::Duration::from_millis(200));
            }
            tracing::info!(shell, question = p.question, "auto approve: the question changed before it was due; not answered");
            a.pending = None;
            return None;
        }
        let p = a.pending.take()?;
        tab.session.write(b"\r".to_vec());
        a.approved += 1;
        tracing::info!(shell, question = p.question, tab = title, "auto approve: answered Yes");
        None
    }

    /// The person typed in `shell`'s tab, or pressed Stop: the question
    /// waiting is theirs.
    pub(crate) fn auto_approve_stop(&mut self, cx: &mut Cx, shell: u64) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        if let Some(p) = t.tabs[i].auto_approve.as_mut().and_then(|a| a.pending.as_mut()).filter(|p| !p.stopped) {
            p.stopped = true;
            tracing::info!(shell, question = p.question, "auto approve: stopped; the person answers");
            cx.redraw(win);
        }
    }

    /// The tabs that wait for the person (an agent that needs an answer,
    /// or is done, in a tab not looked at since: `Tab::attention`), the
    /// longest waiting first, each with what waits ("Claude Code needs
    /// your answer", as its note says), where (its tab) and how it's shown
    /// (`--show-shell ID`), said when it changes: Deskbar's red dot beside
    /// Terminal, and each listed in Notifications' "Waiting in apps" and
    /// the Inbox, where a click goes to its window and tab
    /// (`Notifier::waiting`; Ben, 2026-11-19: "it doesn't take me to the
    /// specific terminal window + tab that has the activity").
    pub(crate) fn say_waiting(&mut self) {
        // (Asked each frame: the words are made only when what they're
        // made of changed, told by its hash; with no tab waiting, nothing.)
        let made_of = waits_made_of(self.windows.values().filter_map(|w| if let Win::Term(t) = w { Some(t) } else { None }).flat_map(|t| {
            t.tabs.iter().filter(|tab| tab.attention).map(move |tab| (tab.session.id, tab.attention_for, tab.title.as_str(), tab.group.and_then(|g| t.groups.get(g)).map(|g| g.name.as_str())))
        }));
        if self.waiting_made_of == made_of {
            return;
        }
        self.waiting_made_of = made_of;
        let mut waits: Vec<(Instant, Waits)> = Vec::new();
        for w in self.windows.values() {
            let Win::Term(t) = w else { continue };
            for tab in t.tabs.iter().filter(|tab| tab.attention) {
                let Some((agent, state, since)) = tab.attention_for else { continue };
                let what = match state {
                    State::Blocked => olo_kit::tr!("{} needs your answer", agent.name()),
                    _ => olo_kit::tr!("{} is waiting for you", agent.name()),
                };
                let place = match tab.group.and_then(|g| t.groups.get(g)) {
                    Some(g) => format!("{} — {}", g.name, tab.title),
                    None => tab.title.clone(),
                };
                waits.push((since, Waits { what, place, shows: vec![SHOW_SHELL.to_owned(), tab.session.id.to_string()] }));
            }
        }
        waits.sort_by_key(|(since, w)| (*since, w.shows.clone()));
        let waits: Vec<Waits> = waits.into_iter().map(|(_, w)| w).collect();
        if self.waiting_said != waits {
            self.waiting_said = waits.clone();
            self.notifier.waiting(waits);
        }
    }

    /// A tab's agent started, stopped or moved on: show it, and say so
    /// when it now needs the person and they aren't looking at it.
    fn agent_changed(&mut self, cx: &mut Cx, agent::Report(shell, now): agent::Report) {
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let seen = t.focused && i == t.active;
        let tab = &mut t.tabs[i];
        let before = tab.agent;
        tab.agent = now;
        if now.is_some() {
            tab.agent_title_until = None;
        } else if tab.agent_title.take().is_some() {
            retitle(cx, win, t);
        }
        let tab = &mut t.tabs[i];
        cx.redraw(win);
        let wants = match (before, now) {
            (_, Some((agent, State::Blocked))) => Some((agent, State::Blocked)),
            (Some((_, State::Working | State::Blocked)), Some((agent, State::Idle))) => Some((agent, State::Idle)),
            _ => None,
        };
        let Some((agent, state)) = wants.filter(|_| !seen) else {
            // Answered or moving again: the note has had its day.
            if let Some(id) = self.notes.remove(&shell) {
                self.notifier.close(id);
            }
            return;
        };
        tab.attention = true;
        tab.attention_for = Some((agent, state, Instant::now()));
        tab.attention_seen = None;
        // Its window's tab gets the red dot too, until this tab is looked
        // at (`Tab::look_at`; said in the window's body).
        if !t.unread_said {
            t.unread_said = true;
            cx.mark_unread(win, true);
        }
        self.say_waiting();
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let tab = &mut t.tabs[i];
        let place = match tab.group.and_then(|g| t.groups.get(g)) {
            Some(g) => format!("{} — {}", g.name, tab.title),
            None => tab.title.clone(),
        };
        let folder = tab.session.cwd().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()));
        let body = match folder {
            Some(f) => format!("In “{place}”, in {f}."),
            None => format!("In “{place}”."),
        };
        let (summary, kind) = match state {
            State::Blocked => (olo_kit::tr!("{} needs your answer", agent.name()), NoteKind::Important),
            _ => (olo_kit::tr!("{} is waiting for you", agent.name()), NoteKind::Information),
        };
        let body = match tab.auto_approve.as_ref().and_then(|a| a.pending.as_ref()).filter(|p| state == State::Blocked && !p.stopped) {
            Some(p) => olo_kit::tr!("{} Auto Approve answers Yes in {} s.", body, p.due.saturating_duration_since(Instant::now()).as_secs_f32().ceil()),
            None => body,
        };
        // (Shown by a click whenever: while the note is open, its action;
        // closed since, as the agent went on, or after Terminal or the
        // notifications centre started again, the centre starts
        // `olo-terminal --show-shell ID`, which this Terminal takes.)
        let note = Note::new(summary).body(body).kind(kind).action("default", "Show").shows([SHOW_SHELL.to_owned(), shell.to_string()]);
        let id = self.notifier.show(self.notes.get(&shell).copied(), note);
        self.notes.insert(shell, id);
    }
}

/// What `say_waiting`'s words are made of (each waiting tab's shell, its
/// agent and how it stood, its title and group), as a hash: asked each
/// frame, so the words are made only when it changes.
fn waits_made_of<'a>(tabs: impl Iterator<Item = (u64, Option<(Agent, State, Instant)>, &'a str, Option<&'a str>)>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for tab in tabs {
        tab.hash(&mut h);
    }
    h.finish()
}

const NAME_W: f32 = 340.0;
const NAME_H: f32 = 2.0 * m::WINDOW_INSET + m::CONTROL_HEIGHT + 2.0 * m::SPACING + ui::SWATCH + m::SPACING + m::CONTROL_HEIGHT;

impl Terminal {
    /// Saved group `i`: where it is open, its first tab; else at the end
    /// of `into` (the window it was chosen in), a shell in each of its
    /// tabs' folders; else in a window of its own.
    fn open_group(&mut self, cx: &mut Cx, i: usize, into: Option<WindowId>) {
        let Some(saved) = self.saved_groups.get(i).cloned() else { return };
        let open = self.windows.iter().find_map(|(&id, w)| match w {
            Win::Term(x) => x.groups.iter().position(|g| g.name == saved.group.name).map(|g| (id, g)),
            _ => None,
        });
        if let Some((id, g)) = open {
            if let Some(Win::Term(t)) = self.windows.get_mut(&id)
                && let Some(&first) = t.members(g).first()
            {
                t.select(first);
                cx.redraw(id);
            }
            return cx.activate(id);
        }
        let mut starts: Vec<Start> = saved.tabs.iter().map(|t| Start::Spawn { command: None, cwd: t.cwd.clone().filter(|d| d.is_dir()) }).collect();
        if starts.is_empty() {
            starts.push(Start::Spawn { command: None, cwd: None });
        }
        let n = starts.len();
        let Some((win, (cols, rows))) = into.and_then(|w| match self.windows.get(&w) {
            Some(Win::Term(t)) => Some((w, t.grid())),
            _ => None,
        }) else {
            let (cols, rows) = (self.settings.cols, self.settings.rows);
            let options = self.window_options(cols, rows);
            self.add(cx, options, Size { cols, rows }, Some((cols, rows)), starts, saved.active, (vec![saved.group], vec![(Some(0), false, false); n]), None);
            return;
        };
        let tabs: Vec<Tab> = starts.into_iter().map(|s| self.start(cx, Size { cols, rows }, s)).collect();
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let g = t.groups.len();
        t.groups.push(saved.group);
        let first = t.tabs.len();
        for mut tab in tabs {
            tab.group = Some(g);
            t.tabs.push(tab);
        }
        t.select(first + saved.active.min(n - 1));
        t.tidy();
        cx.redraw(win);
        cx.activate(win);
    }

    /// The Group window for `target`'s group `group`, else for a new group
    /// of its tab `tab`.
    fn name_group(&mut self, cx: &mut Cx, target: WindowId, group: Option<usize>, tab: u64) {
        let Some(Win::Term(t)) = self.windows.get(&target) else { return };
        let (name, color) = match group.and_then(|g| t.groups.get(g)) {
            Some(g) => (g.name.clone(), g.color),
            None => {
                let all: Vec<&Group> = self.windows.values().filter_map(|w| if let Win::Term(x) = w { Some(x) } else { None }).flat_map(|x| x.groups.iter()).collect();
                let names: Vec<&str> = all.iter().map(|g| g.name.as_str()).chain(self.saved_groups.iter().map(|g| g.group.name.as_str())).collect();
                let used: Vec<usize> = t.groups.iter().map(|g| g.color).collect();
                // In a repository: its name.
                let repo = t.position(tab).and_then(|i| t.tabs[i].repo.as_ref()).map(|r| r.name.clone());
                (repo.unwrap_or_else(|| groups::new_name(&names)), groups::new_color(&used))
            }
        };
        if let Some((&id, _)) = self.windows.iter().find(|(_, w)| matches!(w, Win::NameGroup { target: t, .. } if *t == target)) {
            self.windows.remove(&id);
            cx.close_window(id);
        }
        // The name it would have, selected: typing gives it another.
        let field = FieldSpec { text: name, select_all: true, entered: Some(|t, cx, id| t.name_group_done(cx, id, true)), ..Default::default() };
        let id = cx.open_window(WindowOptions::new("Group", NAME_W as u32, NAME_H as u32).min_size(NAME_W as u32, NAME_H as u32).max_size(NAME_W as u32, NAME_H as u32).field(field));
        self.windows.insert(id, Win::NameGroup { target, group, tab, color });
    }

    /// The Group window answered: name (or make) the group, or not.
    pub(crate) fn name_group_done(&mut self, cx: &mut Cx, window: WindowId, ok: bool) {
        let Some(Win::NameGroup { color, group, tab, target }) = self.windows.get(&window) else { return };
        let (name, color, group, tab, target) = (cx.field_text(window).trim().to_owned(), *color, *group, *tab, *target);
        if ok && name.is_empty() {
            return;
        }
        self.windows.remove(&window);
        cx.close_window(window);
        if !ok {
            return;
        }
        let Some(Win::Term(t)) = self.windows.get_mut(&target) else { return };
        match group.filter(|&g| g < t.groups.len()) {
            Some(g) => {
                // A saved group renamed here keeps its saved tabs under the new name.
                if let Some(s) = self.saved_groups.iter_mut().find(|s| s.group.name == t.groups[g].name) {
                    s.group.name = name.clone();
                    s.group.color = color;
                    groups::store(&self.saved_groups);
                }
                let g = &mut t.groups[g];
                (g.name, g.color, g.auto) = (name, color, false);
            }
            None => {
                let Some(i) = t.position(tab) else { return };
                // Its repository's, if it's in one (its worktrees in the group's menu).
                let repo = t.tabs[i].repo.as_ref().map(|r| r.main.clone());
                t.groups.push(Group { name, color, repo, auto: false });
                t.tabs[i].group = Some(t.groups.len() - 1);
                t.tabs[i].own_grouping = true;
                t.tidy();
            }
        }
        cx.redraw(target);
        cx.activate(target);
    }
}

// ---- sudo's password (sudo.rs) ---------------------------------------------

impl Terminal {
    /// The tab process `pid` runs in (its shell is an ancestor), and the
    /// coding agent that started it, if one did.
    fn requester(&self, pid: i32) -> (Option<(WindowId, usize)>, Option<Agent>) {
        let mut agent = None;
        for p in sudo::ancestors(pid) {
            let tab = self.windows.iter().find_map(|(&id, w)| match w {
                Win::Term(t) => t.tabs.iter().position(|x| x.session.shared.shell() == Some(p)).map(|i| (id, i)),
                _ => None,
            });
            if tab.is_some() {
                return (tab, agent);
            }
            agent = agent.or_else(|| agent::which(p));
        }
        (None, agent)
    }

    fn sudo_window(&self, conn: u64) -> Option<WindowId> {
        self.windows.iter().find_map(|(&id, w)| matches!(w, Win::Sudo(r) if r.conn == conn).then_some(id))
    }

    fn sudo_event(&mut self, cx: &mut Cx, e: sudo::Event) {
        match e {
            sudo::Event::Begin { conn, pid, stream, args, tty, quiet, approval } => {
                let (tab, who) = self.requester(pid);
                let title = tab.and_then(|(id, i)| match self.windows.get(&id) {
                    Some(Win::Term(t)) => Some(t.tabs[i].current_title()),
                    _ => None,
                });
                let mut r = sudo::Request::new(conn, stream, &args, who, title);
                r.quiet = quiet;
                // Typed at a shell, with the window turned off: there.
                if tty && !self.settings.sudo_window && !quiet {
                    return r.reply(&sudo_wire::Reply::Pass);
                }
                // (Approved without asking: said first, so that sudo starts
                // nothing that looks for the person. Ben, 2026-11-20:
                // "it still starts the ir camera etc. for a few seconds
                // before it stops and approves".)
                if approval.is_some() {
                    r.reply(&sudo_wire::Reply::Approved);
                }
                r.reply(&sudo_wire::Reply::Go);
                // Approved without asking: sudo gets the password when
                // it asks for it.
                if approval.is_some() {
                    r.approval = approval;
                    tracing::info!(command = ?args, agent = ?who.map(Agent::name), "sudo approved without asking");
                    self.sudo_approved.insert(conn, (Box::new(r), tab.map(|(id, _)| id)));
                    return;
                }
                tracing::info!(command = ?args, agent = ?who.map(Agent::name), "sudo asks for a password");
                self.sudo_ask(cx, r, tab.map(|(id, _)| id));
            }
            sudo::Event::Said(conn, said) if self.sudo_approved.contains_key(&conn) => {
                let Some((mut r, over)) = self.sudo_approved.remove(&conn) else { return };
                match r.approved(said) {
                    sudo::Approved::Waiting => {
                        self.sudo_approved.insert(conn, (r, over));
                    }
                    sudo::Approved::Done(ok) => {
                        let what = r.summary();
                        tracing::info!(ok, what, "sudo approved without asking: done");
                        // Quietly, so it doesn't pass unseen.
                        let title = if ok { "Approved without asking" } else { "sudo said no" };
                        let mut note = Note::new(title).body(what);
                        note.silent = true;
                        self.notifier.show(None, note);
                    }
                    sudo::Approved::AskPerson if r.quiet => {
                        tracing::warn!(what = r.summary(), "sudo -n approved without asking: the password didn't do");
                        r.reply(&sudo_wire::Reply::Cancel);
                    }
                    sudo::Approved::AskPerson => {
                        tracing::warn!(what = r.summary(), "sudo approved without asking: the password didn't do; asking");
                        self.sudo_ask(cx, *r, over);
                    }
                }
            }
            sudo::Event::Said(conn, said) => {
                let Some(id) = self.sudo_window(conn) else { return };
                let Some(Win::Sudo(r)) = self.windows.get_mut(&id) else { return };
                if r.said(said) {
                    self.sudo_done(cx, id, None);
                } else {
                    // (The key answered before sudo asked.)
                    r.answer_with_key(cx, Some(id));
                    cx.redraw(id);
                }
            }
            sudo::Event::KeyWaiting(conn) => {
                if let Some(id) = self.sudo_window(conn)
                    && let Some(Win::Sudo(r)) = self.windows.get_mut(&id)
                {
                    r.key_waiting();
                    cx.redraw(id);
                }
            }
            sudo::Event::Key(conn, said) => {
                if let Some(id) = self.sudo_window(conn)
                    && let Some(Win::Sudo(r)) = self.windows.get_mut(&id)
                {
                    tracing::info!(what = r.summary(), ok = said.is_ok(), "sudo: the security key answered");
                    r.key_said(said, cx, Some(id));
                    cx.redraw(id);
                }
            }
            sudo::Event::Touch(conn) => {
                if let Some(id) = self.sudo_window(conn)
                    && let Some(Win::Sudo(r)) = self.windows.get_mut(&id)
                {
                    r.touch();
                    cx.redraw(id);
                }
            }
            sudo::Event::Gone(conn) => {
                self.sudo_approved.remove(&conn);
                if let Some(id) = self.sudo_window(conn) {
                    self.sudo_done(cx, id, None);
                }
            }
        }
    }

    /// Ask the person for sudo's password, in an alert over `over` (else
    /// the front window).
    fn sudo_ask(&mut self, cx: &mut Cx, mut r: sudo::Request, over: Option<WindowId>) {
        let _ = over;
        let id = cx.open_window(sudo::window_options());
        r.wait_for_key(cx.proxy());
        self.windows.insert(id, Win::Sudo(Box::new(r)));
        cx.activate(id);
    }

    /// Close a sudo window, telling sudo `reply` first.
    fn sudo_done(&mut self, cx: &mut Cx, window: WindowId, reply: Option<sudo_wire::Reply>) {
        if let Some(Win::Sudo(mut r)) = self.windows.remove(&window) {
            if let Some(reply) = reply {
                r.reply(&reply);
            }
            r.clear(cx, Some(window));
        }
        cx.close_window(window);
    }
}

impl Terminal {
    /// Button `choice` of alert window `window` (Return, Escape, a click).
    pub(crate) fn alert_chosen(&mut self, cx: &mut Cx, window: WindowId, choice: usize) {
        match self.windows.get(&window) {
            Some(&Win::ConfirmClose { target, shell, .. }) => {
                self.windows.remove(&window);
                cx.close_window(window);
                if choice == 1 {
                    match shell {
                        Some(shell) => self.close_tab(cx, target, shell),
                        None => self.close(cx, target),
                    }
                }
            }
            Some(Win::ConfirmRemove { .. }) => {
                let Some(Win::ConfirmRemove { main, path, .. }) = self.windows.remove(&window) else { return };
                cx.close_window(window);
                if choice == 1 {
                    self.remove_worktree(cx, main, path);
                }
            }
            Some(Win::Failed { .. }) => {
                self.windows.remove(&window);
                cx.close_window(window);
            }
            Some(&Win::ConfirmAutoApprove { shell, .. }) => {
                self.windows.remove(&window);
                cx.close_window(window);
                // (Turn On is the first; Cancel, Return's and Escape's.)
                if choice == 0 {
                    self.set_auto_approve(cx, shell, true);
                    self.remember_soon(cx);
                } else {
                    tracing::info!(shell, "auto approve: not turned on (the person said no)");
                }
            }
            Some(&Win::ConfirmStartOver { target }) => {
                self.windows.remove(&window);
                cx.close_window(window);
                if choice == 1
                    && let Some(Win::Daemon(d)) = self.windows.get_mut(&target)
                {
                    self.respawn = true;
                    // Its shells go for good: not kept for next time.
                    self.link.starting_over();
                    d.start_over(cx.proxy());
                }
            }
            _ => {}
        }
    }

    /// What was done in the Terminal Daemon window.
    pub(crate) fn daemon_action(&mut self, cx: &mut Cx, window: WindowId, action: daemon::Action) {
        match action {
            daemon::Action::ConfirmStartOver => {
                let id = cx.open_window(WindowOptions::alert("Terminal", START_OVER));
                self.windows.insert(id, Win::ConfirmStartOver { target: window });
            }
            daemon::Action::Show(shell) => match self.find_shell(shell.id) {
                Some((id, i)) => {
                    if let Some(Win::Term(t)) = self.windows.get_mut(&id) {
                        t.select(i);
                    }
                    cx.activate(id);
                    cx.redraw(id);
                }
                None => {
                    self.reopen(cx, vec![Start::Attach { id: shell.id, pid: (shell.pid > 0).then_some(shell.pid), cwd: None }], Some(&shell), None, 0, Default::default(), None);
                }
            },
        }
    }

    /// The sudo window's answer: its password, or no.
    pub(crate) fn sudo_choice(&mut self, cx: &mut Cx, window: WindowId, choice: sudo::Choice) {
        match choice {
            sudo::Choice::Authenticate => {
                if let Some(Win::Sudo(r)) = self.windows.get_mut(&window) {
                    r.answer(cx, window);
                    cx.redraw(window);
                }
            }
            sudo::Choice::Cancel => self.sudo_done(cx, window, Some(sudo_wire::Reply::Cancel)),
        }
    }

    /// Files dropped on a terminal are typed as their paths (quoted for
    /// the shell, as macOS's Terminal does), text as if pasted.
    pub(crate) fn dropped(&mut self, cx: &mut Cx, window: WindowId, paths: &[PathBuf], text: Option<&str>) {
        let Some(Win::Term(t)) = self.windows.get(&window) else { return };
        let text = if paths.is_empty() { text.unwrap_or_default().to_owned() } else { paths.iter().map(|p| shell_quote(&p.to_string_lossy())).collect::<Vec<_>>().join(" ") + " " };
        view::paste(&t.tab().session, &text);
        cx.activate(window);
    }

    pub(crate) fn menus(&self, window: WindowId) -> Option<Vec<Menu>> {
        let Some(Win::Term(t)) = self.windows.get(&window) else { return None };
        let has_selection = t.tab().session.has_selection();
        let size = t.grid();
        let several = t.tabs.len() > 1;
        let mut window_size = Menu::new("Window Size");
        for (c, r) in [(80, 24), (80, 25), (80, 40), (120, 25), (120, 40), (132, 25), (132, 50)] {
            window_size = window_size.item(format!("{c} × {r}"), format!("grid-{c}x{r}")).checked(size == (c, r));
        }
        // (The text's size, as it is and as its pane's Appearance has
        // it: Bigger and Smaller step through the pane's sizes.)
        let text_size = self.settings.text_size;
        const NUMBERS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
        let shell = t.tab().session.id;
        let in_group = t.tab().group;
        let mut open_group = Menu::new("Open Saved Group");
        let mut forget_group = Menu::new("Forget Saved Group");
        for (i, g) in self.saved_groups.iter().enumerate() {
            let open = self.windows.values().any(|w| matches!(w, Win::Term(x) if x.groups.iter().any(|x| x.name == g.group.name)));
            open_group = open_group.item(&g.group.name, format!("open-group:{i}")).checked(open);
            forget_group = forget_group.item(&g.group.name, format!("forget-group:{i}"));
        }
        if self.saved_groups.is_empty() {
            open_group = open_group.item("No Saved Groups", "none").enabled(false);
            forget_group = forget_group.item("No Saved Groups", "none").enabled(false);
        }
        // The group of the tab showing.
        let of = |command: &str| in_group.map_or_else(|| "none".to_owned(), |g| format!("{command}:{g}"));
        let alone = in_group.is_some_and(|g| t.tabs.iter().all(|x| x.group == Some(g)));
        let group = Menu::new("Group")
            .item("New Group…", format!("tab-new-group:{shell}"))
            .submenu(self.add_to_group_menu(window, shell, false))
            .item("Remove Tab from Group", format!("tab-ungroup:{shell}"))
            .enabled(in_group.is_some())
            .separator()
            .item("Rename Group…", of("group-rename"))
            .enabled(in_group.is_some())
            .item("New Tab in Group", of("group-new-tab"))
            .enabled(in_group.is_some())
            .item("Save Group", of("group-save"))
            .enabled(in_group.is_some())
            .item("Move Group to New Window", of("group-window"))
            .enabled(in_group.is_some() && !alone)
            .submenu(self.move_group_menu(window, in_group))
            .item("Ungroup", of("group-ungroup"))
            .enabled(in_group.is_some())
            .item("Close Group", of("group-close"))
            .enabled(in_group.is_some())
            .separator()
            .submenu(open_group)
            .submenu(forget_group);
        let mut tabs = Menu::new("Tabs")
            .item("Previous Tab", "prev-tab")
            .shift_key("[")
            .enabled(several)
            .item("Next Tab", "next-tab")
            .shift_key("]")
            .enabled(several)
            .separator()
            .item("Rename Tab\u{2026}", format!("tab-rename:{shell}"))
            .item("Move Tab to New Window", "detach")
            .enabled(several)
            .submenu(self.move_to_window_menu(window, shell, false))
            .separator()
            .submenu(group)
            .submenu(self.repository_menu(window))
            .item("Tile All Tabs", "tile-tabs")
            .shift_key("d")
            .enabled(several)
            .checked(t.tiled && several)
            .item(if t.tab().hidden_tiled { "Show Tab When Tiled" } else { "Hide Tab When Tiled" }, format!("tab-tile-hide:{shell}"))
            .enabled(several)
            .submenu(self.keep_going_menu(t.tab()))
            .item("Auto Approve", format!("tab-auto-approve:{shell}"))
            .checked(t.tab().auto_approve.is_some())
            .enabled(t.tab().agent.is_some() || t.tab().auto_approve.is_some())
            .separator();
        for (i, tab) in t.tabs.iter().enumerate() {
            let label = match (tab.agent, tab.rang) {
                (Some((agent, state)), _) => format!("{} — {} {}", tab.title, agent.name(), state.describe()),
                (None, true) => format!("{} (bell)", tab.title),
                (None, false) => tab.title.clone(),
            };
            tabs = match NUMBERS.get(i) {
                Some(&key) => tabs.item(label, format!("tab:{i}")).shift_key(key),
                None => tabs.item(label, format!("tab:{i}")),
            }
            .checked(i == t.active);
        }
        // (Their keys are Terminal's in the keyboard profile, olo_protocol's
        // app_keys: Ctrl+Shift with any other key goes to the shell.)
        Some(vec![
            // (Preferences…: its pane, with everything of Terminal's in
            // it, GitHub too, which gives each tab its pull request.)
            Menu::new("Terminal")
                .app_items(Some("terminal"))
                .item("New Terminal", "new")
                .shift_key("n")
                .item("New Tab", "new-tab")
                .shift_key("t")
                .separator()
                .item(olo_kit_base::tracker::LABEL, olo_kit_base::tracker::COMMAND)
                .separator()
                .item("Terminal Daemon…", "daemon")
                .separator()
                .item(if several { "Close Tab" } else { "Close" }, "close")
                .shift_key("w")
                .item("Close Window", "close-window")
                .enabled(several)
                .item("Quit", "quit")
                .shift_key("q"),
            self.history
                .edit_items(Menu::new("Edit"))
                .separator()
                .item("Copy", "copy")
                .shift_key("c")
                .enabled(has_selection)
                .item("Paste", "paste")
                .shift_key("v")
                .separator()
                .item("Select All", "select-all")
                .shift_key("a")
                .separator()
                .item("Find…", "find")
                .shift_key("f")
                .item("Find Again", "find-again")
                .shift_key("g")
                .enabled(!self.search.text.is_empty())
                .item("Find Previous", "find-previous")
                .enabled(!self.search.text.is_empty())
                .item("Find Selection", "find-selection")
                .shift_key("e")
                .enabled(has_selection)
                .separator()
                .item("Clear Scrollback", "clear")
                .shift_key("k"),
            // What this window shows: its text bigger or smaller (the
            // size is its pane's Appearance's, which these change) and
            // its size in columns and rows. (A Settings menu was here,
            // with the colours, where the tabs are and sudo's window
            // too: all in Terminal ▸ Preferences… since every app's
            // settings came to one place, Ben, 2026-12-01.)
            Menu::new("View")
                .item("Bigger Text", "bigger")
                .shift_key("=")
                .enabled(text_size < TEXT_SIZES[TEXT_SIZES.len() - 1])
                .item("Smaller Text", "smaller")
                .shift_key("-")
                .enabled(text_size > TEXT_SIZES[0])
                .item("Default Text Size", "default-size")
                .shift_key("0")
                .enabled(text_size != DEFAULT_TEXT_SIZE)
                .separator()
                .submenu(window_size),
            tabs,
        ])
    }

    pub(crate) fn command(&mut self, cx: &mut Cx, window: WindowId, command: &str) {
        if !matches!(self.windows.get(&window), Some(Win::Term(_))) || self.repo_command(cx, window, command) {
            return;
        }
        // Groups made, renamed, left: a step putting the tabs back.
        let order = self.tab_order(window);
        if self.group_command(cx, window, command) {
            self.tabs_moved(window, order, "Group");
            return;
        }
        if command == "undo" || command == "redo" {
            return self.undo_redo(cx, command == "redo");
        }
        // The settings a command changes: a step putting them back.
        let named = match command {
            "bigger" | "smaller" | "default-size" => Some("Text Size"),
            c if c.starts_with("size-") => Some("Text Size"),
            "tabs-top" | "tabs-side" => Some("Tabs"),
            "sudo-window" => Some("sudo Passwords in a Window"),
            c if c.starts_with("scheme-") || c.starts_with("colors-") => Some("Colors"),
            _ => None,
        };
        if let Some(name) = named {
            let before = self.kept();
            self.run_command(cx, window, command);
            self.settings_changed(cx, before, name);
            return;
        }
        self.run_command(cx, window, command);
    }

    fn run_command(&mut self, cx: &mut Cx, window: WindowId, command: &str) {
        let Some(Win::Term(t)) = self.windows.get_mut(&window) else { return };
        match command {
            "new" => {
                let cwd = t.tab().session.foreground_cwd();
                self.open(cx, cwd, None);
            }
            "new-tab" => {
                let cwd = t.tab().session.foreground_cwd();
                self.add_tab(cx, window, Start::Spawn { command: None, cwd });
            }
            "close" => {
                let shell = t.tab().session.id;
                self.close_tab_requested(cx, window, shell, "Terminal ▸ Close Tab (⌘W)");
            }
            "close-window" => self.close_window_requested(cx, window, "Terminal ▸ Close Window"),
            "next-tab" | "prev-tab" => {
                let n = t.tabs.len();
                let i = if command == "next-tab" { (t.active + 1) % n } else { (t.active + n - 1) % n };
                t.select(i);
                cx.redraw(window);
            }
            "detach" => {
                let shell = t.tab().session.id;
                self.detach(cx, window, shell, false);
            }
            "tile-reset-heights" => {
                if let Some(Win::Term(t)) = self.windows.get_mut(&window) {
                    t.tile_heights.clear();
                    t.tile_widths.clear();
                    cx.redraw(window);
                }
            }
            "tile-tabs" => {
                if let Some(Win::Term(t)) = self.windows.get_mut(&window) {
                    t.tiled = !t.tiled;
                    if !t.tiled {
                        // Back to one at a time: each tab takes the window's grid.
                        t.snap_to = None;
                    }
                    t.type_into_a_tile();
                    cx.redraw(window);
                }
            }
            "quit" => {
                // The shells stay in olo-termd for next time, and the
                // windows on disk.
                self.remember(true);
                self.link.bye();
                for id in self.windows.keys().copied().collect::<Vec<_>>() {
                    cx.close_window(id);
                }
                self.windows.clear();
                cx.quit();
            }
            "copy" => {
                let text = t.tab().session.term.lock().selection_to_string();
                if let Some(text) = text {
                    cx.copy(text);
                }
            }
            "paste" => self.paste(cx, window),
            "select-all" => {
                use alacritty_terminal::{
                    index::{Column, Line, Point, Side},
                    selection::{Selection, SelectionType},
                };
                let mut term = t.tab().session.term.lock();
                let top = Point::new(Line(-(term.history_size() as i32)), Column(0));
                let bottom = Point::new(Line(term.screen_lines() as i32 - 1), term.last_column());
                let mut sel = Selection::new(SelectionType::Simple, top, Side::Left);
                sel.update(bottom, Side::Right);
                term.selection = Some(sel);
                drop(term);
                cx.redraw(window);
            }
            "find" => self.open_find(cx, window),
            "daemon" => {
                if let Some((&id, _)) = self.windows.iter().find(|(_, w)| matches!(w, Win::Daemon(_))) {
                    cx.activate(id);
                } else {
                    let (id, d) = daemon::open(cx);
                    self.windows.insert(id, Win::Daemon(Box::new(d)));
                }
            }
            "find-again" => self.find_in(cx, window),
            // The other way from Find's "Search backwards".
            "find-previous" => {
                self.search.backwards ^= true;
                self.find_in(cx, window);
                self.search.backwards ^= true;
            }
            "find-selection" => {
                let text = t.tab().session.term.lock().selection_to_string();
                if let Some(text) = text {
                    // One line: a match never crosses one.
                    self.search.text = text.lines().next().unwrap_or_default().to_owned();
                    self.find_in(cx, window);
                }
            }
            "clear" => {
                t.tab().session.clear_history();
                cx.redraw(window);
            }
            olo_kit_base::tracker::COMMAND => open_in_tracker(t.tab()),
            "bigger" | "smaller" | "default-size" => {
                let cur = self.settings.text_size;
                let next = match command {
                    "bigger" => TEXT_SIZES.iter().copied().find(|&s| s > cur).unwrap_or(cur),
                    "smaller" => TEXT_SIZES.iter().rev().copied().find(|&s| s < cur).unwrap_or(cur),
                    _ => DEFAULT_TEXT_SIZE,
                };
                self.set_text_size(cx, next);
            }
            c if c.starts_with("size-") => {
                if let Ok(s) = c[5..].parse::<f32>() {
                    self.set_text_size(cx, s);
                }
            }
            c if c.starts_with("grid-") => {
                if let Some((cols, rows)) = c[5..].split_once('x')
                    && let (Ok(cols), Ok(rows)) = (cols.parse(), rows.parse())
                {
                    self.set_grid(cx, window, cols, rows);
                }
            }
            "sudo-window" => {
                self.settings.sudo_window = !self.settings.sudo_window;
                sudo::WINDOW_FOR_TYPED.store(self.settings.sudo_window, std::sync::atomic::Ordering::Relaxed);
                self.settings.save();
            }
            "tabs-top" | "tabs-side" => {
                // The windows keep their sizes; their grids make room.
                self.settings.side_tabs = command == "tabs-side";
                self.settings.save();
                cx.redraw_all();
            }
            "scheme-auto" | "scheme-light" | "scheme-dark" => {
                self.settings.scheme = match command {
                    "scheme-light" => SchemeChoice::Light,
                    "scheme-dark" => SchemeChoice::Dark,
                    _ => SchemeChoice::Auto,
                };
                self.settings.save();
                cx.redraw_all();
            }
            c if let Some((slot, id)) = c.strip_prefix("colors-").and_then(|c| c.split_once(':'))
                && (id.is_empty() || looks::terminal(id).is_some()) =>
            {
                // (None: as in Themes, followed.)
                let id = Some(id.to_owned()).filter(|id| !id.is_empty());
                if slot == "dark" {
                    self.settings.dark_colors = id;
                } else {
                    self.settings.light_colors = id;
                }
                self.settings.save();
                cx.redraw_all();
            }
            c => {
                if let Some(i) = c.strip_prefix("tab:").and_then(|n| n.parse().ok()) {
                    t.select(i);
                    cx.redraw(window);
                } else if let Some(shell) = c.strip_prefix("tab-close:").and_then(|n| n.parse().ok()) {
                    self.close_tab_requested(cx, window, shell, "the tab's menu ▸ Close Tab");
                } else if let Some(shell) = c.strip_prefix("tab-detach:").and_then(|n| n.parse().ok()) {
                    self.detach(cx, window, shell, false);
                } else if let Some((shell, to)) = c.strip_prefix("tab-screen:").and_then(|r| r.split_once(':')).and_then(|(n, to)| Some((n.parse::<u64>().ok()?, olo_kit::moving::screen_command(to)?)))
                {
                    self.tab_to_screen(cx, shell, to);
                } else if let Some(shell) = c.strip_prefix(olo_kit_base::tracker::COMMAND).and_then(|n| n.strip_prefix(':')?.parse::<u64>().ok()) {
                    if let Some(tab) = t.position(shell).map(|i| &t.tabs[i]) {
                        open_in_tracker(tab);
                    }
                } else if let Some(i) = c.strip_prefix("open-group:").and_then(|n| n.parse::<usize>().ok()) {
                    self.open_group(cx, i, Some(window));
                } else if let Some(i) = c.strip_prefix("forget-group:").and_then(|n| n.parse::<usize>().ok()) {
                    if i < self.saved_groups.len() {
                        self.saved_groups.remove(i);
                        groups::store(&self.saved_groups);
                    }
                } else if let Some(keep) = c.strip_prefix("tab-close-others:").and_then(|n| n.parse::<u64>().ok()) {
                    let others: Vec<u64> = t.tabs.iter().map(|x| x.session.id).filter(|&s| s != keep).collect();
                    for shell in others {
                        self.close_tab_requested(cx, window, shell, "the tab's menu ▸ Close Other Tabs");
                    }
                }
            }
        }
    }

    /// A window of it came to the front (`git::Watcher::front`).
    pub(crate) fn git_front(&self) {
        self.git.front();
    }

    pub(crate) fn close_requested(&mut self, cx: &mut Cx, window: WindowId) {
        // The window's close box, or another program (app_server logs which).
        self.close_window_requested(cx, window, "app_server");
    }

    pub(crate) fn message(&mut self, cx: &mut Cx, message: Box<dyn std::any::Any + Send>) {
        let message = match message.downcast::<Launch>() {
            Ok(launch) => return self.handle_launch(cx, *launch),
            Err(m) => m,
        };
        let message = match message.downcast::<AgentContext>() {
            Ok(on) => return self.set_agent_context(*on),
            Err(m) => m,
        };
        let message = match message.downcast::<LookSaid>() {
            Ok(said) => {
                self.set_font(cx, said.2);
                return self.follow_look(cx, said.0, said.1);
            }
            Err(m) => m,
        };
        let message = match message.downcast::<KeepGoingSays>() {
            Ok(says) => {
                if self.keep_going_says != says.0 {
                    self.keep_going_says = says.0;
                    // (The tab names that say it.)
                    cx.redraw_all();
                }
                return;
            }
            Err(m) => m,
        };
        let message = match message.downcast::<TintTabs>() {
            Ok(on) => {
                if std::mem::replace(&mut self.tint_tabs, on.0) != on.0 {
                    cx.redraw_all();
                }
                return;
            }
            Err(m) => m,
        };
        let message = match message.downcast::<daemon::Report>() {
            Ok(report) => {
                for w in self.windows.values_mut() {
                    if let Win::Daemon(d) = w {
                        d.report(*report);
                        break;
                    }
                }
                cx.redraw_all();
                return;
            }
            Err(m) => m,
        };
        let message = match message.downcast::<sudo::Event>() {
            Ok(event) => return self.sudo_event(cx, *event),
            Err(m) => m,
        };
        let message = match message.downcast::<agent::Report>() {
            Ok(report) => return self.agent_changed(cx, *report),
            Err(m) => m,
        };
        let message = match message.downcast::<agent::Asking>() {
            Ok(asking) => return self.auto_approve_asking(cx, *asking),
            Err(m) => m,
        };
        let message = match message.downcast::<agent::Activity>() {
            Ok(a) => {
                self.keep_going_activity(a.0);
                return;
            }
            Err(m) => m,
        };
        let Some(message) = self.repo_message(cx, message) else { return };
        let message = match message.downcast::<NoteEvent>() {
            Ok(event) => {
                if let NoteEvent::Action { id, token, .. } = *event
                    && let Some((&shell, _)) = self.notes.iter().find(|(_, n)| **n == id)
                {
                    self.show_shell(cx, shell, token);
                }
                return;
            }
            Err(m) => m,
        };
        let Ok(msg) = message.downcast::<Message>() else { return };
        let Message(shell, event) = *msg;
        let Some((win, i)) = self.find_shell(shell) else { return };
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        // (Drawn: the active tab, or a tile of tabs tiled: a tile not the
        // active one printing redrew nothing, and its wake-up wasn't taken
        // either, so it stood still till something else drew the window.)
        let showing = t.drawn(i);
        let tab = &mut t.tabs[i];
        match event {
            // A tab that isn't showing is drawn (and woken again) when it is.
            // (Its screens alone: nothing else of the window shows it.)
            TermEvent::Wakeup => {
                if showing {
                    cx.redraw_screens(win);
                }
                self.retitle_soon(cx);
            }
            // (Its window was told to draw it by the thread that took the
            // output in.)
            TermEvent::Printed => self.retitle_soon(cx),
            TermEvent::Title(title) => {
                // (A spinner's next frame is the title it was: nothing to
                // show, here or anywhere that lists the window.)
                let title = title.map(|t| titles::steady(&t));
                if tab.session.title != title {
                    tab.session.title = title;
                    self.title_changed(cx, win);
                }
            }
            TermEvent::Bell => {
                if showing {
                    tab.bell = Some(Instant::now());
                } else {
                    tab.rang = true;
                }
                cx.redraw(win);
            }
            TermEvent::Clipboard(text) => cx.copy(text),
            TermEvent::Exited(code) => {
                tab.session.exited = Some(code);
                // As on BeOS: the window goes when its (last) shell does.
                self.close_tab(cx, win, shell);
            }
        }
    }

    pub(crate) fn save_state(&self) -> Option<String> {
        serde_json::to_string(&self.layout()).ok()
    }

    /// A tab to an agent screen (`screen`; None: a new one): a Terminal
    /// there takes its shell (olo-termd detaching it here, so the tab goes
    /// as it's taken, the shell running on), in a window of its own.
    fn tab_to_screen(&mut self, _: &mut Cx, shell: u64, screen: Option<String>) {
        if std::env::var_os("OLO_SCREEN").is_some() && olo_kit_base::moving::home().is_none() {
            return;
        }
        let layout = self.layout();
        let Some(w) = layout.windows.iter().find(|w| w.tabs.contains(&shell)) else { return };
        let i = w.tabs.iter().position(|&s| s == shell).unwrap_or(0);
        let one = SavedWindow {
            key: new_window_key(),
            shell,
            tabs: vec![shell],
            active: 0,
            size: w.size,
            group: None,
            tiled: false,
            tile_groups: Vec::new(),
            tile_heights: Default::default(),
            tile_widths: Default::default(),
            cwds: vec![w.cwds.get(i).cloned().flatten()],
            own_grouping: false,
            groups: Vec::new(),
            tab_groups: Vec::new(),
            own: Vec::new(),
            agent_titles: w.agent_titles.get(i).cloned().map(|t| vec![t]).unwrap_or_default(),
            hidden_tiled: Vec::new(),
            keep_going: w.keep_going.get(i).cloned().map(|k| vec![k]).unwrap_or_default(),
            keep_going_own: w.keep_going_own.get(i).cloned().map(|k| vec![k]).unwrap_or_default(),
            own_titles: w.own_titles.get(i).cloned().map(|k| vec![k]).unwrap_or_default(),
            auto_approve: w.auto_approve.get(i).copied().map(|a| vec![a]).unwrap_or_default(),
        };
        let state = serde_json::to_string(&Saved { windows: vec![one], moved: true }).ok();
        olo_kit_base::moving::copy_to_screen(screen, Vec::new(), state, |_| {});
    }

    /// One window to another display (an agent screen's, or back): a
    /// Terminal started there with that window's layout takes its shells
    /// (olo-termd detaching them here, so each tab goes as it's taken, its
    /// shell running on), from this display's olo-termd still
    /// (`wire::display`).
    pub(crate) fn move_window(&mut self, surface: u32) -> Result<olo_kit::WindowMove, String> {
        let id = ui::window_of(surface).ok_or("it has no such window")?;
        let key = match self.windows.get(&id) {
            Some(Win::Term(t)) => t.key,
            _ => return Err(olo_kit::words::tr("only terminal windows move").into()),
        };
        let mut saved = self.layout();
        saved.windows.retain(|w| w.key == key);
        if saved.windows.is_empty() {
            return Err(olo_kit::words::tr("its shells have all ended").into());
        }
        saved.moved = true;
        Ok(olo_kit::WindowMove { args: Vec::new(), state: serde_json::to_string(&saved).ok(), gone: Box::new(|| {}) })
    }

    pub(crate) fn window_dropped(&mut self, cx: &mut Cx, window: WindowId, onto: WindowId, place: Option<usize>) {
        if let Some(place) = place {
            self.merge(cx, window, onto, place);
        }
    }
}

impl Terminal {
    /// Each window's shells, in order, and where they are.
    fn layout(&self) -> Saved {
        let mut ids: Vec<WindowId> = self.windows.keys().copied().collect();
        ids.sort();
        let windows = ids
            .into_iter()
            .filter_map(|id| match self.windows.get(&id) {
                Some(Win::Term(t)) => {
                    let live: Vec<&Tab> = t.tabs.iter().filter(|x| x.session.exited.is_none()).collect();
                    let tabs: Vec<u64> = live.iter().map(|x| x.session.id).collect();
                    let shell = t.tab().session.id;
                    let active = tabs.iter().position(|&s| s == shell).unwrap_or(0);
                    (!tabs.is_empty()).then(|| SavedWindow {
                        key: t.key,
                        shell: tabs[active],
                        tabs,
                        active,
                        size: ui::window_size(id).unwrap_or((640, 400)),
                        group: None,
                        tiled: t.tiled,
                        tile_groups: t.tile_groups.clone(),
                        tile_heights: t.tile_heights.clone(),
                        tile_widths: t.tile_widths.clone(),
                        cwds: live.iter().map(|x| x.session.cwd()).collect(),
                        own_grouping: false,
                        groups: t.groups.clone(),
                        tab_groups: live.iter().map(|x| x.group).collect(),
                        own: live.iter().map(|x| x.own_grouping).collect(),
                        agent_titles: if live.iter().any(|x| x.agent_title.is_some()) { live.iter().map(|x| x.agent_title.clone()).collect() } else { Vec::new() },
                        hidden_tiled: if live.iter().any(|x| x.hidden_tiled) { live.iter().map(|x| x.hidden_tiled).collect() } else { Vec::new() },
                        keep_going: if live.iter().any(|x| x.keep_going.is_some()) { live.iter().map(|x| x.keep_going.as_ref().map(|k| k.said.unwrap_or(0))).collect() } else { Vec::new() },
                        keep_going_own: if live.iter().any(|x| x.keep_going_own.is_some()) { live.iter().map(|x| x.keep_going_own.clone()).collect() } else { Vec::new() },
                        own_titles: if live.iter().any(|x| x.own_title.is_some()) { live.iter().map(|x| x.own_title.clone()).collect() } else { Vec::new() },
                        auto_approve: if live.iter().any(|x| x.auto_approve.is_some()) { live.iter().map(|x| x.auto_approve.as_ref().map(AutoApprove::saved)).collect() } else { Vec::new() },
                    })
                }
                _ => None,
            })
            .collect();
        Saved { windows, moved: false }
    }

    /// Keep the windows as they are on disk, so that the next Terminal
    /// (after Quit, a crash, or in the next session) comes back with every
    /// window, group, tab and folder. `now`: before quitting, rather than
    /// on a thread of its own. Not once the session is ending: they're
    /// kept as they were, while their shells go.
    /// Preferences ▸ Terminal's agent settings: the agents' hook (either)
    /// and title tool (`titles`) put in or taken out, off the UI thread,
    /// and their file kept or not.
    fn set_agent_context(&mut self, now: AgentContext) {
        let was = self.agent_context;
        if was == Some(now) {
            return;
        }
        self.agent_context = Some(now);
        self.agent_snapshot = None;
        let (on, titles) = (now.any(), now.titles);
        let hooks = was.is_none_or(|w| w.any() != on);
        let tool = was.is_none_or(|w| w.titles != titles);
        let exe = std::env::current_exe().ok().map(|e| e.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).unwrap_or(e));
        std::thread::spawn(move || {
            if !on {
                agent_context::clear();
            }
            let Some(exe) = exe else { return };
            // (What wasn't put in is said in an alert: the switch reads on,
            // and the person is told the agents aren't given it. What
            // wasn't taken out, in the log alone.)
            let mut unsaid = Vec::new();
            if hooks && let Err(failed) = agent_context::set_hooks(on, &exe) {
                for e in failed {
                    tracing::warn!("coding agents' hook: {e}");
                    if on {
                        unsaid.push(e.to_string());
                    }
                }
            }
            if tool && let Err(failed) = agent_title::register(titles) {
                for e in failed {
                    tracing::warn!("coding agents' tab title tool: {e}");
                    if titles {
                        unsaid.push(e.to_string());
                    }
                }
            }
            if !unsaid.is_empty() {
                unsaid.dedup();
                let message = format!(
                    "{}\n\n{}\n{}",
                    olo_kit::tr!("Coding agents’ settings left as they are"),
                    unsaid.join("\n"),
                    olo_kit::tr!(
                        "Terminal leaves a settings file it can’t read as it is: what’s turned on for coding agents in Preferences ▸ Terminal isn’t in it until it’s mended or moved aside, and the setting turned off and on again."
                    )
                );
                olo_kit::widgets::open_app_alert("Terminal", "warning", &message, &["OK"], |_| {});
            }
        });
        if on {
            self.keep_agent_snapshot();
        }
    }

    /// Titles back from before a restart whose agents weren't seen again.
    fn expire_agent_titles(&mut self, cx: &mut Cx) {
        let now = Instant::now();
        for (&win, w) in self.windows.iter_mut() {
            let Win::Term(t) = w else { continue };
            let mut changed = false;
            for tab in t.tabs.iter_mut().filter(|tab| tab.agent_title_until.is_some_and(|u| u <= now)) {
                tab.agent_title_until = None;
                if tab.agent.is_none() {
                    changed |= tab.agent_title.take().is_some();
                }
            }
            if changed {
                retitle(cx, win, t);
                cx.redraw(win);
            }
        }
    }

    /// A coding agent's title for the tab whose shell is `pid`
    /// (agent_title.rs; empty: the tab's own again).
    fn set_agent_title(&mut self, cx: &mut Cx, pid: i32, title: &str) {
        let title = agent_title::tidy(title);
        for (&win, w) in self.windows.iter_mut() {
            let Win::Term(t) = w else { continue };
            let Some(tab) = t.tabs.iter_mut().find(|tab| tab.session.shared.shell() == Some(pid)) else { continue };
            tab.agent_title = (!title.is_empty()).then_some(title);
            retitle(cx, win, t);
            cx.redraw(win);
            return;
        }
    }

    /// While coding agents are told about their groups: each tab's shell,
    /// group, folder and agent, kept for the hook when they change.
    fn keep_agent_snapshot(&mut self) {
        let Some(AgentContext { groups, titles, screens }) = self.agent_context.filter(|a| a.any()) else { return };
        let display = olo_xdg::display_name();
        let tabs = self
            .windows
            .values()
            .filter_map(|w| match w {
                Win::Term(t) => Some(t),
                _ => None,
            })
            .flat_map(|t| {
                t.tabs.iter().map(|tab| agent_context::TabInfo {
                    shell: tab.session.shared.shell(),
                    group: tab.group.and_then(|g| t.groups.get(g)).map(|g| g.name.clone()),
                    cwd: tab.session.cwd(),
                    agent: tab.agent.map(|(a, _)| a.name().to_owned()),
                    display: Some(display.clone()),
                })
            })
            .collect();
        let snapshot = agent_context::Snapshot { tabs, groups, titles, screens };
        if self.agent_snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        self.agent_snapshot = Some(snapshot.clone());
        std::thread::spawn(move || {
            if let Err(e) = agent_context::write(&snapshot) {
                tracing::warn!("coding agents' tab groups: {e}");
            }
        });
    }

    /// Something was typed: the titles are looked at again soon (and
    /// the windows kept).
    pub(crate) fn typed(&mut self, cx: &mut Cx) {
        self.retitle_soon(cx);
    }

    /// A program in a tab of `win` set another title: shown at once (not
    /// at its next frame: a window not shown, behind another in its tab
    /// group or covered, is only let draw once a second, and its tab
    /// would lag that much), unless the window showed one less than
    /// `titles::EVERY` ago: then once, when that time is up, whatever
    /// came meanwhile.
    fn title_changed(&mut self, cx: &mut Cx, win: WindowId) {
        let Some(Win::Term(t)) = self.windows.get_mut(&win) else { return };
        let wait = t.titled.map(|at| titles::EVERY.saturating_sub(at.elapsed())).unwrap_or_default();
        if wait.is_zero() {
            t.titled = Some(Instant::now());
            retitle(cx, win, t);
            cx.redraw(win);
        } else if !std::mem::replace(&mut t.title_due, true) {
            cx.later(wait, move |app, cx| {
                let Some(Win::Term(t)) = app.windows.get_mut(&win) else { return };
                t.title_due = false;
                t.titled = Some(Instant::now());
                retitle(cx, win, t);
                cx.redraw(win);
            });
        }
    }

    /// The tabs' titles looked at again soon: once for a burst of output
    /// or typing (a program started may write nothing; its name is the
    /// title), not on a timer.
    pub(crate) fn retitle_soon(&mut self, cx: &mut Cx) {
        if std::mem::replace(&mut self.retitling, true) {
            return;
        }
        session::TITLES_DUE.store(true, std::sync::atomic::Ordering::Release);
        cx.later(RETITLE_AFTER, |t, cx| {
            t.retitling = false;
            session::TITLES_DUE.store(false, std::sync::atomic::Ordering::Release);
            let ids: Vec<WindowId> = t.windows.keys().copied().collect();
            for id in ids {
                if let Some(Win::Term(w)) = t.windows.get_mut(&id) {
                    retitle(cx, id, w);
                }
            }
            t.remember_soon(cx);
        });
    }

    /// The windows kept on disk soon: once for a burst of changes.
    pub(crate) fn remember_soon(&mut self, cx: &mut Cx) {
        if std::mem::replace(&mut self.remembering, true) {
            return;
        }
        cx.later(REMEMBER_AFTER, |t, _| {
            t.remembering = false;
            t.keep_agent_snapshot();
            t.remember(false);
        });
    }

    fn remember(&mut self, now: bool) {
        // (Nor once it has quit: kept as it was then. A Terminal that
        // stays on after Quit, holding what was copied for the clipboard,
        // wrote its windows again as they closed, none: all of them, their
        // groups and each tab's Keep It Going and Auto Approve forgotten.)
        if self.link.ended() || self.link.leaving() {
            return;
        }
        let Ok(text) = serde_json::to_string(&self.layout()) else { return };
        if self.remembered.as_deref() == Some(text.as_str()) {
            return;
        }
        self.remembered = Some(text.clone());
        let write = move || {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            let path = layout_path();
            if let Some(dir) = path.parent() {
                let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
            }
            let new = path.with_extension("json.new");
            let file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new);
            if file.and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes())).is_ok() {
                let _ = std::fs::rename(&new, &path);
            }
        };
        if now {
            write();
        } else {
            std::thread::spawn(write);
        }
    }
}

/// `--show-shell ID`: bring forward the window and the tab that shell is
/// in (what a notification about a tab says shows it).
const SHOW_SHELL: &str = "--show-shell";

const USAGE: &str = "usage: olo-terminal [--tab] [-w DIR] [-e COMMAND [ARG…]]
  (nothing)                  a new window (in the Terminal that runs)
  --tab                      a new tab in the window in front instead
  -w, --working-directory DIR
                             its shell starts in DIR
  -e, -- COMMAND [ARG…]      run COMMAND in it instead of a shell
  --tab-title TITLE          title the tab this is run in (a coding agent's)
  --show-shell ID            bring forward the window and tab of that shell
  --help                     this";

/// Whether a launch's arguments ask for help (true), are a launch's own
/// (false), or have an option that isn't one (which).
fn launch_check(args: &[String]) -> Result<bool, String> {
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(true),
            "--tab" => {}
            "-w" | "--working-directory" | SHOW_SHELL => {
                args.next();
            }
            // (The command and its own arguments: anything.)
            "-e" | "--" => return Ok(false),
            // (A tab's title set from its shell: its words follow.)
            s if s == agent_title::SET_FLAG => return Ok(false),
            s if s.starts_with('-') => return Err(s.to_owned()),
            _ => {}
        }
    }
    Ok(false)
}

fn main() {
    olo_crash::install();
    // A session or install from before the rename (Tabula) carries on.
    olo_xdg::legacy::adopt();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A coding agent's hook (Preferences ▸ Terminal): what it's told.
    if args.first().map(String::as_str) == Some(agent_context::FLAG) {
        std::process::exit(match agent_context::run() {
            c if c == std::process::ExitCode::SUCCESS => 0,
            _ => 1,
        });
    }
    // The coding agents' tab title tool, served for the session over
    // loopback HTTP (one of its services).
    if args.first().map(String::as_str) == Some(title_service::FLAG) {
        std::process::exit(match title_service::serve() {
            c if c == std::process::ExitCode::SUCCESS => 0,
            _ => 1,
        });
    }
    // The same from an agent's shell, for one without the tool.
    if args.first().map(String::as_str) == Some(agent_title::TITLE_FLAG) {
        std::process::exit(match agent_title::from_shell(&args[1..]) {
            c if c == std::process::ExitCode::SUCCESS => 0,
            _ => 1,
        });
    }
    // The same over stdin and stdout (an agent whose settings still name it).
    if args.first().map(String::as_str) == Some(agent_title::MCP_FLAG) {
        std::process::exit(match agent_title::serve() {
            c if c == std::process::ExitCode::SUCCESS => 0,
            _ => 1,
        });
    }
    // Anything else opens a window (here, or handed to the Terminal that
    // runs): never for a question or a slip. `--help` says what there is,
    // and an option that isn't one is refused, both without a window.
    // (Any option it didn't know was passed over, so `olo-terminal
    // --help` from an agent's shell opened a window on the person's
    // screen: 2026-11-17.)
    match launch_check(&args) {
        Ok(false) => {}
        Ok(true) => {
            println!("{USAGE}");
            return;
        }
        Err(option) => {
            eprintln!("olo-terminal: no option {option}\n{USAGE}");
            std::process::exit(2);
        }
    }
    if instance::forward(APP_ID, &args) {
        return;
    }
    if args.first().map(String::as_str) == Some(agent_title::SET_FLAG) {
        eprintln!("olo-terminal: Terminal isn't running");
        std::process::exit(1);
    }
    let (link, shells) = match client::connect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("olo-terminal: can't reach olo-termd: {e}");
            std::process::exit(1);
        }
    };
    // (Its window's thread at the shell's tier, as its echo path's are: a
    // key's echo is drawn there, and under load it waited behind whatever
    // else was running. Ben, 2026-11-22: "make sure olo terminal and rex
    // has real time priority too (but not all the processes they launch,
    // only the gui app itself and the terminal sessions)". Its shells are
    // termd's, put back at 0.)
    olo_system::priority::raise_self_patiently(olo_protocol::performance::SHELL_NICE);
    olo_kit::run(APP_ID, move |app| {
        // Launches handed over by another `olo-terminal` (a new window from
        // Deskbar, `--tab`, a coding agent's tab title): without it each
        // started a Terminal of its own, and agents' titles never arrived
        // ("Terminal isn't answering").
        instance::listen(APP_ID, olo_kit::proxy());
        sudo::listen(olo_kit::proxy());
        let proxy = olo_kit::proxy();
        let look = olo_kit::theme::palette();
        let state = olo_kit::restored_state();
        let cx = &mut Cx;
        let mut t = Terminal {
            link,
            windows: HashMap::new(),
            history: Default::default(),
            closing_as: HashMap::new(),
            detaching_as: None,
            settings: Settings::load(),
            font: view::Fonts::default(),
            metrics: None,
            look: look.clone(),
            search: find::Search::default(),
            respawn: false,
            front: None,
            saved_groups: groups::load(),
            agents: agent::Watcher::start(proxy.clone()),
            git: git::Watcher::start(proxy.clone()),
            worktrees: HashMap::new(),
            branches: HashMap::new(),
            prs: HashMap::new(),
            worktrees_at: olo_protocol::TerminalSettings::default().worktrees,
            keep_going_says: olo_protocol::TerminalSettings::KEEP_GOING_SAYS.into(),
            tint_tabs: olo_protocol::TerminalSettings::default().tint_chosen_tab(),
            look_chosen: None,
            look_changes: 0,
            look_waiting: None,
            notifier: Notifier::new(proxy.clone(), "Terminal", "olo-terminal"),
            waiting_said: Vec::new(),
            waiting_made_of: std::hash::Hasher::finish(&std::collections::hash_map::DefaultHasher::new()),
            notes: HashMap::new(),
            remembered: None,
            remembering: false,
            retitling: false,
            agent_context: None,
            agent_snapshot: None,
            sudo_approved: HashMap::new(),
        };
        t.follow(&look);
        sudo::WINDOW_FOR_TYPED.store(t.settings.sudo_window, std::sync::atomic::Ordering::Relaxed);
        let saved = state.as_deref().and_then(|s| serde_json::from_str::<Saved>(s).ok());
        let legacy = state.as_deref().filter(|_| saved.is_none()).and_then(|s| serde_json::from_str::<Legacy>(s).ok());
        let adopted = legacy.is_some_and(|l| t.adopt(cx, l));
        // Not an upgrade: the windows as they were when Terminal last
        // quit (or the session ended), shells that have gone restored.
        let fresh = state.is_none();
        let saved = saved.or_else(|| fresh.then(remembered).flatten());
        let reattached = t.reattach(cx, shells, saved.as_ref(), fresh) || adopted;
        // Agents' titles back from before: let go if their agents
        // aren't seen again soon.
        cx.later(AGENT_SEEN_WITHIN, |t, cx| t.expire_agent_titles(cx));
        // Asked for a new window (or there's nothing to show): open one.
        if !reattached || (state.is_none() && !args.is_empty()) {
            t.handle_launch(cx, Launch::new(args, std::env::current_dir().ok()));
        }
        // (Its windows, opened above, wait for it here: `ui::terminal`.)
        ui::set_terminal(t);
        // What the proxy brings is Terminal's, taken on the app's looper,
        // which keeps its timers too.
        olo_kit::message_handler(app, |message, app| match message.downcast::<ui::Later>() {
            Ok(later) => ui::set_timer(app, *later),
            Err(message) => terminal().message(&mut Cx, message),
        });
        olo_kit::on_upgrade(|_| terminal().save_state());
        olo_kit::on_move_window(|surface| terminal().move_window(surface));
        // Started on an agent screen, its shells are that screen's
        // olo-termd's, which ends with it.
        olo_kit::refuse_moves_while(|| {
            (std::env::var_os("OLO_SCREEN").is_some() && olo_kit_base::moving::home().is_none())
                .then(|| olo_kit::words::tr("Terminal's shells here belong to this screen and end with it: open the person's own Terminal for work to keep").to_owned())
        });
        widgets::strip::on_window_dropped(|window, onto, place| {
            let (Some(window), Some(onto)) = (ui::window_of(window), ui::window_of(onto)) else { return };
            terminal().window_dropped(&mut Cx, window, onto, Some(place));
        });
        let font_cache = std::cell::RefCell::new(None::<FontChoice>);
        let font_styles = std::cell::RefCell::new(HashMap::new());
        olo_kit_base::settings::watch(move |s| {
            let family = s.terminal.font_family.trim().to_owned();
            let weight = s.terminal.font_weight;
            let selected_style = s.terminal.font_style.clone();
            let mut cached = font_cache.borrow_mut();
            if cached.as_ref().is_none_or(|c| c.family != family || c.style != selected_style || c.weight != weight) {
                let prepare = || -> Result<view::Fonts, String> {
                    // The initial faces already match the defaults. Even a
                    // lookup of the bundled family would scan system fonts.
                    if family.is_empty() && selected_style.is_empty() && weight == olo_protocol::TermFontWeight::Normal {
                        return Ok(view::Fonts::default());
                    }
                    let text = olo_kit::text_system();
                    let mut catalogs = font_styles.borrow_mut();
                    let requested = if family.is_empty() { style::MONO_FONT } else { &family };
                    if !catalogs.contains_key(requested) {
                        catalogs.insert(requested.to_owned(), text.monospaced_font_styles(requested).map_err(|error| error.to_string())?);
                    }
                    let Some(selected) = catalogs[requested].select(&selected_style, FontWeight(weight as u16 as f32)) else {
                        tracing::warn!("Terminal needs a fixed-width font. Using {} in place of '{requested}'.", style::MONO_FONT);
                        return Ok(view::Fonts::default());
                    };
                    if selected.missing {
                        tracing::warn!("Terminal style '{selected_style}' is missing; using {}", selected.normal.name);
                    }
                    let fonts = view::Fonts { normal: selected.normal.font(requested.to_owned()), bold: selected.bold.font(requested.to_owned()) };
                    for font in [&fonts.normal, &fonts.bold] {
                        for style in [olo_kit::FontStyle::Normal, olo_kit::FontStyle::Italic] {
                            let mut face = font.clone();
                            face.style = style;
                            if style != olo_kit::FontStyle::Normal {
                                face.face_style = None;
                            }
                            text.resolve_font(&face);
                        }
                    }
                    Ok(fonts)
                };
                let fonts = match prepare() {
                    Ok(fonts) => fonts,
                    Err(error) => {
                        tracing::error!("couldn't prepare Terminal font: {error}");
                        view::Fonts::default()
                    }
                };
                *cached = Some(FontChoice { family, style: selected_style, weight, fonts });
            }
            proxy.send(AgentContext { groups: s.terminal.agent_context, titles: s.terminal.agent_titles, screens: s.terminal.agent_screens });
            proxy.send(KeepGoingSays(s.terminal.keep_going_says().to_owned()));
            proxy.send(TintTabs(s.terminal.tint_chosen_tab()));
            proxy.send(repos::WorktreesAt(s.terminal.worktrees));
            proxy.send(LookSaid(s.terminal.look, s.terminal.sudo_window, cached.as_ref().expect("font prepared").clone()));
        });
    });
}

/// A window's own number, for app_server (`TermWin::key`): unique in
/// this Terminal and any other (seeded as olo-termd's shell ids are, by
/// the process and the time).
fn new_window_key() -> u64 {
    static NEXT: std::sync::OnceLock<std::sync::atomic::AtomicU64> = std::sync::OnceLock::new();
    let next = NEXT.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
        std::sync::atomic::AtomicU64::new(((std::process::id() as u64) << 32 ^ nanos) | 1)
    });
    next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A window's key to app_server (`TermWin::key`).
fn restore_key(key: u64) -> String {
    format!("window-{key}")
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Insertion index and group for a new tab in a window whose tabs belong to
/// `tab_groups` with `active` currently selected. When `into` names a valid
/// group, appends at the end of that group; otherwise inserts immediately to
/// the right of `active` in the active tab's group.
fn new_tab_placement(tab_groups: &[Option<usize>], active: usize, group_count: usize, into: Option<usize>) -> (usize, Option<usize>) {
    match into.filter(|&g| g < group_count) {
        Some(g) => (tab_groups.iter().rposition(|&tg| tg == Some(g)).map_or(tab_groups.len(), |i| i + 1), Some(g)),
        None => ((active + 1).min(tab_groups.len()), tab_groups.get(active).copied().flatten()),
    }
}

/// `s` as one shell word: as it is when that is safe, else single-quoted.
fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-._+,:@%=".contains(&b)) { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Tile All Tabs' rows (`TermWin::tile_rows`) of tabs each in a group
/// or none and hidden when tiled or not, groups `chosen` of `groups`.
fn tile_rows_of(tabs: &[(Option<usize>, bool)], chosen: &[usize], groups: usize) -> Vec<Vec<usize>> {
    let mut rows: Vec<(Option<usize>, Vec<usize>)> = Vec::new();
    for (i, &(group, _)) in tabs.iter().enumerate().filter(|(_, (_, hidden))| !hidden) {
        match rows.iter_mut().find(|(g, _)| *g == group) {
            Some((_, row)) => row.push(i),
            None => rows.push((group, vec![i])),
        }
    }
    if !chosen.is_empty() && chosen.len() < groups {
        rows.retain(|(g, _)| g.is_some_and(|g| chosen.contains(&g)));
    }
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Tile All Tabs' chosen groups (`chosen`, of `all`; none: every one)
/// once `name`'s header is clicked: tiled, it leaves (the last one tiled
/// stays); not, it's back; all chosen is none.
fn tile_groups_toggled(chosen: &[String], all: &[String], name: &str) -> Vec<String> {
    let mut out: Vec<String> = if chosen.is_empty() { all.to_vec() } else { chosen.iter().filter(|n| all.contains(n)).cloned().collect() };
    match out.iter().position(|n| n == name) {
        Some(_) if out.len() == 1 => {}
        Some(i) => {
            out.remove(i);
        }
        None => out.push(name.to_owned()),
    }
    if out.len() >= all.len() {
        out.clear();
    }
    out
}

#[cfg(test)]
mod tab_name_tests {
    use super::{Saved, tab_name};

    #[test]
    fn only_a_chosen_name_overrides_the_program() {
        // The program moved from build to test while the field was open.
        assert_eq!(tab_name("build", "build", false).as_deref().unwrap_or("test"), "test");
        assert_eq!(tab_name("build", "build", true).as_deref(), Some("build"));
        assert_eq!(tab_name("deploy", "build", false).as_deref(), Some("deploy"));
        assert_eq!(tab_name("", "deploy", true), None);
        assert_eq!(tab_name("  logs  ", "deploy", true).as_deref(), Some("logs"));
    }

    #[test]
    fn saved_names_stay_with_their_shells_across_an_upgrade() {
        let old = r#"{"windows":[{"shell":2,"tabs":[1,2,3],"active":1,"size":[800,480]}]}"#;
        let mut layout: Saved = serde_json::from_str(old).unwrap();
        assert!(layout.windows[0].own_titles.is_empty());
        layout.windows[0].own_titles = vec![Some("Build".into()), None, Some("Logs".into())];
        let saved = serde_json::to_string(&layout).unwrap();
        let restored: Saved = serde_json::from_str(&saved).unwrap();
        let window = &restored.windows[0];
        let names: Vec<_> = window.tabs.iter().copied().zip(window.own_titles.iter().map(Option::as_deref)).collect();
        assert_eq!(names, [(1, Some("Build")), (2, None), (3, Some("Logs"))]);
    }
}

#[cfg(test)]
mod tile_group_tests {
    use super::tile_groups_toggled as t;

    #[test]
    fn every_group_starts_shown_and_each_click_takes_it_out_or_back() {
        let all: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let shown = |chosen: &[String]| all.iter().filter(|n| chosen.is_empty() || chosen.contains(n)).cloned().collect::<Vec<_>>();
        // At first every group shows (none chosen); a click takes one out.
        let one = t(&[], &all, "b");
        assert_eq!(shown(&one), ["a", "c"]);
        // Again: it's back, and every group shows (none chosen).
        assert!(t(&one, &all, "b").is_empty());
        // Down to one: that one stays.
        let c = t(&one, &all, "a");
        assert_eq!(shown(&c), ["c"]);
        assert_eq!(t(&c, &all, "c"), c);
        // A group gone since is let go.
        assert_eq!(shown(&t(&["c".into(), "gone".into()], &all, "a")), ["a", "c"]);
    }

    #[test]
    #[ignore]
    fn tile_rows_cost() {
        let tabs: Vec<(Option<usize>, bool)> = (0..12).map(|i| (Some(i % 3), i == 4)).collect();
        let n = 1_000_000;
        let t = std::time::Instant::now();
        let mut k = 0;
        for _ in 0..n {
            k += std::hint::black_box(super::tile_rows_of(std::hint::black_box(&tabs), &[], 3)).len();
        }
        eprintln!("tile_rows_of, 12 tabs: {:?} a call ({k})", t.elapsed() / n);
    }

    #[test]
    fn a_tab_hidden_when_tiled_is_left_out_of_every_row() {
        use super::tile_rows_of as rows;
        // Two in group 0 (the second hidden), one in none, one in group 1.
        let tabs = [(Some(0), false), (Some(0), true), (None, false), (Some(1), false)];
        assert_eq!(rows(&tabs, &[], 2), [vec![0], vec![2], vec![3]]);
        // A group whose every tab is hidden has no row.
        let tabs = [(Some(0), true), (Some(1), false), (Some(1), false)];
        assert_eq!(rows(&tabs, &[], 2), [vec![1, 2]]);
        // With groups chosen, still none of the hidden.
        let tabs = [(Some(0), false), (Some(1), true), (Some(1), false)];
        assert_eq!(rows(&tabs, &[1], 2), [vec![2]]);
        // Every tab hidden: no tiles (the one typed into shows alone).
        assert!(rows(&[(None, true), (None, true)], &[], 0).is_empty());
    }
}

#[cfg(test)]
mod drop_tests {
    /// A launch's options: its own pass, help is asked for, and one
    /// that isn't an option is refused (never a window for a slip).
    #[test]
    fn a_launchs_options() {
        let check = |args: &[&str]| super::launch_check(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>());
        assert_eq!(check(&[]), Ok(false));
        assert_eq!(check(&["--tab", "-w", "/srv/x"]), Ok(false));
        assert_eq!(check(&["-w", "--odd-folder"]), Ok(false), "a folder's name isn't an option");
        assert_eq!(check(&["-e", "ls", "--color"]), Ok(false), "the command's own options are its");
        assert_eq!(check(&["--", "top", "-d", "1"]), Ok(false));
        assert_eq!(check(&["--help"]), Ok(true));
        assert_eq!(check(&["--tab", "-h"]), Ok(true));
        assert_eq!(check(&["--show-shell", "17"]), Ok(false));
        assert_eq!(check(&["--version"]), Err("--version".into()));
        assert_eq!(check(&["--tab", "--frob"]), Err("--frob".into()));
    }

    /// A tab's kept settings find it again: by its shell where that's
    /// the one it had, by its place where the shell is a new one (after
    /// a restart), and not at all if fewer opened than were kept (which
    /// is which isn't known then).
    #[test]
    fn a_reopened_tab_is_found_by_its_shell_or_its_place() {
        let ids = [11, 12, 13];
        // An upgrade: the same shells.
        assert_eq!(super::kept_index(&ids, &[0, 1, 2], 3, 1, 12), Some(1));
        // A restart: new shells (31, 32, 33), in the kept tabs' order.
        assert_eq!(super::kept_index(&ids, &[0, 1, 2], 3, 2, 33), Some(2));
        // The middle tab's shell was someone else's (not opened here):
        // the two opened are the first and the third.
        assert_eq!(super::kept_index(&ids, &[0, 2], 2, 1, 33), Some(2));
        // One of them didn't open: by its shell or not at all.
        assert_eq!(super::kept_index(&ids, &[0, 1, 2], 2, 1, 33), None);
        assert_eq!(super::kept_index(&ids, &[0, 1, 2], 2, 1, 13), Some(2));
    }

    #[test]
    fn shell_quote() {
        assert_eq!(super::shell_quote("/tmp/a.png"), "/tmp/a.png");
        assert_eq!(super::shell_quote("/tmp/My Photo.png"), "'/tmp/My Photo.png'");
        assert_eq!(super::shell_quote("/tmp/it's"), "'/tmp/it'\\''s'");
    }

    #[test]
    fn new_tab_opens_immediately_right_of_active_tab() {
        // Active at start, middle, and end of ungrouped tabs.
        let ungrouped = [None, None, None];
        assert_eq!(super::new_tab_placement(&ungrouped, 0, 0, None), (1, None));
        assert_eq!(super::new_tab_placement(&ungrouped, 1, 0, None), (2, None));
        assert_eq!(super::new_tab_placement(&ungrouped, 2, 0, None), (3, None));
        // Single tab appends at index 1.
        assert_eq!(super::new_tab_placement(&[None], 0, 0, None), (1, None));
        // Active inside a group inserts immediately right of active in that group.
        let grouped = [Some(0), Some(0), None, Some(1)];
        assert_eq!(super::new_tab_placement(&grouped, 0, 2, None), (1, Some(0)));
        assert_eq!(super::new_tab_placement(&grouped, 1, 2, None), (2, Some(0)));
        assert_eq!(super::new_tab_placement(&grouped, 2, 2, None), (3, None));
        // Explicit `into` appends at the end of that group.
        assert_eq!(super::new_tab_placement(&grouped, 2, 2, Some(0)), (2, Some(0)));
        assert_eq!(super::new_tab_placement(&grouped, 0, 2, Some(1)), (4, Some(1)));
        // Out-of-range `into` falls back to right of active.
        assert_eq!(super::new_tab_placement(&grouped, 1, 2, Some(9)), (2, Some(0)));
    }
}

#[cfg(test)]
mod settings_tests {
    use super::{ABOUT_SELECTION, SchemeChoice, Settings, about_text};

    fn colors(s: &Settings) -> (Option<&str>, Option<&str>) {
        (s.light_colors.as_deref(), s.dark_colors.as_deref())
    }

    /// What a question asked from a tab carries: the shell, the folder,
    /// what runs there, what's selected (cut to its start when long);
    /// nothing it doesn't know.
    #[test]
    fn what_a_tab_says_of_itself() {
        let all = about_text(Some("fish"), Some(std::path::Path::new("/home/a/src")), Some("cargo"), Some("error[E0308]: mismatched types"));
        assert!(all.starts_with("Asked from Olo's Terminal"), "{all}");
        assert!(
            all.contains("\nShell: fish\nWorking directory: /home/a/src\nRunning in the tab now (not the shell's prompt): cargo\nSelected in the terminal:\nerror[E0308]: mismatched types"),
            "{all}"
        );
        let bare = about_text(None, None, None, None);
        assert_eq!(bare.lines().count(), 1, "{bare}");
        let long = "é".repeat(ABOUT_SELECTION + 10);
        let cut = about_text(None, None, None, Some(&long));
        assert!(cut.contains("Selected in the terminal (its start):\n") && cut.ends_with(&"é".repeat(ABOUT_SELECTION)) && !cut.ends_with(&"é".repeat(ABOUT_SELECTION + 1)), "{}", cut.len());
    }

    #[test]
    fn colours_for_each_appearance() {
        // New: the look's own, light and dark.
        let s = Settings::parse("{}");
        assert_eq!(colors(&s), (None, None));
        let old = r#"{"text_size":12.0,"cols":120,"rows":25,"scheme":"#;
        // Saved before the choice: matching the appearance takes the
        // look's, while one who picked Olo Light (or Dark) keeps it, now
        // BeOS's.
        let s = Settings::parse(&format!("{old}\"Auto\"}}"));
        assert_eq!((s.scheme, colors(&s)), (SchemeChoice::Auto, (None, None)));
        let s = Settings::parse(&format!("{old}\"Light\"}}"));
        assert_eq!((s.scheme, colors(&s)), (SchemeChoice::Light, (Some("beos-light"), None)));
        let s = Settings::parse(&format!("{old}\"Dark\"}}"));
        assert_eq!((s.scheme, colors(&s)), (SchemeChoice::Dark, (None, Some("beos-dark"))));
        // Saved since: as saved (Olo's own now BeOS's).
        let s = Settings::parse(&format!("{old}\"Light\",\"light_colors\":\"frappe\",\"dark_colors\":\"olo-dark\"}}"));
        assert_eq!(colors(&s), (Some("frappe"), Some("beos-dark")));
        let round = Settings::parse(&serde_json::to_string(&s).unwrap());
        assert_eq!((round.scheme, colors(&round)), (s.scheme, colors(&s)));
    }
}

#[cfg(test)]
mod waits_cost {
    use super::*;

    /// What `say_waiting` costs a frame: its check (`waits_made_of`) beside
    /// what it did before (counting the waiting tabs), over 3 windows of 8
    /// tabs with none, and then 3, waiting. Run on a release build:
    /// `cargo test --release -p olo-terminal waits_check_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn waits_check_cost() {
        const N: u32 = 2_000_000;
        let now = Instant::now();
        let titles: Vec<String> = (0..24).map(|i| format!("ben@host:~/src/project-{i}")).collect();
        for waiting in [0usize, 3] {
            let tabs: Vec<(u64, Option<(Agent, State, Instant)>, &str, Option<&str>, bool)> =
                (0..24).map(|i| (i as u64, (i < waiting).then_some((Agent::Claude, State::Blocked, now)), titles[i].as_str(), None, i < waiting)).collect();
            let t = Instant::now();
            let mut sink = 0u64;
            for _ in 0..N {
                sink = sink.wrapping_add(tabs.iter().filter(|t| t.4).count() as u64);
            }
            let before = t.elapsed().as_nanos() as f64 / N as f64;
            let t = Instant::now();
            for _ in 0..N {
                sink = sink.wrapping_add(waits_made_of(std::hint::black_box(&tabs).iter().filter(|t| t.4).map(|t| (t.0, t.1, t.2, t.3))));
            }
            let after = t.elapsed().as_nanos() as f64 / N as f64;
            println!("{waiting} of 24 tabs waiting: counting {before:.1} ns a frame, the check {after:.1} ns ({sink})");
        }
    }
}
