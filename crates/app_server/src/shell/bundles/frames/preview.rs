//! A window outline or an insertion line. Neither the window nor a
//! picture of its content moves under the pointer.

use smithay::{
    backend::renderer::{
        element::{Id, Kind, solid::SolidColorRenderElement},
        utils::CommitCounter,
    },
    output::Output,
    utils::{Logical, Physical, Rectangle},
};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Window,
    Insert,
    Mark,
}

struct Picture {
    rect: Rectangle<i32, Logical>,
    shape: Shape,
    ids: [Id; 5],
    commit: CommitCounter,
}

#[derive(Default)]
struct Slot(olo_sync::Mutex<Option<Picture>>);

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn show(output: &Output, rect: Rectangle<i32, Logical>, shape: Shape) {
    output.user_data().insert_if_missing_threadsafe(Slot::default);
    let mut slot = output.user_data().get::<Slot>().unwrap().0.lock().unwrap();
    let picture = slot.get_or_insert_with(|| Picture { rect, shape, ids: std::array::from_fn(|_| Id::new()), commit: CommitCounter::default() });
    if picture.rect != rect || picture.shape != shape {
        picture.rect = rect;
        picture.shape = shape;
        picture.commit.increment();
    }
    ACTIVE.store(true, Ordering::Relaxed);
}

pub(super) fn clear(output: &Output) {
    ACTIVE.store(false, Ordering::Relaxed);
    if let Some(slot) = output.user_data().get::<Slot>() {
        slot.0.lock().unwrap().take();
    }
}

pub(crate) fn elements(output: &Output) -> Vec<SolidColorRenderElement> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let Some(slot) = output.user_data().get::<Slot>() else { return Vec::new() };
    let slot = slot.0.lock().unwrap();
    let Some(picture) = slot.as_ref() else { return Vec::new() };
    let scale = output.current_scale().fractional_scale();
    let rect: Rectangle<i32, Physical> = picture.rect.to_physical_precise_round(scale);
    let (x, y, w, h) = (rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);
    let line = (2.0 * scale).round() as i32;
    let c = crate::theme::palette().keyboard_navigation;
    let element = |i: usize, area, a: f32| {
        let channel = |component: u8| component as f32 / 255.0 * a;
        SolidColorRenderElement::new(picture.ids[i].clone(), area, picture.commit, [channel(c[0]), channel(c[1]), channel(c[2]), a], Kind::Unspecified)
    };
    if picture.shape == Shape::Insert || w <= 2 * line || h <= 2 * line {
        return vec![element(0, rect, 1.)];
    }
    let part = |x, y, w, h| Rectangle::new((x, y).into(), (w, h).into());
    vec![
        element(0, part(x, y, w, line), 1.),
        element(1, part(x, y + h - line, w, line), 1.),
        element(2, part(x, y + line, line, h - 2 * line), 1.),
        element(3, part(x + w - line, y + line, line, h - 2 * line), 1.),
        element(4, part(x + line, y + line, w - 2 * line, h - 2 * line), if picture.shape == Shape::Mark { 0.35 } else { 0.12 }),
    ]
}
