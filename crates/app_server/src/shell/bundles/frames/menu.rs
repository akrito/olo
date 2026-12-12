//! A menu holds one offer on its connection. The palette gets counts,
//! available actions and excluded apps. The server keeps the row ID.

use super::*;
use olo_protocol::{TabChoice, TabMenu, TabOrder, TabPut};
use panel::Hit;

pub(crate) struct Offer {
    window: u64,
    generation: u64,
    snapshot: Snapshot,
}

/// A right click and a keyboard menu both name the row before starting
/// the palette. Only the newest request can claim its offer.
pub(super) struct Pending {
    ticket: u64,
    window: u64,
    offer: Result<(Offer, TabMenu), Block>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Window,
    Show,
    Panel(Option<u64>),
}

#[derive(PartialEq, Eq)]
pub(super) struct Snapshot {
    place: Place,
    frame: Frame,
    bundle: Option<(u64, Target)>,
    members: Vec<u64>,
    checked: Vec<u64>,
    source: Source,
    undo: Option<Undo>,
    put: Option<TabPut>,
    order: TabOrder,
    names_only: Option<bool>,
}

impl Snapshot {
    fn menu(&self) -> TabMenu {
        let count = self.members.len() as u64;
        let selected = !self.checked.is_empty();
        match self.source {
            Source::Window => {
                let outside = self.frame.tabs.iter().filter(|t| t.keep_out.is_some()).map(|t| t.app.clone()).collect();
                TabMenu::Bundle { count, outside, put: self.put }
            }
            Source::Show => TabMenu::Show { count, selected },
            Source::Panel(row) => TabMenu::Panel {
                count,
                selected,
                row: row.is_some(),
                undo: self.undo.is_some(),
                put: self.put,
                hide_blocked: self.frame.tabs.iter().find_map(|t| t.keep_out),
                order: self.order,
                names_only: self.names_only,
            },
        }
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    pub(super) fn row_snapshot(&self, w: &WindowElement, id: u64) -> Option<Snapshot> {
        self.tab_snapshot(w, Source::Panel(Some(id)), TabRead::Command).ok()
    }

    fn tab_snapshot(&self, window: &WindowElement, source: Source, purpose: TabRead) -> Result<Snapshot, Block> {
        let frame = self.frame_for_tabs(window, purpose).ok_or(Block::Changed)?;
        frame.can_open()?;
        let place = self.bundle_place(window).ok_or(Block::Changed)?;
        let record = self.bundles.record(window.id());
        if record.is_some_and(|r| r.place != place || !frame.same_group(&r.bundle)) {
            return Err(Block::Changed);
        }
        let bundle = record.map(|r| &r.bundle);
        let active = bundle.filter(|b| b.count() > 0);
        let mut checked = Vec::new();
        let mut undo = None;
        let mut put = None;
        let members = if source == Source::Window {
            if bundle.is_some_and(|b| b.contains(window.id())) {
                return Err(Block::Changed);
            }
            match frame.candidates(bundle) {
                Ok(ids) => ids,
                // One exposed tab can still go into the existing bundle.
                Err(Block::TooFew) if active.is_some() => Vec::new(),
                Err(why) => return Err(why),
            }
        } else {
            if record.is_some_and(|r| r.view.navigation.editing()) {
                return Err(Block::Changed);
            }
            let b = active.filter(|_| frame.front == window.id()).ok_or(Block::Changed)?;
            if b.target() == Target::Bundle {
                let scene = record.and_then(|r| r.view.shown.as_ref()).ok_or(Block::Changed)?;
                if let Source::Panel(Some(id)) = source
                    && (!b.contains(id) || !scene.layout.rows.iter().any(|r| r.0 == id))
                {
                    return Err(Block::Changed);
                }
                checked.clone_from(&scene.panel.checked);
            } else if source != Source::Panel(None) {
                return Err(Block::Changed);
            }
            if matches!(source, Source::Panel(_)) && b.can_undo() {
                undo.clone_from(&b.undo);
            }
            b.members(&frame).collect()
        };
        if let Some(b) = active
            && (source == Source::Window || (source == Source::Panel(None) && b.target == Target::Window(window.id())))
        {
            let tab = frame.tabs.iter().find(|t| t.id == window.id()).ok_or(Block::Changed)?;
            put = Some(match tab.keep_out {
                Some(reason) => TabPut::Blocked(reason),
                None if b.revealed.contains(&tab.id) => TabPut::Back,
                None => TabPut::In,
            });
        }
        let names_only = match source {
            Source::Panel(Some(id)) => frame.tabs.iter().find(|t| t.id == id && !t.app.is_empty()).map(|t| self.bundles.session.masked.contains(&t.app)),
            Source::Panel(None) => active.map(|b| b.app_only),
            _ => None,
        };
        let order = record.map(|r| r.view.order).unwrap_or_default();
        Ok(Snapshot { place, frame, bundle: bundle.map(|b| (b.id(), b.target())), members, checked, source, undo, put, order, names_only })
    }

    pub(crate) fn offer_tabs(&self, window: &WindowElement, show: bool) -> Result<(Offer, TabMenu), Block> {
        self.tab_offer(window, if show { Source::Show } else { Source::Window })
    }

    fn tab_offer(&self, window: &WindowElement, source: Source) -> Result<(Offer, TabMenu), Block> {
        let snapshot = self.tab_snapshot(window, source, TabRead::Menu)?;
        let menu = snapshot.menu();
        Ok((Offer { window: window.id(), generation: self.menus.generation(), snapshot }, menu))
    }

    pub(crate) fn reserve_bundle_menu(&mut self, w: &WindowElement, row: Option<u64>) -> u64 {
        let ticket = u64::from(u32::from(smithay::utils::SERIAL_COUNTER.next_serial()));
        let offer = self.tab_offer(w, Source::Panel(row));
        self.bundles.menu = Some(Pending { ticket, window: w.id(), offer });
        ticket
    }

    pub(crate) fn claim_bundle_menu(&mut self, w: &WindowElement, ticket: u64) -> Result<(Offer, TabMenu), Block> {
        let pending = &mut self.bundles.menu;
        let Some(menu) = pending.take_if(|m| m.ticket == ticket && m.window == w.id()) else { return Err(Block::Changed) };
        let (offer, menu) = menu.offer?;
        if self.lock.locked() || self.menus.generation() != offer.generation || self.tab_snapshot(w, offer.snapshot.source, TabRead::Menu)? != offer.snapshot {
            return Err(Block::Changed);
        }
        Ok((offer, menu))
    }

    pub(crate) fn choose_tabs(&mut self, offer: Offer, choice: TabChoice, pid: Option<i32>) -> Result<(), Block> {
        if self.lock.locked() || self.menus.generation() != offer.generation.wrapping_add(1) {
            return Err(Block::Changed);
        }
        let window = self.window_by_id(offer.window).ok_or(Block::Changed)?;
        self.finish_tab_menu(pid.ok_or(Block::Changed)?)?;
        self.take_tabs(&window, offer, choice)
    }

    fn take_tabs(&mut self, w: &WindowElement, offer: Offer, choice: TabChoice) -> Result<(), Block> {
        let before = offer.snapshot;
        if self.tab_snapshot(w, before.source, TabRead::Command)? != before {
            return Err(Block::Changed);
        }
        let source = before.source;
        if source == Source::Window && choice == TabChoice::Bundle {
            return self.bundle_tabs(w, &before.members);
        }
        let record = self.bundles.record_mut(w.id()).ok_or(Block::Changed)?;
        let target = match (source, choice) {
            (_, TabChoice::Put) if before.put.is_some() => {
                record.bundle.put(&before.frame, w.id())?;
                record.bundle.target()
            }
            (Source::Panel(None), TabChoice::Rename) => {
                record.bundle.open(&before.frame)?;
                record.view.navigation.rename(record.bundle.name(crate::twitcher::app_label, &[]));
                Target::Bundle
            }
            (Source::Panel(_), TabChoice::Order(order)) => {
                record.view.order = order;
                record.view.release_order();
                self.attach_tabs(w);
                self.backend_data.wake(None);
                return Ok(());
            }
            (Source::Panel(row), TabChoice::NamesOnly) => {
                let on = !before.names_only.ok_or(Block::Changed)?;
                if let Some(id) = row {
                    let app = &before.frame.tabs.iter().find(|t| t.id == id).ok_or(Block::Changed)?.app;
                    self.bundles.session.use_app_names_only(app, on);
                    self.restrict_panels(Some(app), None);
                } else {
                    record.bundle.use_app_names_only(on);
                    let bundle = record.bundle.id;
                    self.restrict_panels(None, Some(bundle));
                }
                return Ok(());
            }
            (Source::Panel(_), TabChoice::Undo) => record.bundle.undo().ok_or(Block::Changed)?,
            (Source::Panel(_), TabChoice::HideGroup) => return self.hide_bundle_group(w),
            (Source::Panel(Some(id)), TabChoice::ShowRow) => Target::Window(id),
            (Source::Panel(Some(id)), TabChoice::Separate) => {
                let window = self.window_by_id(id).ok_or(Block::Changed)?;
                if !self.ungroup_window(&window) {
                    return Err(Block::Changed);
                }
                self.bundles.changed();
                return Ok(());
            }
            (Source::Show | Source::Panel(_), TabChoice::ShowSelected) => record.bundle.show(&before.checked).ok_or(Block::Changed)?,
            (Source::Show | Source::Panel(_), TabChoice::ShowAll) => record.bundle.show_all(&self.recent),
            _ => return Err(Block::Changed),
        };
        match target {
            Target::Window(id) => {
                let window = self.window_by_id(id).ok_or(Block::Changed)?;
                self.restore(&window);
            }
            Target::Bundle => {
                let front = self.window_by_id(before.frame.front).ok_or(Block::Changed)?;
                self.select_bundle(&front);
            }
        }
        Ok(())
    }

    pub(crate) fn bundle_context(&mut self, w: &WindowElement, keyboard: bool) {
        use crate::shell::deco;
        let d = w.decoration();
        let Some(slot) = &d.bundle else { return };
        let Some(b) = self.bundles.record(w.id()) else { return };
        if b.view.navigation.editing() {
            return;
        }
        let Some(scene) = &b.view.shown else { return };
        let scale = slot.face.scale();
        let mut at = d.pointer;
        let mut row = None;
        if keyboard || d.hover == deco::Part::Panel {
            // A kept picture can still show the row before a scroll.
            if !slot.panel || !slot.face.ready() {
                return;
            }
            let offset = deco::content_offset().to_f64();
            let p = at - offset;
            let hit = if keyboard { scene.panel.focus } else { scene.layout.hit(((p.x * scale).floor() as i32, (p.y * scale).floor() as i32)) };
            if let Some(Hit::Row(id) | Hit::Check(id)) = hit {
                row = Some(id);
            }
            if keyboard {
                let area = scene.layout.rows.iter().find(|r| Some(r.0) == row).map_or(scene.layout.heading, |r| r.1);
                at = offset + smithay::utils::Point::from(((area.x + 4) as f64 / scale, (area.y + area.h) as f64 / scale));
            }
        }
        let id = b.bundle.id;
        let window = w.clone();
        // Pointer dispatch holds the seat lock. Read grabs once it releases it.
        self.handle.insert_idle(move |state| {
            if state.lock.locked() || state.bundles.of(window.id()).is_none_or(|b| b.id != id) {
                return;
            }
            let Some(loc) = state.space.element_location(&window) else { return };
            let Some(output) = state.window_output(&window) else { return };
            let Some(geo) = state.space.output_geometry(&output) else { return };
            let p = loc.to_f64() + at - geo.loc.to_f64();
            let ticket = state.reserve_bundle_menu(&window, row);
            state.spawn_program("olo-palette", &["--bundle-menu", &window.id().to_string(), &p.x.round().to_string(), &p.y.round().to_string(), &output.name(), &ticket.to_string()]);
        });
    }

    pub(super) fn show_tabs_menu(&self, w: &WindowElement) {
        let Some(scene) = self.bundles.record(w.id()).and_then(|r| r.view.shown.as_ref()) else { return };
        let Some((_, button, _)) = scene.layout.buttons.iter().find(|b| b.0 == panel::Hit::Show) else { return };
        let Some(loc) = self.space.element_location(w) else { return };
        let Some(output) = self.window_output(w) else { return };
        let Some(geo) = self.space.output_geometry(&output) else { return };
        let at = loc + w.content_offset() - geo.loc;
        let scale = output.current_scale().fractional_scale();
        let x = at.x + (button.x as f64 / scale).round() as i32;
        let y = at.y + (button.y as f64 / scale).round() as i32;
        self.spawn_program("olo-palette", &["--bundle-show", &w.id().to_string(), &x.to_string(), &y.to_string(), &output.name()]);
    }
}
