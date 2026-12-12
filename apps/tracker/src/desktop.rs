//! The desktop: a clear background layer showing volumes, Home, the
//! contents of ~/Desktop and the Trash, laid out as on BeOS (volumes down
//! the right-hand side next to the Deskbar, Trash in the bottom-right
//! corner).

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use olo_kit::{
    Bounds, Cx, DragAction, DropAccept, DropOffer, Dropped, Element, FocusHandle, InteractiveElement as _, IntoElement as _, KeyDownEvent, Keystroke, LayerKeyboard, LayerShellLayer, Menu, Messenger,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Styled as _, View, WindowOptions, div, menu, metrics as m, point, px, size, style, theme,
    widgets::{TextFieldEvent, open_alert},
};
use olo_kit_base::list::SelectionBand;
use olo_protocol::deskbar::Spot;

use crate::{
    FolderAsk, JobKind, ToHub, WinInfo,
    folder::mods,
    fs::{self, Entry},
    items::{self, DropTarget, ICON_CELL, ItemLayout, Look, Rename, Spring},
    launchers, to_hub, undo, watch,
};

/// Room left for the Deskbar in its corner (its width).
const DESKBAR_WIDTH: f32 = 172.0;
/// Room left for the Deskbar as a row along the top or bottom (its height).
const DESKBAR_ROW: f32 = olo_kit::metrics::DESKBAR_ROW_HEIGHT;

/// Where Deskbar is (app_server's settings, updated through [`set_deskbar_spot`]):
/// the icons keep out of its room.
static DESKBAR: std::sync::Mutex<Spot> = std::sync::Mutex::new(Spot::TopRight);

/// Records where Deskbar is now; returns `true` when it moved so the open
/// desktop window can redraw.
pub fn set_deskbar_spot(spot: Spot) -> bool {
    let mut at = DESKBAR.lock().unwrap_or_else(|e| e.into_inner());
    if *at == spot {
        return false;
    }
    *at = spot;
    true
}

/// Older servers report no free area. Allow for Deskbar's row here
/// only in that case.
fn free_part(screen: Bounds<Pixels>, free: Option<Bounds<Pixels>>, spot: Spot) -> Bounds<Pixels> {
    if let Some(free) = free.map(|f| f.intersect(&screen)).filter(|f| !f.is_empty()) {
        return free;
    }
    let mut r = screen;
    match spot {
        Spot::Top => {
            r.origin.y += px(DESKBAR_ROW);
            r.size.height -= px(DESKBAR_ROW);
        }
        Spot::Bottom => r.size.height -= px(DESKBAR_ROW),
        _ => {}
    }
    r
}

/// Trash sits at the bottom right unless Deskbar takes that corner.
fn trash_cell(free: Bounds<Pixels>, spot: Spot) -> Bounds<Pixels> {
    let cell = size(px(ICON_CELL.0), px(ICON_CELL.1));
    let right = match spot {
        Spot::BottomRight => free.right() - px(DESKBAR_WIDTH),
        _ => free.right(),
    };
    let x = (right - px(EDGE) - cell.width).max(free.left());
    let y = (free.bottom() - px(EDGE) - cell.height).max(free.top());
    Bounds { origin: point(x, y), size: cell }
}

/// Keep the grid beside Deskbar's column, even when a panel moves
/// the column away from the screen edge.
fn room(free: Bounds<Pixels>, spot: Spot) -> Bounds<Pixels> {
    let w = px(DESKBAR_WIDTH).min((free.size.width - px(ICON_CELL.0 + 2.0 * EDGE)).max(px(0.0)));
    let mut r = free;
    match spot {
        Spot::TopRight | Spot::BottomRight => r.size.width -= w,
        Spot::TopLeft | Spot::BottomLeft => {
            r.origin.x += w;
            r.size.width -= w;
        }
        Spot::Top | Spot::Bottom => {}
    }
    r
}
/// From the screen edge to the first column of icons.
const EDGE: f32 = m::SPACING;
const DRAG_SLOP: f32 = 3.0;

/// Which of the items laid out in `hits` (in the order they're drawn) is
/// under `p`: the last, drawn over the others (where the grid goes round
/// between its cells, an icon can be over another; the first under the
/// pointer opened the one under the one seen: review, 2026-11-28).
fn top_hit(hits: impl DoubleEndedIterator<Item = Bounds<Pixels>> + ExactSizeIterator, p: Point<Pixels>) -> Option<usize> {
    let n = hits.len();
    // (Counted from the end: the index from the start.)
    hits.rev().position(|b| b.contains(&p)).map(|k| n - 1 - k)
}

/// The `k`th cell of the desktop's grid on `screen`: columns downward
/// from the top right, beside the Deskbar, wrapping leftward, each as
/// tall as the screen (the Trash is in a column of its own, under the
/// Deskbar: keeping its row free in every column put a 720 × 450
/// screen's fourth row out of use, and an icon a column past the left
/// edge with it: review, 2026-11-28). Past the last whole column the
/// grid goes round again between its cells, half a cell across and down,
/// so an icon is never put where nothing could reach it (there's no
/// scrolling the desktop).
fn grid_slot(k: usize, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    let fit = |room: f32, step: f32| ((room / step).floor() as usize).max(1);
    let (rows, cols) = (fit(f32::from(screen.size.height) - 2.0 * EDGE, ICON_CELL.1), fit(f32::from(screen.size.width) - 2.0 * EDGE, ICON_CELL.0));
    let (k, rows, half) = if k < rows * cols {
        (k, rows, (0.0, 0.0))
    } else {
        // (One fewer each way, so a cell between stays on the screen; none
        // fewer where there's only one.)
        let (r, c) = ((rows - 1).max(1), (cols - 1).max(1));
        ((k - rows * cols) % (r * c), r, (if cols > 1 { 0.5 } else { 0.0 }, if rows > 1 { 0.5 } else { 0.0 }))
    };
    let (col, row) = (k / rows, k % rows);
    let right = screen.right() - px(EDGE + (col as f32 + half.0) * ICON_CELL.0);
    Bounds { origin: point((right - px(ICON_CELL.0)).max(screen.left()), screen.top() + px(EDGE + (row as f32 + half.1) * ICON_CELL.1)), size: size(px(ICON_CELL.0), px(ICON_CELL.1)) }
}

/// Icons being moved, by [`place_key`], and where each cell was.
type Dragged = Vec<(String, Point<Pixels>)>;

struct Item {
    entry: Entry,
    label: String,
    icon: String,
}

/// What the desktop is told: by the app, by itself later.
pub enum DesktopMsg {
    /// Changes seen on disk.
    Changed(Arc<Vec<watch::Change>>),
    Reload,
    Select(Vec<PathBuf>),
    /// An Empty Trash chosen here left something: said over the desktop.
    Leftovers(crate::ops::Leftovers),
    /// `from` is `to` now: its icon's place goes with it.
    Renamed(Vec<(PathBuf, PathBuf)>),
    /// Icons back where they were (Undo, Redo).
    PutPlaces(Placed),
    /// Something it shows that isn't its own changed (a backup's marks).
    Refresh,
    /// Launchers read on a worker, by path (None: gone).
    Launchers(Vec<(PathBuf, Option<Entry>)>),
    /// A drag out of it is over.
    DragOver,
}

pub struct Desktop {
    /// The app's number for this window.
    id: u64,
    items: Vec<Item>,
    /// The Trash, pinned to the bottom-right corner.
    trash: Item,
    selected: BTreeSet<usize>,
    /// Selected paths temporarily missing from the grid during a launcher read.
    waiting: BTreeSet<PathBuf>,
    /// A band: where it began, what was selected, where it reaches now.
    band: Option<(Point<Pixels>, SelectionBand, Point<Pixels>)>,
    /// A ~/Desktop item whose name is being edited in place.
    editing: Option<Rename>,
    focus_after_edit: bool,
    /// Where icons were put by hand (the rest fill the grid around them).
    places: Places,
    /// The screen, as last laid out.
    screen: Bounds<Pixels>,
    /// A drag of icons started here: where the button went down, and
    /// where they were then (to put them where they are dropped).
    dragging: Option<(Point<Pixels>, Dragged)>,
    press: Option<Press>,
    /// The items as last laid out, and what each was laid out from (a
    /// name's lines are measured: laid out again only when its cell,
    /// name, selection or the scale changes).
    layouts: RefCell<Vec<ItemLayout>>,
    laid: Vec<u64>,
    spring: Spring,
    /// The item what's dragged over the desktop would be dropped on
    /// (a folder, the Trash), if it would be taken there.
    drop_on: Option<usize>,
    focus: FocusHandle,
    /// What the app was last told of it.
    told: Option<WinInfo>,
    /// This desktop, for its workers to answer.
    me: Messenger<DesktopMsg>,
    /// Its `.desktop` files as a worker last read them, by path (a
    /// launcher's name, icon and program): what a listing shows while the
    /// file is as it was then. The desktop's own listing, made on its
    /// thread, reads none (`fs::list_quick`).
    launchers: HashMap<PathBuf, Entry>,
    /// Those a worker is reading now.
    reading: BTreeSet<PathBuf>,
}

struct Press {
    at: Point<Pixels>,
    button: MouseButton,
    item: Option<usize>,
    was_selected: bool,
    ctrl: bool,
    shift: bool,
    dragging: bool,
    /// The second press of a double click: it opens at its release,
    /// unless dragged.
    opens: bool,
}

/// Icons placed by hand, by [`place_key`], as the top-left of each one's
/// cell from the screen's top-right corner (where the grid starts, so
/// they keep their place beside the Deskbar when the screen size
/// changes). Kept in `~/.config/olo/desktop.json`, which agents can read
/// too.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Places {
    #[serde(default)]
    icons: BTreeMap<String, [f32; 2]>,
}

fn places_path() -> PathBuf {
    olo_kit::config_dir().join("desktop.json")
}

impl Places {
    /// One cell per desktop item, with Trash last. Use the saved positions
    /// whenever the display has room for them.
    fn cells<'a>(&self, screen: Bounds<Pixels>, free: Option<Bounds<Pixels>>, spot: Spot, paths: impl Iterator<Item = &'a Path>) -> Vec<Bounds<Pixels>> {
        let free = free_part(screen, free, spot);
        let room = room(free, spot);
        let cell = size(px(ICON_CELL.0), px(ICON_CELL.1));
        let placed = |path: &Path| {
            if self.icons.is_empty() {
                return None;
            }
            let p = self.icons.get(&place_key(path))?;
            let x = (screen.right() - px(p[0])).clamp(screen.left(), (screen.right() - cell.width).max(screen.left()));
            let y = (screen.top() + px(p[1])).clamp(screen.top(), (screen.bottom() - cell.height).max(screen.top()));
            let bounds = Bounds { origin: point(x, y), size: cell };
            // Clamping each icon to a panel's edge piles them on top
            // of one another. Let the grid find a temporary slot for
            // each one the panel or the shifted column now covers.
            let left = if free.left() > screen.left() { room.left() } else { free.left() };
            let right = if free.right() < screen.right() { room.right() } else { free.right() };
            (x >= left && bounds.right() <= right && y >= free.top() && bounds.bottom() <= free.bottom()).then_some(bounds)
        };
        let mut cells: Vec<Option<Bounds<Pixels>>> = paths.map(placed).collect();
        let (trash, icons) = cells.split_last_mut().expect("the desktop always includes Trash");
        let corner = trash.get_or_insert_with(|| trash_cell(free, spot));
        if free != screen {
            for icon in icons.iter_mut() {
                if icon.is_some_and(|cell| cell.intersects(corner)) {
                    *icon = None;
                }
            }
        }
        // (What the grid goes round: the icons placed by hand and the
        // Trash, not the grid's own, which past the last column that
        // shows are stacked over the first round.)
        let fixed: Vec<_> = icons.iter().flatten().copied().chain([*corner]).collect();
        let shrink = |b: Bounds<Pixels>| Bounds { origin: point(b.left() + px(4.0), b.top() + px(4.0)), size: size(b.size.width - px(8.0), b.size.height - px(8.0)) };
        let mut k = 0;
        for slot in icons {
            if slot.is_some() {
                continue;
            }
            // The next grid slot no placed icon covers (a few thousand
            // slots at most).
            while k < 4096 && fixed.iter().any(|c| shrink(*c).intersects(&grid_slot(k, room))) {
                k += 1;
            }
            *slot = Some(grid_slot(k, room));
            k += 1;
        }
        cells.into_iter().map(|c| c.unwrap_or_default()).collect()
    }

    fn load() -> Places {
        olo_kit::store::load(&places_path()).unwrap_or_default()
    }

    /// Written on a worker (nothing waits for the disk).
    fn save(&self) {
        olo_kit::store::save(places_path(), self);
    }
}

/// Icons whose places changed: each one's key, and its place before and
/// after (None: on the grid).
pub type Placed = Vec<(String, Option<[f32; 2]>, Option<[f32; 2]>)>;

/// What a desktop icon's place is kept under: a ~/Desktop item's name,
/// else its path (Home, volumes), or "Trash".
fn place_key(path: &Path) -> String {
    // (Both found once: this is asked for each icon whenever the desktop
    // says what it shows, as a band is drawn at every move.)
    static DIRS: std::sync::OnceLock<(PathBuf, PathBuf)> = std::sync::OnceLock::new();
    let (trash, desktop) = DIRS.get_or_init(|| (fs::trash_files(), desktop_dir()));
    if path == trash {
        return "Trash".into();
    }
    match path.strip_prefix(desktop) {
        Ok(name) if !name.as_os_str().is_empty() => name.to_string_lossy().into_owned(),
        _ => path.to_string_lossy().into_owned(),
    }
}

/// The desktop's surface: a layer behind every window, over the whole
/// screen, taking the keyboard when clicked.
pub fn options() -> WindowOptions {
    WindowOptions::new("Desktop", 1.0, 1.0)
        .layer("desktop", LayerShellLayer::Background, (true, true, true, true))
        .layer_options(|l| {
            l.exclusive_zone = -1;
            l.keyboard = LayerKeyboard::OnDemand;
        })
        .no_panel()
}

/// The folders the desktop shows: ~/Desktop, and the Trash (for its icon).
pub fn watched() -> [PathBuf; 2] {
    [desktop_dir(), fs::trash_files()]
}

fn desktop_dir() -> PathBuf {
    fs::home().join("Desktop")
}

fn pressed(k: &Keystroke, command: &str) -> bool {
    olo_kit_base::keys::shortcut(command).is_some_and(|s| olo_kit::keys::pressed(&s, k))
}

// A reload can hide a changed launcher before either the watch or the
// worker supplies its new label. Keep its path until it has an index again.
fn desktop_selection<'a>(visible: impl Iterator<Item = &'a PathBuf>, selected: &[PathBuf], reading: &BTreeSet<PathBuf>, waiting: &mut BTreeSet<PathBuf>) -> BTreeSet<usize> {
    waiting.extend(selected.iter().filter(|p| reading.contains(*p)).cloned());
    let mut indices = BTreeSet::new();
    for (i, path) in visible.enumerate() {
        if waiting.remove(path) || selected.contains(path) {
            indices.insert(i);
        }
    }
    indices
}

impl Desktop {
    pub fn new(id: u64, selected: Vec<PathBuf>, cx: &mut Cx<Self>) -> Self {
        // Made up front so it can be watched from the start.
        let _ = std::fs::create_dir_all(desktop_dir());
        let mut d = Desktop {
            id,
            items: Vec::new(),
            trash: trash_item(),
            selected: BTreeSet::new(),
            waiting: BTreeSet::new(),
            band: None,
            editing: None,
            focus_after_edit: false,
            places: Places::load(),
            screen: Bounds::default(),
            dragging: None,
            press: None,
            layouts: RefCell::default(),
            laid: Vec::new(),
            spring: Spring::default(),
            drop_on: None,
            focus: FocusHandle::new(),
            told: None,
            me: cx.messenger(),
            launchers: HashMap::new(),
            reading: BTreeSet::new(),
        };
        d.reload();
        d.select_paths(&selected);
        d
    }

    pub fn reload(&mut self) {
        let selected = self.selected_paths();
        let mut items = Vec::new();
        for (label, path, icon) in fs::volumes() {
            if let Some(entry) = fs::entry(&path) {
                items.push(Item { entry, label, icon: icon.into() });
            }
        }
        if let Some(entry) = fs::entry(&fs::home()) {
            items.push(Item { entry, label: "Home".into(), icon: "home".into() });
        }
        if let Ok(list) = fs::list_quick(&desktop_dir(), false) {
            let mut unread = Vec::new();
            let present: std::collections::HashSet<_> = list.iter().map(|e| &e.path).collect();
            self.launchers.retain(|p, _| present.contains(p));
            self.waiting.retain(|p| present.contains(p));
            for entry in list {
                let Some(entry) = self.as_read(entry, &mut unread) else { continue };
                let icon = items::icon_of(&entry).to_owned();
                items.push(Item { label: entry.label().to_owned(), entry, icon });
            }
            self.read_launchers(unread);
        }
        // What Open With offers for the kinds here, worked out off the
        // UI thread so a menu finds it at once.
        let kinds: std::collections::BTreeSet<String> = items.iter().map(|it| olo_xdg::open::kind_of(&it.entry.name, it.entry.is_dir)).collect();
        std::thread::spawn(move || olo_xdg::open::warm(kinds));
        self.items = items;
        self.trash = trash_item();
        self.restore_selection(&selected);
    }

    /// `listed` as the desktop shows it. A `.desktop` file is shown as a
    /// worker last read it. Wait for a fresh read if it changed so the
    /// old command cannot lend its name or icon to a new one.
    fn as_read(&self, listed: Entry, unread: &mut Vec<PathBuf>) -> Option<Entry> {
        if listed.is_dir || listed.broken || !launchers::may_be(&listed.path) {
            return Some(listed);
        }
        let read = self.launchers.get(&listed.path);
        if !read.is_some_and(|r| (r.modified, r.size, r.is_link) == (listed.modified, listed.size, listed.is_link)) {
            unread.push(listed.path);
            return None;
        }
        read.cloned()
    }

    /// Reads the launchers at `paths` on a worker, which tells the desktop
    /// (`DesktopMsg::Launchers`).
    fn read_launchers(&mut self, paths: Vec<PathBuf>) {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| self.reading.insert(p.clone())).collect();
        if paths.is_empty() {
            return;
        }
        let me = self.me.clone();
        std::thread::spawn(move || {
            let read = fs::worker_reader();
            me.send(DesktopMsg::Launchers(
                paths
                    .into_iter()
                    .map(|p| {
                        let entry = read(&p);
                        (p, entry)
                    })
                    .collect(),
            ));
        });
    }

    /// Launchers a worker read: kept, and the desktop listed again when
    /// one differs from what it shows (or wasn't shown yet). Returns
    /// whether it was.
    fn launchers_read(&mut self, read: Vec<(PathBuf, Option<Entry>)>) -> bool {
        let mut differs = false;
        let shown: std::collections::HashMap<_, _> = self.items.iter().map(|it| (&it.entry.path, &it.entry)).collect();
        for (path, entry) in read {
            self.reading.remove(&path);
            let shown = shown.get(&path);
            match entry {
                Some(e) => {
                    differs |= shown.is_none_or(|s| s.launcher != e.launcher);
                    self.launchers.insert(path, e);
                }
                // (Gone: the watch says so.)
                None => {
                    self.waiting.remove(&path);
                    self.launchers.remove(&path);
                }
            }
        }
        if differs {
            self.reload();
        }
        differs
    }

    /// Splice in changes seen on disk: ~/Desktop items that came or went,
    /// the Trash filling or emptying, volumes (un)mounted. Returns whether
    /// anything shown changed.
    pub fn apply(&mut self, changes: &[watch::Change]) -> bool {
        let (desk, trash) = (desktop_dir(), fs::trash_files());
        let mut changed = false;
        let selected: Vec<PathBuf> = self.selected_paths();
        for c in changes {
            match c {
                watch::Change::Mounts => {
                    self.reload();
                    return true;
                }
                watch::Change::Rescan(d) if *d == desk => {
                    self.reload();
                    return true;
                }
                watch::Change::Rescan(d) | watch::Change::Item { dir: d, .. } if *d == trash => {
                    let t = trash_item();
                    if t.icon != self.trash.icon {
                        self.trash = t;
                        changed = true;
                    }
                }
                watch::Change::Item { dir, path, entry } if *dir == desk => {
                    // (Read on the watch's thread, a launcher's file too:
                    // what a listing shows of it from now.)
                    match entry {
                        Some(e) if launchers::may_be(path) => {
                            self.launchers.insert(path.clone(), e.clone());
                        }
                        _ => {
                            self.launchers.remove(path);
                        }
                    }
                    if entry.is_none() {
                        self.waiting.remove(path);
                    }
                    let at = self.items.iter().position(|it| it.entry.path == *path);
                    match (at, entry) {
                        (Some(i), Some(e)) => {
                            // (An edited launcher name comes from its
                            // file, so the label is read again.)
                            self.items[i].icon = items::icon_of(e).to_owned();
                            self.items[i].label = e.label().to_owned();
                            self.items[i].entry = e.clone();
                        }
                        (None, Some(e)) if !e.name.starts_with('.') => {
                            let icon = items::icon_of(e).to_owned();
                            self.items.push(Item { label: e.label().to_owned(), entry: e.clone(), icon });
                        }
                        (Some(i), None) => {
                            self.items.remove(i);
                        }
                        _ => continue,
                    }
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            self.restore_selection(&selected);
        }
        changed
    }

    /// Items by index; the Trash comes last.
    fn item(&self, i: usize) -> Option<&Item> {
        if i == self.items.len() { Some(&self.trash) } else { self.items.get(i) }
    }

    /// Item `i`, as last laid out (its label left out while its name is
    /// edited).
    fn paint_icon(&self, g: &mut olo_kit::Painter, i: usize, label: bool) {
        let layouts = self.layouts.borrow();
        let (Some(it), Some(l)) = (self.item(i), layouts.get(i)) else { return };
        let p = theme::palette();
        let small = items::small(g, &it.entry);
        items::paint_item(g, l, &it.icon, small.as_ref(), self.selected.contains(&i) || self.drop_on == Some(i), true, label, it.entry.faded(), &p);
        if crate::backups::backed_up(&it.entry.path) {
            items::paint_mark(g, l.icon, &l.name, &p);
        }
    }

    pub fn select_paths(&mut self, paths: &[PathBuf]) {
        self.waiting.clear();
        self.restore_selection(paths);
    }

    fn restore_selection(&mut self, paths: &[PathBuf]) {
        let visible = self.items.iter().chain([&self.trash]).map(|it| &it.entry.path);
        self.selected = desktop_selection(visible, paths, &self.reading, &mut self.waiting);
    }

    /// Select `p` and start editing its name in place.
    pub fn edit_name(&mut self, p: &Path, cx: &mut Cx<Self>) {
        if let Some(i) = self.items.iter().position(|it| it.entry.path == p) {
            self.waiting.clear();
            self.selected = BTreeSet::from([i]);
            let e = &self.items[i].entry;
            let shown = e.launcher.as_ref().and_then(|l| l.application_name());
            let rename = Rename::new(p.to_owned(), e.is_link, shown, cx);
            cx.subscribe(&rename.field, |d: &mut Desktop, e: &TextFieldEvent, cx| {
                if matches!(e, TextFieldEvent::Entered) {
                    d.end_rename(true, cx);
                } else {
                    cx.invalidate();
                }
            });
            self.editing = Some(rename);
            cx.invalidate();
        }
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_entries().into_iter().map(|e| e.path).collect()
    }

    pub fn selected_entries(&self) -> Vec<Entry> {
        self.selected.iter().filter_map(|&i| self.item(i)).map(|it| it.entry.clone()).collect()
    }

    /// Selected items that are files or folders on the Desktop (not
    /// volumes, Home or the Trash, which can't be moved to the Trash).
    pub fn movable(&self) -> Vec<PathBuf> {
        let dir = desktop_dir();
        self.selected_paths().into_iter().filter(|p| p.parent() == Some(dir.as_path())).collect()
    }

    /// Put the icons that were dragged from here where they were dropped
    /// (`at`, the pointer); where each was and is now (Edit ▸ Undo).
    pub fn place_dragged(&mut self, at: Point<Pixels>) -> Placed {
        let Some((from, icons)) = self.dragging.take() else { return Vec::new() };
        let screen = self.screen;
        let mut moved = Vec::new();
        for (key, was) in icons {
            let to = point(was.x + (at.x - from.x), was.y + (at.y - from.y));
            let to = [f32::from(screen.right() - to.x), f32::from(to.y - screen.top())];
            let before = self.places.icons.insert(key.clone(), to);
            moved.push((key, before, Some(to)));
        }
        self.places.save();
        moved
    }

    /// Each icon of `moved` back where it was before it (Undo; Redo gives
    /// them the other way round): placed, or on the grid.
    pub fn put_places(&mut self, moved: &Placed) {
        for (key, before, _) in moved {
            match before {
                Some(at) => self.places.icons.insert(key.clone(), *at),
                None => self.places.icons.remove(key),
            };
        }
        self.places.save();
    }

    /// Put the things just dropped here from elsewhere (now in ~/Desktop,
    /// as `names`) where they were dropped, side by side.
    pub fn place_new(&mut self, names: &[String], at: Point<Pixels>) {
        let screen = self.screen;
        for (k, name) in names.iter().enumerate() {
            let min = point(at.x - px(ICON_CELL.0 / 2.0) + px(k as f32 * ICON_CELL.0), at.y - px(ICON_CELL.1 / 2.0));
            self.places.icons.insert(name.clone(), [f32::from(screen.right() - min.x), f32::from(min.y - screen.top())]);
        }
        self.places.save();
    }

    /// `from` is now `to`: its place goes with it.
    pub fn renamed(&mut self, from: &Path, to: &Path) {
        if let Some(at) = self.places.icons.remove(&place_key(from)) {
            self.places.icons.insert(place_key(to), at);
            self.places.save();
        }
    }

    /// BeOS's Clean Up: every icon back on the grid; where each was.
    pub fn clean_up(&mut self) -> Placed {
        let moved = std::mem::take(&mut self.places.icons).into_iter().map(|(k, at)| (k, Some(at), None)).collect();
        self.places.save();
        moved
    }

    /// Opens `e`: a folder's window, a file by what opens its kind.
    fn open(&self, e: &Entry) {
        if e.is_dir {
            to_hub(FolderAsk::Open { path: e.path.clone(), from: None });
        } else {
            fs::open(e);
        }
    }

    fn error(&self, message: String, cx: &mut Cx<Self>) {
        let _ = open_alert(cx, "Tracker", "about", &message, &["OK"], |_, _| {});
    }

    fn end_rename(&mut self, commit: bool, cx: &mut Cx<Self>) {
        let Some(r) = self.editing.take() else { return };
        if commit {
            let name = r.text(cx);
            to_hub(FolderAsk::Rename { win: None, path: r.path, name });
        }
        self.focus_after_edit = true;
        cx.invalidate();
    }

    /// The desktop's commands (its menus' and its keys').
    pub fn command(&mut self, cmd: &str, cx: &mut Cx<Self>) {
        // One of a launcher's actions (a web app's page), from its menu.
        if let Some(action) = cmd.strip_prefix(launchers::ACTION) {
            if let [one] = self.selected_entries().as_slice() {
                launchers::run_action(&one.path, action);
            }
            return;
        }
        match cmd {
            "clean-up" => {
                let moved = self.clean_up();
                to_hub(ToHub::Done(olo_kit::words::tr("Clean Up").into(), undo::Change::Placed(moved)));
            }
            // (Files together, so links that can't be opened are said once.)
            "open" => {
                let (folders, files): (Vec<Entry>, Vec<Entry>) = self.selected_entries().into_iter().partition(|e| e.is_dir && !e.is_link);
                for e in &folders {
                    self.open(e);
                }
                fs::open_files(&files, None);
            }
            "new-window" => {
                if let Some(app) = self.selected_entries().first().and_then(fs::running_app) {
                    fs::new_window(app);
                }
            }
            "group-windows" => fs::toggle_grouping(self.selected_entries().first()),
            "trash" => {
                // Only items that live in ~/Desktop can go to the Trash.
                let dir = desktop_dir();
                self.selected.retain(|&i| self.items.get(i).is_some_and(|it| it.entry.path.parent() == Some(dir.as_path())));
                let paths = self.movable();
                if !paths.is_empty() {
                    to_hub(FolderAsk::Job { kind: JobKind::Trash, sources: paths, dest: None, origin: Some(self.id) });
                }
            }
            "rename" => {
                if let [p] = self.movable().as_slice() {
                    let p = p.clone();
                    self.edit_name(&p, cx);
                }
            }
            c if olo_kit::open_with::is_command(c) => crate::open_with(c, &self.selected_entries()),
            c if crate::folder::play_on(c, &self.selected_entries()) => {}
            "new-folder" => {
                let dir = desktop_dir();
                let _ = std::fs::create_dir_all(&dir);
                match fs::new_folder(&dir) {
                    Ok(p) => {
                        to_hub(ToHub::Done(olo_kit::words::tr("New Folder").into(), undo::Change::Made(vec![p.clone()])));
                        self.reload();
                        self.edit_name(&p, cx);
                    }
                    Err(e) => self.error(olo_kit::tr!("Couldn't create a folder: {}", e), cx),
                }
            }
            "empty-trash" => crate::confirm_empty_trash(cx, self.id),
            "undo" => to_hub(FolderAsk::UndoRedo(false, Some(self.id))),
            "redo" => to_hub(FolderAsk::UndoRedo(true, Some(self.id))),
            "terminal" => fs::open_in_terminal(&desktop_dir()),
            "rex" => fs::open_in_rex(&desktop_dir()),
            // From the desktop: a window on Home.
            "new" => to_hub(FolderAsk::NewWindow(fs::home(), None)),
            "backgrounds" => {
                let _ = olo_xdg::spawn_detached("olo-preferences backgrounds");
            }
            "info" => to_hub(FolderAsk::GetInfo(self.selected_entries())),
            "older-versions" => {
                if let Some(e) = self.selected_entries().first() {
                    crate::backups::older_versions(&e.path);
                }
            }
            _ => {}
        }
        cx.invalidate();
    }

    fn menu(&self, hit: Option<usize>) -> Menu {
        match hit {
            Some(i) if i == self.items.len() => Menu::new("").item("Open", "open").key("o").item("Empty Trash", "empty-trash").enabled(!fs::trash_is_empty()),
            Some(i) => {
                let mut m = launchers::action_items(Menu::new("").item("Open", "open").key("o"), &self.selected_entries());
                // A running app of ours can open another window.
                if self.selected.len() <= 1 && self.item(i).and_then(|it| fs::running_app(&it.entry)).is_some() {
                    m = m.item("New Window", "new-window");
                }
                if self.selected.len() <= 1 {
                    m = fs::grouping_item(m, self.item(i).map(|it| &it.entry));
                }
                if let Some(open_with) = crate::folder::open_with_menu(&self.selected_entries()) {
                    m = m.submenu(open_with);
                }
                if let Some(play) = crate::folder::play_on_menu(&self.selected_entries()) {
                    m = m.submenu(play);
                }
                m = m.item("Get Info", "info").key("i");
                if crate::backups::on() {
                    let file = self.selected.len() <= 1 && self.item(i).is_some_and(|it| !it.entry.is_dir);
                    m = m.item("Older Versions…", "older-versions").enabled(file);
                }
                m.separator().item("Move to Trash", "trash").key("t").enabled(!self.movable().is_empty())
            }
            None => Menu::new("")
                .item("New Window", "new")
                .item("New Folder", "new-folder")
                .item("Open in Terminal", "terminal")
                .item("Open in Olo Rex Client", "rex")
                .separator()
                .item("Clean Up", "clean-up")
                .enabled(!self.places.icons.is_empty())
                .separator()
                .item("Change Background…", "backgrounds"),
        }
    }

    // ---- input -------------------------------------------------------------

    fn hit(&self, p: Point<Pixels>) -> Option<usize> {
        top_hit(self.layouts.borrow().iter().map(|l| l.hit()), p)
    }

    fn press(&mut self, e: &MouseDownEvent, cx: &mut Cx<Self>) {
        if self.editing.is_some() {
            self.end_rename(true, cx);
        }
        self.focus.focus(cx);
        let pos = e.position;
        let hit = self.hit(pos);
        let (ctrl, shift) = (e.modifiers.control || e.modifiers.platform, e.modifiers.shift);
        // (A double click opens at its release, where it wasn't
        // dragged: a press that moves is a drag, the second of two quick
        // ones too. See `FolderWin::icon_press`.)
        let opens = e.button == MouseButton::Left && e.click_count >= 2 && hit.is_some();
        let was_selected = hit.is_some_and(|i| self.selected.contains(&i));
        match hit {
            // Kept for the menu, or a drag, if it's one of them; ⌘ or ⇧
            // adds it (icons placed anywhere have no order for a range).
            Some(i) if !was_selected => {
                if !(ctrl || shift) {
                    self.waiting.clear();
                    self.selected.clear();
                }
                self.selected.insert(i);
            }
            Some(_) => {}
            None => {
                // A band: with ⇧ adding to what's selected, with ⌘ flipping
                // what it covers.
                if e.button == MouseButton::Left {
                    let base = if ctrl || shift { self.selected.clone() } else { BTreeSet::new() };
                    self.band = Some((pos, SelectionBand { base, flip: ctrl }, pos));
                }
                if !(ctrl || shift) {
                    self.waiting.clear();
                    self.selected.clear();
                }
            }
        }
        let _ = mods;
        self.press = Some(Press { at: pos, button: e.button, item: hit, was_selected, ctrl, shift, dragging: false, opens });
        cx.invalidate();
    }

    fn moved(&mut self, e: &MouseMoveEvent, cx: &mut Cx<Self>) {
        let Some(press) = &mut self.press else { return };
        if e.pressed_button.is_none() {
            return;
        }
        let moved = (e.position - press.at).magnitude() >= DRAG_SLOP as f64;
        match press.item {
            Some(i) if moved && !press.dragging => {
                press.dragging = true;
                let (at, ask) = (press.at, press.button == MouseButton::Right);
                // Every icon can be moved about the desktop.
                let layouts = self.layouts.borrow();
                let icons = self
                    .selected
                    .iter()
                    .filter_map(|&j| Some((place_key(&self.item(j)?.entry.path), layouts.get(j)?.icon.origin - point(px((ICON_CELL.0 - items::ICON) / 2.0), px(m::TIGHT)))))
                    .collect();
                let icon = layouts.get(i).map(|l| l.icon).unwrap_or_default();
                drop(layouts);
                self.dragging = Some((at, icons));
                // Everything but the Trash can go elsewhere.
                let paths: Vec<PathBuf> = self.selected.iter().filter(|&&j| j < self.items.len()).map(|&j| self.items[j].entry.path.clone()).collect();
                let Some(it) = self.item(i) else { return };
                let d = items::Drag {
                    paths,
                    icon: it.icon.clone(),
                    size: f32::from(icon.size.width),
                    hotspot: point((at.x - icon.left()).clamp(px(0.0), icon.size.width), (at.y - icon.top()).clamp(px(0.0), icon.size.height)),
                    ask,
                    name: it.label.clone(),
                };
                items::start(cx, self.id, d, || DesktopMsg::DragOver);
                cx.invalidate();
            }
            None if press.button == MouseButton::Left => {
                if let Some((start, base, now)) = &mut self.band {
                    *now = e.position;
                    let r = Bounds::from_corners(point(start.x.min(e.position.x), start.y.min(e.position.y)), point(start.x.max(e.position.x), start.y.max(e.position.y)));
                    let covered: Vec<usize> = self.layouts.borrow().iter().enumerate().filter(|(_, l)| l.hit().intersects(&r)).map(|(i, _)| i).collect();
                    self.selected = base.over(covered);
                }
                cx.invalidate();
            }
            _ => {}
        }
    }

    fn released(&mut self, e: &MouseUpEvent, cx: &mut Cx<Self>) {
        let Some(press) = self.press.take() else { return };
        self.band = None;
        if press.dragging {
            cx.invalidate();
            return;
        }
        if press.opens {
            if (e.position - press.at).magnitude() < DRAG_SLOP as f64
                && let Some(entry) = press.item.and_then(|i| self.item(i)).map(|it| it.entry.clone())
            {
                self.open(&entry);
            }
            cx.invalidate();
            return;
        }
        match (press.button, press.item) {
            (MouseButton::Left, Some(i)) if press.was_selected => {
                if !(press.ctrl || press.shift) {
                    self.waiting.clear();
                    self.selected = BTreeSet::from([i]);
                } else {
                    self.selected.remove(&i);
                }
            }
            (MouseButton::Right, hit) => {
                let me = cx.view_ref();
                menu::context_menu(cx, self.menu(hit), e.position, move |cmd, cx| {
                    let cmd = cmd.to_owned();
                    me.update(cx, move |d, cx| d.command(&cmd, cx));
                });
            }
            _ => {}
        }
        cx.invalidate();
    }

    /// Keys, when the desktop has the keyboard and no name is being
    /// edited: the menus' keys in the keyboard profile (⌘O opens, ⌘⌫
    /// trashes, ⌘I gets info, ⌘E edits a name, on a Mac), and Return, ⌘↓,
    /// Delete and F2 as well.
    fn key_down(&mut self, e: &KeyDownEvent, cx: &mut Cx<Self>) {
        let k = &e.keystroke;
        if self.editing.is_some() {
            if k.key == "escape" {
                self.end_rename(false, cx);
                cx.stop_propagation();
            }
            return;
        }
        let ctrl = k.modifiers.control;
        let plain = !ctrl && !k.modifiers.alt && !k.modifiers.shift;
        let cmd = if pressed(k, "open") || (plain && k.key == "enter") || (ctrl && k.key == "down") {
            "open"
        } else if pressed(k, "trash") || (plain && k.key == "delete") {
            "trash"
        } else if pressed(k, "info") {
            "info"
        } else if pressed(k, "rename") || (plain && k.key == "f2") {
            "rename"
        } else if pressed(k, "new") {
            "new"
        } else if pressed(k, "new-folder") {
            "new-folder"
        } else if pressed(k, "redo") {
            "redo"
        } else if pressed(k, "undo") {
            "undo"
        } else {
            return;
        };
        if cmd == "trash" && self.movable().is_empty() {
            return;
        }
        cx.stop_propagation();
        self.command(cmd, cx);
    }

    /// What the app knows of the desktop, told when it changes: its one
    /// selected item (Quick Look follows it), what an upgrade keeps.
    fn tell_app(&mut self, surface: Option<u32>) {
        let mut sel = self.selected_entries().into_iter();
        let info = WinInfo { path: desktop_dir(), surface, watched: watched().to_vec(), selected: sel.next().filter(|_| sel.next().is_none()), folder: None, find: false };
        if self.told.as_ref().is_none_or(|t| !t.same(&info)) {
            crate::publish(self.id, info.clone());
            self.told = Some(info);
        }
    }
}

impl View for Desktop {
    type Message = DesktopMsg;

    fn message(&mut self, message: DesktopMsg, cx: &mut Cx<Self>) {
        match message {
            DesktopMsg::Changed(changes) => {
                if !self.apply(&changes) {
                    return;
                }
            }
            DesktopMsg::Reload => self.reload(),
            DesktopMsg::Select(paths) => self.select_paths(&paths),
            DesktopMsg::Leftovers(left) => crate::say_leftovers(cx, left),
            DesktopMsg::Renamed(pairs) => {
                for (from, to) in &pairs {
                    self.renamed(from, to);
                }
            }
            DesktopMsg::PutPlaces(moved) => self.put_places(&moved),
            DesktopMsg::Refresh => {}
            DesktopMsg::Launchers(read) => {
                if !self.launchers_read(read) {
                    return;
                }
            }
            DesktopMsg::DragOver => {
                self.press = None;
                self.dragging = None;
            }
        }
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        Desktop::command(self, command, cx);
        true
    }

    /// The desktop stays.
    fn close_requested(&mut self, _: &mut Cx<Self>) -> bool {
        false
    }

    fn window_activated(&mut self, active: bool, cx: &mut Cx<Self>) {
        if !active && self.editing.is_some() {
            self.end_rename(true, cx);
        }
    }

    fn save_state(&mut self, _: &mut Cx<Self>) -> Option<String> {
        serde_json::to_string(&crate::SavedWindow::Desktop(self.selected_paths())).ok()
    }

    fn takes_drops(&self) -> bool {
        true
    }

    fn drop_over(&mut self, offer: Option<&DropOffer>, at: Point<Pixels>, cx: &mut Cx<Self>) -> Option<DropAccept> {
        let was = self.drop_on;
        let Some(o) = offer else {
            self.drop_on = None;
            self.spring.rest(None);
            if was.is_some() {
                cx.invalidate();
            }
            return None;
        };
        // Onto a folder or the Trash, or onto the desktop (into
        // ~/Desktop).
        let over = self.hit(at).and_then(|i| Some((i, &self.item(i)?.entry, self.selected.contains(&i))));
        let (mut accept, on) = items::item_drop(self.id, o, over, Some(&desktop_dir()));
        // Icons dragged from here and let go anywhere but on a folder or
        // the Trash: put them there. (Home and the volumes too, which
        // aren't in ~/Desktop: let go on the desktop they were taken as
        // going into it, and Home "can't go inside itself".)
        if on.is_none() && items::from_view(self.id) && self.dragging.is_some() && o.move_ && o.has("text/uri-list") {
            accept = Some(DropAccept { target: DropTarget::Place.name(), mime: "text/uri-list".into(), action: DragAction::Move, allow_copy: false });
        }
        let took = accept.is_some();
        self.drop_on = on.filter(|_| took);
        let spring_to = self.drop_on.and_then(|i| self.item(i)).filter(|it| it.entry.is_dir).map(|it| it.entry.path.clone());
        if self.spring.rest(spring_to.as_deref()) {
            cx.after_do(items::SPRING + Duration::from_millis(10), |d, _| {
                if let Some(dir) = d.spring.due() {
                    to_hub(FolderAsk::Open { path: dir, from: None });
                }
            });
        }
        if self.drop_on != was {
            cx.invalidate();
        }
        accept
    }

    fn dropped(&mut self, drop: Dropped, cx: &mut Cx<Self>) {
        let Some(target) = DropTarget::parse(&drop.target) else { return };
        let paths = drop.paths();
        let desk = desktop_dir();
        let dest = match target {
            DropTarget::Trash => {
                let trash = fs::trash_files();
                let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !p.starts_with(&trash)).collect();
                if !paths.is_empty() {
                    to_hub(FolderAsk::Job { kind: JobKind::Trash, sources: paths, dest: None, origin: Some(self.id) });
                }
                return;
            }
            DropTarget::Place => {
                let moved = self.place_dragged(drop.position);
                to_hub(ToHub::Done(if moved.len() == 1 { "Move Icon" } else { "Move Icons" }.into(), undo::Change::Placed(moved)));
                return cx.invalidate();
            }
            DropTarget::Folder(dest) => dest,
        };
        // Dropped on the desktop: they go where they were let go (an
        // application dragged out of Deskbar: its link, once it's made).
        let link = drop.types.iter().any(|t| t == olo_kit::dnd::LINK_TYPE) && drop.mime == "text/uri-list" && drop.action != DragAction::Ask;
        if dest == desk && drop.action != DragAction::Ask && !link {
            let names: Vec<String> = paths.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
            self.place_new(&names, drop.position);
        }
        let on_desk = dest == desk;
        match crate::dropped_into(&drop, paths, dest, Some(self.id), cx) {
            Ok(links) if link && on_desk => self.place_new(&links, drop.position),
            Ok(_) => {}
            Err(e) => self.error(e, cx),
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        if self.editing.is_none() && self.focus_after_edit {
            self.focus_after_edit = false;
            self.focus.focus(cx);
        }
        self.tell_app(cx.surface_id());
        let screen = Bounds { origin: point(px(0.0), px(0.0)), size: cx.viewport_size() };
        self.screen = screen;
        let free = cx.display_bounds().and_then(olo_kit::theme::free_area_in);
        let spot = *DESKBAR.lock().unwrap_or_else(|e| e.into_inner());
        let paths = self.items.iter().chain([&self.trash]).map(|item| item.entry.path.as_path());
        let cells = self.places.cells(screen, free, spot, paths);
        let n = self.items.len() + 1;
        let bits = |r: Bounds<Pixels>| [r.origin.x, r.origin.y, r.size.width, r.size.height].map(|v| f32::from(v).to_bits());
        let scale = olo_kit::scale_factor().to_bits();
        let (laid, layouts): (Vec<u64>, Vec<ItemLayout>) = {
            let old = self.layouts.borrow();
            (0..n)
                .map(|i| {
                    let it = self.item(i).expect("an item");
                    let selected = self.selected.contains(&i);
                    let key = style::key((bits(cells[i]), &it.label, selected, it.entry.is_link, scale));
                    let l = match (self.laid.get(i), old.get(i)) {
                        (Some(k), Some(l)) if *k == key => l.clone(),
                        _ => items::layout_item(cells[i], &it.label, Look::Icons, it.entry.is_link),
                    };
                    (key, l)
                })
                .unzip()
        };
        self.laid = laid;
        let editing = self.editing.as_ref().and_then(|r| self.items.iter().position(|it| it.entry.path == r.path));
        if self.editing.is_some() && editing.is_none() {
            self.editing = None;
        }
        let field = editing.and_then(|i| Some(self.editing.as_ref()?.element(cx, &layouts[i], point(px(0.0), px(0.0)))));
        *self.layouts.borrow_mut() = layouts;
        // Each item a drawing of its own, drawn again only when what it
        // shows changes (a step of the selection draws the two it's
        // between, a band's sweep only those it takes in or lets go).
        let icons: Vec<Element> = (0..n)
            .map(|i| {
                let it = self.item(i).expect("an item");
                let selected = self.selected.contains(&i);
                let lit = selected || self.drop_on == Some(i);
                // (A picture's icon is drawn again as pictures are made small.)
                let made = items::small_of(&it.entry).map(|_| crate::thumbs::made());
                let key = style::key((it.entry.look(), &it.label, &it.icon, selected, lit, editing == Some(i), crate::backups::backed_up(&it.entry.path), made));
                let c = cells[i];
                cx.canvas(move |d: &Desktop, g, _| d.paint_icon(g, i, editing != Some(i)))
                    .paint_key(key)
                    // (Its drawing kept as others come and go before it.)
                    .id(("icon", it.entry.look()))
                    .absolute()
                    .left(c.left())
                    .top(c.top())
                    .w(c.size.width)
                    .h(c.size.height)
            })
            .collect();
        // Over them: the band.
        let band = self
            .band
            .as_ref()
            .filter(|_| self.press.as_ref().is_some_and(|p| p.item.is_none()))
            .map(|(start, _, now)| Bounds::from_corners(point(start.x.min(now.x), start.y.min(now.y)), point(start.x.max(now.x), start.y.max(now.y))).intersect(&screen));
        let over = olo_kit::canvas(move |g, _| {
            if let Some(r) = band {
                style::selection_band(g, r, &theme::palette());
            }
        })
        .paint_key(style::key(band.map(bits)))
        .absolute()
        .inset_0();
        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|d: &mut Desktop, e: &KeyDownEvent, cx| d.key_down(e, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|d: &mut Desktop, e: &MouseDownEvent, cx| d.press(e, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|d: &mut Desktop, e: &MouseDownEvent, cx| d.press(e, cx)))
            .on_drag_move(cx.listener(|d: &mut Desktop, e: &MouseMoveEvent, cx| d.moved(e, cx)))
            .on_window_mouse_up(cx.listener(|d: &mut Desktop, e: &MouseUpEvent, cx| d.released(e, cx)))
            .children(icons)
            .child(over)
            .children(field)
            .into_any_element()
    }
}

fn trash_item() -> Item {
    let path = fs::trash_files();
    let _ = std::fs::create_dir_all(&path);
    let icon = if fs::trash_is_empty() { "trash-empty" } else { "trash-full" };
    let entry = fs::entry(&path).unwrap_or(Entry {
        path: path.clone(),
        name: "Trash".into(),
        is_dir: true,
        is_link: false,
        broken: false,
        size: 0,
        modified: None,
        mode: 0o40755,
        kind: fs::Kind::Folder,
        app_icon: None,
        downloading: None,
        leads_out: None,
        launcher: None,
        shown: Default::default(),
    });
    Item { entry, label: "Trash".into(), icon: icon.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_launcher_selection_survives_a_reread() {
        let launcher = PathBuf::from("Calendar.desktop");
        let other = PathBuf::from("notes");
        for watch_first in [true, false] {
            let mut reading = BTreeSet::from([launcher.clone()]);
            let mut waiting = BTreeSet::new();
            let paths = [launcher.clone(), other.clone()];
            let visible = desktop_selection([&other].into_iter(), &paths, &reading, &mut waiting);
            assert_eq!(visible, BTreeSet::from([0]));
            if !watch_first {
                reading.clear();
            }
            let visible = desktop_selection([&other, &launcher].into_iter(), &paths[1..], &reading, &mut waiting);
            assert_eq!(visible, BTreeSet::from([0, 1]));
            // A later worker reply cannot select it again after a click elsewhere.
            let visible = desktop_selection([&launcher, &other].into_iter(), &paths[1..], &BTreeSet::new(), &mut waiting);
            assert_eq!(visible, BTreeSet::from([1]));
        }
    }

    /// On the smallest screen the review measured (720 × 450 points) the
    /// grid has its four rows again, its twentieth slot (the last whole
    /// one) on the screen; and every slot after it, round after round,
    /// stays on the screen, clear of the Deskbar's column.
    #[test]
    fn the_icon_drawn_over_another_is_the_one_hit() {
        let at = |x: f32, y: f32| Bounds { origin: point(px(x), px(y)), size: size(px(96.0), px(100.0)) };
        let screen = room(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(720.0), px(450.0)) }, Spot::TopRight);
        // Slots 20 and 32 go round onto the same place: the later, drawn
        // over the earlier, is the one a click there opens.
        let hits = [at(0.0, 0.0), grid_slot(20, screen), at(400.0, 0.0), grid_slot(32, screen)];
        assert_eq!(hits[1], hits[3]);
        assert_eq!(top_hit(hits.iter().copied(), hits[1].center()), Some(3));
        assert_eq!(top_hit(hits.iter().copied(), point(px(10.0), px(10.0))), Some(0));
        assert_eq!(top_hit(hits.iter().copied(), point(px(700.0), px(440.0))), None);
    }

    #[test]
    fn desktop_slots_stay_on_the_screen() {
        let whole = Bounds { origin: point(px(0.0), px(0.0)), size: size(px(720.0), px(450.0)) };
        // (Where Deskbar is in the top right: the grid in the room left of it.)
        let screen = room(whole, Spot::TopRight);
        let on_screen = |b: Bounds<Pixels>| b.left() >= whole.left() && b.top() >= whole.top() && b.right() <= whole.right() - px(DESKBAR_WIDTH) && b.bottom() <= whole.bottom();
        // Four rows: the fourth slot is the first column's last.
        assert_eq!(grid_slot(3, screen).left(), grid_slot(0, screen).left());
        assert_eq!(grid_slot(4, screen).top(), grid_slot(0, screen).top());
        let last = grid_slot(19, screen);
        assert!(on_screen(last), "the twentieth slot is at {last:?}");
        assert_eq!(f32::from(last.left()), 56.0);
        for k in 0..500 {
            let b = grid_slot(k, screen);
            assert!(on_screen(b), "slot {k} is at {b:?}");
        }
        // Going round, between the cells, not over them.
        let (first, again) = (grid_slot(0, screen), grid_slot(20, screen));
        assert_eq!(again.left(), first.left() - px(ICON_CELL.0 / 2.0));
        assert_eq!(again.top(), first.top() + px(ICON_CELL.1 / 2.0));
        // A screen with room for one row and one column.
        let tiny = room(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(300.0), px(130.0)) }, Spot::TopRight);
        assert_eq!(grid_slot(7, tiny), grid_slot(0, tiny));
    }

    #[test]
    fn trash_stays_in_bottom_right_except_when_deskbar_takes_it() {
        let screen = Bounds { origin: point(px(0.0), px(0.0)), size: size(px(1280.0), px(800.0)) };
        let corner = Bounds { origin: point(px(1280.0 - EDGE - ICON_CELL.0), px(800.0 - EDGE - ICON_CELL.1)), size: size(px(ICON_CELL.0), px(ICON_CELL.1)) };

        // An older server omits the free area.
        let trash = |spot| trash_cell(free_part(screen, None, spot), spot);

        // Wherever Deskbar isn't in the bottom-right corner, Trash stays put.
        for spot in [Spot::TopRight, Spot::TopLeft, Spot::BottomLeft, Spot::Top] {
            assert_eq!(trash(spot), corner, "Trash should stay in bottom-right for {spot:?}");
        }
        // BottomRight: left of Deskbar's column, at the bottom.
        let br = trash(Spot::BottomRight);
        assert_eq!(br.right(), px(1280.0 - DESKBAR_WIDTH - EDGE));
        assert_eq!(br.bottom(), px(800.0 - EDGE));
        // Bottom: above Deskbar's row, at the right.
        let b = trash(Spot::Bottom);
        assert_eq!(b.right(), px(1280.0 - EDGE));
        assert_eq!(b.bottom(), px(800.0 - DESKBAR_ROW - EDGE));
        let above = room(free_part(screen, None, Spot::Bottom), Spot::Bottom);
        assert_eq!(trash_cell(free_part(screen, Some(above), Spot::Bottom), Spot::Bottom), b);
    }

    #[test]
    fn a_panel_moves_icons_apart_until_it_leaves() {
        let screen = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(800.0)));
        let mut places = Places::default();
        let amber = desktop_dir().join("Amber");
        let blue = desktop_dir().join("Blue");
        let trash = fs::trash_files();
        places.icons.insert("Amber".into(), [104.0, 280.0]);
        places.icons.insert("Blue".into(), [206.0, 280.0]);
        let layout = |free| places.cells(screen, Some(free), Spot::TopRight, [&amber, &blue, &trash].into_iter().map(PathBuf::as_path));
        let before = layout(screen);
        assert_eq!((before[0].left(), before[1].left()), (px(1176.0), px(1074.0)));

        let mut free = screen;
        free.size.width -= px(160.0);
        let during = layout(free);
        assert_eq!(during[2].right(), free.right() - px(EDGE));
        for (i, icon) in during[..2].iter().enumerate() {
            assert!(icon.right() <= free.right() - px(DESKBAR_WIDTH));
            assert!(during[i + 1..].iter().all(|other| !icon.intersects(other)));
        }
        assert_eq!(layout(screen), before);
    }

    #[test]
    fn set_deskbar_spot_reports_only_moves() {
        let _ = set_deskbar_spot(Spot::TopRight);
        assert!(!set_deskbar_spot(Spot::TopRight));
        assert!(set_deskbar_spot(Spot::Bottom));
        assert!(!set_deskbar_spot(Spot::Bottom));
        assert!(set_deskbar_spot(Spot::TopRight));
    }
}
