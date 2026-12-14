//! A bundle belongs to a frame. The group still determines the tab order
//! and owns every window. Putting a tab away never minimizes its window.
//!
//! A window ID lasts for the life of that window in this server. Neither
//! the title nor the app ID identifies a window. Ask for titles only when
//! making the permitted rows, so a bundle never retains them.

mod frames;
pub mod panel;
pub use frames::Bundles;
pub(crate) use frames::Slot;
pub(crate) use frames::preview;
pub(crate) use frames::reload;

use std::collections::{BTreeMap, BTreeSet};

use olo_kit_base::tr;
use smithay::{reexports::wayland_server::Resource, utils::IsAlive};

use super::{WindowElement, autotile, groups};
use crate::state::{AnvilState, Backend};

pub(crate) use frames::Offer;
pub use olo_protocol::TabBlock as Block;

enum TabRead {
    Command,
    Menu,
    Picture,
}

/// A fresh look at one group. The compositor takes another when the
/// person chooses an action, since a menu can outlive any of its tabs.
#[derive(PartialEq, Eq)]
pub struct Frame {
    tabs: Vec<Tab>,
    front: u64,
    hold: Option<Block>,
}

#[derive(PartialEq, Eq)]
struct Tab {
    id: u64,
    app: String,
    keep_out: Option<Block>,
}

// Some apps show a protected view in an ordinary resizable window.
// Until the app can distinguish that view, leave the window exposed.
// Chrome's installer uses olo.chrome. Its browser windows use Chrome's
// own app ID.
fn protected(app: &str) -> bool {
    matches!(
        app,
        "olo.passwords"
            | "olo.armada"
            | "olo.telegram"
            | "olo.screen"
            | "olo.doctor.pqc"
            | "olo.preferences"
            | "olo.chrome"
            | "olo.polkit-agent"
            | "olo.portal"
            | "olo.supervisor"
            | "olo.greeter"
            | "olo.lock"
            | "olo.screensaver"
            | "olo.rescue"
            | "olo.installer"
            | "olo.deskbar"
            | "olo.palette"
            | "olo.emoji-picker"
            | "olo.screenshot"
    )
}

impl Tab {
    fn new(id: u64, app: String, ordinary: bool, shared: bool) -> Self {
        let keep_out = if shared {
            Some(Block::Shared)
        } else if !ordinary || protected(&app) {
            Some(Block::KeepVisible)
        } else {
            None
        };
        Self { id, app, keep_out }
    }
}

// As in keep_children_above, an app-modal alert need not have
// named its parent. Match its connection, never its title.
fn blocks(child: &WindowElement, window: &WindowElement) -> bool {
    if let Some(parent) = child.0.toplevel().and_then(|t| t.parent()) {
        return window.wl_surface().as_deref() == Some(&parent);
    }
    let client = |w: &WindowElement| w.wl_surface().and_then(|s| s.client()).map(|c| c.id());
    groups::is_parentless_alert(child) && client(child).is_some_and(|id| client(window) == Some(id))
}

impl<B: Backend + 'static> AnvilState<B> {
    fn bundle_tab(&self, w: &WindowElement, hidden: bool) -> Tab {
        let meta = w.meta();
        let ordinary = self.groupable(w) && !meta.fullscreen.get() && !autotile::fullscreen(w) && !meta.scratch.get() && !meta.all_workspaces.get() && (hidden || !meta.minimized.get());
        Tab::new(w.id(), w.app_id(), ordinary, self.shared_windows.contains(&w.id()))
    }

    /// Read only the group present on this display's current workspace.
    /// A raise or a change of membership can precede the next sync_groups.
    pub fn bundle_frame(&self, window: &WindowElement) -> Option<Frame> {
        self.frame_for_tabs(window, TabRead::Command)
    }

    fn frame_for_tabs(&self, window: &WindowElement, purpose: TabRead) -> Option<Frame> {
        let key = self.group_key(window)?;
        let display = self.group_display(window);
        let mates = self.groups.mates(window);
        if self.lock.locked() || mates.len() < 2 || display.is_empty() || self.tab_drag.is_some() || self.twitch.is_some() {
            return None;
        }
        let live: Vec<_> = self.space.elements().filter(|w| w.alive() && self.groupable(w) && self.group_key(w).as_ref() == Some(&key) && self.group_display(w) == display).collect();
        if live.len() != mates.len() || !live.iter().all(|w| mates.contains(w)) {
            return None;
        }
        let front = live.last()?.id();
        let tabs = groups::in_tab_order(&mates).iter().map(|w| self.bundle_tab(w, false)).collect();
        let prompt = self.space.elements().any(|child| mates.iter().any(|w| blocks(child, w)));
        // A menu can ask for counts before its opening button comes
        // up. A scroll press can outlast the picture it requested.
        // Neither exception applies when taking a command.
        let pointer_held = self
            .pointer
            .with_grab(|_, grab| {
                if !grab.is::<smithay::input::pointer::ClickGrab<Self>>() {
                    return true;
                }
                let start = grab.start_data();
                if !matches!(&start.focus, Some((crate::focus::PointerFocusTarget::SSD(ssd), _)) if &ssd.0 == window) {
                    return true;
                }
                match purpose {
                    TabRead::Command => true,
                    TabRead::Menu => start.button != 0x111,
                    TabRead::Picture => start.button != 0x110 || window.decoration().pressed != super::deco::Part::Panel,
                }
            })
            .unwrap_or(false);
        let hold = if prompt {
            Some(Block::Prompt)
        } else if self.pointer_constrained || pointer_held || self.seat.get_keyboard().is_some_and(|k| k.is_grabbed()) || self.seat.get_touch().is_some_and(|t| t.is_grabbed()) {
            Some(Block::Input)
        } else {
            None
        };
        Some(Frame { tabs, front, hold })
    }
}

/// The two kinds of automatic name. An app with no ID is still distinct
/// from a group with several apps.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
enum Kind {
    App(String),
    Mixed,
}

/// Counters and app choices last until logout, even after the last
/// frame of an app closes.
#[derive(Default)]
pub struct Session {
    next_id: u64,
    numbers: BTreeMap<Kind, u64>,
    masked: BTreeSet<String>,
}

impl Session {
    pub fn use_app_names_only(&mut self, app: &str, on: bool) {
        if on {
            self.masked.insert(app.to_owned());
        } else {
            self.masked.remove(app);
        }
    }
}

/// Which part of the frame should have the keyboard when it is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Bundle,
    Window(u64),
}

#[derive(Clone, PartialEq, Eq)]
struct Undo {
    added: BTreeSet<u64>,
    previous: Target,
}

/// Keep this while the group survives, even after Show All. A live
/// frame with an empty bundle has no bundle tab.
pub struct Bundle {
    id: u64,
    automatic: Kind,
    numbers: BTreeMap<Kind, u64>,
    custom: String,
    app_only: bool,
    last_number: u64,
    places: BTreeMap<u64, u64>,
    inside: BTreeSet<u64>,
    // Only a tab taken out of this bundle offers Put Back.
    revealed: BTreeSet<u64>,
    former_front: u64,
    target: Target,
    undo: Option<Undo>,
}

impl Frame {
    fn app_kind(&self) -> Kind {
        let app = &self.tabs[0].app;
        if self.tabs.iter().all(|t| t.app == *app) { Kind::App(app.clone()) } else { Kind::Mixed }
    }

    fn can_open(&self) -> Result<(), Block> {
        if let Some(why) = self.hold {
            return Err(why);
        }
        let front = self.tabs.iter().find(|t| t.id == self.front).ok_or(Block::Changed)?;
        front.keep_out.map_or(Ok(()), Err)
    }

    /// The windows the counted command would put away in strip order.
    /// A protected window behind the front can stay on the strip. A
    /// protected front must not lose focus to the bundle.
    pub fn candidates(&self, bundle: Option<&Bundle>) -> Result<Vec<u64>, Block> {
        self.can_open()?;
        let ids: Vec<_> = self.tabs.iter().filter(|t| t.keep_out.is_none() && !bundle.is_some_and(|b| b.contains(t.id))).map(|t| t.id).collect();
        if ids.len() < 2 { Err(Block::TooFew) } else { Ok(ids) }
    }

    /// Allocate a name only once the first command succeeds.
    pub fn bundle(&self, session: &mut Session, expected: &[u64]) -> Result<Bundle, Block> {
        let ids = self.candidates(None)?;
        if ids != expected {
            return Err(Block::Changed);
        }
        session.next_id += 1;
        let mut bundle = Bundle {
            id: session.next_id,
            automatic: self.app_kind(),
            numbers: BTreeMap::new(),
            custom: String::new(),
            app_only: false,
            last_number: 0,
            places: BTreeMap::new(),
            inside: BTreeSet::new(),
            revealed: BTreeSet::new(),
            former_front: self.front,
            target: Target::Window(self.front),
            undo: None,
        };
        bundle.sync(self, session);
        bundle.add(ids);
        Ok(bundle)
    }
}

impl Bundle {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn contains(&self, id: u64) -> bool {
        self.inside.contains(&id)
    }

    pub fn count(&self) -> usize {
        self.inside.len()
    }

    /// The group supplies the order, including after a reorder or sort.
    pub fn members<'a>(&'a self, frame: &'a Frame) -> impl Iterator<Item = u64> + 'a {
        frame.tabs.iter().map(|t| t.id).filter(|id| self.contains(*id))
    }

    /// Refresh the surviving frame. The caller discards the association
    /// when the group dissolves. New windows start on the strip.
    pub fn sync(&mut self, frame: &Frame, session: &mut Session) {
        let arrival = !self.places.contains_key(&frame.front);
        self.automatic = frame.app_kind();
        self.numbers.entry(self.automatic.clone()).or_insert_with(|| {
            let number = session.numbers.entry(self.automatic.clone()).or_default();
            *number += 1;
            *number
        });
        self.places.retain(|id, _| frame.tabs.iter().any(|t| t.id == *id));
        for t in &frame.tabs {
            self.places.entry(t.id).or_insert_with(|| {
                self.last_number += 1;
                self.last_number
            });
            if t.keep_out.is_some() {
                self.inside.remove(&t.id);
            }
        }
        self.inside.retain(|id| self.places.contains_key(id));
        self.revealed.retain(|id| self.places.contains_key(id) && !self.inside.contains(id));
        if let Some(undo) = &mut self.undo {
            undo.added.retain(|id| self.inside.contains(id));
        }
        if self.inside.is_empty() || arrival || frame.tabs.iter().any(|t| t.id == frame.front && t.keep_out.is_some()) {
            self.target = Target::Window(frame.front);
        } else if matches!(self.target, Target::Window(id) if !self.places.contains_key(&id)) {
            self.target = if self.contains(frame.front) { Target::Bundle } else { Target::Window(frame.front) };
        }
    }

    fn add(&mut self, ids: Vec<u64>) {
        if let Target::Window(id) = self.target {
            self.former_front = id;
        }
        self.inside.extend(&ids);
        self.revealed.retain(|id| !self.inside.contains(id));
        self.undo = Some(Undo { added: ids.into_iter().collect(), previous: self.target });
        self.target = Target::Bundle;
    }

    pub fn bundle_more(&mut self, frame: &Frame, expected: &[u64]) -> Result<(), Block> {
        let ids = frame.candidates(Some(self))?;
        if ids != expected || ids.iter().any(|id| !self.places.contains_key(id)) {
            return Err(Block::Changed);
        }
        self.add(ids);
        Ok(())
    }

    /// Put one exposed tab into the existing bundle. This is separate
    /// from the counted command, whose undo still covers only its batch.
    pub fn put(&mut self, frame: &Frame, id: u64) -> Result<(), Block> {
        frame.can_open()?;
        let tab = frame.tabs.iter().find(|t| t.id == id).ok_or(Block::Changed)?;
        if let Some(why) = tab.keep_out {
            return Err(why);
        }
        if self.inside.is_empty() || !self.places.contains_key(&id) || !self.inside.insert(id) {
            return Err(Block::TooFew);
        }
        self.revealed.remove(&id);
        if self.target == Target::Window(id) {
            self.target = Target::Bundle;
        }
        Ok(())
    }

    pub fn open(&mut self, frame: &Frame) -> Result<(), Block> {
        frame.can_open()?;
        if self.inside.is_empty() || self.members(frame).count() != self.count() {
            return Err(Block::Changed);
        }
        self.target = Target::Bundle;
        Ok(())
    }

    /// Once a drag, the filter and checks are clear, Escape returns to
    /// an exposed window. Only take a member out if none is exposed.
    pub fn escape(&mut self, recent: &[u64]) -> Target {
        let exposed = recent.iter().chain(self.places.keys()).find(|id| self.places.contains_key(id) && !self.contains(**id)).copied();
        if let Some(id) = exposed {
            self.target = Target::Window(id);
        } else if !self.inside.is_empty() {
            self.activate(self.preferred(recent));
        }
        self.target
    }

    /// An explicit activation of a window reveals it, even from another
    /// app. The caller raises the returned target.
    pub fn activate(&mut self, id: u64) -> Option<Target> {
        if !self.places.contains_key(&id) {
            return None;
        }
        if self.inside.remove(&id) {
            self.revealed.insert(id);
        }
        if let Some(undo) = &mut self.undo {
            undo.added.remove(&id);
        }
        self.target = Target::Window(id);
        Some(self.target)
    }

    /// The check order determines focus, never the order of the strip.
    pub fn show(&mut self, checked: &[u64]) -> Option<Target> {
        let mut last = None;
        for &id in checked {
            if self.contains(id) {
                last = self.activate(id);
            }
        }
        last
    }

    pub fn show_all(&mut self, recent: &[u64]) -> Target {
        if self.inside.is_empty() {
            return self.target;
        }
        let id = self.preferred(recent);
        self.inside.clear();
        self.revealed.clear();
        self.undo = None;
        self.target = Target::Window(id);
        self.target
    }

    fn preferred(&self, recent: &[u64]) -> u64 {
        std::iter::once(&self.former_front).chain(recent).find(|id| self.inside.contains(id)).copied().unwrap_or_else(|| *self.inside.first().unwrap())
    }

    pub fn can_undo(&self) -> bool {
        self.undo.as_ref().is_some_and(|u| !u.added.is_empty())
    }

    pub fn undo(&mut self) -> Option<Target> {
        let undo = self.undo.take().filter(|u| !u.added.is_empty())?;
        self.inside.retain(|id| !undo.added.contains(id));
        self.target = match undo.previous {
            Target::Bundle if !self.inside.is_empty() => Target::Bundle,
            Target::Window(id) if self.places.contains_key(&id) && !self.contains(id) => Target::Window(id),
            _ => Target::Window(*undo.added.first().unwrap()),
        };
        Some(self.target)
    }

    pub fn use_app_names_only(&mut self, on: bool) {
        self.app_only = on;
    }

    pub fn rename(&mut self, name: &str) {
        self.custom = name.trim().to_owned();
    }

    /// The caller resolves the app name from its icon cache. The number
    /// belongs to the app ID, independent of language and window titles.
    pub fn automatic_name(&self, app_name: impl FnOnce(&str) -> String) -> String {
        let number = self.numbers[&self.automatic];
        match &self.automatic {
            Kind::Mixed => tr!("Mixed {}", number),
            Kind::App(app) => format!("{} {number}", name_of(app, app_name)),
        }
    }

    pub fn name(&self, app_name: impl FnOnce(&str) -> String, others: &[Bundle]) -> String {
        if self.custom.is_empty() {
            self.automatic_name(app_name)
        } else if others.iter().any(|b| b.id != self.id && b.custom == self.custom) {
            tr!("{} ({})", self.custom, self.automatic_name(app_name))
        } else {
            self.custom.clone()
        }
    }
}

fn name_of(app: &str, resolve: impl FnOnce(&str) -> String) -> String {
    if app.is_empty() { tr!("Unknown app").to_owned() } else { resolve(app) }
}

/// Only the permitted strings reach filtering, sorting, tips and speech.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub(crate) mark: crate::window_name::Mark,
    pub id: u64,
    pub app_id: String,
    pub app: String,
    pub name: String,
}

impl Bundle {
    pub(crate) fn rows(&self, frame: &Frame, session: &Session, resolve: impl Fn(&str) -> String, title: impl Fn(u64) -> (String, crate::window_name::Mark)) -> Vec<Row> {
        let mut rows = Vec::with_capacity(self.count());
        for t in frame.tabs.iter().filter(|t| self.contains(t.id) && t.keep_out.is_none()) {
            let (mut name, mark) = if !self.app_only && !session.masked.contains(&t.app) {
                title(t.id)
            } else {
                Default::default()
            };
            if name.is_empty() {
                name = tr!("Window {}", self.places[&t.id]);
            }
            let app = name_of(&t.app, &resolve);
            rows.push(Row { id: t.id, app_id: t.app.clone(), app, name, mark });
        }
        let mut first = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        for row in &rows {
            if let Some(other) = first.insert((&row.app, &row.name), row.id) {
                duplicates.extend([other, row.id]);
            }
        }
        for row in &mut rows {
            if duplicates.contains(&row.id) {
                row.name = tr!("{} ({})", row.name, self.places[&row.id]);
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminals(ids: &[u64], front: u64) -> Frame {
        let tabs = ids.iter().map(|&id| Tab::new(id, "olo.terminal".into(), true, false)).collect();
        Frame { tabs, front, hold: None }
    }

    fn name(app: &str) -> String {
        olo_xdg::apps::app_name(app, None).0
    }

    #[test]
    fn a_changed_frame_cannot_hide_the_wrong_tabs() {
        let mut session = Session::default();
        let mut frame = terminals(&[24, 13, 97], 13);
        let offered = frame.candidates(None).unwrap();
        // Same number, different window, while the menu was open.
        frame.tabs[0] = Tab::new(33, "google-chrome".into(), true, false);
        assert!(matches!(frame.bundle(&mut session, &offered), Err(Block::Changed)));
        for why in [Block::Input, Block::Prompt] {
            frame.hold = Some(why);
            assert_eq!(frame.candidates(None), Err(why));
        }
        frame.hold = None;
        frame.tabs.extend([
            Tab::new(8, "olo.terminal".into(), false, false),
            Tab::new(9, "olo.terminal".into(), true, true),
            Tab::new(10, "olo.passwords".into(), true, false),
            Tab::new(11, "olo.screen".into(), true, false),
            Tab::new(12, "olo.doctor.pqc".into(), true, false),
        ]);
        let ids = frame.candidates(None).unwrap();
        assert_eq!(ids, [33, 13, 97]);
        let mut bundle = frame.bundle(&mut session, &ids).unwrap();
        assert_eq!(bundle.automatic_name(name), "Mixed 1");
        for id in [8, 10, 11, 12] {
            assert_eq!(bundle.put(&frame, id), Err(Block::KeepVisible));
        }
        frame.front = 9;
        assert_eq!(bundle.open(&frame), Err(Block::Shared));
        assert_eq!(bundle.members(&frame).collect::<Vec<_>>(), ids);
        // Sharing starts while a tab is put away.
        frame.tabs[1] = Tab::new(13, "olo.terminal".into(), true, true);
        bundle.sync(&frame, &mut session);
        assert_eq!(bundle.members(&frame).collect::<Vec<_>>(), [33, 97]);
        assert_eq!(bundle.target(), Target::Window(9));
    }

    #[test]
    fn revealing_tabs_keeps_strip_order_and_focus_follows_the_last_surviving_check() {
        let mut session = Session::default();
        let frame = terminals(&[7, 1, 5, 4], 5);
        let mut bundle = frame.bundle(&mut session, &[7, 1, 5, 4]).unwrap();
        assert_eq!(bundle.target(), Target::Bundle);
        assert_eq!(bundle.escape(&[]), Target::Window(5));
        bundle.put(&frame, 5).unwrap();
        let now = terminals(&[7, 5, 4], 5);
        bundle.sync(&now, &mut session);
        assert_eq!(bundle.show(&[4, 7, 1]), Some(Target::Window(7)));
        bundle.open(&now).unwrap();
        assert_eq!(bundle.escape(&[1, 7, 4]), Target::Window(7));
        assert_eq!(bundle.members(&now).collect::<Vec<_>>(), [5]);
        bundle.put(&now, 4).unwrap();
        assert_eq!(bundle.members(&now).collect::<Vec<_>>(), [5, 4]);
        assert_eq!(bundle.show_all(&[4, 7]), Target::Window(5));
        assert_eq!(bundle.count(), 0);
        assert_eq!(bundle.open(&now), Err(Block::Changed));
        bundle.bundle_more(&now, &[7, 5, 4]).unwrap();
        assert_eq!(bundle.activate(5), Some(Target::Window(5)));
        assert_eq!(bundle.show_all(&[5, 4, 7]), Target::Window(4));
    }

    #[test]
    fn undo_returns_only_survivors_of_the_last_bundle_command() {
        let mut session = Session::default();
        let frame = terminals(&[1, 2, 3, 4, 5], 2);
        let mut bundle = frame.bundle(&mut session, &[1, 2, 3, 4, 5]).unwrap();
        bundle.show(&[3, 4, 2]);
        bundle.bundle_more(&frame, &[2, 3, 4]).unwrap();
        bundle.activate(4);
        bundle.put(&frame, 4).unwrap();
        let now = terminals(&[5, 4, 6, 2, 1], 6);
        bundle.sync(&now, &mut session);
        assert!(!bundle.contains(6));
        assert_eq!(bundle.undo(), Some(Target::Window(2)));
        assert_eq!(bundle.members(&now).collect::<Vec<_>>(), [5, 4, 1]);
        assert!(!bundle.can_undo());
        assert_eq!(bundle.activate(3), None);
    }

    #[test]
    fn names_follow_the_whole_frame_and_numbers_survive_show_all() {
        let mut session = Session::default();
        let first = terminals(&[1, 2], 2);
        let mut a = first.bundle(&mut session, &[1, 2]).unwrap();
        let mut b = terminals(&[3, 4], 3).bundle(&mut session, &[3, 4]).unwrap();
        assert_ne!(a.id(), b.id());
        a.rename("Amber");
        b.rename("Amber");
        assert_eq!(a.name(name, std::slice::from_ref(&b)), "Amber (Terminal 1)");
        assert_eq!(b.name(name, std::slice::from_ref(&a)), "Amber (Terminal 2)");
        let mut mixed = terminals(&[1, 2], 7);
        mixed.tabs.push(Tab::new(7, "olo.tracker".into(), true, false));
        a.sync(&mixed, &mut session);
        assert!(!a.contains(7));
        assert_eq!(a.name(name, &[]), "Amber");
        a.rename("");
        assert_eq!(a.name(name, &[]), "Mixed 1");
        a.sync(&first, &mut session);
        a.show_all(&[]);
        a.bundle_more(&first, &[1, 2]).unwrap();
        assert_eq!(a.name(name, &[]), "Terminal 1");
        drop(a);
        assert_eq!(b.name(name, &[]), "Amber");
        let c = terminals(&[8, 9], 9).bundle(&mut session, &[8, 9]).unwrap();
        assert_eq!(c.name(name, &[]), "Terminal 3");
    }

    #[test]
    fn masked_rows_never_ask_for_a_title_and_twin_titles_keep_their_numbers() {
        let mut session = Session::default();
        let frame = terminals(&[3, 8, 4], 8);
        let mut bundle = frame.bundle(&mut session, &[3, 8, 4]).unwrap();
        let now = terminals(&[4, 3, 9], 3);
        bundle.sync(&now, &mut session);
        bundle.put(&now, 9).unwrap();
        let labels = |rows: Vec<Row>| rows.into_iter().map(|r| r.name).collect::<Vec<_>>();
        assert_eq!(labels(bundle.rows(&now, &session, name, |_| ("sam / Blue".to_owned(), Default::default()))), ["sam / Blue (3)", "sam / Blue (1)", "sam / Blue (4)"]);
        let hidden = |_| panic!("read a masked title");
        bundle.use_app_names_only(true);
        assert_eq!(labels(bundle.rows(&now, &session, name, hidden)), ["Window 3", "Window 1", "Window 4"]);
        session.use_app_names_only("olo.terminal", true);
        bundle.use_app_names_only(false);
        assert_eq!(labels(bundle.rows(&now, &session, name, hidden)), ["Window 3", "Window 1", "Window 4"]);
        session.use_app_names_only("olo.terminal", false);
        assert_eq!(labels(bundle.rows(&now, &session, name, |id| (if id == 3 { "ana".into() } else { String::new() }, Default::default()))), ["Window 3", "ana", "Window 4"]);
    }
}
