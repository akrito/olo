//! Prepare one drawing per display scale. The tab, tip and lists share it.
use super::{AnvilState, Backend, WindowElement};
use olo_emoji::{ColorFont, WindowBackground};
use smithay::reexports::calloop::channel;
use std::sync::{Arc, Weak, mpsc};
use tiny_skia::Pixmap;

pub(crate) struct Request {
    id: u64,
    sequence: String,
    sizes: Vec<u32>,
}

pub(crate) type Worker = std::cell::OnceCell<mpsc::Sender<Weak<Request>>>;

struct Glyph {
    side: u32,
    light: Pixmap,
    dark: Option<Pixmap>,
}

fn side(scale: f64) -> u32 {
    (13. * scale).round() as u32
}

impl Glyph {
    fn new(sequence: &str, side: u32) -> Option<Self> {
        let image = |background| {
            let data = ColorFont::system()?.window_name(sequence, side, background)?;
            Pixmap::from_vec(data.rgba, tiny_skia::IntSize::from_wh(data.width, data.height)?)
        };
        if let Some(light) = image(WindowBackground::Light) {
            let dark = WindowBackground::has_colours(sequence).then(|| image(WindowBackground::Dark)).flatten();
            return Some(Self { side, light, dark });
        }
        let light = crate::text::window_glyph(sequence, side, 0)?;
        let dark = crate::text::window_glyph(sequence, side, 255).filter(|d| d.data() != light.data());
        // A text font can show the first letter of a flag or joined emoji alone.
        if dark.is_some() && sequence.chars().filter(|c| !matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{fe0e}')).count() > 1 {
            return None;
        }
        Some(Self { side, light, dark })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Mark(Option<Arc<[Glyph]>>);

impl std::fmt::Debug for Mark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mark")
    }
}

impl PartialEq for Mark {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for Mark {}

impl Mark {
    pub(crate) fn width(&self) -> i32 {
        if self.0.is_some() { 16 } else { 0 }
    }

    fn glyph(&self, scale: f64) -> Option<&Glyph> {
        self.0.as_ref()?.iter().find(|g| g.side == side(scale))
    }

    pub(crate) fn advance(&self, scale: f64) -> i32 {
        if self.glyph(scale).is_some() { (16. * scale).round() as i32 } else { 0 }
    }

    pub(crate) fn draw(&self, pm: &mut Pixmap, x: i32, centre: f32, scale: f64, ink: olo_theme::Rgba) -> i32 {
        let Some(g) = self.glyph(scale) else { return 0 };
        let picture = if olo_theme::luminance(ink) > 0.5 { g.dark.as_ref().unwrap_or(&g.light) } else { &g.light };
        let left = x + (g.side as i32 - picture.width() as i32) / 2;
        let top = (centre - picture.height() as f32 / 2.).round() as i32;
        pm.draw_pixmap(left, top, picture.as_ref(), &Default::default(), Default::default(), None);
        self.advance(scale)
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    pub(super) fn prepare_mark(&self, window: &WindowElement, sequence: Option<&str>) {
        let mut deco = window.decoration();
        let Some(sequence) = sequence else { return deco.clear_mark() };
        let mut sizes: Vec<_> = self.space.outputs().map(|o| side(o.current_scale().fractional_scale())).collect();
        sizes.sort_unstable();
        sizes.dedup();
        if let Some(old) = &deco.requested_mark
            && old.sequence == sequence
        {
            if old.sizes == sizes {
                return;
            }
        } else {
            deco.clear_mark();
        }
        let worker = self.window_marks.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Weak<Request>>();
            let (done, ready) = channel::channel::<(Arc<Request>, Mark)>();
            self.handle.insert_source(ready, |event, _, state| {
                let channel::Event::Msg((job, mark)) = event else { return };
                let Some(w) = state.window_by_id(job.id).or_else(|| state.waiting_for_display.iter().find(|w| w.id() == job.id).cloned()) else { return };
                let mut deco = w.decoration();
                if !deco.requested_mark.as_ref().is_some_and(|r| Arc::ptr_eq(r, &job)) {
                    return;
                }
                deco.mark = mark;
                drop(deco);
                state.bundles.changed();
                state.overview_names_changed();
                state.backend_data.wake(None);
            }).expect("window emoji channel");
            std::thread::spawn(move || {
                for weak in rx {
                    let Some(job) = weak.upgrade() else { continue };
                    let drawings: Vec<_> = job.sizes.iter().filter_map(|&s| Glyph::new(&job.sequence, s)).collect();
                    let mark = Mark((!drawings.is_empty()).then(|| drawings.into()));
                    if done.send((job, mark)).is_err() {
                        break;
                    }
                }
            });
            tx
        });
        let job = Arc::new(Request { id: window.id(), sequence: sequence.into(), sizes });
        let _ = worker.send(Arc::downgrade(&job));
        deco.requested_mark = Some(job);
    }
}
