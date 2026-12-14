//! An emoji beside a window name. The app icon keeps its own column.

use crate::{icons, style, theme};
use olo_emoji::{ColorFont, WindowBackground};
use olo_interface::{Corners, Painter, Pixels, Point, RenderImage, SharedString};
use olo_sync::Mutex;
use std::{
    num::NonZeroUsize,
    sync::{Arc, OnceLock},
};

pub const SIDE: f32 = 13.0;
pub const ADVANCE: f32 = SIDE + 3.0;

/// Call on a worker. Cancelling leaves the caller's draft alone.
pub fn pick() -> Option<String> {
    let out = crate::emoji_output(&["--pick", "--window-name"])?;
    if !out.status.success() {
        return None;
    }
    let picked = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!picked.is_empty()).then_some(picked)
}

/// Ask on a worker whether the kit draws one complete glyph, and whether it has colour.
pub fn kit_shapes() -> impl Fn(&str) -> Option<bool> {
    let ts = crate::text_system();
    let font = crate::style::ui_font(crate::FontWeight::NORMAL);
    move |cluster: &str| {
        let run = crate::TextRun { len: cluster.len(), font: font.clone(), color: Default::default(), background_color: None, underline: None, strikethrough: None, size: None };
        let line = ts.layout_line_now(cluster, crate::px(24.0), &[run]);
        // (What joins or chooses a look draws nothing of its own.)
        let mut drawn = line.runs.iter().flat_map(|r| r.glyphs.iter().map(move |g| (r.font_id, g))).filter_map(|(font, g)| {
            let ch = cluster.get(g.index..)?.chars().next()?;
            (!matches!(ch, '\u{200d}' | '\u{fe0f}' | '\u{fe0e}')).then_some((font, ch, g.is_emoji))
        });
        match (drawn.next(), drawn.next()) {
            (Some((font, ch, colour)), None) if ts.glyph_for_char(font, ch).is_some() => Some(colour),
            _ => None,
        }
    }
}

/// Joiners and variation selectors have no picture of their own.
pub fn visible_codepoints(cluster: &str) -> usize {
    cluster.chars().filter(|c| !matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{fe0e}')).count()
}

type Key = (SharedString, u32, WindowBackground);
type Entry = Arc<OnceLock<Glyph>>;

enum Glyph {
    Picture(Arc<RenderImage>),
    Text,
    Missing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Drawn {
    Loading,
    Painted,
    Missing,
}

fn load((sequence, pixels, background): &Key) -> Glyph {
    if let Some(img) = ColorFont::system().and_then(|font| font.window_name(sequence, *pixels, *background))
        && let Some(picture) = icons::to_render_image(olo_xdg::Image { width: img.width, height: img.height, rgba: img.rgba, premultiplied: true }, *pixels)
    {
        return Glyph::Picture(picture);
    }
    // A bitmap font can draw a flag or family as a single colour glyph.
    // A plain font drawing only the first character loses the rest.
    if kit_shapes()(sequence).is_some_and(|colour| colour || visible_codepoints(sequence) == 1) { Glyph::Text } else { Glyph::Missing }
}

fn cache() -> &'static Mutex<lru::LruCache<Key, Entry>> {
    static CACHE: OnceLock<Mutex<lru::LruCache<Key, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(lru::LruCache::new(NonZeroUsize::new(256).unwrap())))
}

// The worker fills only its own entry. A late result can't evict a newer one.
fn request(key: Key) -> Entry {
    let mut entries = cache().lock().unwrap();
    if let Some(entry) = entries.get(&key) {
        return entry.clone();
    }
    if WindowBackground::has_colours(&key.0) {
        let other = if key.2 == WindowBackground::Light { WindowBackground::Dark } else { WindowBackground::Light };
        if let Some(entry) = entries.get(&(key.0.clone(), key.1, other))
            && matches!(entry.get(), Some(Glyph::Text | Glyph::Missing))
        {
            return entry.clone();
        }
    }
    let entry = Entry::default();
    entries.put(key.clone(), entry.clone());
    drop(entries);
    let pending = entry.clone();
    olo_app::pool::run(move || {
        let _ = pending.set(load(&key));
        icons::wake();
    })
    .detach();
    entry
}

#[cfg(test)]
pub(crate) fn wait_for_mark(sequence: &SharedString, scale: f32) {
    request((sequence.clone(), (SIDE * scale).round() as u32, WindowBackground::Light)).wait();
}

/// Reserve the mark while it loads. Both palettes use the same glyphs.
pub(crate) fn advance(sequence: &SharedString, scale: f32) -> f32 {
    let pixels = (SIDE * scale).round() as u32;
    let entries = cache().lock().unwrap();
    for background in [WindowBackground::Light, WindowBackground::Dark] {
        if let Some(Glyph::Missing) = entries.peek(&(sequence.clone(), pixels, background)).and_then(|e| e.get()) {
            return 0.0;
        }
    }
    ADVANCE
}

/// Paint at the centre of the capitals. Use the ink chosen for the actual
/// fill, including when the pointer highlights a menu row.
pub fn paint(g: &mut Painter, centre: Point<Pixels>, sequence: &SharedString, side: f32, fill: olo_theme::Rgba) -> Drawn {
    let scale = g.scale_factor();
    let pixels = (side * scale).round() as u32;
    let ink = theme::palette().ink_on(fill);
    let background = if WindowBackground::has_colours(sequence) && olo_theme::luminance(ink) > 0.5 { WindowBackground::Dark } else { WindowBackground::Light };
    let entry = request((sequence.clone(), pixels, background));
    match entry.get() {
        None => {
            g.paint_unfinished();
            Drawn::Loading
        }
        Some(Glyph::Missing) => Drawn::Missing,
        Some(Glyph::Text) => {
            let font = style::ui_font(crate::FontWeight::NORMAL);
            let width = f32::from(style::text_width(sequence.clone(), side, font.clone()));
            let size = if width > side { side * side / width } else { side };
            style::label(g, centre.x, centre.y, style::Align::Center, sequence.clone(), size, font, style::c(ink));
            Drawn::Painted
        }
        Some(Glyph::Picture(image)) => {
            let size = image.size(0);
            let bounds = style::snap_centred(g, centre, size.width.0 as f32 / scale, size.height.0 as f32 / scale);
            if g.paint_image(bounds, Corners::default(), image.clone(), 0, false).is_ok() { Drawn::Painted } else { Drawn::Missing }
        }
    }
}
