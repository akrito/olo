//! Text for app_server's own drawing (window tab titles), via cosmic-text
//! onto tiny-skia pixmaps.
//!
//! Each thread that draws or measures text has a font system of its own
//! (made the first time from one database of the fonts, found once), so
//! none ever waits on another's: the main loop measuring a new tab's
//! title once waited on the tab worker drawing five others (a held lock,
//! the loop stalled up to 13 ms as windows opened).

use std::{cell::RefCell, sync::OnceLock};

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};
use tiny_skia::Pixmap;

struct Fonts {
    system: FontSystem,
    cache: SwashCache,
    ui_family: String,
}

/// The fonts, found once (scanning the system's takes a while: `warm_up`
/// does it off the loop): their database and locale, and the family tabs
/// are in.
struct Base {
    locale: String,
    db: cosmic_text::fontdb::Database,
    ui_family: String,
}

fn base() -> &'static Base {
    static BASE: OnceLock<Base> = OnceLock::new();
    BASE.get_or_init(|| {
        let (locale, mut db) = font_db();
        let ui_family = olo_theme::fonts::UI.iter().find(|name| db.faces().any(|f| f.families.iter().any(|(fam, _)| fam == *name))).map(|s| s.to_string()).unwrap_or_else(|| "sans-serif".into());
        // The tab family's faces read once and shared by every thread's
        // font system (mapped, not copied each time).
        let ids: Vec<_> = db.faces().filter(|f| f.families.iter().any(|(fam, _)| *fam == ui_family)).map(|f| f.id).collect();
        for id in ids {
            // SAFETY: font files aren't changed under a running
            // app_server (Olo's own are its install's).
            unsafe { db.make_shared_face_data(id) };
        }
        tracing::info!(font = ui_family, "tab font");
        Base { locale, db, ui_family }
    })
}

thread_local! {
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
}

/// This thread's fonts (made from `base` the first time).
fn with_fonts<R>(f: impl FnOnce(&mut Fonts) -> R) -> R {
    FONTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let fonts = slot.get_or_insert_with(|| {
            let b = base();
            Fonts { system: FontSystem::new_with_locale_and_db(b.locale.clone(), b.db.clone()), cache: SwashCache::new(), ui_family: b.ui_family.clone() }
        });
        f(fonts)
    })
}

/// The system's fonts, with Olo's own (data/fonts) in place of the
/// system's copies of the same families: tabs in the faces the kit draws
/// in, whatever the system has.
fn font_db() -> (String, cosmic_text::fontdb::Database) {
    let (locale, mut db) = FontSystem::new().into_locale_and_db();
    if let Some(dir) = olo_xdg::fonts_dir() {
        let mut own = cosmic_text::fontdb::Database::new();
        own.load_fonts_dir(&dir);
        let ours: std::collections::HashSet<&str> = own.faces().flat_map(|f| f.families.iter().map(|(name, _)| name.as_str())).collect();
        let theirs: Vec<_> = db.faces().filter(|f| f.families.iter().any(|(name, _)| ours.contains(name.as_str()))).map(|f| f.id).collect();
        for id in theirs {
            db.remove_face(id);
        }
        db.load_fonts_dir(&dir);
    }
    (locale, db)
}

/// Find the fonts on a background thread so the first window doesn't
/// stall.
pub fn warm_up() {
    std::thread::spawn(|| {
        base();
    });
}

fn shaped(fonts: &mut Fonts, text: &str, size: f32, bold: bool) -> Buffer {
    let Fonts { system, ui_family, .. } = fonts;
    let mut buffer = Buffer::new(system, Metrics::new(size, size * 1.25));
    let mut b = buffer.borrow_with(system);
    b.set_size(None, None);
    let family = ui_family.clone();
    let attrs = Attrs::new().family(Family::Name(&family)).weight(if bold { Weight::BOLD } else { Weight::NORMAL });
    b.set_text(text, &attrs, Shaping::Advanced, None);
    b.shape_until_scroll(true);
    buffer
}

/// Hit a single line after shaping it once, including ligatures.
pub(crate) fn hit_line(text: &str, size: f32, x: f32) -> usize {
    with_fonts(|fonts| shaped(fonts, text, size, false).hit(x, size / 2.).map_or(text.len(), |c| c.index))
}

/// Break a single public label at the display edge. The caller paints
/// the lines independently so the tip can never grow past the screen.
pub(crate) fn wrap_label(text: &str, size: f32, bold: bool, width: f32, limit: usize) -> Vec<&str> {
    with_fonts(|fonts| {
        let mut buffer = shaped(fonts, text, size, bold);
        let mut b = buffer.borrow_with(&mut fonts.system);
        b.set_size(Some(width), None);
        b.shape_until_scroll(true);
        let mut lines = Vec::new();
        let mut start = 0;
        for run in buffer.layout_runs() {
            if lines.len() + 1 == limit {
                break;
            }
            let Some(end) = run.glyphs.iter().map(|g| g.end).max() else { continue };
            if end > start {
                lines.push(text[start..end].trim_end());
                start = end;
            }
        }
        if start < text.len() {
            lines.push(&text[start..]);
        }
        lines
    })
}

/// Width in pixels of `text` at `size` pixels.
pub fn measure(text: &str, size: f32, bold: bool) -> f32 {
    with_fonts(|fonts| {
        let buffer = shaped(fonts, text, size, bold);
        buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    })
}

/// Where to `draw` text at `size` pixels so its capitals are centred on
/// `centre` (pixels down the pixmap), its baseline on a whole pixel: from
/// the face's own ascent and cap height, so whichever font the UI is in
/// sits in the middle of a tab or badge.
pub fn top_for_centre(centre: f32, size: f32, bold: bool) -> f32 {
    with_fonts(|fonts| {
        let buffer = shaped(fonts, "H", size, bold);
        let Some(run) = buffer.layout_runs().next() else {
            return (centre - size * 0.625).round();
        };
        let cap = run
            .glyphs
            .first()
            .and_then(|g| fonts.system.get_font(g.font_id, g.font_weight))
            .map(|f| {
                let m = f.as_swash().metrics(&[]);
                m.cap_height / f32::from(m.units_per_em)
            })
            .unwrap_or(0.7);
        // `draw` puts the baseline at the top plus `line_y`, cut to a pixel.
        (centre + cap * size / 2.0).round() - run.line_y.trunc()
    })
}

/// Keep the end of a path, window number or distinguishing suffix.
pub(crate) fn middle(value: &str, size: f32, bold: bool, available: i32) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let width = |s: &str| measure(s, size, bold).ceil() as i32;
    if width(value) <= available {
        return value.to_owned();
    }
    if available < width("…") {
        return String::new();
    }
    let chars: Vec<_> = value.graphemes(true).collect();
    let both = |n: usize| format!("{}…{}", chars[..n / 2].concat(), chars[chars.len() - n.div_ceil(2)..].concat());
    // No need to shape a long title over and over. Grow the part
    // we keep until it reaches the edge, then narrow the interval.
    let (mut lo, mut hi) = (0, chars.len().min(8));
    while hi < chars.len() && width(&both(hi)) <= available {
        lo = hi;
        hi = (hi * 2).min(chars.len());
    }
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(&both(mid)) <= available {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    both(lo)
}

/// Truncate with an ellipsis so the text fits in `max_width` pixels.
pub fn ellipsize(text: &str, size: f32, bold: bool, max_width: f32) -> String {
    if measure(text, size, bold) <= max_width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if measure(&candidate, size, bold) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

/// Draw `text` with its top-left at (x, y); vertically, `y` is the top of
/// the line box. Colour is straight-alpha RGBA.
pub fn draw(pixmap: &mut Pixmap, text: &str, x: f32, y: f32, size: f32, bold: bool, rgba: [u8; 4]) {
    with_fonts(|fonts| draw_with(fonts, pixmap, text, x, y, size, bold, rgba));
}

#[allow(clippy::too_many_arguments)]
fn draw_with(fonts: &mut Fonts, pixmap: &mut Pixmap, text: &str, x: f32, y: f32, size: f32, bold: bool, rgba: [u8; 4]) {
    let mut buffer = shaped(fonts, text, size, bold);
    let Fonts { system, cache, .. } = fonts;
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let data = pixmap.data_mut();
    let color = Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
    buffer.draw(system, cache, color, |gx, gy, w, h, c| {
        let a = c.a() as u32;
        if a == 0 {
            return;
        }
        for dy in 0..h as i32 {
            for dx in 0..w as i32 {
                let px = x as i32 + gx + dx;
                let py = y as i32 + gy + dy;
                if px < 0 || py < 0 || px >= pw || py >= ph {
                    continue;
                }
                // tiny-skia stores premultiplied RGBA.
                let i = ((py * pw + px) * 4) as usize;
                let inv = 255 - a;
                let blend = |src: u8, dst: u8| ((src as u32 * a + dst as u32 * inv) / 255) as u8;
                data[i] = blend(c.r(), data[i]);
                data[i + 1] = blend(c.g(), data[i + 1]);
                data[i + 2] = blend(c.b(), data[i + 2]);
                data[i + 3] = (a + data[i + 3] as u32 * inv / 255).min(255) as u8;
            }
        }
    });
}

/// A bitmap or outline fallback must draw the whole sequence as one mark.
pub(crate) fn window_glyph(sequence: &str, side: u32, ink: u8) -> Option<Pixmap> {
    with_fonts(|fonts| {
        for height in (1..=side).rev() {
            let size = height as f32;
            let buffer = shaped(fonts, sequence, size, false);
            let run = buffer.layout_runs().next()?;
            let mut visible = run.glyphs.iter().filter(|g| g.w > 0.);
            if visible.next()?.glyph_id == 0 || visible.next().is_some() {
                return None;
            }
            let mut canvas = Pixmap::new(3 * side, 3 * side)?;
            draw_with(fonts, &mut canvas, sequence, side as f32, side as f32, size, false, [ink, ink, ink, 255]);
            let (mut x, mut y, mut r, mut b) = (canvas.width(), canvas.height(), 0, 0);
            for (i, pixel) in canvas.pixels().iter().enumerate() {
                if pixel.alpha() > 0 {
                    let (col, row) = (i as u32 % canvas.width(), i as u32 / canvas.width());
                    x = x.min(col);
                    y = y.min(row);
                    r = r.max(col + 1);
                    b = b.max(row + 1);
                }
            }
            if r == 0 {
                return None;
            }
            if r - x <= side && b - y <= side {
                return canvas.clone_rect(tiny_skia::IntRect::from_xywh(x as i32, y as i32, r - x, b - y)?);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_shortens_titles_without_splitting_accents_or_joined_emoji() {
        let title = "e\u{301}👩🏽‍💻".repeat(6);
        for width in (8..140).step_by(4) {
            let shown = middle(&title, 12., false, width);
            assert!(measure(&shown, 12., false) <= width as f32);
            assert!(shown.replace("e\u{301}", "").replace("👩🏽‍💻", "").trim_matches('…').is_empty(), "{shown}");
        }
        assert_eq!(middle(&title, 12., false, 70).matches('…').count(), 1);
    }

    /// Tabs' titles at every scale, light and dark, bold and plain,
    /// written out to look at (`cargo test -p app_server --lib
    /// titles_to_look_at -- --ignored`; `OLO_CAPS_SHEET` says where, as
    /// for `caps_to_look_at`).
    #[test]
    #[ignore]
    fn titles_to_look_at() {
        let Some(dir) = std::env::var_os("OLO_CAPS_SHEET") else { return };
        let titles = ["Erase the Disk", "Terminal — ~/src/olo", "Preferences", "Keyboard Shortcuts…", "Mail (3 unread)"];
        // A focused tab's yellow with black, a dark look's grey with white.
        let looks = [([255u8, 203, 0], [0u8, 0, 0, 255]), ([58, 58, 64], [236, 236, 236, 255])];
        for s in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let size = olo_theme::fonts::TAB_SIZE * s;
            let (line, half) = ((21.0 * s).round() as u32, (260.0 * s).round() as u32);
            let mut sheet = Pixmap::new(half * 2, line * (titles.len() * looks.len()) as u32).unwrap();
            for (l, (ground, ink)) in looks.into_iter().enumerate() {
                for (i, title) in titles.iter().enumerate() {
                    let y = (l * titles.len() + i) as u32 * line;
                    let row = tiny_skia::Rect::from_xywh(0.0, y as f32, (half * 2) as f32, line as f32).unwrap();
                    let paint = tiny_skia::Paint { shader: tiny_skia::Shader::SolidColor(tiny_skia::Color::from_rgba8(ground[0], ground[1], ground[2], 255)), ..Default::default() };
                    sheet.fill_rect(row, &paint, tiny_skia::Transform::identity(), None);
                    for (j, bold) in [true, false].into_iter().enumerate() {
                        let top = top_for_centre(y as f32 + line as f32 / 2.0, size, bold);
                        draw(&mut sheet, title, (j as u32 * half) as f32 + (6.0 * s).round(), top, size, bold, ink);
                    }
                }
            }
            sheet.save_png(std::path::Path::new(&dir).join(format!("titles-{s}.png"))).unwrap();
        }
    }

    /// A capital drawn at `top_for_centre` has its middle there, give or
    /// take the half pixel the baseline is rounded to, at every scale.
    #[test]
    fn capitals_centre_where_asked() {
        for s in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let size = olo_theme::fonts::TAB_SIZE * s;
            let (w, h) = (40u32, (21.0 * s).round() as u32);
            let centre = h as f32 / 2.0;
            let mut pm = Pixmap::new(w, h).unwrap();
            draw(&mut pm, "H", 2.0, top_for_centre(centre, size, true), size, true, [0, 0, 0, 255]);
            // The stem: the column with the most ink, weighed by coverage.
            let alpha = |x: u32, y: u32| f32::from(pm.data()[((y * w + x) * 4 + 3) as usize]) / 255.0;
            let stem = (0..w).max_by(|&a, &b| {
                let sum = |x| (0..h).map(|y| alpha(x, y)).sum::<f32>();
                sum(a).total_cmp(&sum(b))
            });
            let x = stem.unwrap();
            let ink: f32 = (0..h).map(|y| alpha(x, y)).sum();
            let middle = (0..h).map(|y| (y as f32 + 0.5) * alpha(x, y)).sum::<f32>() / ink;
            assert!((middle - centre).abs() <= 0.5, "at {s}×, the H's middle is {middle}, asked {centre}");
        }
    }
}
