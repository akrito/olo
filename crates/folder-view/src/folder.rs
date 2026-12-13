//! A folder window: its menu bar, the folder shown as icons, mini icons,
//! a list or columns, and the count along the bottom. Its window's own
//! view, on a looper of its own: it lists its folder (on workers),
//! selects, takes the keyboard, drags out, takes what's dropped on it,
//! edits a name; what opens other windows or changes files it asks of
//! the app ([`crate::FolderAsk`]), which tells it what happened
//! ([`FolderMsg`]).

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use olo_kit::{
    Bounds, Child, ClickEvent, CursorStyle, Cx, DropAccept, DropOffer, Dropped, Element, FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement as _, KeyDownEvent, Menu, MenuBar,
    Messenger, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Painter, ParentElement as _, PathBuilder, Pixels, Point, ScrollHandle, SharedString, Styled as _, View, WindowCx,
    canvas, div, menu, metrics as m, point, px, size,
    style::{self, Align},
    theme,
    widgets::{
        Button, SCROLL_BAR, ScrollView, TextField, TextFieldEvent,
        list::{Cell, Column, ColumnListView, ListModel},
        open_alert, text_field,
    },
};
use olo_kit_base::list::{ListState, Mods, SelectionBand, TypeSelect};
use olo_theme::mix;

use olo_files::progress::CancelWake;

use crate::{
    FolderAsk, JobKind, SavedFolder, ViewMode, WinInfo, ask, columns,
    fs::{self, Entry},
    items::{self, DropTarget, Look, Rename, Spring},
    model::{Loader, Order, Pane, SortKey},
    watch,
};

/// How long after a click on a selected item's name editing starts (a
/// double-click within it opens the item instead), as on BeOS.
const EDIT_DELAY: Duration = Duration::from_millis(600);
/// How far a press moves before it's a drag.
const DRAG_SLOP: f32 = 3.0;
/// Navigator bar geometry: 32 pt bar (symmetric 6 pt top/bottom margins around
/// 22 × 20 pt bevelled Back / Forward / Up / Refresh buttons and the sunken
/// path well 6 pt from them, snapping every horizontal edge to whole device
/// pixels at 1×, 1.5×, and 2×).
const NAV_HEIGHT: f32 = 32.0;
const NAV_BTN_W: f32 = 22.0;
const NAV_BTN_H: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NavBtn {
    Back,
    Forward,
    Up,
    Refresh,
}

/// Delay before showing a pending spinner for a slow inline address submission
/// (fast local lookups finish in < 1 ms without flashing a spinner).
const PATH_PENDING_DELAY: Duration = Duration::from_millis(150);
const PATH_SPINNER_TICK: Duration = Duration::from_millis(60);

/// Inline location edit inside the Navigator bar's path well.
pub(crate) struct PathEdit {
    field: Child<TextField>,
    /// Location the edit began from (so switching views before pressing Enter
    /// resolves relative paths against the folder the user started editing).
    base: PathBuf,
    /// Remote host prefix kept in the left status prefix while editing a
    /// `rex://` path (typing `/other/dir` or `~/other` stays on this host;
    /// typing a full `rex://host/…` or `file://…` switches).
    remote_host: Option<String>,
    /// Inline error shown in red on the focus ring and status bar while keeping
    /// the typed text in place for quick correction.
    error: Option<String>,
    /// True while a submitted target is resolving/verifying on the bounded
    /// per-window resolver worker.
    pending: bool,
    /// True once a slow submission has crossed `PATH_PENDING_DELAY`, showing
    /// a neutral ¾-arc spinner inside the well and `"Opening…"` in the count bar.
    pending_shown: bool,
    /// Instant the pending spinner started showing (drives smooth paint-time
    /// rotation via `g.paint_again_within` without a separate UI timer loop).
    pending_since: Option<Instant>,
}

/// Result of resolving a local path submitted in the inline Navigator address
/// bar on a worker thread.
pub enum LocalResolution {
    Dir(PathBuf),
    File { parent: PathBuf, item: PathBuf, hidden: bool },
    Missing,
}

/// Verified destination folder listing fetched on the inline address resolver
/// worker so the window never replaces its current folder until the target can
/// actually be listed, and never fetches the destination twice.
pub struct VerifiedListing {
    pub dir: PathBuf,
    pub entries: Vec<Entry>,
    pub sorted_order: crate::model::Order,
    pub free_bytes: Option<u64>,
    pub host_state: Option<crate::remote::HostState>,
    pub select: Option<PathBuf>,
}

/// Outcome of resolving and verifying a path submitted in the Navigator address bar.
pub enum AddressOutcome {
    Ready(VerifiedListing),
    SelectInCurrent { parent: PathBuf, item: PathBuf },
    HiddenFile(String),
    MissingLocal(PathBuf),
    MissingRemote { host: String, resolved: String },
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PathResolveJob {
    edit_gen: u64,
    target: PathBuf,
    hidden: bool,
    current_loc: PathBuf,
    current_healthy: bool,
    allow_same_dir_shortcut: bool,
}

struct InFlightResolve {
    target: PathBuf,
    hidden: bool,
    cancel: Arc<AtomicBool>,
    wake: Arc<CancelWake>,
}

struct PathResolverState {
    in_flight: Option<InFlightResolve>,
    queued: Option<PathResolveJob>,
    closed: bool,
    spawned: bool,
}

type PostResolve = Box<dyn FnOnce(bool) + Send>;
type ResolveRunner = Arc<dyn Fn(PathResolveJob, Arc<AtomicBool>, Arc<CancelWake>) -> Option<PostResolve> + Send + Sync>;

/// One bounded, single-slot inline address resolver per folder window:
/// - Allocates at most one worker thread for the lifetime of the window.
/// - Coalesces duplicate submissions matching the in-flight or queued `(target, hidden)`.
/// - Retains only the newest queued target while a previous call is blocked.
/// - Cancels and wakes in-flight remote Rex calls on re-submission, edit, or close.
pub(crate) struct PathResolver {
    inner: Arc<(Mutex<PathResolverState>, Condvar)>,
    runner: ResolveRunner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmitOutcome {
    Scheduled,
    Coalesced,
}

impl PathResolver {
    fn new(to: Messenger<FolderMsg>) -> Self {
        Self::with_runner(move |job, cancel, wake| {
            let (outcome, warm_kinds) = resolve_and_verify(&job, &cancel, &wake);
            let to = to.clone();
            let cancel_post = cancel.clone();
            Some(Box::new(move |has_queued: bool| {
                to.send(FolderMsg::AddressResolved { edit_gen: job.edit_gen, hidden: job.hidden, outcome });
                if !has_queued && !warm_kinds.is_empty() && !cancel_post.load(Ordering::Acquire) {
                    olo_xdg::open::warm(warm_kinds);
                }
            }))
        })
    }

    fn with_runner<F>(runner: F) -> Self
    where
        F: Fn(PathResolveJob, Arc<AtomicBool>, Arc<CancelWake>) -> Option<PostResolve> + Send + Sync + 'static,
    {
        Self { inner: Arc::new((Mutex::new(PathResolverState { in_flight: None, queued: None, closed: false, spawned: false }), Condvar::new())), runner: Arc::new(runner) }
    }

    fn submit(&self, job: PathResolveJob) -> SubmitOutcome {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed {
            return SubmitOutcome::Coalesced;
        }
        // Coalesce duplicate Enter presses matching an already-queued job.
        if let Some(queued) = &st.queued
            && queued.target == job.target
            && queued.hidden == job.hidden
        {
            return SubmitOutcome::Coalesced;
        }
        // Coalesce duplicate Enter presses for the exact same active target.
        if st.queued.is_none()
            && let Some(active) = &st.in_flight
            && active.target == job.target
            && active.hidden == job.hidden
            && !active.cancel.load(Ordering::Acquire)
        {
            return SubmitOutcome::Coalesced;
        }
        if let Some(active) = &st.in_flight {
            active.cancel.store(true, Ordering::Release);
            active.wake.wake();
        }
        st.queued = Some(job);
        let need_spawn = !st.spawned;
        if need_spawn {
            st.spawned = true;
        }
        cv.notify_one();
        drop(st);
        if need_spawn {
            let shared = self.inner.clone();
            let runner = self.runner.clone();
            std::thread::spawn(move || {
                let (lock, cv) = &*shared;
                loop {
                    let (job, cancel, wake) = {
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if st.closed {
                                st.in_flight = None;
                                return;
                            }
                            if let Some(job) = st.queued.take() {
                                let cancel = Arc::new(AtomicBool::new(false));
                                let wake = Arc::new(CancelWake::new());
                                st.in_flight = Some(InFlightResolve { target: job.target.clone(), hidden: job.hidden, cancel: cancel.clone(), wake: wake.clone() });
                                break (job, cancel, wake);
                            }
                            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let post = runner(job, cancel.clone(), wake);
                    let (should_run, has_queued) = {
                        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                        st.in_flight = None;
                        (!cancel.load(Ordering::Acquire) && !st.closed, st.queued.is_some())
                    };
                    if let Some(finish) = post
                        && should_run
                    {
                        finish(has_queued);
                    }
                }
            });
        }
        SubmitOutcome::Scheduled
    }

    pub(crate) fn cancel_active(&self) {
        let (lock, _) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.queued = None;
        if let Some(active) = &st.in_flight {
            active.cancel.store(true, Ordering::Release);
            active.wake.wake();
        }
    }

    fn shutdown(&self) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        st.queued = None;
        if let Some(active) = &st.in_flight {
            active.cancel.store(true, Ordering::Release);
            active.wake.wake();
        }
        cv.notify_all();
    }
}

impl Drop for PathResolver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// What a folder window is told: by its workers, by the app, by itself
/// later.
pub enum FolderMsg {
    /// A folder listed (asked as request `generation`).
    Listed {
        path: PathBuf,
        generation: u64,
        result: Result<Vec<Entry>, String>,
        free_bytes: Option<u64>,
        host_state: Option<crate::remote::HostState>,
        resolved: Option<PathBuf>,
    },
    /// Local free space refreshed off the UI thread after listing or incremental
    /// disk changes (`generation` guards against stale directory listings and
    /// `seq` guards single-flight watcher refreshes).
    FreeSpace {
        path: PathBuf,
        generation: Option<u64>,
        seq: Option<u64>,
        free_bytes: Option<u64>,
    },
    /// A new remote folder created off the UI thread, ready to rename in place.
    Created {
        dir: PathBuf,
        result: Result<(PathBuf, Option<Entry>), String>,
    },
    /// A path submitted in the inline Navigator address bar, resolved and
    /// verified (including initial destination listing) on the window's bounded
    /// resolver worker.
    AddressResolved {
        edit_gen: u64,
        hidden: bool,
        outcome: AddressOutcome,
    },
    /// Changes seen on disk.
    Changed(Arc<Vec<watch::Change>>),
    /// List everything again (hidden files shown or not, now).
    Reload(bool),
    /// These, selected (as their listing brings them in).
    Select(Vec<PathBuf>),
    /// A rename was refused: the item's name field again, with what was
    /// typed in it.
    EditNameAgain(PathBuf, String),
    /// An Empty Trash chosen here left something: said over this window.
    Leftovers(crate::Leftovers),
    /// Opened from this folder's window: Back goes there.
    CameFrom(PathBuf),
    /// Goes to a folder in this window (a link opened here found one:
    /// `fs::open_files`).
    GoTo(PathBuf),
    /// Empty Trash asked here, as its File menu asks it, for another
    /// program (`olo-tracker --empty-trash`).
    AskEmptyTrash,
    /// Something it shows that isn't its own changed (Undo's name, the
    /// places, a backup's marks, a thumbnail): shown again.
    Refresh,
    /// Quick Look's arrows: the selection a step on, and shown there.
    Step(isize),
    /// What a Paste found on the clipboard, for the folder asked in.
    Pasted(PathBuf, Option<(String, Vec<u8>)>),
    FilesPasted {
        win: u64,
        from: PathBuf,
        dest: PathBuf,
        paths: Vec<PathBuf>,
    },
    /// A drag out of it is over.
    DragOver,
    /// Forward (its tab chosen from a notification), with a token.
    Activate(Option<String>),
    Close,
}

/// A view held in a pane of another app's window (the Armada app's file manager over a
/// host's home), not a window of its own: no menu bar of its own (its window's carries
/// what it does), its title and path the window's, and kept within one folder.
#[derive(Clone, Debug, PartialEq)]
pub struct InPane {
    /// The folder it is kept within (`armada://HOST/~`): Home goes there, and an address
    /// elsewhere is said not to be shown here.
    pub within: PathBuf,
    /// `within`'s full path on its host (`/home/sam`): a full path typed inside it is taken
    /// as from it.
    pub within_full: String,
    /// Whether its app changes files there yet (a new folder, a name, a drop, the Trash):
    /// where not, nothing in the view asks it to.
    pub changes: bool,
    /// Take incoming file copies while all of the other edit commands are off.
    pub incoming_files: bool,
    /// Its host's name as the person knows it, in the navigator's chip (its address has
    /// the host's id).
    pub host: String,
}

/// What a view held in a pane ([`InPane`]) never asks of its app while it changes nothing.
const PANE_CHANGES: &[&str] = &[
    "new-folder", "rename", "duplicate", "link", "undo", "redo", "trash", "remote-delete", "restore", "empty-trash", "cut", "copy", "paste", "paste-into", "older-versions",
];

/// What only a window of its own on this computer does (its own windows, this computer's
/// places, Tracker's and Rex's own windows): never asked in a pane.
const PANE_NEVER: &[&str] = &[
    "new", "new-window", "open-new-window", "group-windows", "terminal", "terminal-selected", "rex", "rex-selected", "go-desktop", "go-root", "go-trash", "favorite-on", "favorite-off",
    "find", "quick-look", "info", "navigator",
];

pub struct FolderWin {
    pub path: PathBuf,
    /// Held in a pane of another app's window, not a window of its own.
    pub pane: Option<InPane>,
    /// The folders it showed, the one it was opened from first, and which
    /// it shows now (Go ▸ Back and Forward, the mouse's back and forward
    /// buttons: in this window, as Haiku's Tracker navigates in one).
    pub history: Vec<PathBuf>,
    pub at: usize,
    pub entries: Vec<Entry>,
    pub view: ViewMode,
    pub list: ListState,
    /// Its folder's order (`sorts`: the one chosen for it, else Olo's).
    pub sort: Order,
    /// Changed on disk while being listed: list again when it lands.
    pub dirty: bool,
    pub error: Option<String>,
    /// The item whose name is being edited in place.
    pub editing: Option<Rename>,
    /// A click on an already-selected item's name starts editing it after
    /// a moment, unless a double-click (open) follows.
    pub pending_edit: Option<(PathBuf, Instant)>,
    /// Column view: the columns after the root, which column has the
    /// keyboard (0 is the root).
    pub panes: Vec<Pane>,
    pub active: usize,
    /// What the columns' scroll last brought into view (active column,
    /// columns, preview): scrolling follows the keyboard only when that
    /// changes.
    pub col_focus: Option<(usize, usize, bool)>,
    /// Whether hidden files are listed (Tracker-wide; kept for new columns).
    pub hidden: bool,
    pub loader: Loader,
    /// Listing requests: the last one made, the one the root waits for,
    /// and how many items the root's listing has found so far.
    pub generation: u64,
    pub root_generation: u64,
    pub loading: bool,
    pub listed: Arc<AtomicU64>,
    /// Items to select once their folder's listing brings them in, by
    /// folder.
    pub pending_select: Vec<(PathBuf, Vec<PathBuf>)>,
    /// Selections made in code, to scroll into view: (column, row).
    pub show: Vec<(usize, usize)>,

    /// The app's number for this window.
    pub id: u64,
    /// The window's surface, as last drawn (which workspace it's on),
    /// and its size (kept for an upgrade).
    pub surface: Option<u32>,
    pub size: (u32, u32),
    pub focus: FocusHandle,
    scroll: ScrollHandle,
    geo: RefCell<IconGeo>,
    press: Option<Press>,
    band: Option<(Point<Pixels>, SelectionBand)>,
    /// Where the band reaches now (in the window).
    band_at: Point<Pixels>,
    pub typing: TypeSelect,
    pub spring: Spring,
    /// Where what's dragged over it would go: the column and item it
    /// would be dropped on (None: into the column's folder), if it's
    /// taken there.
    pub dropping: Option<(usize, Option<usize>)>,
    list_model: ListModel,
    pub cols: columns::Cols,
    pub(crate) path_said: bool,
    /// Last location reflected in the window title & agent path (follows
    /// Columns view's deepest open subfolder so tab title and path well agree).
    shown_loc: PathBuf,
    /// The keyboard goes back to the view (a name's edit ended).
    focus_after_edit: bool,
    /// The view the keyboard was last given to.
    focused_view: Option<ViewMode>,
    /// Bumped whenever the items change (`names` follows it).
    pub stamp: u64,
    names: (u64, Rc<[SharedString]>),
    polling: bool,
    /// Free bytes reported by the root folder's last listing worker (local or remote).
    pub free_bytes: Option<u64>,
    /// Debounce timestamp for async local free-space refreshes after watcher events.
    free_refresh_at: Option<Instant>,
    /// True while a trailing free-space refresh timer is scheduled for bursts of edits.
    free_refresh_pending: bool,
    /// True while a watcher-driven `statvfs` worker is already in flight for this window.
    free_refresh_in_flight: bool,
    /// True when another watcher change arrived while a `statvfs` worker was in flight.
    free_refresh_queued: bool,
    /// Monotonic sequence number for watcher-driven free-space measurements.
    free_refresh_seq: u64,
    /// Connection state of a remote host, shown as the Navigator's live status light.
    pub remote_state: Option<crate::remote::HostState>,
    nav_hover: Option<NavBtn>,
    nav_press: Option<NavBtn>,
    /// Inline address-bar edit in the Navigator path well.
    pub(crate) path_edit: Option<PathEdit>,
    /// Bumped on every submitted inline address or folder change so stale
    /// async path resolution replies are ignored.
    pub(crate) path_edit_gen: u64,
    /// Single-slot bounded worker resolving and verifying inline address edits.
    pub(crate) path_resolver: PathResolver,
    /// What the app was last told of this window.
    told: Option<WinInfo>,
}

/// The icon view's grid as last laid out; with where its content is (in
/// the window: it scrolls) and what of it shows when asked for
/// (`FolderWin::icon_geo`).
#[derive(Default, Clone, Copy)]
struct IconGeo {
    origin: Point<Pixels>,
    view: Bounds<Pixels>,
    cols: usize,
    cell: (f32, f32),
    inset: f32,
    /// From the left to the first column: the room past the columns
    /// shared by both sides in the icon view (`inset` and the rest on the
    /// right, the grid sat off to the left: Gemini's look, 2026-11-28).
    inset_x: f32,
}

impl IconGeo {
    /// Item `i`'s cell, in the window.
    fn cell_at(&self, i: usize) -> Bounds<Pixels> {
        let (c, r) = (i % self.cols.max(1), i / self.cols.max(1));
        Bounds { origin: point(self.origin.x + px(self.inset_x + c as f32 * self.cell.0), self.origin.y + px(self.inset + r as f32 * self.cell.1)), size: size(px(self.cell.0), px(self.cell.1)) }
    }

    /// The item whose cell `p` is in, of `n`.
    fn index_at(&self, p: Point<Pixels>, n: usize) -> Option<usize> {
        let (x, y) = (f32::from(p.x - self.origin.x) - self.inset_x, f32::from(p.y - self.origin.y) - self.inset);
        if x < 0.0 || y < 0.0 || self.cols == 0 {
            return None;
        }
        let (c, r) = ((x / self.cell.0.max(1.0)) as usize, (y / self.cell.1.max(1.0)) as usize);
        (c < self.cols).then_some(r * self.cols + c).filter(|i| *i < n)
    }
}

/// A press in the icon view: where (in the window and the content), with
/// what, on which item, and what it has become.
struct Press {
    at: Point<Pixels>,
    button: MouseButton,
    item: Option<usize>,
    /// The item was selected before (a click then selects it alone, on
    /// release, so a drag takes the whole selection).
    was_selected: bool,
    on_label: bool,
    mods: Modifiers,
    dragging: bool,
    /// The second press of a double click: it opens at its release,
    /// unless dragged.
    opens: bool,
}

pub fn mods(m: &Modifiers) -> Mods {
    Mods { command: m.control || m.platform, shift: m.shift }
}

impl FolderWin {
    pub fn new(id: u64, path: PathBuf, view: ViewMode, hidden: bool, cx: &mut Cx<Self>) -> Self {
        let loader = Loader { to: cx.messenger() };
        let path_resolver = PathResolver::new(cx.messenger());
        let list_model = ListModel::new(true);
        let sort = crate::sorts::of(&path);
        let mut w = FolderWin {
            history: vec![path.clone()],
            at: 0,
            path,
            entries: Vec::new(),
            view,
            list: ListState { multiple: true, ..Default::default() },
            sort,
            dirty: false,
            error: None,
            editing: None,
            pending_edit: None,
            panes: Vec::new(),
            active: 0,
            col_focus: None,
            hidden,
            loader,
            generation: 0,
            root_generation: 0,
            loading: true,
            listed: Arc::default(),
            pending_select: Vec::new(),
            show: Vec::new(),
            id,
            surface: None,
            size: (560, 380),
            focus: FocusHandle::new(),
            scroll: ScrollHandle::new(),
            geo: RefCell::default(),
            press: None,
            band: None,
            band_at: Point::default(),
            typing: TypeSelect::default(),
            spring: Spring::default(),
            dropping: None,
            list_model,
            cols: columns::Cols::default(),
            path_said: false,
            shown_loc: PathBuf::new(),
            focus_after_edit: false,
            focused_view: None,
            stamp: 0,
            names: (u64::MAX, Rc::from(Vec::new())),
            polling: false,
            free_bytes: None,
            free_refresh_at: None,
            free_refresh_pending: false,
            free_refresh_in_flight: false,
            free_refresh_queued: false,
            free_refresh_seq: 0,
            remote_state: None,
            nav_hover: None,
            nav_press: None,
            path_edit: None,
            path_edit_gen: 0,
            path_resolver,
            told: None,
            pane: None,
        };
        w.reload(hidden);
        w
    }

    /// A view held in a pane of another app's window ([`InPane`]), at `path`.
    pub fn in_pane(id: u64, path: PathBuf, view: ViewMode, hidden: bool, pane: InPane, cx: &mut Cx<Self>) -> Self {
        let mut w = Self::new(id, path, view, hidden, cx);
        w.pane = Some(pane);
        w
    }

    /// The name the navigator's chip gives the host of `rex`: a pane's host as its window
    /// names it.
    fn host_shown(&self, rex: &fs::RexPath) -> String {
        self.pane.as_ref().map_or_else(|| rex.host.clone(), |p| p.host.clone())
    }

    /// What a pane offers in its window's menu of it (Olo Agent Armada's Files menu): each
    /// item's command `prefix` and the view's own, for the window to hand back to
    /// [`Self::run`]; what it can't do there now dimmed, the view and Show Hidden Files
    /// checked as they are.
    pub fn pane_menu(&self, title: &str, prefix: &str) -> Menu {
        let c = |command: &str| format!("{prefix}{command}");
        let has_sel = !self.current().1.selected.is_empty();
        Menu::new(title.to_owned())
            .item("Open", c("open"))
            .key("o")
            .enabled(has_sel)
            .item("Open Parent", c("parent"))
            .key("up")
            .separator()
            .item("Back", c("back"))
            .key("[")
            .enabled(self.can_go(-1))
            .item("Forward", c("forward"))
            .key("]")
            .enabled(self.can_go(1))
            .item("Edit Location", c("edit-location"))
            .shift_key("g")
            .item("Home", c("go-home"))
            .separator()
            .item("Icon View", c("view-icons"))
            .key("1")
            .checked(self.view == ViewMode::Icons)
            .item("Mini Icon View", c("view-mini"))
            .key("2")
            .checked(self.view == ViewMode::MiniIcons)
            .item("List View", c("view-list"))
            .key("3")
            .checked(self.view == ViewMode::List)
            .item("Column View", c("view-columns"))
            .key("4")
            .checked(self.view == ViewMode::Columns)
            .separator()
            .item("Show Hidden Files", c("hidden"))
            .checked(self.hidden)
            .item("Refresh", c("reload"))
    }

    /// Whether its location is being edited (its Navigator's field takes Edit's commands).
    pub fn editing_location(&self) -> bool {
        self.path_edit.is_some()
    }

    /// Gives the keyboard where a click in it would leave it, once it is drawn: a name's or
    /// the address's field being edited, else List view's list, else the view. For an app
    /// that shows it in another's place (Armada's file managers): the view's own first
    /// element is its root, and the keyboard given there was never its list's (a file shown
    /// selected in the colour of one without the keyboard, the arrows going nowhere).
    pub fn take_keyboard(&mut self, cx: &mut Cx<Self>) {
        if let Some(r) = &self.editing {
            r.field.focus(cx);
        } else if let Some(pe) = &self.path_edit {
            pe.field.focus(cx);
        } else if self.view == ViewMode::List {
            self.list_model.focus(cx);
        } else {
            self.focus.focus(cx);
        }
    }

    /// Whether it has the keyboard where [`Self::take_keyboard`] gives it.
    pub fn has_keyboard(&self, cx: &WindowCx) -> bool {
        if let Some(r) = &self.editing {
            r.field.is_focused(cx)
        } else if let Some(pe) = &self.path_edit {
            pe.field.is_focused(cx)
        } else if self.view == ViewMode::List {
            self.list_model.is_focused(cx)
        } else {
            self.focus.is_focused(cx)
        }
    }

    /// Whether it may ask its app to change files.
    pub fn may_change(&self) -> bool {
        self.pane.as_ref().is_none_or(|p| p.changes)
    }

    pub(crate) fn takes_file_copies(&self) -> bool {
        self.pane.as_ref().is_some_and(|p| p.incoming_files)
    }

    /// A file copy on the surrounding window, into the active folder.
    pub fn window_file_drop(&self, offer: &DropOffer) -> Option<DropAccept> {
        self.takes_file_copies().then(|| items::incoming_copy(offer, &self.current_dir())).flatten()
    }

    /// Whether its items are dragged out: not from a pane that changes nothing, whose paths
    /// (`armada://…`) nothing they'd be dropped on knows. A press on a row that moves draws
    /// a band there, as it does past the rows.
    pub(crate) fn drags_out(&self) -> bool {
        self.may_change()
    }

    /// `target` (an address typed) as a pane keeps it: a full path inside its folder taken
    /// as from it; none where it is elsewhere.
    fn within_pane(&self, target: PathBuf) -> Option<PathBuf> {
        let Some(pane) = &self.pane else { return Some(target) };
        let target = match (fs::rex_path(&target), fs::rex_path(&pane.within)) {
            (Some(t), Some(w)) if t.host == w.host && t.scheme == w.scheme && t.path.starts_with('/') => {
                let full = pane.within_full.trim_end_matches('/');
                match t.path.strip_prefix(full) {
                    Some("") => pane.within.clone(),
                    Some(rest) if rest.starts_with('/') => fs::join_name(&pane.within, rest.trim_start_matches('/')),
                    _ => return None,
                }
            }
            _ => target,
        };
        fs::starts_with_dir(&target, &pane.within).then_some(target)
    }

    /// Opened from `from`'s window: Back goes there.
    pub fn came_from(&mut self, from: PathBuf) {
        if self.history.len() == 1 && from != self.path {
            self.history.insert(0, from);
            self.at = 1;
        }
    }

    pub fn can_go(&self, by: isize) -> bool {
        self.at.checked_add_signed(by).is_some_and(|i| i < self.history.len())
    }

    /// Where it is: its folder, or in column view its deepest column's.
    pub fn location(&self) -> PathBuf {
        if self.view == ViewMode::Columns { self.panes.last().map_or_else(|| self.path.clone(), |p| p.path.clone()) } else { self.path.clone() }
    }

    /// A move into another folder by the person (in column view, a column
    /// opened or closed) kept in its history, the places after the one it
    /// was at forgotten, as a browser's. (Ben, 2026-11-07: "in column mode
    /// and go between columns/files the back/forward navigation doesn't
    /// seem to work": only the folder it was opened from was kept.)
    pub fn record_location(&mut self) {
        const KEPT: usize = 100;
        let here = self.location();
        if self.history.get(self.at) == Some(&here) {
            return;
        }
        self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
        self.path_resolver.cancel_active();
        self.history.truncate(self.at + 1);
        self.history.push(here);
        if self.history.len() > KEPT {
            self.history.remove(0);
        }
        self.at = self.history.len() - 1;
    }

    /// Back (`by` −1) or Forward (+1) through the places it was: in this
    /// window, the folder it comes back out of selected. In column view,
    /// a place inside its folder is the columns opened down to it.
    pub fn go(&mut self, by: isize, cx: &mut Cx<Self>) {
        let Some(to) = self.at.checked_add_signed(by).filter(|&i| i < self.history.len()) else { return };
        self.end_path_edit(cx);
        let (from, path) = (self.location(), self.history[to].clone());
        self.at = to;
        if self.view == ViewMode::Columns && fs::starts_with_dir(&path, &self.path) {
            if self.editing.is_some() {
                self.end_rename(false, cx);
            }
            self.cols.end_press();
            self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
            self.show_in_columns(&path, &from);
            cx.invalidate();
            return;
        }
        self.show_folder(path.clone(), cx);
        // Back out of a folder inside it: that folder selected (except in
        // column view, where selecting a folder immediately opens its column
        // again and traps navigation).
        if self.view != ViewMode::Columns
            && let Some(segs) = fs::relative_components(&from, &path)
            && let Some(first) = segs.first()
        {
            self.pending_select.push((path.clone(), vec![fs::join_os(&path, first)]));
        }
    }

    /// Column view: the columns opened down to `dir` (inside its folder),
    /// each folder on the way selected in the column before, nothing in
    /// `dir`'s. Columns already showing the way stay; each other opens as
    /// the one before it is listed (`pending_select`).
    fn show_in_columns(&mut self, dir: &std::path::Path, from: &std::path::Path) {
        let Some(segs) = fs::relative_components(dir, &self.path) else { return };
        let mut way = vec![self.path.clone()];
        for c in segs {
            let next = fs::join_os(&way[way.len() - 1], &c);
            way.push(next);
        }
        let kept = self.panes.iter().zip(way.iter().skip(1)).take_while(|(p, d)| p.path == **d).count();
        self.panes.truncate(kept.min(way.len() - 1));
        self.pending_select.clear();
        for w in way.windows(2) {
            self.pending_select.push((w[0].clone(), vec![w[1].clone()]));
        }
        // Nothing selected in `dir`'s own column, so no column after it:
        // the folder come back out of, selected, would open again (a
        // folder chosen in a column opens the next), as Finder's columns
        // don't.
        let _ = from;
        match way.len() {
            1 => self.list.selected.clear(),
            n => {
                if let Some(p) = self.panes.get_mut(n - 2) {
                    p.list.selected.clear();
                }
            }
        }
        self.active = way.len() - 1;
        // Columns listed already take their selection now (and open the
        // next); the rest as their listings land.
        let mut k = 0;
        while k <= self.panes.len() {
            self.select_pending(k, false);
            k += 1;
        }
    }

    /// Show `path` in this window: listed afresh, sorted as it's sorted,
    /// nothing selected, the window titled for it.
    fn show_folder(&mut self, path: PathBuf, cx: &mut Cx<Self>) {
        let same_remote_host = fs::rex_path(&self.path).zip(fs::rex_path(&path)).is_some_and(|(a, b)| a.host.eq_ignore_ascii_case(&b.host));
        if !fs::is_remote(&path) {
            let places = path.clone();
            std::thread::spawn(move || olo_kit_base::places::visited(&places));
            self.free_bytes = None;
            self.remote_state = None;
        } else {
            self.free_bytes = None;
            if !same_remote_host {
                self.remote_state = None;
            }
        }
        self.sort = crate::sorts::of(&path);
        self.path = path;
        self.entries.clear();
        self.list = ListState { multiple: true, ..Default::default() };
        self.list_model.state_mut().selected.clear();
        self.error = None;
        if self.editing.take().is_some() || self.path_edit.take().is_some() {
            self.focus_after_edit = true;
        }
        self.pending_edit = None;
        self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
        self.path_resolver.cancel_active();
        self.cols.end_press();
        self.panes.clear();
        self.active = 0;
        self.col_focus = None;
        self.pending_select.clear();
        self.show.clear();
        self.scroll.set_offset(cx, Point::default());
        self.path_said = false;
        self.request(None);
        cx.invalidate();
    }

    /// Opens `e`: a folder in this window (`go_to`), a file by what opens
    /// its kind.
    pub fn open(&mut self, e: &Entry, cx: &mut Cx<Self>) {
        if e.is_dir {
            self.go_to(e.path.clone(), None, cx);
        } else {
            fs::open(e);
        }
    }

    /// Goes to folder `path` in this window (Ben, 2026-11-25: "when
    /// opening a folder it shouldn't open it in a new window it should
    /// take you to that folder in the current window you open it from"),
    /// where BeOS's Tracker opened a window a folder: a new place in its
    /// history, so Back comes back to where it was. `select`: what is
    /// selected there once it is listed (Open Parent: the folder it came
    /// out of). File ▸ New Window and Open in New Window still give a
    /// window of its own.
    pub fn go_to(&mut self, path: PathBuf, select: Option<PathBuf>, cx: &mut Cx<Self>) {
        if path == self.location() {
            return;
        }
        self.record_location();
        self.history.truncate(self.at + 1);
        self.history.push(path.clone());
        self.at = self.history.len() - 1;
        self.show_folder(path.clone(), cx);
        if let Some(select) = select {
            self.pending_select.push((path, vec![select]));
        }
    }

    /// Goes up one folder (Open Parent / Navigator Up button). In column view,
    /// closes the deepest open child column if one is open, or ascends Column 0
    /// to its parent WITHOUT re-selecting the child folder (selecting a folder
    /// in column view calls `follow()` and immediately re-opens that child
    /// column, trapping Up in an infinite loop).
    pub fn go_parent(&mut self, cx: &mut Cx<Self>) {
        self.end_path_edit(cx);
        match plan_parent(self.view, &self.path, self.panes.last().map(|p| p.path.as_path())) {
            ParentAction::PopPane => {
                if self.editing.is_some() {
                    self.end_rename(false, cx);
                }
                self.cols.end_press();
                self.record_location();
                self.panes.pop();
                let last = self.panes.len();
                if last > 0 {
                    self.panes[last - 1].first = false;
                }
                let parent_dir = self.column_at(last).0.to_owned();
                self.column_at(last).2.selected.clear();
                self.active = last;
                let kept: Vec<PathBuf> = self.watched().map(Path::to_owned).collect();
                retain_pending_after_pop(&mut self.pending_select, &kept, &parent_dir);
                self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
                self.path_resolver.cancel_active();
                self.record_location();
                cx.invalidate();
            }
            ParentAction::GoTo { dir, select } => self.go_to(dir, select, cx),
            ParentAction::AtRoot => {}
        }
    }

    /// Starts editing the Navigator address bar inline in place of the display
    /// path well, pre-filled with the current location (selected for quick
    /// replacement or editing).
    pub(crate) fn begin_path_edit(&mut self, cx: &mut Cx<Self>) {
        self.pending_edit = None;
        self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
        self.path_resolver.cancel_active();
        if self.editing.is_some() {
            self.end_rename(true, cx);
        }
        if let Some(pe) = &mut self.path_edit {
            pe.error = None;
            pe.pending = false;
            pe.pending_shown = false;
            let len = pe.field.read(cx).text().len();
            pe.field.update(cx, move |f, cx| f.set_selection(0..len, cx));
            pe.field.focus(cx);
            cx.invalidate();
            return;
        }
        let loc = self.location();
        let (remote_host, initial) = match fs::rex_path(&loc) {
            Some(rex) => (Some(self.host_shown(&rex)), rex.path),
            None => (None, fs::display_path(&loc)),
        };
        let len = initial.len();
        let field = text_field(cx, |f| f.keeps_enter().font_size(style::SMALL_SIZE).name("Location").with_text(initial));
        field.update(cx, move |f, cx| f.set_selection(0..len, cx));
        field.focus(cx);
        cx.subscribe(&field, |f: &mut FolderWin, e: &TextFieldEvent, cx| match e {
            TextFieldEvent::Entered => f.commit_path_edit(cx),
            TextFieldEvent::Changed => {
                f.path_edit_gen = f.path_edit_gen.wrapping_add(1);
                f.path_resolver.cancel_active();
                if let Some(pe) = &mut f.path_edit {
                    let had_state = pe.error.take().is_some() || pe.pending || pe.pending_shown;
                    pe.pending = false;
                    pe.pending_shown = false;
                    if had_state {
                        cx.invalidate();
                    }
                }
            }
            TextFieldEvent::Typed(_) => {}
        });
        self.path_edit = Some(PathEdit { field, base: loc, remote_host, error: None, pending: false, pending_shown: false, pending_since: None });
        cx.invalidate();
    }

    /// Leaves inline address-bar editing without navigating, returning keyboard
    /// focus to the folder view.
    pub(crate) fn end_path_edit(&mut self, cx: &mut Cx<Self>) {
        self.end_path_edit_inner(true, cx);
    }

    /// Leaves inline address-bar editing when focus moves away (e.g. via Tab
    /// or clicking toolbar buttons): restores List View focus if focus landed
    /// on the window root, while leaving focus on any newly focused control.
    fn end_path_edit_from_blur(&mut self, cx: &mut Cx<Self>) {
        let restore = self.view == ViewMode::List && self.focus.is_focused(cx);
        self.end_path_edit_inner(restore, cx);
    }

    fn end_path_edit_inner(&mut self, restore_focus: bool, cx: &mut Cx<Self>) {
        if self.path_edit.take().is_some() {
            self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
            self.path_resolver.cancel_active();
            if restore_focus {
                self.focus_after_edit = true;
            }
            cx.invalidate();
        }
    }

    fn set_path_edit_error(&mut self, message: String, cx: &mut Cx<Self>) {
        if let Some(pe) = &mut self.path_edit {
            pe.pending = false;
            pe.pending_shown = false;
            pe.error = Some(message);
            pe.field.focus(cx);
            cx.invalidate();
        } else {
            self.error(message, cx);
        }
    }

    /// Navigates this window to the path typed in the inline Navigator address
    /// bar via this window's single bounded resolver worker: resolves and lists
    /// the destination off the UI thread before replacing the current folder,
    /// keeping the old folder and typed text intact on failure.
    fn commit_path_edit(&mut self, cx: &mut Cx<Self>) {
        self.submit_path_edit(true, cx);
    }

    fn submit_path_edit(&mut self, allow_same_dir_shortcut: bool, cx: &mut Cx<Self>) {
        let Some((raw, base)) = self.path_edit.as_ref().map(|pe| (pe.field.read(cx).text().to_owned(), pe.base.clone())) else { return };
        if raw.trim().is_empty() {
            self.end_path_edit(cx);
            return;
        }
        let loc = self.location();
        let Some(target) = resolve_address_input(&raw, &base) else {
            self.set_path_edit_error("That isn’t a valid location.".into(), cx);
            return;
        };
        let Some(target) = self.within_pane(target) else {
            self.set_path_edit_error(olo_kit::tr!("Only your home on this host can be shown here.").to_owned(), cx);
            return;
        };
        if target == loc && self.error.is_none() {
            self.end_path_edit(cx);
            return;
        }
        let next_gen = self.path_edit_gen.wrapping_add(1);
        let active_loading = match self.active_pane() {
            Some(p) => p.loading,
            None => self.loading,
        };
        let job = PathResolveJob { edit_gen: next_gen, target, hidden: self.hidden, current_loc: loc, current_healthy: self.error.is_none() && !active_loading, allow_same_dir_shortcut };
        if allow_same_dir_shortcut {
            if self.path_resolver.submit(job) == SubmitOutcome::Coalesced {
                return;
            }
        } else {
            self.path_resolver.cancel_active();
            self.path_resolver.submit(job);
        }
        self.path_edit_gen = next_gen;
        if let Some(pe) = &mut self.path_edit {
            pe.error = None;
            pe.pending = true;
            pe.pending_shown = false;
            pe.pending_since = None;
        }
        cx.after_do(PATH_PENDING_DELAY, move |f, cx| f.show_path_pending(next_gen, cx));
        cx.invalidate();
    }

    fn show_path_pending(&mut self, edit_gen: u64, cx: &mut Cx<Self>) {
        let Some(pe) = &mut self.path_edit else { return };
        if self.path_edit_gen != edit_gen || !pe.pending {
            return;
        }
        pe.pending_shown = true;
        pe.pending_since = Some(Instant::now());
        cx.invalidate();
    }

    /// Transition cleanly to a destination folder that was already listed on the
    /// address resolver worker (avoiding a duplicate `list` / `readdir`).
    fn apply_verified_listing(&mut self, mut v: VerifiedListing, cx: &mut Cx<Self>) {
        let dir = v.dir;
        let same_loc = dir == self.location();
        if same_loc && self.error.is_none() && v.select.is_none() {
            self.end_path_edit(cx);
            return;
        }
        if !same_loc {
            self.record_location();
            self.history.truncate(self.at + 1);
            self.history.push(dir.clone());
            self.at = self.history.len() - 1;
        }
        if !fs::is_remote(&dir) {
            let places = dir.clone();
            std::thread::spawn(move || olo_kit_base::places::visited(&places));
        }
        self.sort = crate::sorts::of(&dir);
        if v.sorted_order != self.sort {
            crate::model::sort_entries(&mut v.entries, self.sort);
        }
        self.path = dir;
        self.stamp += 1;
        self.generation += 1;
        self.root_generation = self.generation;
        self.loading = false;
        self.dirty = false;
        self.error = None;
        self.free_bytes = v.free_bytes;
        self.remote_state = v.host_state;
        if !fs::is_remote(&self.path) && self.free_bytes.is_none() {
            let dir_for_space = self.path.clone();
            let gen_for_space = self.root_generation;
            let to = self.loader.to.clone();
            std::thread::spawn(move || {
                let free_bytes = fs::fs_space(&dir_for_space).map(|(f, _)| f);
                to.send(FolderMsg::FreeSpace { path: dir_for_space, generation: Some(gen_for_space), seq: None, free_bytes });
            });
        }
        self.entries = v.entries;
        self.list = ListState { multiple: true, ..Default::default() };
        self.list_model.state_mut().selected.clear();
        if self.editing.take().is_some() || self.path_edit.take().is_some() {
            self.focus_after_edit = true;
        }
        self.pending_edit = None;
        self.path_edit_gen = self.path_edit_gen.wrapping_add(1);
        self.path_resolver.cancel_active();
        self.cols.end_press();
        self.panes.clear();
        self.active = 0;
        self.col_focus = None;
        self.pending_select.clear();
        self.show.clear();
        self.scroll.set_offset(cx, Point::default());
        self.path_said = false;
        if let Some(item) = v.select {
            self.select_paths(std::slice::from_ref(&item));
        }
        cx.invalidate();
    }

    fn error(&self, message: String, cx: &mut Cx<Self>) {
        let _ = open_alert(cx, "Tracker", "warning", &message, &["OK"], |_, _| {});
    }

    /// Ends editing a name: renamed to what's in the field (`commit`), or
    /// left as it was.
    pub fn end_rename(&mut self, commit: bool, cx: &mut Cx<Self>) {
        let Some(r) = self.editing.take() else { return };
        if commit {
            let name = r.text(cx);
            ask(FolderAsk::Rename { win: Some(self.id), path: r.path, name });
        }
        // The keyboard back to the view.
        self.focus_after_edit = true;
        cx.invalidate();
    }

    /// The menus' and the views' items as the window shows them now.
    pub fn item_menu(&self, can_paste: bool) -> Menu {
        let one = self.current().1.selected.len() == 1;
        let dir = self.current_dir();
        let remote = fs::is_remote(&dir);
        let in_trash = !remote && dir.starts_with(fs::trash_files());
        let selected = self.selected_entries();

        // Group 1: Open family (Opus, 2026-11-25: keep all Open… items together).
        let mut menu = crate::launchers::action_items(Menu::new("").item("Open", "open").key("o"), &selected);
        if selected.iter().any(|e| e.is_dir) {
            menu = menu.item("Open in New Window", "open-new-window");
        }
        if !remote {
            if one && selected.first().and_then(fs::running_app).is_some() {
                menu = menu.item("New Window", "new-window");
            }
            if one {
                menu = fs::grouping_item(menu, selected.first());
            }
            if let Some(open_with) = open_with_menu(&selected) {
                menu = menu.submenu(open_with);
            }
            if let Some(play) = play_on_menu(&selected) {
                menu = menu.submenu(play);
            }
            if selected.iter().all(|e| e.is_dir) {
                menu = menu.item("Open in Terminal", "terminal-selected");
                menu = menu.item("Open in Olo Rex Client", "rex-selected");
            }
        } else if selected.iter().all(|e| e.is_dir) {
            menu = menu.item("Show Host in Olo Rex Client", "rex-selected");
        }

        // Group 2: Inspect.
        menu = menu.separator().item("Quick Look", "quick-look").key("y").enabled(one).item("Get Info", "info").key("i");
        if !remote && crate::backups::on() {
            let file = one && selected.first().is_some_and(|e| !e.is_dir);
            menu = menu.item("Older Versions…", "older-versions").enabled(file);
        }

        // Group 3: Modify.
        menu = menu.separator().item("Edit Name", "rename").key("e").enabled(one).item("Duplicate", "duplicate").key("d");
        if !remote {
            menu = menu.item("Create Link", "link");
            if !in_trash {
                menu = crate::archives::menu_items(menu, &selected);
            }
        }

        // Group 4: Clipboard.
        menu = clipboard_items(menu.separator(), &selected, &dir, can_paste && !in_trash).separator();

        // Group 5: Remove / Restore.
        if remote {
            menu = menu.item("Delete…", "remote-delete");
        } else if !in_trash {
            menu = menu.item("Move to Trash", "trash").key("t");
        } else if dir == fs::trash_files() {
            // Items at the top of the Trash go back where they came from.
            menu = menu.item("Restore", "restore");
        }
        menu
    }

    pub fn background_menu(&self, can_paste: bool) -> Menu {
        let dir = self.current_dir();
        let remote = fs::is_remote(&dir);
        let in_trash = !remote && dir.starts_with(fs::trash_files());
        let mut menu = Menu::new("")
            .item("New Folder", "new-folder")
            .shift_key("n")
            .enabled(!in_trash)
            .item("Paste", "paste")
            .key("v")
            .enabled(can_paste && !in_trash)
            .separator()
            .item("Icon View", "view-icons")
            .key("1")
            .checked(self.view == ViewMode::Icons)
            .item("Mini Icon View", "view-mini")
            .key("2")
            .checked(self.view == ViewMode::MiniIcons)
            .item("List View", "view-list")
            .key("3")
            .checked(self.view == ViewMode::List)
            .item("Column View", "view-columns")
            .key("4")
            .checked(self.view == ViewMode::Columns)
            .separator()
            .item("Get Info", "info")
            .key("i");
        if remote {
            menu = menu.item("Refresh", "reload").key("r").item("Show Host in Olo Rex Client", "rex");
        } else {
            menu = menu.item("Open in Terminal", "terminal").item("Open in Olo Rex Client", "rex");
        }
        let can_parent = !matches!(plan_parent(self.view, &self.path, self.panes.last().map(|p| p.path.as_path())), ParentAction::AtRoot);
        menu.item("Open Parent", "parent").key("up").enabled(can_parent)
    }

    /// The menu bar's menus.
    /// `undo`: Edit ▸ Undo's and Redo's names, and whether there's a step
    /// for each (the app's history).
    fn menus(&self, cx: &WindowCx, can_paste: bool, places: &olo_kit_base::places::Places, undo: &[(String, bool); 2]) -> Vec<Menu> {
        let current = self.current().1;
        let has_sel = !current.selected.is_empty();
        let dir = self.current_dir();
        let remote = fs::is_remote(&dir);
        let in_trash = !remote && dir.starts_with(fs::trash_files());
        let editing_path = self.path_edit.as_ref();
        // ⌘N a new window, ⇧⌘N a new folder, as Finder has them (Ben,
        // 2026-11-04: "pressing super+n should open a new tracker window").
        // (Its settings: its own, and which app opens which files.)
        let mut file = Menu::new("File")
            .app_items(Some("tracker"))
            .item("New Window", "new")
            .key("n")
            .item("New Folder", "new-folder")
            .shift_key("n")
            .enabled(!in_trash)
            .separator()
            .item("Open", "open")
            .key("o")
            .enabled(has_sel && editing_path.is_none())
            .item("Open Parent", "parent")
            .key("up")
            .enabled(!matches!(plan_parent(self.view, &self.path, self.panes.last().map(|p| p.path.as_path())), ParentAction::AtRoot))
            .item("Get Info", "info")
            .key("i");
        if remote {
            file = file.item("Show Host in Olo Rex Client", "rex");
        } else {
            file = file.item("Open in Terminal", "terminal").item("Open in Olo Rex Client", "rex");
        }
        file = file
            .item("Quick Look", "quick-look")
            .key("y")
            .enabled(has_sel && editing_path.is_none())
            .item("Edit Name", "rename")
            .key("e")
            .enabled(current.selected.len() == 1 && editing_path.is_none())
            .item("Duplicate", "duplicate")
            .key("d")
            .enabled(has_sel && editing_path.is_none());
        if !remote {
            file = file.item("Create Link", "link").enabled(has_sel && editing_path.is_none());
            if has_sel && !in_trash && editing_path.is_none() {
                file = crate::archives::menu_items(file, &self.selected_entries());
            }
        }
        let mut file = if remote {
            file.separator().item("Delete…", "remote-delete").enabled(has_sel && editing_path.is_none())
        } else {
            file.separator().item("Move to Trash", "trash").key("t").enabled(has_sel && !in_trash && editing_path.is_none())
        };
        if in_trash {
            file = file.item("Restore", "restore").enabled(has_sel && dir == fs::trash_files() && editing_path.is_none()).item("Empty Trash", "empty-trash").enabled(!fs::trash_is_empty());
        }
        let file = file.close_quit();
        let edit = if let Some(pe) = editing_path {
            let tf = pe.field.read(cx);
            let tf_sel = !tf.selection().is_empty();
            Menu::new("Edit")
                .item("Undo", "undo")
                .key("z")
                .enabled(tf.can_undo())
                .item("Redo", "redo")
                .shift_key("z")
                .enabled(tf.can_redo())
                .separator()
                .item("Cut", "cut")
                .key("x")
                .enabled(tf_sel)
                .item("Copy", "copy")
                .key("c")
                .enabled(tf_sel)
                .item("Paste", "paste")
                .key("v")
                .separator()
                .item("Select All", "select-all")
                .key("a")
                .item("Invert Selection", "invert")
                .key("s")
                .enabled(false)
                .separator()
                .item("Find…", "find")
                .key("f")
        } else {
            Menu::new("Edit")
                .item(undo[0].0.clone(), "undo")
                .key("z")
                .enabled(undo[0].1)
                .item(undo[1].0.clone(), "redo")
                .shift_key("z")
                .enabled(undo[1].1)
                .separator()
                .item("Cut", "cut")
                .key("x")
                .enabled(has_sel)
                .item("Copy", "copy")
                .key("c")
                .enabled(has_sel)
                .item("Paste", "paste")
                .key("v")
                .enabled(can_paste)
                .separator()
                .item("Select All", "select-all")
                .key("a")
                .item("Invert Selection", "invert")
                .key("s")
                .separator()
                // (A query of the disk, BeOS's File ▸ Find…, where every app's
                // Find… is.)
                .item("Find…", "find")
                .key("f")
        };
        let sort = |k: SortKey| self.sort.is_some_and(|(s, _)| s == k);
        let window = Menu::new("View")
            .item("Icon View", "view-icons")
            .key("1")
            .checked(self.view == ViewMode::Icons)
            .item("Mini Icon View", "view-mini")
            .key("2")
            .checked(self.view == ViewMode::MiniIcons)
            .item("List View", "view-list")
            .key("3")
            .checked(self.view == ViewMode::List)
            .item("Column View", "view-columns")
            .key("4")
            .checked(self.view == ViewMode::Columns)
            .separator()
            .submenu(
                Menu::new("Sort By")
                    .item("Folders by Name, Files by Date", "sort-default")
                    .checked(self.sort.is_none())
                    .separator()
                    .item("Name", "sort-name")
                    .checked(sort(SortKey::Name))
                    .item("Size", "sort-size")
                    .checked(sort(SortKey::Size))
                    .item("Modified", "sort-modified")
                    .checked(sort(SortKey::Modified))
                    .item("Kind", "sort-kind")
                    .checked(sort(SortKey::Kind)),
            )
            .item("Show Navigator", "navigator")
            .checked(crate::show_navigator())
            .item("Show Hidden Files", "hidden")
            .checked(self.hidden)
            .separator()
            .item("Refresh", "reload")
            .key("r");
        // The standard folders, favourites (this one added or taken away)
        // and recent folders, as every file panel has them.
        let here = self.current_dir();
        let mut favorites = Menu::new("Favorites");
        for d in places.favorites.iter() {
            favorites = favorites.item(olo_kit_base::places::label(d), format!("go-place:{}", d.display()));
        }
        // (Not the Trash: it has its place on the desktop, and its folder's
        // own name, "files", is no name a person knows it by. QA 001.)
        if !remote && !here.starts_with(fs::trash_files()) {
            if !places.favorites.is_empty() {
                favorites = favorites.separator();
            }
            let name = olo_kit_base::places::label(&here);
            favorites = if places.favorites.contains(&here) {
                favorites.item(olo_kit::tr!("Remove “{}” from Favorites", name), "favorite-off")
            } else {
                favorites.item(olo_kit::tr!("Add “{}” to Favorites", name), "favorite-on")
            };
        }
        let mut go = Menu::new("Go")
            // (Their keys the profile's: `app_keys`' tracker.back and .forward.)
            .item("Back", "back")
            .enabled(self.can_go(-1))
            .item("Forward", "forward")
            .enabled(self.can_go(1))
            .separator()
            .item("Edit Location", "edit-location")
            .item("Go to File or Folder…", "go-to")
            .shift_key("g")
            .separator();
        for (label, dir) in olo_kit_base::places::standard() {
            let cmd = if dir == fs::home() { "go-home".to_owned() } else { format!("go-place:{}", dir.display()) };
            go = go.item(label, cmd);
        }
        go = go.item(fs::volume_label(), "go-root").item("Trash", "go-trash").separator().submenu(favorites);
        let recent: Vec<&PathBuf> = places.recent.iter().filter(|r| **r != here).collect();
        if !recent.is_empty() {
            let mut sub = Menu::new("Recent Folders");
            for r in recent {
                sub = sub.item(olo_kit_base::places::label(r), format!("go-place:{}", r.display()));
            }
            go = go.submenu(sub);
        }
        vec![file, edit, window, go]
    }

    /// What a pane that changes nothing offers on a right click: opening what is selected,
    /// on an item; how its folder is shown, on its background.
    fn pane_context_menu(&self, on_item: bool) -> Menu {
        if on_item {
            return Menu::new("").item("Open", "open").enabled(!self.current().1.selected.is_empty());
        }
        let menu = Menu::new("")
            .item("Icon View", "view-icons")
            .checked(self.view == ViewMode::Icons)
            .item("Mini Icon View", "view-mini")
            .checked(self.view == ViewMode::MiniIcons)
            .item("List View", "view-list")
            .checked(self.view == ViewMode::List)
            .item("Column View", "view-columns")
            .checked(self.view == ViewMode::Columns)
            .separator()
            .item("Show Hidden Files", "hidden")
            .checked(self.hidden);
        menu.separator().item("Refresh", "reload")
    }

    /// Shows a context menu at `at`: the items' if `on_item`, else the
    /// folder's.
    pub fn context_menu(&self, on_item: bool, at: Point<Pixels>, cx: &mut Cx<Self>) {
        let can_paste = crate::can_paste();
        let menu = match (&self.pane, on_item) {
            (Some(pane), _) if !pane.changes => self.pane_context_menu(on_item),
            (_, true) => self.item_menu(can_paste),
            (_, false) => self.background_menu(can_paste),
        };
        let me = cx.view_ref();
        menu::context_menu(cx, menu, at, move |cmd, cx| {
            let cmd = cmd.to_owned();
            me.update(cx, move |f, cx| f.run(&cmd, cx));
        });
    }

    // ---- keyboard --------------------------------------------------------

    fn key_down(&mut self, e: &KeyDownEvent, cx: &mut Cx<Self>) {
        let k = &e.keystroke;
        if self.editing.is_some() {
            if k.key == "escape" {
                self.end_rename(false, cx);
                cx.stop_propagation();
            }
            return;
        }
        if self.path_edit.is_some() {
            let command = k.modifiers.control || k.modifiers.platform;
            if k.key == "escape" {
                self.end_path_edit(cx);
                cx.stop_propagation();
            } else if command && !k.modifiers.shift && !k.modifiers.alt && k.key == "l" {
                self.begin_path_edit(cx);
                cx.stop_propagation();
            }
            return;
        }
        // Alt's are the menus' (Windows' Alt+↑, Alt+Enter).
        if k.modifiers.alt {
            return;
        }
        let command = k.modifiers.control || k.modifiers.platform;
        if command {
            if k.key == "down" {
                self.run("open", cx);
                cx.stop_propagation();
            } else if !k.modifiers.shift && k.key == "l" {
                self.run("edit-location", cx);
                cx.stop_propagation();
            }
            return;
        }
        // Space is Quick Look, unless it goes on with a name being typed.
        let typing = match self.view {
            ViewMode::List => self.list_model.typing(),
            _ => self.typing.typing(),
        };
        if k.key == "space" && !typing {
            self.run("quick-look", cx);
            cx.stop_propagation();
            return;
        }
        match k.key.as_str() {
            "delete" if plain_extra("trash", "delete") => {
                if fs::is_remote(&self.current_dir()) {
                    self.run("remote-delete", cx);
                } else {
                    self.run("trash", cx);
                }
                cx.stop_propagation();
                return;
            }
            "f2" if plain_extra("rename", "f2") => {
                self.run("rename", cx);
                cx.stop_propagation();
                return;
            }
            _ => {}
        }
        match self.view {
            // The list takes its own keys.
            ViewMode::List => {}
            ViewMode::Columns => {
                if self.column_key(e, cx) {
                    cx.stop_propagation();
                }
            }
            ViewMode::Icons | ViewMode::MiniIcons => {
                if self.icon_key(e, cx) {
                    cx.stop_propagation();
                }
            }
        }
    }

    /// The icon views' keys: the arrows, Page Up and Down, Home and End
    /// move (with ⇧, grow or shrink the selection from the anchor), Return
    /// opens, typing selects.
    fn icon_key(&mut self, e: &KeyDownEvent, cx: &mut Cx<Self>) -> bool {
        let n = self.entries.len();
        if n == 0 {
            return false;
        }
        let k = &e.keystroke;
        let (cols, rows_in_view) = {
            let g = self.geo.borrow();
            (g.cols.max(1), ((f32::from(self.scroll.bounds().size.height) - 2.0 * g.inset) / g.cell.1.max(1.0)).floor().max(1.0) as isize)
        };
        let page = rows_in_view * cols as isize;
        let list = &self.list;
        let to = match k.key.as_str() {
            "left" => list.step(-1, n),
            "right" => list.step(1, n),
            "up" => list.step(-(cols as isize), n),
            "down" => list.step(cols as isize, n),
            "pageup" => list.step(-page, n),
            "pagedown" => list.step(page, n),
            "home" => Some(0),
            "end" => Some(n - 1),
            "enter" => {
                self.run("open", cx);
                return true;
            }
            _ => None,
        };
        let (to, extend) = match to {
            Some(t) => (Some(t), k.modifiers.shift),
            None => match k.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) {
                Some(typed) => {
                    let entries = &self.entries;
                    (self.typing.typed(typed, n, self.list.cursor(), |i| entries[i].label()), false)
                }
                None => (None, false),
            },
        };
        let Some(to) = to else { return k.key_char.is_some() };
        self.list.move_to(to, extend);
        self.reveal_icon(to, 0.0, cx);
        cx.invalidate();
        true
    }

    /// Scrolls the icon view so item `i` shows, with `around` rows' room
    /// round it.
    fn reveal_icon(&self, i: usize, around: f32, cx: &mut WindowCx) {
        let g = *self.geo.borrow();
        if g.cols == 0 {
            return;
        }
        let view = f32::from(self.scroll.bounds().size.height);
        let top = g.inset + (i / g.cols) as f32 * g.cell.1;
        let (lo, hi) = (top - g.inset - around * g.cell.1, top + g.cell.1 + g.inset + around * g.cell.1);
        let now = -f32::from(self.scroll.offset().y);
        let to = if lo < now {
            lo
        } else if hi > now + view {
            hi - view
        } else {
            return;
        };
        let max = f32::from(self.scroll.max_offset().height);
        self.scroll.set_offset(cx, point(px(0.0), px(-to.clamp(0.0, max.max(0.0)))));
    }

    /// The icon view's look and grid.
    fn icon_look(&self) -> Look {
        if self.view == ViewMode::Icons { Look::Icons } else { Look::Mini }
    }

    /// The icon view's grid, with where its content is in the window now
    /// and what shows of it: from where it's scrolled to, not where it
    /// was last drawn (its rows are drawn only when they change).
    fn icon_geo(&self) -> IconGeo {
        let mut g = *self.geo.borrow();
        let view = self.scroll.bounds();
        g.origin = view.origin + self.scroll.offset();
        g.view = view;
        g
    }

    /// What shows of the icon view's content, in the content.
    fn icon_shown(&self) -> Bounds<Pixels> {
        let o = self.scroll.offset();
        Bounds { origin: point(-o.x, -o.y), size: self.scroll.bounds().size }
    }

    /// The outline round what shows while what's dragged over it would
    /// go into the folder, in the content.
    fn icon_outline(&self) -> Option<Bounds<Pixels>> {
        matches!(self.dropping, Some((_, None))).then(|| self.icon_shown())
    }

    /// The band being drawn, in the content, as far as it shows.
    fn icon_band(&self) -> Option<Bounds<Pixels>> {
        let (start, _) = self.band.as_ref().filter(|_| self.press.as_ref().is_some_and(|p| p.item.is_none() && p.button == MouseButton::Left))?;
        let o = self.icon_geo().origin;
        let now = point(self.band_at.x - o.x, self.band_at.y - o.y);
        let r = Bounds::from_corners(point(start.x.min(now.x), start.y.min(now.y)), point(start.x.max(now.x), start.y.max(now.y)));
        Some(r.intersect(&self.icon_shown()))
    }

    /// Row `row` of the icon view's grid (`cols` items of `look` in
    /// cells of `cell`, `inset` from the left), in `b`.
    #[allow(clippy::too_many_arguments)]
    fn paint_icon_row(&self, g: &mut Painter, b: Bounds<Pixels>, row: usize, look: Look, cols: usize, cell: (f32, f32), inset: f32) {
        let p = theme::palette();
        let drop_on = self.dropping.and_then(|(_, on)| on);
        for i in row * cols..((row + 1) * cols).min(self.entries.len()) {
            let e = &self.entries[i];
            let c = Bounds { origin: point(b.left() + px(inset + (i % cols) as f32 * cell.0), b.top()), size: size(px(cell.0), px(cell.1)) };
            let selected = self.list.selected.contains(&i);
            let l = items::layout_item(c, e.label(), look, e.is_link);
            let editing = self.editing.as_ref().is_some_and(|r| r.path == e.path);
            // (A picture's icon is the picture, a video's a frame of it:
            // the big icons; the small ones are their kinds'.)
            let small = if look == Look::Icons { items::small(g, e) } else { None };
            items::paint_item(g, &l, items::icon_of(e), small.as_ref(), selected || drop_on == Some(i), false, !editing, e.faded(), &p);
            if let Some(done) = e.progress() {
                items::paint_progress(g, l.icon, done, &p);
            }
            if crate::backups::backed_up(&e.path) {
                items::paint_mark(g, l.icon, &l.name, &p);
            }
        }
    }

    /// What row `row` of the icon view shows, as a number that changes
    /// when it does: each of its items' look (`row_key`), whether it's
    /// selected, dropped on or being renamed.
    fn icon_row_key(&self, row: usize, look: Look, cols: usize) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (look == Look::Icons, cols).hash(&mut h);
        let drop_on = self.dropping.and_then(|(_, on)| on);
        for i in row * cols..((row + 1) * cols).min(self.entries.len()) {
            let e = &self.entries[i];
            (row_key(e), self.list.selected.contains(&i), drop_on == Some(i), self.editing.as_ref().is_some_and(|r| r.path == e.path)).hash(&mut h);
            // (A row with a picture in it is drawn again as pictures are
            // made small: its own may be the one that came.)
            if look == Look::Icons && items::small_of(e).is_some() {
                crate::thumbs::made().hash(&mut h);
            }
        }
        h.finish()
    }

    /// Item `i` of the icon view, laid out where it is in the window.
    fn icon_layout(&self, i: usize) -> Option<items::ItemLayout> {
        let e = self.entries.get(i)?;
        Some(items::layout_item(self.icon_geo().cell_at(i), e.label(), self.icon_look(), e.is_link))
    }

    /// The item of the icon view at `p` (on its icon or its label).
    fn icon_hit(&self, p: Point<Pixels>) -> Option<usize> {
        let i = self.icon_geo().index_at(p, self.entries.len())?;
        self.icon_layout(i).filter(|l| l.hit().contains(&p)).map(|_| i)
    }

    // ---- the icon views ----------------------------------------------------

    fn icon_press(&mut self, e: &MouseDownEvent, cx: &mut Cx<Self>) {
        if self.editing.is_some() {
            self.end_rename(true, cx);
        }
        self.end_path_edit(cx);
        self.focus.focus(cx);
        let pos = e.position;
        let hit = self.icon_hit(pos);
        let on_label = hit.and_then(|i| self.icon_layout(i)).is_some_and(|l| l.highlight().contains(&pos));
        let m = mods(&e.modifiers);
        // (A double click opens at its release, where it wasn't dragged:
        // a press that moves is a drag, the second of two quick ones too.
        // It opened at the press, so a name clicked and then dragged at
        // once opened its file, or did nothing, and never dragged: Ben,
        // 2026-11-17, "it always works if i drag by icon but only
        // sometimes if i drag by the name".)
        let opens = e.button == MouseButton::Left && e.click_count >= 2 && hit.is_some();
        if opens {
            self.pending_edit = None;
        }
        let was_selected = hit.is_some_and(|i| self.list.selected.contains(&i));
        match hit {
            Some(i) if !was_selected => {
                if m.command || m.shift {
                    self.list.selected.insert(i);
                    self.list.cursor = Some(i);
                } else {
                    self.list.select(i);
                }
            }
            Some(_) => {}
            None => {
                // A band: with ⇧ adding to what's selected, with ⌘ flipping
                // what it covers.
                if e.button == MouseButton::Left {
                    let origin = self.icon_geo().origin;
                    self.band = Some((point(pos.x - origin.x, pos.y - origin.y), self.list.band(m)));
                    self.band_at = pos;
                }
                if !(m.command || m.shift) {
                    self.list.selected.clear();
                }
            }
        }
        self.press = Some(Press { at: pos, button: e.button, item: hit, was_selected, on_label, mods: e.modifiers, dragging: false, opens });
        cx.invalidate();
    }

    fn icon_move(&mut self, e: &MouseMoveEvent, cx: &mut Cx<Self>) {
        let drags = self.drags_out();
        let Some(press) = &mut self.press else { return };
        if e.pressed_button.is_none() {
            return;
        }
        let moved = (e.position - press.at).magnitude() >= DRAG_SLOP as f64;
        match press.item {
            Some(i) if moved && !press.dragging && drags => {
                press.dragging = true;
                let ask = press.button == MouseButton::Right;
                let at = press.at;
                self.pending_edit = None;
                let Some(entry) = self.entries.get(i) else { return };
                let icon = self.icon_layout(i).map(|l| l.icon).unwrap_or_default();
                let d = items::Drag {
                    paths: self.selected_paths(),
                    icon: items::icon_of(entry).to_owned(),
                    size: f32::from(icon.size.width).max(items::MINI),
                    hotspot: point((at.x - icon.left()).clamp(px(0.0), icon.size.width), (at.y - icon.top()).clamp(px(0.0), icon.size.height)),
                    ask,
                    name: entry.label().to_owned(),
                };
                items::start(cx, self.id, d, || FolderMsg::DragOver);
                cx.invalidate();
            }
            None if press.button == MouseButton::Left => {
                self.band_to(e.position, cx);
                cx.invalidate();
            }
            _ => {}
        }
    }

    /// The band now reaches `now` (in the window): what it covers is
    /// selected (every item in the rows it crosses, not only those
    /// showing), and near the top or bottom it scrolls on.
    fn band_to(&mut self, now: Point<Pixels>, cx: &mut WindowCx) {
        let Some((start, base)) = self.band.clone() else { return };
        self.band_at = now;
        let look = self.icon_look();
        let g = self.icon_geo();
        let here = point(now.x - g.origin.x, now.y - g.origin.y);
        let r = Bounds::from_corners(point(start.x.min(here.x), start.y.min(here.y)), point(start.x.max(here.x), start.y.max(here.y)));
        let r = Bounds { origin: point(r.origin.x + g.origin.x, r.origin.y + g.origin.y), size: r.size };
        let (cols, n) = (g.cols.max(1), self.entries.len());
        let row = |y: Pixels| (f32::from(y - g.origin.y - px(g.inset)) / g.cell.1).floor().max(0.0) as usize;
        let range = (row(r.top()) * cols).min(n)..((row(r.bottom()) + 1) * cols).min(n);
        let mut covered = Vec::new();
        for i in range {
            let e = &self.entries[i];
            if items::layout_item(g.cell_at(i), e.label(), look, e.is_link).hit().intersects(&r) {
                covered.push(i);
            }
        }
        let (view, cell_h) = (self.scroll.bounds(), g.cell.1);
        self.list.selected = base.over(covered);
        // Near or past the top or bottom: scroll on.
        let edge = px(cell_h / 4.0);
        let step = if now.y > view.bottom() - edge {
            f32::from((now.y - view.bottom() + edge) / 2.0).clamp(2.0, cell_h)
        } else if now.y < view.top() + edge {
            -f32::from((view.top() + edge - now.y) / 2.0).clamp(2.0, cell_h)
        } else {
            0.0
        };
        if step != 0.0 {
            let o = self.scroll.offset();
            let max = f32::from(self.scroll.max_offset().height);
            let to = (f32::from(o.y) - step).clamp(-max, 0.0);
            self.scroll.set_offset(cx, point(o.x, px(to)));
        }
    }

    fn icon_release(&mut self, e: &MouseUpEvent, cx: &mut Cx<Self>) {
        let Some(press) = self.press.take() else { return };
        self.band = None;
        if press.dragging {
            cx.invalidate();
            return;
        }
        if press.opens {
            self.pending_edit = None;
            if (e.position - press.at).magnitude() < DRAG_SLOP as f64
                && let Some(entry) = press.item.and_then(|i| self.entries.get(i)).cloned()
            {
                self.open(&entry, cx);
            }
            cx.invalidate();
            return;
        }
        match (press.button, press.item) {
            (MouseButton::Left, Some(i)) if press.was_selected => {
                // A plain click on the name of the only selected item edits
                // it, after a moment (a double-click can still open it).
                let plain = !(press.mods.control || press.mods.platform || press.mods.shift);
                if plain && press.on_label && self.list.selected.len() == 1 {
                    if let Some(entry) = self.entries.get(i) {
                        self.pending_edit = Some((entry.path.clone(), Instant::now()));
                        cx.after_do(EDIT_DELAY, |f, cx| f.edit_if_still_pending(cx));
                    }
                } else {
                    self.pending_edit = None;
                }
                self.list.click(i, mods(&press.mods));
            }
            (MouseButton::Right, item) => self.context_menu(item.is_some(), e.position, cx),
            _ => self.pending_edit = None,
        }
        cx.invalidate();
    }

    /// The moment after a click on a selected name passed with no double
    /// click: edit it, if it's still the one selected.
    fn edit_if_still_pending(&mut self, cx: &mut Cx<Self>) {
        let Some((path, at)) = self.pending_edit.take() else { return };
        if at.elapsed() >= EDIT_DELAY - Duration::from_millis(20) && self.list.selected.len() == 1 && self.selected_paths().first() == Some(&path) {
            self.edit_name(&path, cx);
            cx.invalidate();
        } else if at.elapsed() < EDIT_DELAY - Duration::from_millis(20) {
            // (A later click's moment: its own timer comes.)
            self.pending_edit = Some((path, at));
        }
    }

    fn icon_view(&mut self, cx: &mut Cx<Self>) -> Element {
        let look = self.icon_look();
        let (cell, inset) = if look == Look::Icons { (items::ICON_CELL, m::SPACING) } else { (items::MINI_CELL, m::TIGHT) };
        // As wide as the view less its bar (the window's width, before
        // it's been laid out).
        let view_w = {
            // (Measured, the scroll view's own, its bar left out already:
            // less the bar again, the grid sat off to the left.)
            let w = f32::from(self.scroll.bounds().size.width);
            if w > 0.0 { w } else { f32::from(cx.viewport_size().width) - SCROLL_BAR }
        };
        let cols = (((view_w - 2.0 * inset) / cell.0).floor() as usize).max(1);
        let rows = self.entries.len().div_ceil(cols);
        let height = rows as f32 * cell.1 + 2.0 * inset;
        // (Icons: the room past the columns shared by both sides, on a
        // device pixel. Mini icons start at the left, their names after.)
        let s = cx.scale_factor();
        let inset_x = if look == Look::Icons { (((view_w - cols as f32 * cell.0) / 2.0).max(inset) * s).floor() / s } else { inset };
        {
            let mut g = self.geo.borrow_mut();
            g.cols = cols;
            g.cell = cell;
            g.inset = inset;
            g.inset_x = inset_x;
        }
        // A selection made in code (Show in Tracker, a new item, one put
        // back after a reload): into view, with some of what's around it.
        if let Some(row) = self.take_show() {
            let around = ((f32::from(self.scroll.bounds().size.height) / cell.1 / 2.0).floor() - 1.0).max(0.0);
            self.reveal_icon(row, around, cx);
        }
        if self.editing.as_ref().is_some_and(|r| !self.entries.iter().any(|e| e.path == r.path)) {
            self.editing = None; // the item went away
        }
        // Editing a name: the field over its label, where it is in the
        // content (it scrolls with it).
        let field = self.editing.as_ref().and_then(|r| {
            let i = self.entries.iter().position(|e| e.path == r.path)?;
            let e = &self.entries[i];
            let c = Bounds { origin: point(px(inset_x + (i % cols) as f32 * cell.0), px(inset + (i / cols) as f32 * cell.1)), size: size(px(cell.0), px(cell.1)) };
            let l = items::layout_item(c, e.label(), look, e.is_link);
            Some(r.element(cx, &l, Point::default()))
        });
        let ground = theme::palette().document_background;
        // The items a row of the grid at a time, each row drawn again only
        // when what it shows changes, and made as it comes into view: a
        // step of the selection draws the row it left and the one it's
        // on, a taller window only the rows it uncovers.
        let grid = olo_kit::uniform_rows(rows, px(cell.1), move |near| {
            near.map(|row| {
                olo_kit::view_canvas::<FolderWin>(move |f, g, b| f.paint_icon_row(g, b, row, look, cols, cell, inset_x))
                    .key_by::<FolderWin>(move |f| style::key((f.icon_row_key(row, look, cols), inset_x.to_bits())))
                    .id(row)
                    .w_full()
            })
            .collect()
        })
        // (A row is made of `look` and `cols`, and what its key says.)
        // (The inset too: kept, a row widened past it painted where its
        // clicks no longer went.)
        .row_key_by::<FolderWin>(move |f, row| style::key((f.icon_row_key(row, look, cols), inset_x.to_bits())))
        .absolute()
        .left(px(0.0))
        .top(px(inset));
        // Over them: the band, and the outline round what shows while
        // what's dragged over would go into the folder.
        let bits = |r: Option<Bounds<Pixels>>| r.map(|r| [r.origin.x, r.origin.y, r.size.width, r.size.height].map(|v| f32::from(v).to_bits()));
        let over = olo_kit::view_canvas::<FolderWin>(|f, g, b| {
            let p = theme::palette();
            let at = |r: Bounds<Pixels>| Bounds { origin: r.origin + b.origin, size: r.size };
            if let Some(r) = f.icon_outline() {
                items::outline(g, at(r), &p);
            }
            if let Some(r) = f.icon_band() {
                style::selection_band(g, at(r), &p);
            }
        })
        .key_by::<FolderWin>(move |f| style::key((bits(f.icon_outline()), bits(f.icon_band()))))
        .absolute()
        .inset_0();
        ScrollView::new(&self.scroll)
            .border(false)
            .background(ground)
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(height))
                    .min_h_full()
                    .on_mouse_down(MouseButton::Left, cx.listener(|f: &mut FolderWin, e: &MouseDownEvent, cx| f.icon_press(e, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(|f: &mut FolderWin, e: &MouseDownEvent, cx| f.icon_press(e, cx)))
                    // The pointer held down goes on being followed past the
                    // view's edge.
                    .on_drag_move(cx.listener(|f: &mut FolderWin, e: &MouseMoveEvent, cx| {
                        if f.press.is_some() {
                            f.icon_move(e, cx);
                        }
                    }))
                    .on_window_mouse_up(cx.listener(|f: &mut FolderWin, e: &MouseUpEvent, cx| f.icon_release(e, cx)))
                    .child(grid)
                    .child(over)
                    .children(field),
            )
            .into_any_element()
    }

    // ---- the list view -----------------------------------------------------

    fn list_view(&mut self, cx: &mut Cx<Self>) -> Element {
        // In Olo's own order (folders by name, files newest first: no one
        // column's) the header marks nothing; else the column the rows are
        // in order by, and its way (`header_sort`).
        let sort = header_sort(self.sort);
        let reveal = self.take_show();
        // The window's selection is the list's.
        {
            let mut st = self.list_model.state_mut();
            if st.selected != self.list.selected || st.anchor != self.list.anchor || st.cursor != self.list.cursor || st.sort != sort {
                st.selected = self.list.selected.clone();
                st.anchor = self.list.anchor;
                st.cursor = self.list.cursor;
                st.sort = sort;
            }
        }
        if let Some(row) = reveal {
            self.list_model.reveal(cx, row);
        }
        let cols = list_columns();
        // Names for typing to select, made again only when the items change.
        if self.names.0 != self.stamp {
            self.names = (self.stamp, self.entries.iter().map(|e| SharedString::from(e.label().to_owned())).collect());
        }
        let names = self.names.1.clone();
        if self.editing.as_ref().is_some_and(|r| !self.entries.iter().any(|e| e.path == r.path)) {
            self.editing = None; // the item went away
        }
        // Editing a name: the field over its name, inside the cell (a
        // longer name scrolls in it), as the name cell lays it out.
        let field = self.editing.as_ref().and_then(|r| {
            let row = self.entries.iter().position(|e| e.path == r.path)?;
            let e = &self.entries[row];
            let cell = self.list_model.cell_bounds(&cols, row, 0);
            let inset = px(m::CELL_INSET - m::TIGHT);
            let name = Bounds { origin: point(inset, px(0.0)), size: size(cell.size.width - inset, cell.size.height) };
            let l = items::layout_item(name, e.label(), items::Look::Mini, e.is_link);
            Some((row, r.element_within(cx, &l, Point::default(), Some(cell.size.width - px(1.0)))))
        });
        // What something dragged over it would go into: a folder's row
        // framed, or the rows outlined (the folder shown), as the other
        // views show it; drawn by the list, over its rows.
        self.list_model.mark_drop(self.dropping.map(|(_, on)| on));
        let list = ColumnListView::new(cx, "list", &self.list_model, cols, self.entries.len(), |f: &FolderWin, cell, g| {
            let Some(e) = f.entries.get(cell.row) else { return };
            let editing = f.editing.as_ref().is_some_and(|r| r.path == e.path);
            match cell.column {
                0 => name_cell(cell, g, e, !editing),
                1 => cell.text(g, e.size_text_within(f32::from(cell.bounds.size.width) - 2.0 * m::CELL_INSET)),
                2 => cell.text(g, e.modified_text()),
                _ => cell.text(g, e.shown().kind.clone()),
            }
        })
        // (A row is drawn again only when what it shows changes: a step
        // of the selection draws two rows, not every one showing.)
        .row_key(|f: &FolderWin, row| f.entries.get(row).map_or(0, |e| style::key((dated_row_key(e), f.editing.as_ref().is_some_and(|r| r.path == e.path)))))
        .type_select(move |_, i| names.get(i).cloned().unwrap_or_default())
        .on_select(cx.listener(|f: &mut FolderWin, _: &(), cx| {
            let s = f.list_model.state().clone();
            f.list.selected = s.selected;
            f.list.anchor = s.anchor;
            f.list.cursor = s.cursor;
            if f.editing.is_some() {
                f.end_rename(true, cx);
            }
            f.end_path_edit(cx);
            cx.invalidate();
        }))
        .on_sort(cx.listener(|f: &mut FolderWin, _: &(), cx| {
            f.end_path_edit(cx);
            let Some((col, asc)) = f.list_model.state().sort else { return };
            let key = [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Kind][col.min(3)];
            if f.sort != Some((key, asc)) {
                f.sort = Some((key, asc));
                crate::sorts::remember(&f.path, f.sort);
                f.resort();
                cx.invalidate();
            }
        }))
        .on_open(cx.listener(|f: &mut FolderWin, row: &usize, cx| {
            f.end_path_edit(cx);
            // What's selected, if it's one of them.
            if f.list.selected.contains(row) {
                f.run("open", cx);
            } else if let Some(e) = f.entries.get(*row).cloned() {
                f.open(&e, cx);
            }
        }))
        .on_context(cx.listener(|f: &mut FolderWin, (_, at): &(usize, Point<Pixels>), cx| {
            f.end_path_edit(cx);
            f.context_menu(true, *at, cx);
        }));
        let list = if self.drags_out() {
            list.on_drag(cx.listener(|f: &mut FolderWin, row: &usize, cx| {
                let paths: Vec<PathBuf> = f.list_model.state().selected.iter().filter_map(|&i| f.entries.get(i)).map(|e| e.path.clone()).collect();
                let Some(e) = f.entries.get(*row).cloned() else { return };
                let d = items::Drag { paths, icon: items::icon_of(&e).to_owned(), size: items::MINI, hotspot: point(px(items::MINI / 2.0), px(items::MINI / 2.0)), ask: false, name: e.label().to_owned() };
                items::start(cx, f.id, d, || FolderMsg::DragOver);
            }))
        } else {
            list
        };
        match field {
            Some((row, field)) => list.over_cell(row, 0, field).into_any_element(),
            None => list.into_any_element(),
        }
    }

    // ---- the window --------------------------------------------------------

    /// The Navigator bar directly under the menu bar (View ▸ Show Navigator):
    /// Back, Forward, and Up bevelled 22 × 20 pt buttons with unified BeOS/Haiku
    /// shafted arrows, a sunken path well 6 pt to their right (clickable to edit
    /// inline, with a quiet host prefix inside the well on remote `rex://`
    /// folders), and a Refresh button 6 pt past the well.
    fn navigator_bar(&self, cx: &mut Cx<Self>) -> Element {
        let loc = self.location();
        let remote = fs::rex_path(&loc);
        let can_back = self.can_go(-1);
        let can_fwd = self.can_go(1);
        let is_remote = remote.is_some();
        let remote_state = self.remote_state.clone();
        let is_connecting =
            matches!(remote_state, Some(crate::remote::HostState::Connecting | crate::remote::HostState::Reconnecting)) || (is_remote && self.loading && self.error.is_none() && remote_state.is_none());
        let is_disconnected = is_remote && !is_connecting && !matches!(remote_state, Some(crate::remote::HostState::Connected));
        let parent_plan = plan_parent(self.view, &self.path, self.panes.last().map(|p| p.path.as_path()));
        // Popping an already-open column pane works locally in memory even when
        // the remote host is disconnected.
        let can_up = matches!(parent_plan, ParentAction::PopPane) || (!is_disconnected && !matches!(parent_plan, ParentAction::AtRoot));
        let can_refresh = !is_connecting && !self.loading;

        let nav_button = |btn: NavBtn, label: &'static str, tip: &'static str, enabled: bool, cmd: &'static str, cx: &mut Cx<Self>| -> Element {
            let hovered = enabled && self.nav_hover == Some(btn);
            let pressed = enabled && self.nav_press == Some(btn);
            let el = canvas(move |g, b| {
                let p = theme::palette();
                let bg = p.panel_background;
                let dark = p.mode == olo_theme::ThemeMode::Dark;
                let base = p.control_background;
                // Unified BeOS push-button geometry matching `widgets::Button`:
                // disabled buttons are flat (no bevel, muted frame, disabled glyph)
                // in BOTH light and dark modes so non-pressable arrows don't look live.
                let (top, bottom) = if !enabled {
                    let flat = style::c(mix(bg, base, if dark { 0.25 } else { 0.28 }));
                    (flat, flat)
                } else if pressed {
                    (style::shade(&p, base, 1.2), style::shade(&p, base, 1.12))
                } else if hovered {
                    if !dark { (style::c(mix(base, bg, 0.05)), style::c(mix(base, bg, 0.35))) } else { (style::tint(base, 0.7), style::shade(&p, base, 1.02)) }
                } else if !dark {
                    (style::c(mix(base, bg, 0.14)), style::c(mix(base, bg, 0.52)))
                } else {
                    (style::tint(base, 0.85), style::shade(&p, base, 1.06))
                };
                let border = if enabled {
                    style::shade(&p, bg, 1.6)
                } else if dark {
                    style::c(mix(bg, p.panel_text, 0.18))
                } else {
                    style::shade(&p, bg, 1.3)
                };
                let inner = style::inset(g, b, 1.0);
                style::vgradient(g, inner, top, bottom);
                style::frame_rect(g, b, border);
                if pressed {
                    style::bevel(g, inner, style::shade(&p, base, 1.35), style::shade(&p, base, 1.1));
                } else if enabled {
                    style::bevel(g, inner, style::c(p.shine), style::shade(&p, base, 1.2));
                }

                let ink = if enabled { style::c(p.control_text) } else { style::disabled_text(&p) };
                let scale = g.scale_factor();
                // Unified stroke across all four glyphs: 1px at 1×, 2px at 1.5×, 3px at 2×.
                let sw_px = (1.35 * scale).round().max(1.0);
                let sw = px(sw_px / scale);
                let align_axis = |v: Pixels| -> Pixels {
                    let p_val = (f32::from(v) * scale).round();
                    let snapped = if (sw_px as i32) % 2 == 1 { p_val + 0.5 } else { p_val };
                    px(snapped / scale)
                };
                let off = if pressed { style::hairline(g) } else { px(0.0) };
                let cx_pt = align_axis(b.center().x + off);
                let cy_pt = align_axis(b.center().y + off);
                match btn {
                    NavBtn::Back => {
                        let mut path = PathBuilder::stroke(sw);
                        path.move_to(point(cx_pt + px(3.5), cy_pt));
                        path.line_to(point(cx_pt - px(3.5), cy_pt));
                        path.move_to(point(cx_pt - px(0.5), cy_pt - px(3.0)));
                        path.line_to(point(cx_pt - px(3.5), cy_pt));
                        path.line_to(point(cx_pt - px(0.5), cy_pt + px(3.0)));
                        if let Ok(path) = path.build() {
                            g.paint_path(path, ink);
                        }
                    }
                    NavBtn::Forward => {
                        let mut path = PathBuilder::stroke(sw);
                        path.move_to(point(cx_pt - px(3.5), cy_pt));
                        path.line_to(point(cx_pt + px(3.5), cy_pt));
                        path.move_to(point(cx_pt + px(0.5), cy_pt - px(3.0)));
                        path.line_to(point(cx_pt + px(3.5), cy_pt));
                        path.line_to(point(cx_pt + px(0.5), cy_pt + px(3.0)));
                        if let Ok(path) = path.build() {
                            g.paint_path(path, ink);
                        }
                    }
                    NavBtn::Up => {
                        let mut path = PathBuilder::stroke(sw);
                        path.move_to(point(cx_pt, cy_pt + px(3.5)));
                        path.line_to(point(cx_pt, cy_pt - px(3.5)));
                        path.move_to(point(cx_pt - px(3.0), cy_pt - px(0.5)));
                        path.line_to(point(cx_pt, cy_pt - px(3.5)));
                        path.line_to(point(cx_pt + px(3.0), cy_pt - px(0.5)));
                        if let Ok(path) = path.build() {
                            g.paint_path(path, ink);
                        }
                    }
                    NavBtn::Refresh => {
                        // 300° clockwise arc opening at top-right (2 o'clock → 12 o'clock),
                        // with the exact same open chevron head as ← → ↑ at 12 o'clock
                        // pointing clockwise (+X) so it reads unmistakably as Refresh at 1×–2×.
                        let r = 3.5_f32;
                        let a_start = -std::f32::consts::FRAC_PI_6; // 2 o'clock (-30°)
                        let a_end = 1.5 * std::f32::consts::PI; // 12 o'clock (270°)
                        let mut arc = PathBuilder::stroke(sw);
                        let steps = 20;
                        for s in 0..=steps {
                            let a = a_start + (s as f32 / steps as f32) * (a_end - a_start);
                            let pt = point(cx_pt + px(r * a.cos()), cy_pt + px(r * a.sin()));
                            if s == 0 {
                                arc.move_to(pt);
                            } else {
                                arc.line_to(pt);
                            }
                        }
                        // Open chevron centered on the 12 o'clock stroke endpoint pointing right.
                        let tx = cx_pt + px(0.5);
                        let ty = cy_pt - px(r);
                        arc.move_to(point(tx - px(2.2), ty - px(2.2)));
                        arc.line_to(point(tx, ty));
                        arc.line_to(point(tx - px(2.2), ty + px(2.2)));
                        if let Ok(path) = arc.build() {
                            g.paint_path(path, ink);
                        }
                    }
                }
                olo_kit::agent::record(g, olo_kit::agent::Node { role: "Button", name: Some(label.into()), bounds: b, enabled, clickable: enabled, ..Default::default() });
            })
            .w(px(NAV_BTN_W))
            .h(px(NAV_BTN_H))
            .cursor(if enabled { CursorStyle::PointingHand } else { CursorStyle::Arrow })
            .on_hover(cx.listener(move |f: &mut FolderWin, over: &bool, cx| {
                let next = if *over { Some(btn) } else { f.nav_hover.filter(|&h| h != btn) };
                if next != f.nav_hover {
                    f.nav_hover = next;
                    cx.invalidate();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |f: &mut FolderWin, _: &MouseDownEvent, cx| {
                    if enabled {
                        f.nav_press = Some(btn);
                        cx.invalidate();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |f: &mut FolderWin, _: &MouseUpEvent, cx| {
                    if f.nav_press.take() == Some(btn) && enabled {
                        f.run(cmd, cx);
                    } else {
                        cx.invalidate();
                    }
                }),
            );
            olo_kit::tip::on(el, format!("nav-{cmd}"), tip)
        };

        let shown_path = fs::shown_place(&loc);
        let path_well: Element = if let Some(pe) = &self.path_edit {
            let scale = cx.scale_factor();
            let line_pt = style::line_pixels(scale) / scale;
            let bevel_inset = 2.0 * line_pt;
            let has_error = pe.error.is_some();
            let mut inner = div().absolute().inset(px(bevel_inset)).flex().flex_row().items_center();
            if let Some(host) = &pe.remote_host {
                let regular = style::ui_font(FontWeight::NORMAL);
                let est_well_w = (f32::from(cx.viewport_size().width) - 148.0).max(120.0);
                let max_prefix_w = (est_well_w * 0.40).min(HOST_MAX_W);
                let max_host_w = (max_prefix_w - (HOST_PAD_L + HOST_DOT_D + HOST_DOT_GAP + HOST_PAD_R)).max(24.0);
                let host_fit = style::fit_with(&olo_kit::thread_text_system(), SharedString::from(host.clone()), style::SMALL_SIZE, &regular, px(max_host_w));
                let host_w = f32::from(style::text_width(host_fit.clone(), style::SMALL_SIZE, regular));
                let chip_w = (((HOST_PAD_L + HOST_DOT_D + HOST_DOT_GAP + host_w + HOST_PAD_R).max(24.0) + line_pt) * scale).round() / scale;
                let chip = canvas(move |g, b| {
                    let p = theme::palette();
                    let line = style::hairline(g);
                    let div_x = style::snap_coord(g, b.right() - line);
                    let baseline = style::snap_coord(g, b.center().y + px(0.5 + style::SMALL_SIZE * style::CAP_HEIGHT / 2.0));
                    paint_remote_host_chip(g, Bounds::from_corners(b.origin, point(div_x, b.bottom())), div_x, baseline, &host_fit, is_connecting, is_disconnected, &p);
                })
                .flex_shrink_0()
                .w(px(chip_w))
                .h_full();
                inner = inner.child(chip);
            }
            // `.pt(px(1.0))` shifts TextField's center down by 0.5 pt so the 14 pt
            // selection highlight sits symmetrically (1 pt above / 1 pt below) inside
            // the 16 pt cavity and matches display-mode text with zero vertical shift.
            inner = inner.child(div().flex_1().min_w_0().h_full().pt(px(1.0)).pl(px(NAV_TEXT_PAD_L)).pr(px(if pe.pending_shown { 2.0 } else { 5.0 })).child(&pe.field));
            if pe.pending_shown {
                let started = pe.pending_since.unwrap_or_else(Instant::now);
                let spinner = canvas(move |g, b| {
                    let phase = (started.elapsed().as_secs_f32() * 7.5) % std::f32::consts::TAU;
                    g.paint_again_within(PATH_SPINNER_TICK.as_secs_f64());
                    let p = theme::palette();
                    let dark = p.mode == olo_theme::ThemeMode::Dark;
                    let ink = style::c(if dark { olo_theme::rgb(0x8C, 0x9D, 0xB3) } else { olo_theme::rgb(0x5E, 0x6E, 0x84) });
                    let scale = g.scale_factor();
                    let sw = px((1.4 * scale).round().max(1.0) / scale);
                    let c = b.center();
                    let r = 4.0_f32;
                    let mut arc = PathBuilder::stroke(sw);
                    let steps = 18;
                    for s in 0..=steps {
                        let a = phase + (s as f32 / steps as f32) * 1.5 * std::f32::consts::PI;
                        let pt = point(c.x + px(r * a.cos()), c.y + px(r * a.sin()));
                        if s == 0 {
                            arc.move_to(pt);
                        } else {
                            arc.line_to(pt);
                        }
                    }
                    if let Ok(path) = arc.build() {
                        g.paint_path(path, ink);
                    }
                })
                .flex_shrink_0()
                .w(px(16.0))
                .h_full();
                inner = inner.child(spinner);
            }
            let field_ref = pe.field.downgrade();
            olo_kit::control_canvas(move |g, b, state| {
                let p = theme::palette();
                style::fill_rect(g, style::inset(g, b, 2.0), style::c(p.document_background));
                if has_error {
                    let d = style::snap(g, b);
                    let w = style::hairline(g);
                    style::bevel(g, d, style::tint(p.panel_background, 1.147), style::c(p.shine));
                    let inner_b = Bounds::from_corners(point(d.origin.x + w, d.origin.y + w), point(d.right() - w, d.bottom() - w));
                    style::frame_rect(g, inner_b, style::c(p.failure));
                } else {
                    style::sunken(g, b, &p, state.focused);
                }
            })
            .paint_key(has_error as u64)
            .relative()
            .w_full()
            .h(px(NAV_BTN_H))
            .keeps_focus()
            .focus_within()
            .on_mouse_down(MouseButton::Left, move |_, cx| {
                field_ref.focus(cx);
            })
            .on_focus_changed(cx.listener(|f: &mut FolderWin, has: &bool, cx| {
                if !*has {
                    f.end_path_edit_from_blur(cx);
                }
            }))
            .child(inner)
            .into_any_element()
        } else {
            let path_tip: SharedString = match &remote {
                Some(rex) => {
                    let status = if is_connecting {
                        "Connecting…"
                    } else if is_disconnected {
                        "Not connected"
                    } else {
                        "Connected"
                    };
                    format!("{} — {} · Click to edit location", self.host_shown(rex), status).into()
                }
                None => "Click to edit location".into(),
            };
            let host_shown = remote.as_ref().map(|rex| self.host_shown(rex)).unwrap_or_default();
            olo_kit::tip::on(
                canvas(move |g, b| {
                    let p = theme::palette();
                    let line = style::hairline(g);
                    style::fill_rect(g, b, style::c(p.document_background));
                    // Inside the 2-hairline BeOS sunken bevel.
                    let cavity = Bounds::from_corners(point(b.left() + line * 2.0, b.top() + line * 2.0), point(b.right() - line * 2.0, b.bottom() - line * 2.0));
                    let font = style::ui_font(FontWeight::NORMAL);
                    let cy = cavity.center().y;
                    // Matches edit-mode TextField baseline (shifted +0.5 pt) for zero vertical shift on click.
                    let baseline = style::snap_coord(g, cy + px(0.5 + style::SMALL_SIZE * style::CAP_HEIGHT / 2.0));
                    let doc_ink =
                        if is_disconnected { style::c(olo_theme::readable(mix(p.document_text, p.document_background, 0.40), p.document_background, 4.8)) } else { style::c(p.document_text) };
                    if let Some(rex) = &remote {
                        let max_prefix_w = (f32::from(cavity.size.width) * 0.40).min(HOST_MAX_W);
                        let max_host_w = (max_prefix_w - (HOST_PAD_L + HOST_DOT_D + HOST_DOT_GAP + HOST_PAD_R)).max(24.0);
                        let host_fit = style::fit_with(&olo_kit::thread_text_system(), SharedString::from(host_shown.clone()), style::SMALL_SIZE, &font, px(max_host_w));
                        let host_w = f32::from(style::text_width(host_fit.clone(), style::SMALL_SIZE, font.clone()));
                        let badge_w = (HOST_PAD_L + HOST_DOT_D + HOST_DOT_GAP + host_w + HOST_PAD_R).min(f32::from(cavity.size.width) - 24.0).max(24.0);
                        let div_x = style::snap_coord(g, cavity.left() + px(badge_w));
                        paint_remote_host_chip(g, Bounds::from_corners(cavity.origin, point(div_x, cavity.bottom())), div_x, baseline, &host_fit, is_connecting, is_disconnected, &p);

                        let path_x = div_x + line + px(NAV_TEXT_PAD_L);
                        let avail = (cavity.right() - px(6.0) - path_x).max(px(0.0));
                        paint_path_tail(g, path_x, baseline, &rex.path, style::SMALL_SIZE, font, doc_ink, avail);
                    } else {
                        let path_x = cavity.left() + px(NAV_TEXT_PAD_L);
                        let avail = (cavity.right() - px(6.0) - path_x).max(px(0.0));
                        paint_path_tail(g, path_x, baseline, &shown_path, style::SMALL_SIZE, font, doc_ink, avail);
                    }
                    style::sunken(g, b, &p, false);
                    olo_kit::agent::record(
                        g,
                        olo_kit::agent::Node { role: "Button", name: Some(format!("Path: {shown_path}").into()), bounds: b, enabled: true, clickable: true, ..Default::default() },
                    );
                })
                .w_full()
                .h(px(NAV_BTN_H))
                .cursor(CursorStyle::IBeam)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|f: &mut FolderWin, _: &MouseDownEvent, cx| {
                        f.begin_path_edit(cx);
                    }),
                ),
                "nav-path",
                path_tip,
            )
        };

        let bg = canvas(|g, b| {
            let p = theme::palette();
            style::fill_rect(g, b, style::c(p.panel_background));
            let y = b.bottom() - style::hairline(g);
            style::hline(g, b.left(), b.right(), y, style::shade(&p, p.panel_background, 1.3));
        })
        .absolute()
        .inset_0();

        div()
            .relative()
            .w_full()
            .h(px(NAV_HEIGHT))
            .px(px(m::CELL_INSET))
            .flex()
            .flex_row()
            .items_center()
            .child(bg)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .flex_shrink_0()
                    .child(nav_button(NavBtn::Back, "Back", "Back", can_back, "back", cx))
                    .child(nav_button(NavBtn::Forward, "Forward", "Forward", can_fwd, "forward", cx))
                    .child(nav_button(NavBtn::Up, "Up", "Open Parent", can_up, "parent", cx)),
            )
            .child(div().w(px(6.0)).flex_shrink_0())
            .child(div().flex_1().min_w_0().child(path_well))
            .child(div().w(px(6.0)).flex_shrink_0())
            .child(nav_button(NavBtn::Refresh, "Refresh", "Refresh", can_refresh, "reload", cx))
            .into_any_element()
    }

    /// Designed empty/error state shown inside the document canvas when a remote
    /// host isn't connected, Rex isn't running, or a folder can't be read.
    fn error_view(&self, err: &str, cx: &mut Cx<Self>) -> Element {
        let rex = fs::rex_path(&self.path);
        let is_rex_stopped = matches!(self.remote_state, Some(crate::remote::HostState::RexNotRunning)) || err.contains("Rex isn");
        let is_remote_conn =
            is_rex_stopped || (rex.is_some() && matches!(self.remote_state, Some(crate::remote::HostState::Disconnected | crate::remote::HostState::Error(_) | crate::remote::HostState::Unknown)));
        let (title, body): (String, String) = if is_rex_stopped {
            ("Rex isn’t running".to_owned(), "Open Rex to browse files on remote hosts.".to_owned())
        } else if let Some(rp) = &rex
            && is_remote_conn
        {
            // (A host of Olo Agent Armada's is connected in its own window, by name.)
            let how = if rp.scheme == fs::RemoteScheme::Armada { "Connect to this host to see its files." } else { "Connect it in Olo Rex Client to browse its files." };
            (format!("{} isn’t connected", self.host_shown(rp)), how.to_owned())
        } else if let Some(rp) = &rex {
            (format!("Couldn’t open folder on {}", self.host_shown(rp)), err.to_owned())
        } else {
            ("Couldn’t open folder".to_owned(), err.to_owned())
        };
        let is_remote = rex.is_some();
        let remote_icon = if rex.as_ref().is_some_and(|rp| rp.scheme == fs::RemoteScheme::Armada) { "agent-armada" } else { "rex" };

        let icon = canvas(move |g, b| {
            let p = theme::palette();
            let icon_rect = style::snap_centred(g, b.center(), 32.0, 32.0);
            olo_kit::icons::paint(g, icon_rect, if is_remote { remote_icon } else { "folder" });
            if is_remote_conn {
                // Unplugged red badge with crisp white × at bottom-right of the 32pt icon.
                let badge_c = style::snap_centred(g, point(icon_rect.right() - px(4.0), icon_rect.bottom() - px(4.0)), 12.0, 12.0).center();
                g.paint_sector(badge_c, px(0.0), px(6.5), 0.0, std::f32::consts::TAU, style::c(p.document_background));
                g.paint_sector(badge_c, px(0.0), px(5.5), 0.0, std::f32::consts::TAU, style::c(p.failure));
                style::close_mark(g, badge_c, 5.0, style::c([255, 255, 255, 255]));
            }
        })
        .w(px(40.0))
        .h(px(40.0));

        let title_el = {
            let t = title.clone();
            canvas(move |g, b| {
                let p = theme::palette();
                let at = style::label_fit(
                    g,
                    b.center().x,
                    b.center().y,
                    Align::Center,
                    t.clone(),
                    style::PLAIN_SIZE,
                    style::ui_font(FontWeight::BOLD),
                    style::c(p.document_text),
                    (b.size.width - px(24.0)).max(px(0.0)),
                );
                olo_kit::agent::record(g, olo_kit::agent::Node::label(t.clone(), at));
            })
            .w_full()
            .h(px(m::LABEL_ROW))
        };

        let body_el = {
            let msg = body.clone();
            canvas(move |g, b| {
                let p = theme::palette();
                // Readable secondary contrast (>= 4.8:1) on document_background in both themes.
                let ink = style::c(olo_theme::readable(mix(p.document_text, p.document_background, 0.42), p.document_background, 4.8));
                let at =
                    style::label_fit(g, b.center().x, b.center().y, Align::Center, msg.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), ink, (b.size.width - px(24.0)).max(px(0.0)));
                olo_kit::agent::record(g, olo_kit::agent::Node::label(msg.clone(), at));
            })
            .w_full()
            .h(px(m::LABEL_ROW))
        };

        let retry = cx.listener(|f: &mut FolderWin, _: &ClickEvent, cx| {
            f.run("reload", cx);
        });
        let buttons = if is_remote_conn {
            div().flex().flex_row().items_center().gap(px(m::SPACING + 2.0)).child(Button::new("Try Again").on_click(retry)).child(Button::new("Open Rex").default(true).on_click(|_, _| {
                if let Some(bin) = olo_xdg::find_program("olo-rex") {
                    let _ = std::process::Command::new(bin).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
                }
            }))
        } else {
            div().flex().flex_row().items_center().child(Button::new("Try Again").default(true).on_click(retry))
        };

        let bg = canvas(|g, b| {
            let p = theme::palette();
            style::fill_rect(g, b, style::c(p.document_background));
        })
        .absolute()
        .inset_0();

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .child(bg)
            .child(div().flex_1())
            .child(div().w_full().flex().flex_col().items_center().child(icon).child(div().h(px(8.0))).child(title_el).child(div().h(px(4.0))).child(body_el).child(div().h(px(12.0))).child(buttons))
            .child(div().flex_1())
            .child(div().h(px(32.0)).flex_shrink_0())
            .into_any_element()
    }

    /// The bar along the bottom: the count on the left, free space on the
    /// right (BeOS put the count beside the scroll bar). A scroll bar and
    /// its etched edge tall: the small text's line under the edge (as
    /// tall as a bar, it ran a line past the window's bottom). The edge
    /// is two lines of device pixels, so what's under it is the scroll
    /// bar's height at every scale (at 1.5× it was a pixel taller), and
    /// it's that the text is centred in.
    fn count_bar(&self, cx: &WindowCx) -> Element {
        let (entries, list) = self.current();
        let n = entries.len();
        let loading = self.loading && self.entries.is_empty() && self.error.is_none();
        let is_connecting = matches!(self.remote_state, Some(crate::remote::HostState::Connecting | crate::remote::HostState::Reconnecting));
        let path_error = self.path_edit.as_ref().and_then(|pe| pe.error.clone());
        let path_pending = self.path_edit.as_ref().is_some_and(|pe| pe.pending_shown);
        let (count, muted_count, error_count) = if let Some(err) = path_error {
            (err, false, true)
        } else if path_pending {
            (olo_kit::tr!("Opening…").to_owned(), true, false)
        } else if self.error.is_some() {
            let status = if is_connecting {
                "Connecting…".to_owned()
            } else if fs::is_remote(&self.path) {
                "Not connected".to_owned()
            } else {
                String::new()
            };
            (status, true, false)
        } else if loading {
            let found = self.listed.load(std::sync::atomic::Ordering::Relaxed);
            let label = if is_connecting {
                "Connecting…".to_owned()
            } else if found == 0 {
                "Loading…".to_owned()
            } else {
                format!("Loading… {found} items")
            };
            (label, true, false)
        } else {
            let text = match (n, list.selected.len()) {
                (1, 0) => "1 item".to_owned(),
                (n, 0) => format!("{n} items"),
                (n, s) => olo_kit::tr!("{} of {} selected", s, n),
            };
            (text, false, false)
        };
        let free = if self.error.is_some() || error_count { None } else { self.free_space() };
        // (The list view's own sunken frame edges it: an etched edge
        // under that one too crowded the two, a line apart.)
        let etched = self.view != ViewMode::List || self.error.is_some();
        canvas(move |g, b| {
            let p = theme::palette();
            let line = style::hairline(g);
            if etched {
                style::hline(g, b.left(), b.right(), b.top(), style::shade(&p, p.panel_background, 1.3));
                style::hline(g, b.left(), b.right(), b.top() + line, style::c(p.shine));
            } else {
                style::fill_rect(g, Bounds::from_corners(b.origin, point(b.right(), b.top() + line * 2.0)), style::c(p.panel_background));
            }
            // Below the two-line etched edge.
            let under = Bounds::from_corners(point(b.left(), b.top() + line * 2.0), b.bottom_right());
            style::fill_rect(g, under, style::c(p.panel_background));
            let cy = under.center().y;
            let font = style::ui_font(FontWeight::NORMAL);
            // Readable secondary ink (>= 4.8:1 in both light and dark modes).
            let quiet_ink = style::c(olo_theme::readable(mix(p.panel_text, p.panel_background, 0.38), p.panel_background, 4.8));
            let err_ink = style::c(olo_theme::readable(p.failure, p.panel_background, 4.8));
            if !count.is_empty() {
                let ink = if error_count {
                    err_ink
                } else if muted_count {
                    quiet_ink
                } else {
                    style::c(p.panel_text)
                };
                // In line with the list's first column (its icons) above.
                let avail = (b.size.width - px(2.0 * m::CELL_INSET)).max(px(0.0));
                let at = if error_count {
                    style::label_fit(g, b.left() + px(m::CELL_INSET), cy, Align::Left, count.clone(), style::SMALL_SIZE, font.clone(), ink, avail)
                } else {
                    style::label(g, b.left() + px(m::CELL_INSET), cy, Align::Left, count.clone(), style::SMALL_SIZE, font.clone(), ink)
                };
                olo_kit::agent::record(g, olo_kit::agent::Node::label(count.clone(), at));
            }
            if let Some(free) = free {
                let text = format!("{} free", fs::format_size(free));
                let at = style::label(g, b.right() - px(m::CELL_INSET), cy, Align::Right, text.clone(), style::SMALL_SIZE, font, quiet_ink);
                olo_kit::agent::record(g, olo_kit::agent::Node::label(text, at));
            }
        })
        .w_full()
        .h(px(Self::count_bar_height(cx.scale_factor())))
        .into_any_element()
    }

    /// The count bar's height in points at `scale`, whole device pixels:
    /// its edge's two lines, and under them the device pixels the scroll
    /// bar above it covers. That bar is `SCROLL_BAR` from its bottom, on a
    /// pixel (this bar's top), so its top at a half pixel rounds down
    /// onto the next: 17.5 pixels at 1.25× cover 17, 24.5 at 1.75× 24
    /// (half rounded down). Measured at 1×, 1.25×, 1.5×, 1.75× and 2×:
    /// 14, 17, 21, 24 and 28, the scroll bar's own.
    fn count_bar_height(scale: f32) -> f32 {
        let under = (SCROLL_BAR * scale - 0.5).ceil();
        (under + 2.0 * style::line_pixels(scale)) / scale
    }

    /// The free space where the active folder is, reported off the UI thread by
    /// the listing worker (and debounced async refreshes on local disk changes;
    /// never calls `statvfs` on the UI thread).
    fn free_space(&self) -> Option<u64> {
        match self.active_pane() {
            Some(p) => p.free_bytes,
            None => self.free_bytes,
        }
    }

    /// Refresh local free space off the UI thread after incremental watcher
    /// changes (single-flight with leading + trailing 3 s debounce and
    /// directory-generation/sequence checks so bursts of disk writes never
    /// accumulate `statvfs` threads or apply stale results).
    pub(crate) fn refresh_free_space_async(&mut self, cx: &mut Cx<Self>) {
        let dir = self.current_dir();
        if fs::is_remote(&dir) {
            return;
        }
        let target_gen = match self.active_pane() {
            Some(p) => p.generation,
            None => self.root_generation,
        };
        if let Some(p) = self.active_pane_mut() {
            p.free_dirty = false;
        }
        if self.free_refresh_in_flight {
            self.free_refresh_queued = true;
            return;
        }
        const DEBOUNCE: Duration = Duration::from_secs(3);
        if let Some(last) = self.free_refresh_at {
            let elapsed = last.elapsed();
            if elapsed < DEBOUNCE {
                if !self.free_refresh_pending {
                    self.free_refresh_pending = true;
                    cx.after_do(DEBOUNCE.saturating_sub(elapsed), |f, cx| {
                        f.free_refresh_pending = false;
                        f.refresh_free_space_async(cx);
                    });
                }
                return;
            }
        }
        self.free_refresh_at = Some(Instant::now());
        self.free_refresh_in_flight = true;
        self.free_refresh_queued = false;
        self.free_refresh_seq = self.free_refresh_seq.wrapping_add(1);
        let seq = self.free_refresh_seq;
        let to = self.loader.to.clone();
        std::thread::spawn(move || {
            let free_bytes = fs::fs_space(&dir).map(|(f, _)| f);
            to.send(FolderMsg::FreeSpace { path: dir, generation: Some(target_gen), seq: Some(seq), free_bytes });
        });
    }

    fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        (self.view == ViewMode::Columns && self.active > 0).then(|| self.active - 1).and_then(|k| self.panes.get_mut(k))
    }

    fn has_entry_in(&self, parent: &Path, item: &Path) -> bool {
        if parent == self.path {
            !self.loading && self.entries.iter().any(|e| e.path == *item)
        } else if let Some(p) = self.panes.iter().find(|p| p.path == *parent) {
            !p.loading && p.entries.iter().any(|e| e.path == *item)
        } else {
            false
        }
    }

    /// Listing a big folder shows its count growing: shown again a few
    /// times a second while it lists.
    fn poll_while_loading(&mut self, cx: &mut Cx<Self>) {
        let loading = self.loading && self.entries.is_empty() && self.error.is_none();
        if !loading || self.polling {
            return;
        }
        self.polling = true;
        cx.after_do(Duration::from_millis(100), |f, cx| {
            f.polling = false;
            cx.invalidate();
        });
    }

    // ---- what's dragged over it, and dropped ---------------------------------

    /// The folder a drag would spring open, if it rests there: looked at
    /// again when it would be due.
    pub fn rest_on(&mut self, dir: Option<&Path>, cx: &mut Cx<Self>) {
        if self.spring.rest(dir) {
            cx.after_do(items::SPRING + Duration::from_millis(10), |f, _| {
                if let Some(dir) = f.spring.due() {
                    crate::holder().open_from(f.id, dir, None);
                }
            });
        }
    }

    /// What's dragged over the icon view at `at`.
    fn icon_drop_over(&mut self, o: &DropOffer, at: Point<Pixels>, cx: &mut Cx<Self>) -> Option<DropAccept> {
        if !self.icon_geo().view.contains(&at) {
            self.dropping = None;
            self.rest_on(None, cx);
            return None;
        }
        let over = self.icon_hit(at).map(|i| (i, &self.entries[i], self.list.selected.contains(&i)));
        let (accept, on) = items::item_drop_with(self.id, o, over, Some(&self.current_dir()), self.takes_file_copies());
        let spring_to = on.filter(|_| accept.is_some()).map(|i| self.entries[i].path.clone());
        self.dropping = accept.is_some().then_some((0, on));
        self.rest_on(spring_to.as_deref(), cx);
        accept
    }

    /// What's dragged over the list view at `at`: onto a folder's row, or
    /// (anywhere else over the rows) into the folder shown, as the icon
    /// view takes it. (The list view took no drops at all: a file dragged
    /// onto a folder there, or in from another window, was refused.)
    fn list_drop_over(&mut self, o: &DropOffer, at: Point<Pixels>, cx: &mut Cx<Self>) -> Option<DropAccept> {
        let Some(row) = self.list_model.row_under(at) else {
            self.dropping = None;
            self.rest_on(None, cx);
            return None;
        };
        let over = row.and_then(|i| self.entries.get(i).map(|e| (i, e, self.list.selected.contains(&i))));
        let (accept, on) = items::item_drop_with(self.id, o, over, Some(&self.current_dir()), self.takes_file_copies());
        let spring_to = on.filter(|_| accept.is_some()).map(|i| self.entries[i].path.clone());
        self.dropping = accept.is_some().then_some((0, on));
        self.rest_on(spring_to.as_deref(), cx);
        accept
    }

    /// Files or text dropped on the folder, or on a folder in it.
    fn take_dropped(&mut self, drop: Dropped, cx: &mut Cx<Self>) {
        let Some(target) = DropTarget::parse(&drop.target) else { return };
        if self.takes_file_copies() {
            let DropTarget::Folder(dest) = target else { return };
            let (win, from) = (self.id, self.current_dir());
            if let Some(name) = olo_kit::dropped::named_file(&drop.mime) {
                let files = crate::IncomingFiles::Named { name, data: drop.data };
                ask(FolderAsk::Incoming { win, from, dest, files });
            } else {
                cx.work(move || drop.paths(), move |paths| FolderMsg::FilesPasted { win, from, dest, paths });
            }
            return;
        }
        let paths = drop.paths();
        let dest = match target {
            DropTarget::Trash => {
                let trash = fs::trash_files();
                let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !p.starts_with(&trash)).collect();
                if !paths.is_empty() {
                    ask(FolderAsk::Job { kind: JobKind::Trash, sources: paths, dest: None, origin: Some(self.id) });
                }
                return;
            }
            DropTarget::Place => return,
            DropTarget::Folder(dest) => dest,
        };
        if let Err(e) = crate::dropped_into_owned(drop, paths, dest, Some(self.id), cx) {
            self.error(e, cx);
        }
    }

    // ---- commands ------------------------------------------------------------

    /// A command from the menus, a context menu, a key, an agent.
    pub fn run(&mut self, cmd: &str, cx: &mut Cx<Self>) {
        // While editing the inline Navigator address bar, route Edit commands
        // to the address TextField so clicking Edit ▸ Copy/Paste/Undo/Select All
        // operates on the path text instead of folder files.
        if let Some(pe) = &self.path_edit {
            match cmd {
                "undo" => {
                    pe.field.update(cx, |f, cx| f.undo_step(cx));
                    cx.invalidate();
                    return;
                }
                "redo" => {
                    pe.field.update(cx, |f, cx| f.redo_step(cx));
                    cx.invalidate();
                    return;
                }
                "copy" => {
                    let text = {
                        let tf = pe.field.read(cx);
                        let sel = tf.selection();
                        (!sel.is_empty()).then(|| tf.text()[sel].to_owned())
                    };
                    if let Some(s) = text {
                        olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(s));
                    }
                    return;
                }
                "cut" => {
                    let text = {
                        let tf = pe.field.read(cx);
                        let sel = tf.selection();
                        (!sel.is_empty()).then(|| tf.text()[sel].to_owned())
                    };
                    if let Some(s) = text {
                        olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(s));
                        pe.field.update(cx, |f, cx| f.insert("", cx));
                        cx.invalidate();
                    }
                    return;
                }
                "paste" => {
                    pe.field.update(cx, |f, cx| f.paste_from_clipboard(cx));
                    cx.invalidate();
                    return;
                }
                "select-all" => {
                    pe.field.update(cx, |f, cx| f.select_all_text(cx));
                    cx.invalidate();
                    return;
                }
                "invert" | "rename" | "duplicate" | "link" | "trash" | "remote-delete" | "restore" | "open" | "quick-look" => return,
                _ => {}
            }
        }
        // (A pane asks its app only what it does there: Home is its folder.)
        if let Some(pane) = &self.pane {
            let incoming_paste = pane.incoming_files && matches!(cmd, "paste" | "paste-into");
            if PANE_NEVER.contains(&cmd)
                || cmd.starts_with("go-place:")
                || cmd.starts_with("compress")
                || cmd.starts_with("extract")
                || (!pane.changes && !incoming_paste && PANE_CHANGES.contains(&cmd))
            {
                return;
            }
            if cmd == "go-home" {
                let home = pane.within.clone();
                self.go_to(home, None, cx);
                return;
            }
        }
        let (selected, entries, dir) = (self.selected_paths(), self.selected_entries(), self.current_dir());
        let job = |kind: JobKind, sources: Vec<PathBuf>, id: u64| ask(FolderAsk::Job { kind, sources, dest: None, origin: Some(id) });
        if (cmd.starts_with("compress") || cmd.starts_with("extract")) && crate::archives::command(cmd, selected.clone(), dir.clone(), self.id) {
            return;
        }
        // One of a launcher's actions (a web app's page), from its menu.
        if let Some(action) = cmd.strip_prefix(crate::launchers::ACTION) {
            if let [one] = entries.as_slice() {
                crate::launchers::run_action(&one.path, action);
            }
            return;
        }
        match cmd {
            "quick-look" => ask(FolderAsk::QuickLook(self.id)),
            // (One folder: there, in this window. Several: a window each, as
            // one window can't be in several places; files by their apps,
            // together, so links that can't be opened are said once.)
            // (Links, to folders too, looked at as they are now on a worker,
            // which brings a folder one back here: `fs::open_files`.)
            "open" => {
                let (folders, files): (Vec<&Entry>, Vec<&Entry>) = entries.iter().partition(|e| e.is_dir && !e.is_link);
                let all_folders = entries.iter().filter(|e| e.is_dir).count();
                for e in &folders {
                    if all_folders > 1 {
                        crate::holder().open_from(self.id, e.path.clone(), Some(self.path.clone()));
                    } else {
                        self.open(e, cx);
                    }
                }
                let from = fs::OpenedFrom { win: self.id, path: self.path.clone(), folders: folders.len() };
                fs::open_files(&files.into_iter().cloned().collect::<Vec<_>>(), Some(from));
            }
            "open-new-window" => {
                for e in entries.iter().filter(|e| e.is_dir) {
                    crate::holder().open_from(self.id, e.path.clone(), Some(self.path.clone()));
                }
            }
            // The folder it's in (in column view, closing the deepest child
            // column or climbing Column 0 without re-selecting the child).
            "parent" => self.go_parent(cx),
            "new-folder" => {
                if let Some(rp) = fs::rex_path(&dir) {
                    let to = cx.messenger();
                    let dir_clone = dir.clone();
                    std::thread::spawn(move || {
                        let result = crate::remote::mkdir(&rp.join("New Folder"), true).map(|(p, e)| (p.to_path_buf(), e));
                        to.send(FolderMsg::Created { dir: dir_clone, result });
                    });
                } else {
                    match fs::new_folder(&dir) {
                        Ok(p) => {
                            ask(FolderAsk::Made(olo_kit::words::tr("New Folder").into(), vec![p.clone()]));
                            self.add_entry(&p);
                            self.edit_name(&p, cx);
                        }
                        Err(e) => self.error(olo_kit::tr!("Couldn't create a folder: {}", e), cx),
                    }
                }
            }
            "reload" => {
                self.end_path_edit(cx);
                self.reload(self.hidden);
            }
            "navigator" => ask(FolderAsk::ToggleNavigator),
            "terminal" => {
                if !fs::is_remote(&dir) {
                    fs::open_in_terminal(&dir);
                }
            }
            "rex" => fs::open_in_rex(&dir),
            "back" => self.go(-1, cx),
            "forward" => self.go(1, cx),
            // File ▸ New Window (⌘N): another window on this folder, as
            // it shows it, beside this one (always a new one).
            "new" => ask(FolderAsk::NewWindow(dir, Some(self.view))),
            "new-window" => {
                if let Some(app) = entries.first().and_then(fs::running_app) {
                    fs::new_window(app);
                }
            }
            "group-windows" => fs::toggle_grouping(entries.first()),
            "terminal-selected" => {
                for e in entries.iter().filter(|e| e.is_dir && !fs::is_remote(&e.path)) {
                    fs::open_in_terminal(&e.path);
                }
            }
            "rex-selected" => {
                for e in entries.iter().filter(|e| e.is_dir) {
                    fs::open_in_rex(&e.path);
                }
            }
            "older-versions" => {
                if let Some(e) = entries.iter().find(|e| !e.is_dir && !fs::is_remote(&e.path)) {
                    crate::backups::older_versions(&e.path);
                }
            }
            "info" => {
                if entries.is_empty() {
                    if fs::is_remote(&dir) {
                        std::thread::spawn(move || {
                            if let Some(e) = fs::entry(&dir) {
                                ask(FolderAsk::GetInfo(vec![e]));
                            }
                        });
                    } else {
                        ask(FolderAsk::GetInfo(fs::entry(&dir).into_iter().collect()));
                    }
                } else {
                    ask(FolderAsk::GetInfo(entries));
                }
            }
            "rename" => {
                if let [p] = selected.as_slice() {
                    let p = p.clone();
                    self.edit_name(&p, cx);
                }
            }
            "duplicate" => {
                if !selected.is_empty() {
                    job(JobKind::Duplicate, selected, self.id);
                }
            }
            "link" => {
                if !fs::is_remote(&dir) {
                    let made: Vec<PathBuf> = selected.iter().filter_map(|p| fs::make_link(p).ok()).collect();
                    ask(FolderAsk::Made(if made.len() == 1 { "Create Link" } else { "Create Links" }.into(), made));
                    ask(FolderAsk::ReloadAll);
                }
            }
            "undo" => ask(FolderAsk::UndoRedo(false, Some(self.id))),
            "redo" => ask(FolderAsk::UndoRedo(true, Some(self.id))),
            "trash" => {
                if !selected.is_empty() && !fs::is_remote(&dir) {
                    job(JobKind::Trash, selected, self.id);
                }
            }
            "remote-delete" => {
                if !selected.is_empty()
                    && let Some(rp) = fs::rex_path(&dir)
                {
                    let what = match selected.as_slice() {
                        [one] => format!("“{}”", fs::leaf_name(one)),
                        many => format!("{} items", many.len()),
                    };
                    let msg = olo_kit::tr!("Permanently delete {} on {}? This cannot be undone.", what, rp.host);
                    let id = self.id;
                    let _ = open_alert(cx, "Delete", "trash-full", &msg, &["Cancel", "Delete"], move |choice, _| {
                        if *choice == Some(1) {
                            ask(FolderAsk::Job { kind: JobKind::Delete, sources: selected.clone(), dest: None, origin: Some(id) });
                        }
                    });
                }
            }
            "restore" => {
                let top = fs::trash_files();
                let items: Vec<PathBuf> = selected.into_iter().filter(|p| p.parent() == Some(top.as_path())).collect();
                if !items.is_empty() {
                    job(JobKind::Restore, items, self.id);
                }
            }
            "empty-trash" => crate::confirm_empty_trash(cx, self.id),
            "cut" | "copy" => {
                // As file managers copy files, so they paste into Chrome,
                // Slack, GTK's and Qt's apps and other file managers too.
                if !selected.is_empty() {
                    crate::copy_clip(olo_kit_base::clipboard::files(&selected, cmd == "cut"));
                }
            }
            // (Into the folder showing; or, from a folder's own menu, into
            // that folder: `paste_place`.)
            "paste" | "paste-into" => {
                let dest = if cmd == "paste-into" { paste_place(&entries, &dir).0 } else { dir.clone() };
                if self.takes_file_copies() {
                    let (win, from) = (self.id, dir);
                    let to = cx.messenger();
                    olo_kit::clipboard::paste_as(olo_kit_base::clipboard::FILES.map(str::to_owned).to_vec(), move |found| {
                        if let Some((mime, data)) = found
                            && let Some((paths, _)) = olo_kit_base::clipboard::copied_files(&mime, &data)
                        {
                            to.send(FolderMsg::FilesPasted { win, from, dest, paths });
                        }
                    });
                    return;
                }
                let to = cx.messenger();
                olo_kit::clipboard::paste_as(crate::PASTEABLE.iter().map(|s| s.to_string()).collect(), move |found| {
                    to.send(FolderMsg::Pasted(dest, found));
                });
                return;
            }
            "select-all" => {
                let (entries, list) = self.current_mut();
                list.select_all(entries.len());
            }
            "invert" => {
                let (entries, list) = self.current_mut();
                list.invert(entries.len());
            }
            "view-icons" => self.set_view(ViewMode::Icons),
            "view-mini" => self.set_view(ViewMode::MiniIcons),
            "view-list" => self.set_view(ViewMode::List),
            "view-columns" => self.set_view(ViewMode::Columns),
            "hidden" => ask(FolderAsk::Hidden),
            "sort-default" => {
                self.sort = None;
                crate::sorts::remember(&self.path, None);
                self.resort();
            }
            "sort-name" | "sort-size" | "sort-modified" | "sort-kind" => {
                let key = match cmd {
                    "sort-size" => SortKey::Size,
                    "sort-modified" => SortKey::Modified,
                    "sort-kind" => SortKey::Kind,
                    _ => SortKey::Name,
                };
                self.sort = Some(match self.sort {
                    Some((k, asc)) if k == key => (key, !asc),
                    _ => (key, true),
                });
                crate::sorts::remember(&self.path, self.sort);
                self.resort();
            }
            // (The Go menu's places: there, in this window.)
            "go-home" => self.go_to(fs::home(), None, cx),
            "go-desktop" => self.go_to(fs::home().join("Desktop"), None, cx),
            "go-root" => self.go_to(PathBuf::from("/"), None, cx),
            "go-trash" => {
                let t = fs::trash_files();
                let _ = std::fs::create_dir_all(&t);
                self.go_to(t, None, cx);
            }
            "favorite-on" | "favorite-off" => {
                let on = cmd == "favorite-on";
                std::thread::spawn(move || {
                    olo_kit_base::places::set_favorite(&dir, on);
                    crate::places_changed();
                });
                return;
            }
            "edit-location" => {
                if crate::show_navigator() {
                    self.begin_path_edit(cx);
                } else {
                    ask(FolderAsk::GoTo(self.location()));
                }
            }
            "go-to" => {
                self.end_path_edit(cx);
                ask(FolderAsk::GoTo(self.location()));
            }
            // (Agents': straight there.)
            c if c.starts_with("go-to:") => {
                if let Some(p) = crate::goto::parse(&c["go-to:".len()..], &dir) {
                    ask(FolderAsk::Reveal(p, false));
                }
            }
            // Open With ▸ an app (Always: and make it the kind's).
            c if olo_kit::open_with::is_command(c) => crate::open_with(c, &entries),
            c if play_on(c, &entries) => {}
            c if c.starts_with("go-place:") => {
                let dir = PathBuf::from(&c["go-place:".len()..]);
                if dir.is_dir() {
                    self.go_to(dir, None, cx);
                }
            }
            "find" => ask(FolderAsk::Find),
            // (A pane is closed by the window holding it.)
            "close" if self.pane.is_some() => ask(FolderAsk::Closed(self.id)),
            "close" => cx.close_window(),
            "quit" => ask(FolderAsk::Quit),
            _ => {}
        }
        cx.invalidate();
    }

    /// What a Paste found on the clipboard: files (copied, or cut to move
    /// them), a picture (a file of it), or text (a clipping, as a drop of
    /// text makes).
    fn pasted(&mut self, dir: &Path, mime: &str, data: Vec<u8>, cx: &mut Cx<Self>) {
        // Check MIME BEFORE calling `copied_files` so large binary/image pastes
        // never incur a lossy UTF-8 allocation on Tracker's UI thread.
        if matches!(mime, "x-special/gnome-copied-files" | "text/uri-list")
            && let Some((paths, cut)) = olo_kit_base::clipboard::copied_files(mime, &data)
        {
            // Nothing goes into itself.
            if let Some(p) = paths.iter().find(|p| (fs::is_remote(p) || p.is_dir()) && fs::starts_with_dir(dir, p)) {
                let name = fs::leaf_name(p);
                return self.error(olo_kit::tr!("“{}” can't go inside itself.", name), cx);
            }
            if cut {
                // Moved: the clipboard has them where they are now, copied.
                let moved: Vec<PathBuf> = paths.iter().map(|p| fs::join_name(dir, &fs::leaf_name(p))).collect();
                crate::copy_clip(olo_kit_base::clipboard::files(&moved, false));
            }
            let kind = if cut { JobKind::Move } else { JobKind::Copy };
            return ask(FolderAsk::Job { kind, sources: paths, dest: Some(dir.to_owned()), origin: Some(self.id) });
        }
        if fs::is_remote(dir) {
            let Some(save) = crate::prepare_remote_paste(mime, data) else { return };
            return ask(FolderAsk::RemoteSave { dir: dir.to_owned(), save, origin: Some(self.id) });
        }
        let saved = if let Some(kind) = mime.strip_prefix("image/") {
            fs::pasted_picture(dir, kind, &data)
        } else if mime.starts_with("text/") || mime == "UTF8_STRING" {
            let text = String::from_utf8_lossy(&data);
            if text.trim().is_empty() {
                return;
            }
            fs::clipping(dir, &text)
        } else {
            return;
        };
        match saved {
            Ok(p) => {
                ask(FolderAsk::Made("Paste".into(), vec![p]));
                ask(FolderAsk::ReloadAll);
            }
            Err(e) => self.error(olo_kit::tr!("Couldn't paste: {}", e), cx),
        }
    }

    /// Snapshot of this window's saved upgrade state, carrying the deepest open
    /// Column View directory independently of the current selection.
    fn saved_folder(&self, selected: Vec<PathBuf>) -> SavedFolder {
        let (path, path_bytes) = encode_saved_path(&self.path);
        let loc = (self.view == ViewMode::Columns && !self.panes.is_empty()).then(|| self.location());
        let (location, location_bytes) = match loc {
            Some(p) if p.to_str().is_some() => (Some(p), None),
            #[cfg(unix)]
            Some(p) => {
                use std::os::unix::ffi::OsStrExt;
                (None, Some(p.as_os_str().as_bytes().to_vec()))
            }
            #[cfg(not(unix))]
            Some(p) => (Some(p), None),
            None => (None, None),
        };
        let mut utf8_sel = Vec::new();
        let mut selected_bytes = Vec::new();
        for p in selected {
            if p.to_str().is_some() {
                utf8_sel.push(p);
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    selected_bytes.push(p.as_os_str().as_bytes().to_vec());
                }
                #[cfg(not(unix))]
                utf8_sel.push(p);
            }
        }
        SavedFolder {
            path,
            path_bytes,
            location,
            location_bytes,
            size: self.size,
            view: self.view,
            sort: self.sort.unwrap_or((SortKey::Name, true)),
            own_sort: self.sort.is_some(),
            selected: utf8_sel,
            selected_bytes,
        }
    }

    /// What the app knows of this window, told when it changes: its
    /// folders (to watch), its one selected item (Quick Look follows
    /// it), what an upgrade keeps of it.
    fn tell_app(&mut self) {
        let info = WinInfo {
            path: self.path.clone(),
            surface: self.surface,
            watched: self.watched().map(Path::to_owned).collect(),
            selected: {
                let mut sel = self.selected_entries().into_iter();
                sel.next().filter(|_| sel.next().is_none())
            },
            folder: Some(self.saved_folder(self.selected_paths())),
            find: false,
        };
        match &self.told {
            Some(told) if told.same(&info) => {}
            // (Its size alone: kept for the app to find, not said.)
            Some(told) if told.same_but_for_size(&info) => {
                crate::keep(self.id, info.clone());
                self.told = Some(info);
            }
            _ => {
                crate::publish(self.id, info.clone());
                self.told = Some(info);
            }
        }
    }
}

/// A list cell with a 16-point icon before the name (`text`: and the
/// name, unless it's being edited).
pub fn name_cell(cell: &mut Cell, g: &mut Painter, e: &Entry, text: bool) {
    let b = cell.bounds;
    let icon = Bounds { origin: point(b.left() + px(m::CELL_INSET), b.center().y - px(items::MINI / 2.0)), size: size(px(items::MINI), px(items::MINI)) };
    let name = items::icon_of(e);
    olo_kit::dnd::prepare_picture(name, items::MINI, g.scale_factor());
    if e.faded() {
        olo_kit::icons::paint_faded(g, icon, name, 0.5);
        items::paint_broken(g, icon);
    } else {
        olo_kit::icons::paint(g, icon, name);
    }
    if crate::backups::backed_up(&e.path) {
        items::paint_mark(g, icon, e.label(), &theme::palette());
    }
    let rest = Bounds::from_corners(point(icon.right() + px(m::MARK_GAP - m::CELL_INSET), b.top()), b.bottom_right());
    let saved = cell.bounds;
    cell.bounds = rest;
    if text {
        let color = cell.text_color;
        cell.name_with(g, e.shown().name.clone(), items::name_font(e.is_link), color);
    } else {
        cell.say(e.shown().name.clone());
    }
    cell.bounds = saved;
}

/// What a row of a list of entries shows of `e`, as a number that changes
/// when it does (`ColumnListView::row_key`): its name, icon, mark and
/// columns.
pub fn row_key(e: &Entry) -> u64 {
    style::key((e.look(), items::icon_of(e), crate::backups::backed_up(&e.path)))
}

/// For rows and previews with a Modified field.
pub fn dated_row_key(e: &Entry) -> u64 {
    style::key((row_key(e), olo_kit_base::files::time_format()))
}

/// Delete and F2 trash and rename in a view as well as the menus' keys,
/// unless they are the menus' keys for it already (Windows'), which would
/// do it twice.
pub fn plain_extra(command: &str, key: &str) -> bool {
    olo_kit_base::keys::shortcut(command).is_none_or(|s| !(s.key == olo_kit::keys::evdev(key) && !s.command && !s.alt && !s.shift))
}

impl View for FolderWin {
    type Message = FolderMsg;

    fn message(&mut self, message: FolderMsg, cx: &mut Cx<Self>) {
        match message {
            FolderMsg::Listed { path, generation, result, free_bytes, host_state, resolved } => {
                self.listed(&path, generation, result, free_bytes, host_state, resolved);
            }
            FolderMsg::FreeSpace { path, generation, seq, free_bytes } => {
                if let Some(s) = seq {
                    if s == self.free_refresh_seq {
                        self.free_refresh_in_flight = false;
                        if self.free_refresh_queued {
                            self.free_refresh_queued = false;
                            self.refresh_free_space_async(cx);
                        }
                    } else {
                        return;
                    }
                }
                if path == self.path && generation.is_none_or(|g| g == self.root_generation) {
                    self.free_bytes = free_bytes;
                } else if let Some(p) = self.panes.iter_mut().find(|p| p.path == path && generation.is_none_or(|g| g == p.generation)) {
                    p.free_bytes = free_bytes;
                } else {
                    return;
                }
            }
            FolderMsg::Created { dir, result } => match result {
                Ok((p, entry)) => {
                    if self.current_dir() == dir {
                        if let Some(e) = entry {
                            self.insert_entry(e);
                        }
                        self.edit_name(&p, cx);
                    }
                    ask(FolderAsk::ReloadAll);
                }
                Err(e) => self.error(olo_kit::tr!("Couldn't create a folder: {}", e), cx),
            },
            FolderMsg::AddressResolved { edit_gen, hidden, outcome } => {
                if edit_gen != self.path_edit_gen || self.path_edit.is_none() {
                    return;
                }
                if hidden != self.hidden {
                    self.commit_path_edit(cx);
                    return;
                }
                match outcome {
                    AddressOutcome::Ready(listing) => {
                        self.apply_verified_listing(listing, cx);
                        return;
                    }
                    AddressOutcome::SelectInCurrent { parent, item } => {
                        if parent != self.location() || self.error.is_some() || !self.has_entry_in(&parent, &item) {
                            self.submit_path_edit(false, cx);
                            return;
                        }
                        self.end_path_edit(cx);
                        self.select_paths(std::slice::from_ref(&item));
                    }
                    AddressOutcome::HiddenFile(name) => {
                        self.set_path_edit_error(olo_kit::tr!("“{}” is hidden — turn on View ▸ Show Hidden Files.", name), cx);
                    }
                    AddressOutcome::MissingLocal(target) => {
                        self.set_path_edit_error(olo_kit::tr!("There’s nothing at {}.", fs::display_path(&target)), cx);
                    }
                    AddressOutcome::MissingRemote { host, resolved } => {
                        self.set_path_edit_error(olo_kit::tr!("There’s nothing at {} on {}.", resolved, host), cx);
                    }
                    AddressOutcome::Error(why) => {
                        self.set_path_edit_error(why, cx);
                    }
                }
            }
            FolderMsg::Changed(changes) => {
                let touched = changes.iter().any(|c| match c {
                    watch::Change::Item { dir, .. } | watch::Change::Rescan(dir) | watch::Change::Watched(dir) => self.watched().any(|w| w == dir),
                    watch::Change::Mounts => false,
                });
                if !touched {
                    return;
                }
                self.apply(&changes, cx);
            }
            FolderMsg::Reload(hidden) => {
                let hidden_changed = hidden != self.hidden;
                self.reload(hidden);
                if hidden_changed && self.path_edit.as_ref().is_some_and(|pe| pe.pending) {
                    self.commit_path_edit(cx);
                }
            }
            FolderMsg::Select(paths) => self.select_paths(&paths),
            FolderMsg::EditNameAgain(path, typed) => {
                self.edit_name(&path, cx);
                if let Some(r) = self.editing.as_ref().filter(|r| r.path == path) {
                    r.field.update(cx, |f, cx| {
                        let all = 0..typed.len();
                        f.set_text(typed, cx);
                        f.set_selection(all, cx);
                    });
                }
            }
            FolderMsg::Leftovers(left) => crate::say_leftovers(cx, left),
            FolderMsg::CameFrom(from) => self.came_from(from),
            FolderMsg::GoTo(path) => self.go_to(path, None, cx),
            FolderMsg::AskEmptyTrash => crate::confirm_empty_trash(cx, self.id),
            FolderMsg::Refresh => {}
            FolderMsg::Step(d) => {
                if let Some(e) = self.step_selection(d) {
                    let row = self.current().0.iter().position(|x| x.path == e.path);
                    self.show.extend(row.map(|r| (self.active, r)));
                    ask(FolderAsk::Look(self.id, e));
                }
            }
            FolderMsg::FilesPasted { win, from, dest, paths } => {
                if self.takes_file_copies() && !paths.is_empty() {
                    ask(FolderAsk::Incoming { win, from, dest, files: crate::IncomingFiles::Paths(paths) });
                }
            }
            FolderMsg::Pasted(dir, found) => {
                if let Some((mime, data)) = found {
                    self.pasted(&dir, &mime, data, cx);
                }
            }
            FolderMsg::DragOver => {
                self.press = None;
                self.cols.end_press();
            }
            FolderMsg::Activate(token) => {
                match token {
                    Some(t) => cx.activate_window_with_token(&t),
                    None => cx.activate_window(),
                }
                return;
            }
            FolderMsg::Close if self.pane.is_some() => ask(FolderAsk::Closed(self.id)),
            FolderMsg::Close => return cx.close_window(),
        }
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        self.run(command, cx);
        true
    }

    fn window_activated(&mut self, active: bool, cx: &mut Cx<Self>) {
        // (A name being edited is taken when the person goes elsewhere.)
        if !active && self.editing.is_some() {
            self.end_rename(true, cx);
        }
    }

    fn window_closing(&mut self, _: &mut Cx<Self>) {
        self.path_resolver.shutdown();
        ask(FolderAsk::Closed(self.id));
    }

    fn save_state(&mut self, _: &mut Cx<Self>) -> Option<String> {
        // By what the window is, not by what it last told the app: one
        // brought back and not drawn yet has told nothing, and kept
        // nothing. Told to become its new version and, before its
        // windows had drawn, to start again for an app_server that went
        // (an upgrade does both, a moment apart), Tracker came back
        // without its folder windows one upgrade in three.
        let selected = match self.selected_paths() {
            // (Not listed yet: only pending selection targeting the active directory,
            // never an ancestor column's restore marker.)
            none if none.is_empty() => {
                let cur = self.current_dir();
                self.pending_select.iter().rev().find(|(d, _)| *d == cur).map(|(_, paths)| paths.clone()).unwrap_or_default()
            }
            selected => selected,
        };
        let folder = self.saved_folder(selected);
        crate::holder().saved(folder)
    }

    fn takes_drops(&self) -> bool {
        self.may_change() || self.takes_file_copies()
    }

    fn drop_over(&mut self, offer: Option<&DropOffer>, at: Point<Pixels>, cx: &mut Cx<Self>) -> Option<DropAccept> {
        if !self.takes_drops() {
            return None;
        }
        let was = self.dropping;
        let accept = match (offer, self.view) {
            (None, _) => {
                self.dropping = None;
                self.rest_on(None, cx);
                None
            }
            (Some(o), ViewMode::Columns) => self.columns_drop_over(o, at, cx),
            (Some(o), ViewMode::List) if self.error.is_none() => self.list_drop_over(o, at, cx),
            (Some(o), _) if self.error.is_none() => self.icon_drop_over(o, at, cx),
            _ => None,
        };
        if self.dropping != was {
            cx.invalidate();
        }
        accept
    }

    fn dropped(&mut self, dropped: Dropped, cx: &mut Cx<Self>) {
        self.take_dropped(dropped, cx);
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        self.surface = cx.surface_id().or(self.surface);
        let vs = cx.viewport_size();
        self.size = (f32::from(vs.width).round() as u32, f32::from(vs.height).round() as u32);
        let loc = self.location();
        if !self.path_said || self.shown_loc != loc {
            self.path_said = true;
            self.shown_loc = loc.clone();
            // (In a pane the window's title and path are its window's.)
            if self.pane.is_none() {
                olo_kit::agent::set_path(cx, Some(loc.clone()));
                cx.set_window_title(fs::display_name(&loc));
            }
        }
        if !crate::show_navigator() && self.path_edit.is_some() {
            self.end_path_edit(cx);
        }
        // The keyboard: an edited name's or address bar's field has it
        // (given as the edit began), else the view.
        if self.editing.is_none() && self.path_edit.is_none() {
            if self.focus_after_edit || self.focused_view != Some(self.view) {
                // (Shown another way, the keyboard goes with it.)
                self.focus_after_edit = false;
                self.focused_view = Some(self.view);
                match self.view {
                    ViewMode::List => self.list_model.focus(cx),
                    _ => self.focus.focus(cx),
                }
            } else if self.view != ViewMode::List {
                self.focus.focus_if_none(cx);
            }
        }
        if self.active_pane().is_some_and(|p| p.free_dirty) {
            self.refresh_free_space_async(cx);
        }
        self.poll_while_loading(cx);
        self.tell_app();
        let bar = self.pane.is_none().then(|| MenuBar::of(self, cx, |v, cx| v.menus(cx, crate::can_paste(), &crate::places(), &crate::undo_names())));
        let nav = crate::show_navigator().then(|| self.navigator_bar(cx));
        let body: Element = match (&self.error, self.view) {
            (Some(err), _) => self.error_view(err, cx),
            (None, ViewMode::List) => self.list_view(cx),
            (None, ViewMode::Columns) => self.columns_view(cx),
            (None, _) => self.icon_view(cx),
        };
        use olo_kit::NavigationDirection;
        let mut root = div().size_full().flex().flex_col().track_focus(&self.focus);
        // Make the content focus target a tab stop in Icon / Column views while
        // the inline Navigator address field is open so Tab and Shift+Tab leave
        // it cleanly (List View's ListView is already a tab stop).
        if self.view != ViewMode::List && self.path_edit.is_some() {
            root = root.tab_stop();
        }
        root.on_key_down(cx.listener(|f: &mut FolderWin, e: &KeyDownEvent, cx| f.key_down(e, cx)))
            // The mouse's back and forward buttons.
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|f: &mut FolderWin, _: &MouseDownEvent, cx| f.go(-1, cx)))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|f: &mut FolderWin, _: &MouseDownEvent, cx| f.go(1, cx)))
            .children(bar)
            .children(nav)
            .child(div().flex_1().min_h_0().relative().flex().flex_col().on_mouse_down(MouseButton::Left, cx.listener(|f: &mut FolderWin, _: &MouseDownEvent, cx| f.end_path_edit(cx))).child(body))
            .child(self.count_bar(cx))
            .into_any_element()
    }
}

const HOST_DOT_D: f32 = 6.0;
const HOST_PAD_L: f32 = 6.0;
const HOST_DOT_GAP: f32 = 4.0;
const HOST_PAD_R: f32 = 6.0;
const HOST_MAX_W: f32 = 120.0;
const NAV_TEXT_PAD_L: f32 = 6.0;

/// Paint the quiet `[● host]` prefix inside the left end of the Navigator path
/// well on the well's own `document_background` (identical in both display and
/// inline-editing states so clicking causes zero layout shift).
#[allow(clippy::too_many_arguments)]
fn paint_remote_host_chip(g: &mut Painter, badge_rect: Bounds<Pixels>, div_x: Pixels, baseline: Pixels, host_fit: &SharedString, is_connecting: bool, is_disconnected: bool, p: &olo_theme::Palette) {
    let regular = style::ui_font(FontWeight::NORMAL);
    let div_color = style::c(mix(p.document_text, p.document_background, 0.78));
    let div_top = style::snap_coord(g, badge_rect.top() + px(3.0));
    let div_bottom = style::snap_coord(g, badge_rect.bottom() - px(3.0));
    if div_bottom > div_top {
        style::vline(g, div_x, div_top, div_bottom, div_color);
    }

    let cy = badge_rect.center().y;
    let dot_center = style::snap_centred(g, point(badge_rect.left() + px(HOST_PAD_L + HOST_DOT_D / 2.0), cy), HOST_DOT_D, HOST_DOT_D).center();
    let r_out = HOST_DOT_D / 2.0;
    if is_connecting {
        g.paint_sector(dot_center, px(0.0), px(r_out), 0.0, std::f32::consts::TAU, style::c(p.warning));
    } else if is_disconnected {
        // Hollow ring (not colour alone) so disconnected reads clearly even
        // without colour vision; stroke snaps to >= 1px at 1× with open centre.
        let stroke_pt = (1.4 * g.scale_factor()).round().max(1.0) / g.scale_factor();
        g.paint_sector(dot_center, px((r_out - stroke_pt).max(0.5)), px(r_out), 0.0, std::f32::consts::TAU, style::c(p.failure));
    } else {
        g.paint_sector(dot_center, px(0.0), px(r_out), 0.0, std::f32::consts::TAU, style::c(p.success));
    }
    let host_ink = style::c(olo_theme::readable(mix(p.document_text, p.document_background, 0.38), p.document_background, 4.8));
    let host_x = badge_rect.left() + px(HOST_PAD_L + HOST_DOT_D + HOST_DOT_GAP);
    style::label_on_baseline(g, host_x, baseline, Align::Left, host_fit.clone(), style::SMALL_SIZE, regular, host_ink);
}

fn retain_pending_after_pop(pending_select: &mut Vec<(PathBuf, Vec<PathBuf>)>, kept: &[PathBuf], popped_parent: &Path) {
    pending_select.retain(|(d, _)| d != popped_parent && kept.iter().any(|k| k == d));
}

fn resolve_local_path(target: &Path) -> Result<LocalResolution, String> {
    match std::fs::metadata(target) {
        Ok(md) if md.is_dir() => Ok(LocalResolution::Dir(target.canonicalize().unwrap_or_else(|_| target.to_owned()))),
        Ok(_) => local_file_resolution(target),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::symlink_metadata(target) {
            Ok(_) => local_file_resolution(target),
            Err(se) if se.kind() == std::io::ErrorKind::NotFound => Ok(LocalResolution::Missing),
            Err(se) => Err(local_path_error(target, &se)),
        },
        Err(e) => Err(local_path_error(target, &e)),
    }
}

fn local_file_resolution(target: &Path) -> Result<LocalResolution, String> {
    let Some(parent) = target.parent() else {
        return Ok(LocalResolution::Dir(target.to_owned()));
    };
    let canon_parent = parent.canonicalize().unwrap_or_else(|_| parent.to_owned());
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let hidden = name.starts_with('.');
    let item = target.file_name().map(|n| canon_parent.join(n)).unwrap_or_else(|| target.to_owned());
    Ok(LocalResolution::File { parent: canon_parent, item, hidden })
}

fn local_path_error(target: &Path, err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => olo_kit::tr!("You don’t have permission to open {}.", fs::display_path(target)),
        _ => olo_kit::tr!("Couldn’t open {}: {}", fs::display_path(target), err),
    }
}

fn local_list_error(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => olo_kit::words::tr("This folder was moved or deleted.").to_owned(),
        std::io::ErrorKind::PermissionDenied => olo_kit::words::tr("You don't have permission to see inside this folder.").to_owned(),
        _ => err.to_string(),
    }
}

/// Resolve an inline address-bar target and verify its destination listing on
/// the resolver worker before returning so unreadable targets never replace the
/// current folder and successful navigations reuse the listing without fetching
/// it twice. Returns the outcome alongside the file kinds to warm after the UI
/// message has been delivered.
fn resolve_and_verify(job: &PathResolveJob, cancel: &AtomicBool, wake: &CancelWake) -> (AddressOutcome, std::collections::BTreeSet<String>) {
    let empty = std::collections::BTreeSet::new;
    if cancel.load(Ordering::Acquire) {
        return (AddressOutcome::Error("cancelled".into()), empty());
    }
    if let Some(rp) = fs::rex_path(&job.target) {
        if let Some(local) = rp.local_path() {
            return resolve_and_verify_local(&local, job, cancel);
        }
        let st = match crate::remote::stat_cancellable(&rp, cancel, Some(wake)) {
            Ok(st) => st,
            Err(why) => return (AddressOutcome::Error(why), empty()),
        };
        if !st.exists {
            return (AddressOutcome::MissingRemote { host: st.host, resolved: st.resolved }, empty());
        }
        let canon = fs::RexPath::new(&st.host, &st.resolved).with_scheme(rp.scheme);
        let is_dir = st.entry.as_ref().is_some_and(|e| e.is_dir);
        let (dir_rex, select) = if is_dir {
            (canon, None)
        } else if !job.hidden && canon.file_name().starts_with('.') {
            return (AddressOutcome::HiddenFile(canon.file_name().to_owned()), empty());
        } else if let Some(parent) = canon.parent() {
            let parent_pb = parent.to_path_buf();
            let item_pb = canon.to_path_buf();
            if parent_pb == job.current_loc && job.current_healthy {
                return (AddressOutcome::SelectInCurrent { parent: parent_pb, item: item_pb }, empty());
            }
            (parent, Some(item_pb))
        } else {
            (canon, None)
        };
        let mut listed = match crate::remote::list_cancellable(&dir_rex, job.hidden, cancel, Some(wake)) {
            Ok(res) => res,
            Err(why) => return (AddressOutcome::Error(why), empty()),
        };
        if let Some(ref item) = select
            && !listed.entries.iter().any(|e| e.path == *item)
        {
            return (AddressOutcome::MissingRemote { host: st.host, resolved: st.resolved }, empty());
        }
        let kinds: std::collections::BTreeSet<String> = listed.entries.iter().map(|e| olo_xdg::open::kind_of(&e.name, e.is_dir)).collect();
        let dir = fs::RexPath::new(&listed.host, &listed.resolved).with_scheme(rp.scheme).to_path_buf();
        let sorted_order = crate::sorts::of(&dir);
        crate::model::sort_entries(&mut listed.entries, sorted_order);
        return (
            AddressOutcome::Ready(VerifiedListing { dir, entries: listed.entries, sorted_order, free_bytes: listed.free_bytes, host_state: Some(crate::remote::HostState::Connected), select }),
            kinds,
        );
    }
    resolve_and_verify_local(&job.target, job, cancel)
}

fn resolve_and_verify_local(target: &Path, job: &PathResolveJob, cancel: &AtomicBool) -> (AddressOutcome, std::collections::BTreeSet<String>) {
    let empty = std::collections::BTreeSet::new;
    let (dir, select) = match resolve_local_path(target) {
        Ok(LocalResolution::Dir(canon)) => (canon, None),
        Ok(LocalResolution::File { parent, item, hidden }) => {
            if hidden && !job.hidden {
                return (AddressOutcome::HiddenFile(fs::leaf_name(&item).to_owned()), empty());
            }
            if job.allow_same_dir_shortcut && parent == job.current_loc && job.current_healthy {
                return (AddressOutcome::SelectInCurrent { parent, item }, empty());
            }
            (parent, Some(item))
        }
        Ok(LocalResolution::Missing) => return (AddressOutcome::MissingLocal(target.to_owned()), empty()),
        Err(why) => return (AddressOutcome::Error(why), empty()),
    };
    let counter = AtomicU64::new(0);
    let mut entries = match fs::list_local_cancellable(&dir, job.hidden, &counter, cancel) {
        Ok(entries) => entries,
        Err(e) => return (AddressOutcome::Error(local_list_error(&e)), empty()),
    };
    if let Some(ref item) = select
        && !entries.iter().any(|e| e.path == *item)
    {
        return (AddressOutcome::MissingLocal(item.clone()), empty());
    }
    if cancel.load(Ordering::Acquire) {
        return (AddressOutcome::Error("cancelled".into()), empty());
    }
    // Deliver verified entries without blocking the single resolver thread on
    // `statvfs`; `apply_verified_listing` requests local free space separately.
    let kinds: std::collections::BTreeSet<String> = entries.iter().map(|e| olo_xdg::open::kind_of(&e.name, e.is_dir)).collect();
    let sorted_order = crate::sorts::of(&dir);
    crate::model::sort_entries(&mut entries, sorted_order);
    (AddressOutcome::Ready(VerifiedListing { dir, entries, sorted_order, free_bytes: None, host_state: None, select }), kinds)
}

fn encode_saved_path(p: &Path) -> (PathBuf, Option<Vec<u8>>) {
    if p.to_str().is_some() {
        return (p.to_path_buf(), None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        (PathBuf::new(), Some(p.as_os_str().as_bytes().to_vec()))
    }
    #[cfg(not(unix))]
    (p.to_path_buf(), None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParentAction {
    /// Column view with open child pane(s): pop the deepest pane and clear the
    /// selection in its parent column so `follow()` won't re-open it.
    PopPane,
    /// Navigate to `dir`, optionally selecting `select` once listed (always
    /// `None` in Column View so `follow()` never re-opens the child column).
    GoTo { dir: PathBuf, select: Option<PathBuf> },
    /// Already at `/` or `rex://HOST/`.
    AtRoot,
}

/// Where Paste in the items' menu puts what's pasted, and whether that is
/// the one folder chosen ("Paste into Folder") rather than the folder
/// showing ("Paste", as that folder's own menu has it). (Ben, 2026-12-01:
/// files copied on a host, then a folder right-clicked to take them: "no
/// paste in the context menu for a folder". The items' menu had Cut and
/// Copy alone.)
fn paste_place(selected: &[Entry], showing: &Path) -> (PathBuf, bool) {
    match selected {
        [one] if one.is_dir && !one.broken => (one.path.clone(), true),
        _ => (showing.to_path_buf(), false),
    }
}

/// The items' menu's Cut, Copy and Paste, after `menu`: Paste dimmed with
/// nothing to paste, or where nothing can be put (`can_paste`).
fn clipboard_items(menu: Menu, selected: &[Entry], showing: &Path, can_paste: bool) -> Menu {
    let menu = menu.item("Cut", "cut").key("x").item("Copy", "copy").key("c");
    let menu = if paste_place(selected, showing).1 { menu.item("Paste into Folder", "paste-into") } else { menu.item("Paste", "paste").key("v") };
    menu.enabled(can_paste)
}

fn plan_parent(view: ViewMode, root: &Path, deepest_pane: Option<&Path>) -> ParentAction {
    if view == ViewMode::Columns {
        if deepest_pane.is_some() {
            return ParentAction::PopPane;
        }
        return match fs::parent_of(root) {
            Some(dir) => ParentAction::GoTo { dir, select: None },
            None => ParentAction::AtRoot,
        };
    }
    match fs::parent_of(root) {
        Some(dir) => ParentAction::GoTo { dir, select: Some(root.to_owned()) },
        None => ParentAction::AtRoot,
    }
}

/// The column the list's header marks, and which way: the column the
/// rows are in order by, and only that. Olo's own order (folders by name,
/// then files newest first) is no one column's, so it marks none (it had
/// shown Modified ▼ over folders in order by name, Opus's look of
/// 2026-11-28). A column clicked orders every row by it, folders first.
fn header_sort(order: Order) -> Option<(usize, bool)> {
    order.map(|(k, asc)| {
        let col = match k {
            SortKey::Name => 0,
            SortKey::Size => 1,
            SortKey::Modified => 2,
            SortKey::Kind => 3,
        };
        (col, asc)
    })
}

/// Parse text typed into the inline Navigator address bar relative to `current`:
/// - Explicit `rex://HOST/PATH` URIs navigate anywhere (switching hosts, or
///   unwrapping `rex://local/…` to a local path; malformed bare `rex://` cancels).
/// - Explicit `file://…` URIs navigate locally.
/// - While browsing a remote `rex://` folder, `/…`, `~`, `~/…`, and relative
///   paths stay on that same Rex host.
/// - While browsing locally, delegates to `goto::parse`.
pub(crate) fn resolve_address_input(raw: &str, current: &Path) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() || t.contains('\n') {
        return None;
    }
    let quoted = ['"', '\''].iter().find_map(|q| t.strip_prefix(*q).and_then(|s| s.strip_suffix(*q)));
    let inner = quoted.unwrap_or(t);
    if inner.is_empty() || (quoted.is_none() && inner.trim().is_empty()) {
        return None;
    }
    if inner.starts_with(fs::REX_SCHEME) || inner.starts_with(fs::ARMADA_SCHEME) {
        let rex = fs::RexPath::parse_remote(inner)?;
        return Some(rex.local_path().unwrap_or_else(|| rex.to_path_buf()));
    }
    if inner.starts_with("file://") {
        return olo_kit_base::files::written_path(inner).map(|(_, p)| p);
    }
    if let Some(rex) = fs::rex_path(current) {
        if inner == "~" || inner.starts_with("~/") || inner.starts_with('/') {
            return Some(fs::RexPath::new(&rex.host, inner).with_scheme(rex.scheme).to_path_buf());
        }
        return Some(rex.join(inner).to_path_buf());
    }
    // Preserve meaningful trailing spaces inside explicit quotes on local paths.
    if quoted.is_some() {
        return Some(if inner == "~" {
            fs::home()
        } else if let Some(rest) = inner.strip_prefix("~/") {
            fs::home().join(rest)
        } else if inner.starts_with('/') {
            PathBuf::from(inner)
        } else {
            current.join(inner)
        });
    }
    crate::goto::parse(inner, current)
}

/// Paint a filesystem path on `baseline` within `max_width`, truncating from the
/// start (`…/src/jato`) so the current folder name at the end stays visible.
#[allow(clippy::too_many_arguments)]
fn paint_path_tail(g: &mut Painter, x: Pixels, baseline: Pixels, path: &str, font_size: f32, font: olo_kit::Font, color: Hsla, max_width: Pixels) {
    let fits = |s: &str| style::text_width(s.to_owned(), font_size, font.clone()) <= max_width;
    if fits(path) {
        style::label_on_baseline(g, x, baseline, Align::Left, path.to_owned(), font_size, font, color);
        return;
    }
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut chosen: Option<String> = None;
    for skip in 1..parts.len() {
        let candidate = format!("…/{}", parts[skip..].join("/"));
        if fits(&candidate) {
            chosen = Some(candidate);
            break;
        }
    }
    let shown = chosen.unwrap_or_else(|| {
        // Even the leaf component alone overflows: trim leading chars with `…`.
        let leaf = parts.last().copied().unwrap_or(path);
        let mut chars: Vec<char> = leaf.chars().collect();
        while !chars.is_empty() {
            let cand = format!("…{}", chars.iter().collect::<String>());
            if fits(&cand) {
                return cand;
            }
            chars.remove(0);
        }
        "…".to_owned()
    });
    let at = style::label_on_baseline(g, x, baseline, Align::Left, shown, font_size, font, color);
    g.note_cut(SharedString::from(path.to_owned()), at);
}

/// Play On ▸ for a film (one, not a folder): the AirPlay receivers paired
/// with, each fetching and playing the file itself (`olo-airplay play`).
pub fn play_on_menu(entries: &[Entry]) -> Option<Menu> {
    let [e] = entries else { return None };
    (!e.is_dir && olo_xdg::open::kind_of(&e.name, false).starts_with("video/")).then(|| Menu::airplay("Play On", &olo_kit::airplay::paired(), ""))
}

/// Play On ▸'s command, for the film chosen; false if it isn't one.
pub fn play_on(cmd: &str, entries: &[Entry]) -> bool {
    match entries {
        [e] if olo_protocol::airplay::menu_command(cmd).is_some() => olo_kit::airplay::play_from_menu(cmd, &e.path.to_string_lossy()),
        _ => false,
    }
}

/// Open With ▸ for `entries` of one kind (`olo_kit::open_with`: the
/// apps worked out as the folder was listed; none yet, no submenu).
pub fn open_with_menu(entries: &[Entry]) -> Option<Menu> {
    olo_kit::open_with::menu(&open_with_kind(entries)?)
}

/// The kind `entries` all are, for Open With (None: none, or mixed).
pub fn open_with_kind(entries: &[Entry]) -> Option<String> {
    olo_kit::open_with::kind_of(entries.iter().map(|e| (e.name.as_str(), e.is_dir)))
}

/// The list view's columns as they first are, together a few points
/// narrower than a new window's list (560 points less its frame and
/// scroll bar), so they don't scroll sideways there and Kind, the last,
/// fills what's left: at 580 together, "PDF Document" was cut off under
/// the scroll bar (QA, 2026-11-28). Modified holds the widest date
/// ("Nov 28, 2026, 12:59 PM"), Size the widest size ("1023.9 MB"; a
/// download's progress where it fits, `Entry::size_text_within`), Kind
/// in a new window every kind, "Olo Settings Backup" and "Downloading,
/// 99%" the widest (at 106, a review found them cut;
/// `list_columns_fit_a_new_window`).
pub fn list_columns() -> [Column; 4] {
    let modified = olo_kit::file_panel::modified_width();
    [Column::new("Name", 342.0 - modified), Column::new("Size", 74.0).right(), Column::new("Modified", modified), Column::new("Kind", 122.0)]
}

#[cfg(test)]
mod tests {
    use olo_kit::{FontWeight, metrics as m, style, widgets::scroll::SCROLL_BAR};

    use super::list_columns;

    /// The header marks what orders the rows: nothing in Olo's own order
    /// (folders by name, files newest first: no one column's), else the
    /// column chosen and its way, which orders every row, folders first
    /// (`model`'s tests).
    #[test]
    fn the_header_marks_what_orders_the_rows() {
        use crate::model::SortKey;
        assert_eq!(super::header_sort(None), None);
        assert_eq!(super::header_sort(Some((SortKey::Modified, false))), Some((2, false)));
        assert_eq!(super::header_sort(Some((SortKey::Name, true))), Some((0, true)));
        assert_eq!(super::header_sort(Some((SortKey::Kind, false))), Some((3, false)));
    }

    /// A new window's list (560 points wide, less its sunken frame's
    /// two lines each side and its scroll bar) holds the columns without
    /// scrolling sideways, and each column what the formatters give it
    /// whole: every date and size, every kind (Kind with what's left of
    /// the window), and a download's progress as it is put to fit
    /// (`Entry::size_text_within`).
    #[test]
    fn list_columns_fit_a_new_window() {
        use crate::fs::{Entry, Kind, format_size};
        let cols = list_columns();
        let view = 560.0 - 2.0 * 2.0 - SCROLL_BAR;
        let total: f32 = cols.iter().map(|c| c.width).sum();
        assert!(total + 4.0 <= view, "the columns, {total} together, scroll sideways in a new window's list, {view} wide");
        let width = |text: &str| f32::from(style::text_width(text.to_owned(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL)));
        // (Kind, the last, has what the others leave of the list.)
        let room = |col: usize| cols[col].width + if col == 3 { view - total } else { 0.0 } - 2.0 * m::CELL_INSET;
        let fits = |text: &str, col: usize| assert!(width(text) <= room(col), "“{text}” ({:.1} wide) doesn't fit {} ({})", width(text), cols[col].title, cols[col].width);
        fits("Nov 28, 2026, 12:59 PM", 2);
        fits("Sep 30, 2026, 10:59 PM", 2);
        for n in [1, 1023, 1023 * 1024 + 900 * 1024 / 1000, 1023 * 1024 * 1024 + 1000 * 1024, 999 << 40] {
            fits(&format_size(n), 1);
        }
        let kinds = [
            Kind::Folder,
            Kind::Text,
            Kind::Image,
            Kind::Audio,
            Kind::Video,
            Kind::Archive,
            Kind::Pdf,
            Kind::Application,
            Kind::Executable,
            Kind::Document,
            Kind::WordDocument,
            Kind::Spreadsheet,
            Kind::Presentation,
            Kind::Font,
            Kind::SettingsBackup,
        ];
        for kind in kinds.iter().map(|k| k.name()).chain(["Broken Link", "Downloading", "Downloading, 99%"]) {
            fits(kind, 3);
        }
        // A download: "3.1 of 10 MB" where the column holds it; in a new
        // window's, what's done so far, whole.
        let download = |done: u64, total: u64| Entry {
            path: "/f/big.iso.part".into(),
            name: "big.iso.part".into(),
            is_dir: false,
            is_link: false,
            broken: false,
            size: done,
            modified: None,
            mode: 0o644,
            kind: Kind::Archive,
            app_icon: None,
            downloading: Some(Some(total)),
            leads_out: None,
            launcher: None,
            shown: Default::default(),
        };
        for (done, total) in [(3_250_000, 10_485_760), (1023, 1023), (999 << 20, 1023 << 20), (5 << 30, 9 << 30)] {
            let e = download(done, total);
            let shown = e.size_text_within(room(1));
            assert!(width(&shown) <= room(1), "“{shown}” doesn't fit Size");
            assert_eq!(e.size_text_within(200.0), e.size_text().as_str());
        }
        assert_eq!(download(3_250_000, 10_485_760).size_text_within(room(1)), "3.1 MB");
        assert_eq!(download(3_250_000, 10_485_760).size_text_within(200.0), "3.1 of 10 MB");
    }

    #[test]
    fn inline_address_bar_stays_on_remote_host_and_handles_uris() {
        use std::path::{Path, PathBuf};

        use super::resolve_address_input;

        let remote = Path::new("rex://dev-box/home/dev/src/project");
        // Absolute, home, and relative edits stay on `dev-box`.
        assert_eq!(resolve_address_input("/home/dev/src/olo", remote), Some(PathBuf::from("rex://dev-box/home/dev/src/olo")));
        assert_eq!(resolve_address_input("/home/dev/src/olo/", remote), Some(PathBuf::from("rex://dev-box/home/dev/src/olo")));
        assert_eq!(resolve_address_input("~", remote), Some(PathBuf::from("rex://dev-box/~")));
        assert_eq!(resolve_address_input("~/docs", remote), Some(PathBuf::from("rex://dev-box/~/docs")));
        assert_eq!(resolve_address_input("~/../shared", remote), Some(PathBuf::from("rex://dev-box/~/../shared")));
        assert_eq!(resolve_address_input("rex://dev-box/~/../../etc", remote), Some(PathBuf::from("rex://dev-box/~/../../etc")));
        assert_eq!(resolve_address_input("../jato", remote), Some(PathBuf::from("rex://dev-box/home/dev/src/jato")));
        assert_eq!(resolve_address_input("crates", remote), Some(PathBuf::from("rex://dev-box/home/dev/src/project/crates")));
        assert_eq!(resolve_address_input("  \"/var/log\"  ", remote), Some(PathBuf::from("rex://dev-box/var/log")));

        // Explicit URIs switch hosts or return to the local desktop.
        assert_eq!(resolve_address_input("rex://build-gpu/tmp", remote), Some(PathBuf::from("rex://build-gpu/tmp")));
        assert_eq!(resolve_address_input("rex://local/etc", remote), Some(PathBuf::from("/etc")));
        assert_eq!(resolve_address_input("file:///var/tmp", remote), Some(PathBuf::from("/var/tmp")));

        // Blank, multiline, or malformed schemes cancel/reject cleanly.
        assert_eq!(resolve_address_input("", remote), None);
        assert_eq!(resolve_address_input("   ", remote), None);
        assert_eq!(resolve_address_input("rex://", remote), None);
        assert_eq!(resolve_address_input("file://", remote), None);
        assert_eq!(resolve_address_input("/a\n/b", remote), None);

        // Local paths resolve locally (preserving trailing spaces inside explicit quotes) or jump to a remote host via rex://.
        let local = Path::new("/var/tmp");
        assert_eq!(resolve_address_input("/etc", local), Some(PathBuf::from("/etc")));
        assert_eq!(resolve_address_input("sub", local), Some(PathBuf::from("/var/tmp/sub")));
        assert_eq!(resolve_address_input("\"report \"", local), Some(PathBuf::from("/var/tmp/report ")));
        assert_eq!(resolve_address_input("rex://dev-box/home/dev", local), Some(PathBuf::from("rex://dev-box/home/dev")));
    }

    /// A folder's own menu pastes into that folder, a file's (or several
    /// items') into the folder showing, and neither with nothing to paste
    /// (Ben, 2026-12-01: "no paste in the context menu for a folder").
    #[test]
    fn a_folders_menu_pastes_into_it() {
        use super::{clipboard_items, paste_place};
        let scratch = crate::test_dir::new("paste-into-");
        let dir = scratch.path().to_owned();
        std::fs::create_dir(dir.join("Pictures")).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let (folder, file) = (crate::fs::entry(&dir.join("Pictures")).unwrap(), crate::fs::entry(&dir.join("notes.txt")).unwrap());
        assert_eq!(paste_place(std::slice::from_ref(&folder), &dir), (dir.join("Pictures"), true));
        assert_eq!(paste_place(std::slice::from_ref(&file), &dir), (dir.clone(), false));
        assert_eq!(paste_place(&[folder.clone(), file.clone()], &dir), (dir.clone(), false));
        let menu = |selected: &[crate::fs::Entry], can| clipboard_items(olo_kit::menu::Menu::new(""), selected, &dir, can);
        let of_folder = menu(std::slice::from_ref(&folder), true);
        assert!(of_folder.find_action("paste-into").is_some_and(|a| a.enabled) && of_folder.find_action("paste").is_none(), "a folder's menu has no Paste into Folder");
        assert!(menu(std::slice::from_ref(&file), true).find_action("paste").is_some_and(|a| a.enabled), "a file's menu has no Paste");
        assert!(menu(std::slice::from_ref(&folder), false).find_action("paste-into").is_some_and(|a| !a.enabled), "offered with nothing to paste");
    }

    #[test]
    fn column_view_parent_climbs_without_reopening_child_columns() {
        use std::path::{Path, PathBuf};

        use super::{ParentAction, plan_parent, retain_pending_after_pop};
        use crate::ViewMode;

        // Open child column: Up pops the pane instead of navigating & re-selecting.
        let root = Path::new("rex://dev-box/home/dev/src");
        let pane = Path::new("rex://dev-box/home/dev/src/project");
        assert_eq!(plan_parent(ViewMode::Columns, root, Some(pane)), ParentAction::PopPane);

        // Popping a pane drops pending selections on both the popped pane and its
        // parent column so a late listing never re-opens the popped child column.
        let mut pending = vec![
            (PathBuf::from("rex://dev-box/home/dev"), vec![PathBuf::from("rex://dev-box/home/dev/src")]),
            (PathBuf::from("rex://dev-box/home/dev/src"), vec![PathBuf::from("rex://dev-box/home/dev/src/project")]),
            (PathBuf::from("rex://dev-box/home/dev/src/project"), vec![PathBuf::from("rex://dev-box/home/dev/src/project/Cargo.toml")]),
        ];
        retain_pending_after_pop(&mut pending, &[PathBuf::from("rex://dev-box/home/dev"), PathBuf::from("rex://dev-box/home/dev/src")], Path::new("rex://dev-box/home/dev/src"));
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, PathBuf::from("rex://dev-box/home/dev"));

        // At Column 0: Up climbs step-by-step to the host root with `select: None`
        // (never `Some(child)`, which previously re-opened the child via `follow()`).
        let mut cur = PathBuf::from("rex://dev-box/home/dev/src");
        let mut climbed = Vec::new();
        for _ in 0..8 {
            match plan_parent(ViewMode::Columns, &cur, None) {
                ParentAction::GoTo { dir, select } => {
                    assert_eq!(select, None, "Column View Up must not re-select {cur:?}");
                    climbed.push(dir.clone());
                    cur = dir;
                }
                ParentAction::AtRoot => break,
                ParentAction::PopPane => panic!("unexpected PopPane without open child pane"),
            }
        }
        assert_eq!(climbed, [PathBuf::from("rex://dev-box/home/dev"), PathBuf::from("rex://dev-box/home"), PathBuf::from("rex://dev-box/"),]);
        assert_eq!(plan_parent(ViewMode::Columns, &cur, None), ParentAction::AtRoot);

        // Local Column View also climbs cleanly to `/`.
        assert_eq!(plan_parent(ViewMode::Columns, Path::new("/srv/example/src"), None), ParentAction::GoTo { dir: PathBuf::from("/srv/example"), select: None });
        assert_eq!(plan_parent(ViewMode::Columns, Path::new("/"), None), ParentAction::AtRoot);

        // List / Icon views still highlight the folder they came out of.
        assert_eq!(plan_parent(ViewMode::List, Path::new("/srv/example/src"), None), ParentAction::GoTo { dir: PathBuf::from("/srv/example"), select: Some(PathBuf::from("/srv/example/src")) });
        assert_eq!(
            plan_parent(ViewMode::Icons, Path::new("rex://dev-box/home/dev/src"), None),
            ParentAction::GoTo { dir: PathBuf::from("rex://dev-box/home/dev"), select: Some(PathBuf::from("rex://dev-box/home/dev/src")) }
        );
    }

    #[test]
    fn local_path_resolution_distinguishes_dirs_hidden_files_and_missing() {
        use super::{LocalResolution, resolve_local_path};
        let scratch = crate::test_dir::new("addr-resolve-");
        let dir = scratch.path();
        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let vis = dir.join("readme.txt");
        let hid = dir.join(".secret");
        std::fs::write(&vis, b"hi").unwrap();
        std::fs::write(&hid, b"shh").unwrap();

        assert!(matches!(resolve_local_path(&sub), Ok(LocalResolution::Dir(p)) if p == sub.canonicalize().unwrap()));
        assert!(matches!(resolve_local_path(&vis), Ok(LocalResolution::File { hidden: false, .. })));
        assert!(matches!(resolve_local_path(&hid), Ok(LocalResolution::File { hidden: true, .. })));
        assert!(matches!(resolve_local_path(&dir.join("nope")), Ok(LocalResolution::Missing)));
    }

    #[test]
    fn path_resolver_is_single_thread_coalesces_duplicates_keeps_newest_and_cancels() {
        use std::{
            collections::HashSet,
            path::PathBuf,
            sync::{Arc, Condvar, Mutex, atomic::Ordering},
            thread::ThreadId,
            time::Duration,
        };

        use super::{PathResolveJob, PathResolver, SubmitOutcome};

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let started = Arc::new((Mutex::new(Vec::<(PathBuf, ThreadId)>::new()), Condvar::new()));
        let cancelled = Arc::new(Mutex::new(Vec::<PathBuf>::new()));

        let g = gate.clone();
        let s = started.clone();
        let c = cancelled.clone();
        let delivered = Arc::new((Mutex::new(Vec::<PathBuf>::new()), Condvar::new()));
        let d = delivered.clone();
        let resolver = PathResolver::with_runner(move |job, cancel, wake| {
            let tid = std::thread::current().id();
            {
                let (m, cv) = &*s;
                m.lock().unwrap().push((job.target.clone(), tid));
                cv.notify_all();
            }
            if job.target.as_os_str() == "/slow" {
                let (m, cv) = &*g;
                let mut open = m.lock().unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !*open {
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    assert!(!rem.is_zero(), "timed out waiting for test gate");
                    open = cv.wait_timeout(open, rem.min(Duration::from_millis(20))).unwrap().0;
                }
                if cancel.load(Ordering::Acquire) {
                    c.lock().unwrap().push(job.target.clone());
                }
                // Confirm wake fd became readable on cancellation.
                if let Some(fd) = wake.raw_fd() {
                    let mut pollfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                    // SAFETY: valid single pollfd on stack.
                    let ready = unsafe { libc::poll(&mut pollfd, 1, 0) };
                    assert!(ready > 0, "CancelWake must become readable when in-flight job is cancelled");
                }
            }
            let d_post = d.clone();
            let target = job.target;
            Some(Box::new(move |_| {
                let (m, cv) = &*d_post;
                m.lock().unwrap().push(target);
                cv.notify_all();
            }))
        });

        let wait_started = |need: usize| {
            let (m, cv) = &*started;
            let mut v = m.lock().unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while v.len() < need {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(!rem.is_zero(), "timed out waiting for {need} started jobs");
                v = cv.wait_timeout(v, rem).unwrap().0;
            }
            v.clone()
        };
        let wait_delivered = |need: usize| {
            let (m, cv) = &*delivered;
            let mut v = m.lock().unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while v.len() < need {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(!rem.is_zero(), "timed out waiting for {need} delivered jobs");
                v = cv.wait_timeout(v, rem).unwrap().0;
            }
            v.clone()
        };

        let make = |edit_gen: u64, target: &str| PathResolveJob {
            edit_gen,
            target: PathBuf::from(target),
            hidden: false,
            current_loc: PathBuf::from("/current"),
            current_healthy: true,
            allow_same_dir_shortcut: true,
        };

        // First submission starts on the single worker thread.
        assert_eq!(resolver.submit(make(1, "/slow")), SubmitOutcome::Scheduled);
        wait_started(1);

        // Duplicate Enter on the same target while in-flight coalesces cleanly.
        assert_eq!(resolver.submit(make(2, "/slow")), SubmitOutcome::Coalesced);

        // Multiple newer targets while blocked retain only the newest target and cancel the in-flight one.
        assert_eq!(resolver.submit(make(3, "/drop-1")), SubmitOutcome::Scheduled);
        // Duplicate queued target coalesces without churning generation.
        assert_eq!(resolver.submit(make(4, "/drop-1")), SubmitOutcome::Coalesced);
        assert_eq!(resolver.submit(make(5, "/drop-2")), SubmitOutcome::Scheduled);
        assert_eq!(resolver.submit(make(6, "/newest")), SubmitOutcome::Scheduled);

        // Release the blocked call and wait for `/newest` to deliver.
        {
            let (m, cv) = &*gate;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        let v = wait_started(2);
        let targets: Vec<PathBuf> = v.iter().map(|(p, _)| p.clone()).collect();
        let threads: HashSet<ThreadId> = v.iter().map(|(_, t)| *t).collect();
        assert_eq!(targets, vec![PathBuf::from("/slow"), PathBuf::from("/newest")]);
        assert_eq!(threads.len(), 1, "resolver must reuse one bounded worker thread");
        assert_eq!(*cancelled.lock().unwrap(), vec![PathBuf::from("/slow")]);

        // Once `/newest` delivers, `in_flight` is already cleared so retrying the same target immediately schedules again.
        let done = wait_delivered(1);
        assert_eq!(done, vec![PathBuf::from("/newest")]);
        assert_eq!(resolver.submit(make(7, "/newest")), SubmitOutcome::Scheduled);
        wait_delivered(2);
        resolver.shutdown();
    }

    #[test]
    fn resolve_and_verify_reuses_listing_and_rejects_unreadable_dir_before_switching() {
        use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};

        use super::{AddressOutcome, PathResolveJob, resolve_and_verify};
        use olo_files::progress::CancelWake;

        let scratch = crate::test_dir::new("verify-listing-");
        let dir = scratch.path().to_owned();
        let good = dir.join("readable");
        let locked = dir.join("locked");
        std::fs::create_dir(&good).unwrap();
        std::fs::create_dir(&locked).unwrap();
        let file = good.join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();

        let cancel = AtomicBool::new(false);
        let wake = CancelWake::new();

        // Readable directory returns its verified listing immediately without
        // blocking the single resolver thread on `statvfs` (`free_bytes: None`).
        let job_good = PathResolveJob { edit_gen: 1, target: good.clone(), hidden: false, current_loc: dir.clone(), current_healthy: true, allow_same_dir_shortcut: true };
        match resolve_and_verify(&job_good, &cancel, &wake).0 {
            AddressOutcome::Ready(v) => {
                assert_eq!(v.dir, good.canonicalize().unwrap());
                assert_eq!(v.entries.len(), 1);
                assert_eq!(v.entries[0].name, "hello.txt");
                assert_eq!(v.free_bytes, None);
                assert_eq!(v.select, None);
            }
            _ => panic!("expected verified Ready listing for readable dir"),
        }

        // File in another directory verifies & lists its parent once and carries `select`.
        let job_file = PathResolveJob { edit_gen: 2, target: file.clone(), hidden: false, current_loc: dir.clone(), current_healthy: true, allow_same_dir_shortcut: true };
        match resolve_and_verify(&job_file, &cancel, &wake).0 {
            AddressOutcome::Ready(v) => {
                assert_eq!(v.dir, good.canonicalize().unwrap());
                assert_eq!(v.select, Some(good.canonicalize().unwrap().join("hello.txt")));
                assert_eq!(v.entries.len(), 1);
            }
            _ => panic!("expected verified Ready listing for file in another dir"),
        }

        // File in the already-loaded healthy directory selects in place without re-listing,
        // unless `allow_same_dir_shortcut` is false (fallback when item is not yet in the pane).
        let job_same = PathResolveJob { edit_gen: 3, target: file.clone(), hidden: false, current_loc: good.canonicalize().unwrap(), current_healthy: true, allow_same_dir_shortcut: true };
        assert!(matches!(resolve_and_verify(&job_same, &cancel, &wake).0, AddressOutcome::SelectInCurrent { .. }));
        let job_same_full = PathResolveJob { allow_same_dir_shortcut: false, ..job_same };
        assert!(matches!(resolve_and_verify(&job_same_full, &cancel, &wake).0, AddressOutcome::Ready(_)));

        // Unreadable directory (both 0000 and 0444 missing search bit) fails verification
        // before replacing the current folder (skipped only if uid 0).
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            std::fs::write(locked.join("child.txt"), b"x").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let job_locked = PathResolveJob { edit_gen: 4, target: locked.clone(), hidden: false, current_loc: good.clone(), current_healthy: true, allow_same_dir_shortcut: true };
            let out = resolve_and_verify(&job_locked, &cancel, &wake).0;
            assert!(matches!(out, AddressOutcome::Error(_)), "mode-0000 directory must fail verification");

            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
            let job_no_exec = PathResolveJob { edit_gen: 5, target: locked.clone(), hidden: false, current_loc: good.clone(), current_healthy: true, allow_same_dir_shortcut: true };
            let out_no_exec = resolve_and_verify(&job_no_exec, &cancel, &wake).0;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(out_no_exec, AddressOutcome::Error(_)), "mode-0444 populated directory must fail strict verification instead of appearing empty");
        }
    }

    #[test]
    fn saved_folder_preserves_deepest_column_location_and_reads_legacy_state() {
        use std::path::PathBuf;

        use crate::{SavedFolder, ViewMode, model::SortKey};

        let saved = SavedFolder {
            path: PathBuf::from("rex://dev-box/home/dev"),
            path_bytes: None,
            location: Some(PathBuf::from("rex://dev-box/home/dev/src/olo")),
            location_bytes: None,
            size: (720, 480),
            view: ViewMode::Columns,
            sort: (SortKey::Name, true),
            own_sort: false,
            selected: Vec::new(),
            selected_bytes: Vec::new(),
        };
        let json = serde_json::to_string(&saved).unwrap();
        let decoded: SavedFolder = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, saved);
        assert_eq!(decoded.root_path(), PathBuf::from("rex://dev-box/home/dev"));
        assert_eq!(decoded.location_path(), Some(PathBuf::from("rex://dev-box/home/dev/src/olo")));

        // Non-UTF-8 Unix root, deepest column location, and selection all round-trip losslessly.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let raw_root = b"/var/tmp/root-\xfe".to_vec();
            let raw_loc = b"/var/tmp/root-\xfe/dir-\xff/sub".to_vec();
            let raw_sel = b"/var/tmp/root-\xfe/dir-\xff/sub/file.txt".to_vec();
            let non_utf8_root = PathBuf::from(std::ffi::OsString::from_vec(raw_root.clone()));
            let non_utf8_loc = PathBuf::from(std::ffi::OsString::from_vec(raw_loc.clone()));
            let non_utf8_sel = PathBuf::from(std::ffi::OsString::from_vec(raw_sel.clone()));
            let (path, path_bytes) = super::encode_saved_path(&non_utf8_root);
            let saved_raw = SavedFolder {
                path,
                path_bytes,
                location: None,
                location_bytes: Some(raw_loc),
                size: (720, 480),
                view: ViewMode::Columns,
                sort: (SortKey::Name, true),
                own_sort: false,
                selected: Vec::new(),
                selected_bytes: vec![raw_sel],
            };
            let json_raw = serde_json::to_string(&saved_raw).unwrap();
            let decoded_raw: SavedFolder = serde_json::from_str(&json_raw).unwrap();
            assert_eq!(decoded_raw.root_path(), non_utf8_root);
            assert_eq!(decoded_raw.location_path(), Some(non_utf8_loc));
            assert_eq!(decoded_raw.selected_paths(), vec![non_utf8_sel]);
        }

        // Legacy saved state without `location` / `*_bytes` deserializes cleanly.
        let legacy = r#"{"path":"/home/dev","size":[560,380],"view":"Columns","sort":["Name",true],"own_sort":false,"selected":["/home/dev/src"]}"#;
        let parsed: SavedFolder = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.root_path(), PathBuf::from("/home/dev"));
        assert_eq!(parsed.location, None);
        assert_eq!(parsed.location_path(), None);
        assert_eq!(parsed.selected_paths(), vec![PathBuf::from("/home/dev/src")]);
    }
}
