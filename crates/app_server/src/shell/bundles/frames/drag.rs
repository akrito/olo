//! Drag a row or an exposed tab by its window ID. Until release only the outline changes.
//! Like a row menu, a drop needs the same live frame twice.

use super::*;
use crate::shell::deco;
use olo_theme::deco::TAB_HEIGHT;
use smithay::{
    desktop::space::SpaceElement,
    output::Output,
    utils::{Logical, Point, Rectangle},
};

type Rect = Rectangle<i32, Logical>;
type Position = Point<f64, Logical>;

pub(super) struct BundleDrag {
    owner: WindowElement,
    id: u64,
    start: Start,
    frame: Rect,
    active: bool,
    over: Option<DropAt>,
}

#[derive(PartialEq)]
enum Start {
    Row(Box<menu::Snapshot>),
    Outer { order: Vec<(u64, bool)>, bundle: Option<u64> },
}

#[derive(PartialEq)]
struct DropAt {
    output: Output,
    workspace: u32,
    area: Rect,
    rect: Rect,
    strip: Option<Strip>,
}

#[derive(PartialEq)]
struct Strip {
    target: WindowElement,
    frame: Rect,
    order: Vec<(u64, bool)>,
    bundle: Option<u64>,
    index: usize,
    mark: bool,
}

impl Drop for BundleDrag {
    fn drop(&mut self) {
        if let Some(at) = &self.over {
            preview::clear(&at.output);
        }
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    // Before the pointer takes its click grab. Only the row text starts
    // a drag. Checks, the range gesture and the scroll bar stay local.
    pub(crate) fn press_row(&mut self, w: &WindowElement) {
        if self.seat.get_keyboard().is_some_and(|k| k.modifier_state().shift) {
            return;
        }
        let id = {
            let d = w.decoration();
            let Some(slot) = &d.bundle else { return };
            if !slot.panel || !slot.face.ready() {
                return;
            }
            let p = d.pointer - deco::content_offset().to_f64();
            let s = slot.face.scale();
            let Some(panel::Hit::Row(id)) = slot.face.layout().hit(((p.x * s).floor() as i32, (p.y * s).floor() as i32)) else { return };
            id
        };
        let Some(frame) = self.space.element_geometry(w) else { return };
        let Some(start) = self.row_snapshot(w, id) else { return };
        self.bundles.bundle_drag = Some(BundleDrag { owner: w.clone(), id, frame, start: Start::Row(Box::new(start)), active: false, over: None });
    }

    pub(crate) fn has_bundle_strip(&self) -> bool {
        self.bundles.active() && self.space.elements().any(WindowElement::has_bundle)
    }

    // The ordinary tab drag takes a window out of its group as soon
    // as it leaves the strip. A bundle can be the destination even
    // when the source is a single window. In that case wait for release.
    pub(crate) fn press_outer_tab(&mut self, w: &WindowElement) {
        if !self.has_bundle_strip() {
            return;
        }
        let Some(frame) = self.space.element_geometry(w) else { return };
        let Some(start) = self.outer_snapshot(w) else { return };
        self.bundles.bundle_drag = Some(BundleDrag { owner: w.clone(), id: w.id(), frame, start, active: false, over: None });
    }

    pub(crate) fn dragging_outer_tab(&self, w: &WindowElement) -> bool {
        self.bundles.bundle_drag.as_ref().is_some_and(|d| matches!(d.start, Start::Outer { .. }) && d.owner == *w)
    }

    fn outer_snapshot(&self, w: &WindowElement) -> Option<Start> {
        if self.lock.locked()
            || self.twitch.is_some()
            || self.pointer_constrained
            || self.pointer.is_grabbed()
            || self.seat.get_keyboard().is_some_and(|k| k.is_grabbed())
            || self.seat.get_touch().is_some_and(|t| t.is_grabbed())
            || self.bundle_tab(w, false).keep_out.is_some()
            || self.space.elements().any(|child| blocks(child, w))
        {
            return None;
        }
        let bundle = self.bundles.of(w.id());
        let frame = if self.groups.has(w) {
            let frame = self.bundle_frame(w)?;
            frame.can_open().ok()?;
            if frame.front != w.id() || bundle.is_some_and(|b| b.contains(w.id())) {
                return None;
            }
            Some(frame)
        } else {
            None
        };
        let order = frame.map_or_else(|| vec![(w.id(), false)], |frame| frame.tabs.iter().map(|t| (t.id, bundle.is_some_and(|b| b.contains(t.id)))).collect());
        Some(Start::Outer { order, bundle: bundle.map(Bundle::id) })
    }

    pub(crate) fn move_bundle_drag(&mut self, w: &WindowElement, local: Position) -> bool {
        let Some(mut drag) = self.bundles.bundle_drag.take() else { return false };
        if drag.owner != *w {
            self.cancel_press(&drag);
            return false;
        }
        let p = drag.frame.loc.to_f64() + local;
        drag.active |= matches!(drag.start, Start::Outer { .. }) || !drag.frame.to_f64().contains(p);
        let active = drag.active;
        if active {
            let next = self.tab_destination(&drag, p);
            if next != drag.over {
                if let Some(old) = &drag.over
                    && next.as_ref().is_none_or(|new| new.output != old.output)
                {
                    preview::clear(&old.output);
                }
                if let Some(at) = &next {
                    let mut rect = at.rect;
                    rect.loc -= self.space.output_geometry(&at.output).unwrap().loc;
                    let shape = match &at.strip {
                        Some(s) if s.mark => preview::Shape::Mark,
                        Some(_) => preview::Shape::Insert,
                        None => preview::Shape::Window,
                    };
                    preview::show(&at.output, rect, shape);
                }
                drag.over = next;
                self.backend_data.wake(None);
            }
        }
        self.bundles.bundle_drag = Some(drag);
        active
    }

    // A surface can go away with the button still down. Its click
    // grab may end without a release reaching the decoration.
    pub(crate) fn check_bundle_drag(&mut self) {
        let Some(drag) = &self.bundles.bundle_drag else { return };
        if self.lock.locked()
            || !self.drag_owns_focus(drag)
            || self.space.element_geometry(&drag.owner) != Some(drag.frame)
            || !self.pointer.with_grab(|_, grab| grab.is::<smithay::input::pointer::ClickGrab<Self>>()).unwrap_or(false)
            || drag.over.as_ref().is_some_and(|at| self.space.output_geometry(&at.output).is_none())
        {
            self.cancel_bundle_drag();
        }
    }

    fn drag_owns_focus(&self, drag: &BundleDrag) -> bool {
        match drag.start {
            Start::Row(_) => self.focused_bundle().as_ref() == Some(&drag.owner) && self.bundles.of(drag.id).is_some_and(|b| b.contains(drag.id)),
            Start::Outer { .. } => self.focused_window().as_ref() == Some(&drag.owner),
        }
    }

    fn cancel_press(&mut self, drag: &BundleDrag) {
        if matches!(drag.start, Start::Row(_)) {
            self.bundle_input(&drag.owner, panel::Input::Cancel);
        }
    }

    pub(crate) fn cancel_bundle_drag(&mut self) -> bool {
        let Some(drag) = self.bundles.bundle_drag.take() else { return false };
        self.cancel_press(&drag);
        self.backend_data.wake(None);
        true
    }

    pub(crate) fn release_bundle_drag(&mut self, w: &WindowElement, left: bool) -> bool {
        let Some(mut drag) = self.bundles.bundle_drag.take() else { return false };
        if !drag.active && left && drag.owner == *w {
            return false;
        }
        self.cancel_press(&drag);
        if let Some(at) = drag.over.take() {
            preview::clear(&at.output);
            self.backend_data.wake(None);
            if left && drag.owner == *w {
                let p = drag.frame.loc.to_f64() + w.decoration().pointer;
                // The release still holds the pointer lock. A new grab
                // before the idle callback invalidates the snapshot.
                self.handle.insert_idle(move |state| state.drop_frame_tab(drag, at, p));
            }
        }
        true
    }

    fn tab_destination(&self, drag: &BundleDrag, p: Position) -> Option<DropAt> {
        if matches!(drag.start, Start::Row(_)) && drag.frame.to_f64().contains(p) {
            return None;
        }
        let output = self.space.output_under(p).next()?.clone();
        let area = self.usable_area(&output)?;
        if !area.to_f64().contains(p) || self.space.element_geometry(&drag.owner)? != drag.frame {
            return None;
        }
        let workspace = self.showing(&output);
        for w in self.space.elements().rev() {
            // The press already raised the dragged tab in Space. Until
            // the next paint, behind can still name the previous front.
            if w.meta().covered.get() || (w != &drag.owner && w.decoration().behind) {
                continue;
            }
            let Some(frame) = self.space.element_geometry(w) else { continue };
            if !frame.to_f64().contains(p) {
                continue;
            }
            if p.y >= (frame.loc.y + TAB_HEIGHT) as f64 {
                if w.is_in_input_region(&(p - frame.loc.to_f64())) {
                    return None;
                }
                continue;
            }
            let (strip, rect) = self.strip_target(w, frame, p, matches!(drag.start, Start::Outer { .. }))?;
            return Some(DropAt { output, workspace, area, rect, strip: Some(strip) });
        }
        let size = (drag.frame.size.w.min(area.size.w), drag.frame.size.h.min(area.size.h)).into();
        let mut rect = Rectangle::new(p.to_i32_round() - Point::from((32, TAB_HEIGHT / 2)), size);
        rect.loc.x = rect.loc.x.clamp(area.loc.x, area.loc.x + area.size.w - rect.size.w);
        rect.loc.y = rect.loc.y.clamp(area.loc.y, area.loc.y + area.size.h - rect.size.h);
        Some(DropAt { output, workspace, area, rect, strip: None })
    }

    fn strip_target(&self, w: &WindowElement, frame: Rect, p: Position, outer: bool) -> Option<(Strip, Rect)> {
        if self.bundle_tab(w, false).keep_out.is_some() || self.space.elements().any(|child| blocks(child, w)) {
            return None;
        }
        let mut tabs = groups::in_tab_order(&self.groups.mates(w));
        if tabs.is_empty() {
            tabs.push(w.clone());
        }
        let bundle = self.bundles.of(w.id());
        let order = tabs.iter().map(|t| (t.id(), bundle.is_some_and(|b| b.contains(t.id())))).collect();
        let mut index = tabs.len();
        let mut x = w.decoration().bundle.as_ref().map_or(0, |s| s.face.width);
        let at = p.x - frame.loc.x as f64;
        if at < f64::from(x) {
            if !outer || bundle.is_none_or(|b| b.count() == 0) {
                return None;
            }
            if at < f64::from(panel::MARK_END) {
                let rect = Rectangle::new(frame.loc, (panel::MARK_END.min(x), TAB_HEIGHT).into());
                return Some((Strip { target: w.clone(), frame, order, index, bundle: bundle.map(Bundle::id), mark: true }, rect));
            }
        }
        for (i, t) in tabs.iter().enumerate() {
            if bundle.is_some_and(|b| b.contains(t.id())) {
                continue;
            }
            let (title, size) = (t.window_label(), t.content_size());
            let tab = t.decoration().tab_layout(&title, size);
            if at < f64::from(tab.x + tab.width / 2) {
                index = i;
                x = tab.x;
                break;
            }
            x = tab.x + tab.width;
        }
        let rect = Rectangle::new(frame.loc + Point::from(((x - 1).clamp(0, (frame.size.w - 3).max(0)), 0)), (3, TAB_HEIGHT).into());
        Some((Strip { target: w.clone(), frame, order, index, bundle: bundle.map(Bundle::id), mark: false }, rect))
    }

    // Only permute the exposed slots. A later Show All puts each hidden
    // window back at the same index even when its neighbours changed.
    fn reorder_exposed(&mut self, strip: &Strip, w: &WindowElement) {
        let mut tabs = groups::in_tab_order(&self.groups.mates(w));
        let mut visible = Vec::new();
        let mut index = 0;
        for (i, (tab, (_, hidden))) in tabs.iter().zip(&strip.order).enumerate() {
            if !hidden && tab != w {
                visible.push(tab.clone());
                if i < strip.index {
                    index += 1;
                }
            }
        }
        visible.insert(index, w.clone());
        for ((slot, _), tab) in tabs.iter_mut().zip(&strip.order).filter(|(_, (_, hidden))| !hidden).zip(visible) {
            *slot = tab;
        }
        groups::set_tab_order(&tabs);
        self.bundles.changed();
        self.backend_data.wake(None);
    }

    fn drop_frame_tab(&mut self, drag: BundleDrag, at: DropAt, p: Position) {
        let valid = match &drag.start {
            Start::Row(snapshot) => self.row_snapshot(&drag.owner, drag.id).as_ref() == Some(snapshot.as_ref()),
            Start::Outer { .. } => self.outer_snapshot(&drag.owner).as_ref() == Some(&drag.start),
        };
        if !valid || !self.drag_owns_focus(&drag) || self.tab_destination(&drag, p).as_ref() != Some(&at) {
            return;
        }
        let Some(w) = self.window_by_id(drag.id) else { return };
        if let Some(strip) = at.strip {
            let target = &strip.target;
            if self.groups.has(target) && !self.bundle_frame(target).is_some_and(|f| f.can_open().is_ok() && f.front == target.id()) {
                return;
            }
            let same = strip.order.iter().any(|(id, _)| *id == w.id());
            if same && !strip.mark {
                self.reorder_exposed(&strip, &w);
                return;
            }
            if !same {
                if !self.put_in_group(&w, target, Some(strip.index)) {
                    return;
                }
                self.move_to_workspace(&w, at.workspace);
                self.expose_bundle_window(&w);
                self.focus_window(&w);
            }
            if strip.mark {
                if !same {
                    self.sync_groups();
                    self.bundles.changed();
                    self.sync_bundles(&self.window_infos(), true);
                }
                if let Some(frame) = self.bundle_frame(&w)
                    && let Some(record) = self.bundles.record_mut(w.id())
                    && Some(record.bundle.id()) == strip.bundle
                    && record.bundle.put(&frame, w.id()).is_ok()
                {
                    self.select_bundle(&w);
                }
            }
        } else {
            if self.groups.has(&w) && !self.ungroup_window(&w) {
                return;
            }
            self.move_to_display_workspace(&w, &at.output, at.workspace);
            self.glide_stop(&w);
            self.set_frame(&w, at.rect, false);
            self.focus_window(&w);
        }
        self.bundles.changed();
    }
}
