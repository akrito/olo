//! Window names can use a different set of colours on a bright tab and a dark one.
//! Only the three sequences below have reviewed colours. Other glyphs share some
//! of their palette entries, so we change the entries only for this drawing.

use crate::ColorFont;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WindowBackground {
    Light,
    Dark,
}

impl WindowBackground {
    /// The picker keeps its usual text renderer for all the other sequences.
    pub fn has_colours(sequence: &str) -> bool {
        !colours(sequence).is_empty()
    }
}

// CPAL index, RGB on a light background, RGB on a dark background.
pub(crate) type Override = (usize, u32, u32);

pub(crate) fn colours(sequence: &str) -> &'static [Override] {
    match sequence {
        "🌱" => &[(2875, 0x206637, 0x8BE894), (4630, 0xC3EC82, 0x267043)],
        "📝" => &[
            (2059, 0x1E507B, 0x5294E9),
            (2783, 0x618FBA, 0x80C9F6),
            (3553, 0xC7E0EF, 0xB7E7FF),
            (4044, 0xA22F20, 0xFA9850),
            (4847, 0xC6263B, 0xFA5A65),
            (4916, 0xD9510F, 0xF68E4F),
            (5903, 0xEF5550, 0xF56785),
        ],
        "🏠" => &[
            (1759, 0x352A32, 0xB7E1FF),
            (2111, 0x3B693B, 0x70D181),
            (3141, 0x84BECC, 0x86DAF9),
            (3217, 0x9A4028, 0xEA7956),
            (3219, 0x9A4028, 0xEA7956),
            (4073, 0xB83C2A, 0xEA7D59),
            (4793, 0xC4341C, 0xFE7F5E),
            (6063, 0xEA781A, 0xFFBC43),
        ],
        _ => &[],
    }
}

pub(crate) fn matches_font(data: &[u8], index: u32) -> bool {
    use sha2::{Digest, Sha256};
    // Noto-COLRv1.ttf at noto-emoji e20cbc2bbec1926686be9f9bee7d1d2cfa1fea0e.
    const SHA256: [u8; 32] = [
        0xb8, 0xe2, 0x5e, 0xa6, 0x8d, 0xb8, 0x2f, 0x9e, 0x4d, 0x0a, 0xee, 0x92, 0x1f, 0x44, 0x20, 0xbe,
        0x2b, 0xe3, 0x98, 0x87, 0xbd, 0x5c, 0x89, 0x3a, 0x2a, 0xd9, 0x87, 0x10, 0x53, 0x1f, 0x9d, 0x0c,
    ];
    index == 0 && data.len() == 5_038_236 && Sha256::digest(data)[..] == SHA256
}

impl ColorFont {
    /// The system colour font, shared by the picker and window names. Call on a worker.
    pub fn system() -> Option<&'static Self> {
        static FONT: OnceLock<Option<ColorFont>> = OnceLock::new();
        FONT.get_or_init(load).as_ref()
    }
}

fn load() -> Option<ColorFont> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let query = fontdb::Query { families: &[fontdb::Family::Name("Noto Color Emoji")], ..Default::default() };
    let id = db.query(&query)?;
    let (source, index) = db.face_source(id)?;
    let path = match source {
        fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => path,
        fontdb::Source::Binary(_) => return None,
    };
    // SAFETY: Like the kit, map the system font read-only for the life of the process.
    let map = unsafe { memmap2::Mmap::map(&std::fs::File::open(path).ok()?) }.ok()?;
    ColorFont::from_static(&Box::leak(Box::new(map))[..], index)
}
