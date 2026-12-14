//! A tip belongs to one drawing of the frame. A new mask, another row
//! or a superseded paint request must take the old words off the screen.

use super::*;
use crate::shell::deco::{self, Part};
use panel::Hit;
use smithay::utils::{Physical, Point, Size};

#[derive(Clone, Copy, PartialEq)]
enum At {
    Tab,
    Heading,
    Row(u64),
}

pub(super) struct Tip {
    at: At,
    pointer: bool,
    screen: Size<i32, Physical>,
    margin: i32,
    scene: Weak<Scene>,
    pub(super) picture: OnceLock<(i32, i32, twitcher::Picture)>,
}

impl Tip {
    // The panel worker measures every cell when painting it, so it also
    // knows which labels need a tip. Keep at most one plate per frame.
    pub(super) fn draw(&self) {
        let Some(scene) = self.scene.upgrade() else { return };
        let Some(done) = scene.pictures.get() else { return };
        let scale = scene.scale;
        let top = (deco::content_offset().y as f64 * scale).round() as i32;
        let mut mark = Default::default();
        let (y, h, text) = match self.at {
            At::Tab if done.tab_cut => (0, top, scene.panel.name.clone()),
            At::Heading if done.cuts.heading => (top + scene.layout.heading.y, scene.layout.heading.h, scene.panel.name.clone()),
            At::Row(id) if done.cuts.rows.contains(&id) => {
                let Some((_, area, _)) = scene.layout.rows.iter().find(|r| r.0 == id) else { return };
                let Some(row) = scene.panel.rows.iter().find(|r| r.id == id) else { return };
                mark = row.mark.clone();
                let value = format!("{}  ·  {}", row.name, row.app).replace(char::is_control, " ");
                (top + area.y, area.h, value)
            }
            _ => return,
        };
        let max_w = self.screen.w - 2 * self.margin;
        if let Some(pm) = crate::tabtip::bundle_plate(&theme::palette(), &text, &mark, max_w, self.screen.h - 2 * self.margin, scale) {
            let _ = self.picture.set((y, h, twitcher::gpu(&pm)));
        }
    }
}

impl Face {
    pub(crate) fn tip(&self, origin: Point<i32, Physical>, focused: bool) -> Option<(Point<i32, Physical>, twitcher::Picture)> {
        let tip = self.tip.borrow();
        let tip = tip.as_ref()?;
        if !focused && !tip.pointer {
            return None;
        }
        let (y, h, picture) = tip.picture.get()?;
        let margin = tip.margin;
        let gap = margin / 2;
        let x = (origin.x + margin).clamp(margin, (tip.screen.w - margin - picture.1.w).max(margin));
        let top = origin.y + y;
        let mut at = top + h + gap;
        if at + picture.1.h > tip.screen.h - margin {
            at = top - picture.1.h - gap;
        }
        Some(((x, at.max(margin)).into(), picture.clone()))
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    pub(crate) fn point_bundle(&mut self, w: &WindowElement) {
        if let Some(record) = self.bundles.record_mut(w.id()) {
            record.view.keyboard_tip = false;
        }
        self.bundle_tip(w);
    }

    pub(super) fn bundle_tip(&mut self, w: &WindowElement) {
        let d = w.decoration();
        let Some(slot) = &d.bundle else { return };
        let face = slot.face.clone();
        let scene = face.scene.borrow();
        let Some(s) = scene.as_ref() else { return };
        let keyboard = slot.panel && self.bundles.record(w.id()).is_some_and(|r| r.view.keyboard_tip);
        let pointer = !keyboard && matches!(d.hover, Part::Bundle | Part::Panel);
        let row = |hit| match hit {
            Some(Hit::Row(id) | Hit::Check(id)) => Some(At::Row(id)),
            _ => None,
        };
        let at = if d.pressed != Part::None || s.panel.editing() {
            None
        } else if keyboard {
            row(s.panel.focus)
        } else if d.hover == Part::Bundle {
            Some(At::Tab)
        } else if slot.panel && d.hover == Part::Panel {
            let p = d.pointer - deco::content_offset().to_f64();
            let point = ((p.x * s.scale).floor() as i32, (p.y * s.scale).floor() as i32);
            if s.layout.heading.contains(point) { Some(At::Heading) } else { row(s.layout.hit(point)) }
        } else if slot.panel && d.hover == Part::None && s.panel.filter.is_empty() {
            Some(At::Heading)
        } else {
            None
        };
        drop(d);
        let at = at.filter(|&at| {
            s.pictures.get().is_none_or(|done| match at {
                At::Tab => done.tab_cut,
                At::Heading => done.cuts.heading,
                At::Row(id) => done.cuts.rows.contains(&id),
            })
        });
        let mut current = face.tip.borrow_mut();
        if current.as_ref().is_some_and(|t| Some(t.at) == at && t.pointer == pointer) {
            return;
        }
        if current.take().is_some() {
            self.backend_data.wake(None);
        }
        let Some(at) = at else { return };
        let Some(geo) = self.window_output(w).and_then(|o| self.space.output_geometry(&o)) else { return };
        let screen = geo.size.to_physical_precise_round(s.scale);
        let request = Arc::new(Tip { at, pointer, screen, margin: (crate::tabtip::MARGIN * s.scale).round() as i32, scene: Arc::downgrade(s), picture: OnceLock::new() });
        self.queue_paint(Work::Tip(Arc::downgrade(&request)));
        *current = Some(request);
    }
}
