//! A selected bundle takes the keyboard away from the Wayland client.
//! Keep a real focus target so a layer or the lock screen can give it back.

use super::*;
use crate::focus::KeyboardFocusTarget;
use olo_protocol::TabOrder;
use panel::{Input, Navigation, Response};
use smithay::input::keyboard::Keysym;

#[derive(Default)]
pub(super) struct View {
    pub(super) order: TabOrder,
    pub(super) keyboard_tip: bool,
    displayed: Vec<u64>,
    deferred: bool,
    pub(super) navigation: Navigation,
    pub(super) shown: Option<std::sync::Arc<super::display::Scene>>,
}

impl View {
    pub(super) fn clear(&mut self) {
        *self = Self { order: self.order, ..Default::default() };
    }

    pub(super) fn release_order(&mut self) {
        self.displayed.clear();
        self.deferred = false;
    }

    // Start from strip order every time. Both sorts are stable. While the
    // pointer is over the list, keep the old slots even if a title changes.
    pub(super) fn arrange(&mut self, rows: &mut [Row], pointed: bool) {
        if self.order == TabOrder::Strip {
            return;
        }
        let compare = olo_kit_base::files::name_comparison(olo_kit_base::words::current().code);
        rows.sort_by(|a, b| if self.order == TabOrder::Name { compare(&a.name, &b.name) } else { compare(&a.app, &b.app) });
        self.deferred = pointed && !self.displayed.is_empty() && self.displayed.iter().copied().ne(rows.iter().map(|r| r.id));
        if self.deferred {
            let positions: BTreeMap<_, _> = self.displayed.iter().enumerate().map(|(i, &id)| (id, i)).collect();
            rows.sort_by_key(|r| positions.get(&r.id).copied().unwrap_or(usize::MAX));
        }
        self.displayed.clear();
        self.displayed.extend(rows.iter().map(|r| r.id));
    }
}

/// A window can stay exposed on the strip while the panel covers its content.
pub(crate) struct Slot {
    pub hidden: bool,
    pub panel: bool,
    pub face: std::rc::Rc<super::display::Face>,
}

impl WindowElement {
    pub(crate) fn frame_keyboard(&self) -> bool {
        self.decoration().bundle.as_ref().is_some_and(|slot| slot.hidden || slot.panel)
    }

    pub(crate) fn has_bundle(&self) -> bool {
        self.decoration().bundle.is_some()
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    pub(crate) fn focused_bundle(&self) -> Option<WindowElement> {
        let KeyboardFocusTarget::Bundle(w) = self.seat.get_keyboard()?.current_focus()? else { return None };
        Some(w)
    }

    pub(super) fn select_bundle(&mut self, w: &WindowElement) {
        self.attach_tabs(w);
        self.focus_window(w);
        self.backend_data.wake(None);
    }

    pub(crate) fn expose_bundle_window(&mut self, w: &WindowElement) {
        self.bundles.reveal(w.id());
        if w.has_bundle() {
            // A parked stack has no live group yet. Drop the covering
            // slot now so a direct activation can take the keyboard.
            w.decoration().bundle = None;
            self.attach_tabs(w);
        }
    }

    /// A split or a close can leave an exposed window where the panel
    /// was. Only change focus if the keyboard was on that frame.
    pub(super) fn refresh_bundle_focus(&mut self) {
        for w in self.space.elements() {
            if w.has_bundle() && self.bundles.of(w.id()).is_none_or(|b| b.count() == 0) {
                w.decoration().bundle = None;
            }
        }
        self.refresh_panels(true);
        let keyboard = self.seat.get_keyboard().unwrap();
        if self.lock.locked() || keyboard.is_grabbed() {
            return;
        }
        let Some(w) = self.focused_bundle().or_else(|| self.focused_window()) else { return };
        if self.space.element_location(&w).is_some() && w.frame_keyboard() != self.focused_bundle().is_some() {
            keyboard.set_focus(self, Some(w.into()), smithay::utils::SERIAL_COUNTER.next_serial());
        }
    }

    pub(crate) fn open_bundle(&mut self, w: &WindowElement) -> Result<(), Block> {
        let frame = self.bundle_frame(w).ok_or(Block::Changed)?;
        let front = self.window_by_id(frame.front).ok_or(Block::Changed)?;
        let record = self.bundles.record_mut(w.id()).ok_or(Block::Changed)?;
        if !frame.same_group(&record.bundle) {
            return Err(Block::Changed);
        }
        record.bundle.open(&frame)?;
        self.select_bundle(&front);
        Ok(())
    }

    pub(crate) fn cycle_bundle(&mut self, w: &WindowElement, back: bool) {
        let Some(b) = self.bundles.of(w.id()) else { return };
        let mut tabs = vec![Target::Bundle];
        tabs.extend(groups::in_tab_order(&self.groups.mates(w)).iter().filter(|m| !b.contains(m.id())).map(|m| Target::Window(m.id())));
        let Some(at) = tabs.iter().position(|t| *t == b.target()) else { return };
        match tabs[(at + if back { tabs.len() - 1 } else { 1 }) % tabs.len()] {
            Target::Bundle => {
                let _ = self.open_bundle(w);
            }
            Target::Window(id) => {
                if let Some(mate) = self.window_by_id(id) {
                    self.restore(&mate);
                }
            }
        }
    }

    pub(crate) fn panel_pointer(&mut self, w: &WindowElement, event: fn(i32, i32) -> Input) {
        let d = w.decoration();
        let Some(slot) = &d.bundle else { return };
        let scale = slot.face.scale();
        let offset = crate::shell::deco::content_offset();
        let p = d.pointer - offset.to_f64();
        let input = event((p.x * scale).floor() as i32, (p.y * scale).floor() as i32);
        drop(d);
        self.bundle_input(w, input);
    }

    pub(crate) fn leave_panel(&mut self, w: &WindowElement) {
        if self.bundles.record(w.id()).is_some_and(|r| r.view.deferred) {
            self.attach_tabs(w);
            self.backend_data.wake(None);
        }
    }

    pub(crate) fn bundle_key(&mut self, w: &WindowElement, sym: Keysym, shift: bool) {
        if sym == Keysym::Menu || (shift && sym == Keysym::F10) {
            self.bundle_context(w, true);
        } else {
            self.bundle_input(w, Input::Key(sym, shift));
        }
    }

    pub(crate) fn bundle_input(&mut self, w: &WindowElement, input: Input) {
        let Some(record) = self.bundles.record_mut(w.id()) else { return };
        if record.bundle.target() != Target::Bundle {
            return;
        }
        let view = &mut record.view;
        if matches!(input, Input::Down(..) | Input::RangeDown(..)) && !w.decoration().bundle.as_ref().is_some_and(|slot| slot.face.ready()) {
            return;
        }
        let Some(scene) = &view.shown else { return };
        view.keyboard_tip = matches!(input, Input::Key(..));
        let response = view.navigation.input(&scene.panel, &scene.layout, input);
        // Pointer and touch dispatch hold the seat lock until the event
        // returns. Check the group and take focus outside that lock.
        if matches!(response, Response::Rename(_)) {
            // Only Return commits. Its keyboard callback has already
            // released the seat lock. Finish before the next keystroke.
            let id = record.bundle.id;
            self.finish_bundle_input(w, id, response);
        } else if matches!(response, Response::Show(_) | Response::All | Response::Escape | Response::Menu) {
            let id = record.bundle.id;
            let window = w.clone();
            self.handle.insert_idle(move |state| state.finish_bundle_input(&window, id, response));
        } else if response == Response::Redraw {
            self.attach_tabs(w);
            self.backend_data.wake(None);
        }
    }

    fn finish_bundle_input(&mut self, w: &WindowElement, id: u64, response: Response) {
        let Some(frame) = self.bundle_frame(w) else { return };
        if self.focused_bundle().as_ref() != Some(w) {
            return;
        }
        let Some(record) = self.bundles.record_mut(w.id()) else { return };
        if record.bundle.id != id || record.bundle.target() != Target::Bundle || !frame.same_group(&record.bundle) || frame.hold.is_some() || self.lock.locked() {
            return;
        }
        let target = match response {
            Response::None | Response::Redraw => return,
            Response::Rename(name) => {
                if !record.view.navigation.editing() {
                    return;
                }
                record.view.navigation.end_edit();
                // Accepting the initial automatic name leaves it automatic.
                if !record.bundle.custom.is_empty() || name.trim() != record.bundle.automatic_name(crate::twitcher::app_label) {
                    record.bundle.rename(&name);
                }
                // The other frame with this name may need a suffix now,
                // or may have lost its last namesake.
                self.refresh_panels(true);
                self.backend_data.wake(None);
                return;
            }
            Response::Menu => return self.show_tabs_menu(w),
            Response::Escape => record.bundle.escape(&self.recent),
            Response::All => record.bundle.show_all(&self.recent),
            Response::Show(ids) => {
                let Some(target) = record.bundle.show(&ids) else { return };
                target
            }
        };
        if let Target::Window(id) = target
            && let Some(window) = self.window_by_id(id)
        {
            self.restore(&window);
        }
    }
}
