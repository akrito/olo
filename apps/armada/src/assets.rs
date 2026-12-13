//! Self-contained bundled fonts & SVG icons for standalone single-binary
//! `olo-armada` releases on any Linux Wayland x86_64 desktop and macOS ARM64.
//!
//! Registered once at startup into `olo_xdg`, so typography and icons are
//! pixel-identical even with zero `/usr/share/olo` files on disk.

static BUNDLED_FONTS: &[&[u8]] = &[
    include_bytes!("../../../data/fonts/NotoSans[wght].ttf"),
    include_bytes!("../../../data/fonts/NotoSansMono[wght].ttf"),
    include_bytes!("../../../data/fonts/NotoSansSymbols[wght].ttf"),
    include_bytes!("../../../data/fonts/NotoSansSymbols2-Regular.ttf"),
];

static BUNDLED_ICONS: &[(&str, &[u8])] = &[
    ("agent-armada", include_bytes!("../../../data/icons/svg/agent-armada.svg")),
    ("terminal", include_bytes!("../../../data/icons/svg/terminal.svg")),
    ("passwords", include_bytes!("../../../data/icons/svg/passwords.svg")),
    ("activity", include_bytes!("../../../data/icons/svg/activity.svg")),
    ("network", include_bytes!("../../../data/icons/svg/network.svg")),
    ("info", include_bytes!("../../../data/icons/svg/info.svg")),
    ("warning", include_bytes!("../../../data/icons/svg/warning.svg")),
    ("stop", include_bytes!("../../../data/icons/svg/stop.svg")),
    ("key", include_bytes!("../../../data/icons/svg/key.svg")),
    ("folder", include_bytes!("../../../data/icons/svg/folder.svg")),
    ("preferences", include_bytes!("../../../data/icons/svg/preferences.svg")),
    ("screenshot", include_bytes!("../../../data/icons/svg/screenshot.svg")),
    // (Activity's kinds: a file, a pin, what wants the person, a job; and its empty wells'.)
    ("archive", include_bytes!("../../../data/icons/svg/archive.svg")),
    ("document", include_bytes!("../../../data/icons/svg/document.svg")),
    ("page-view", include_bytes!("../../../data/icons/svg/page-view.svg")),
    ("notifications", include_bytes!("../../../data/icons/svg/notifications.svg")),
    ("process", include_bytes!("../../../data/icons/svg/process.svg")),
    // (A file manager's: New File Manager's tool, and each kind of file the folder view
    // draws; `archive`, `document` and `folder` are above.)
    ("folder-open", include_bytes!("../../../data/icons/svg/folder-open.svg")),
    ("text", include_bytes!("../../../data/icons/svg/text.svg")),
    ("image", include_bytes!("../../../data/icons/svg/image.svg")),
    ("audio", include_bytes!("../../../data/icons/svg/audio.svg")),
    ("video", include_bytes!("../../../data/icons/svg/video.svg")),
    ("pdf", include_bytes!("../../../data/icons/svg/pdf.svg")),
    ("application", include_bytes!("../../../data/icons/svg/application.svg")),
    ("executable", include_bytes!("../../../data/icons/svg/executable.svg")),
    ("word-document", include_bytes!("../../../data/icons/svg/word-document.svg")),
    ("spreadsheet", include_bytes!("../../../data/icons/svg/spreadsheet.svg")),
    ("presentation", include_bytes!("../../../data/icons/svg/presentation.svg")),
    ("font", include_bytes!("../../../data/icons/svg/font.svg")),
    ("backup", include_bytes!("../../../data/icons/svg/backup.svg")),
];

/// Register all embedded fonts and SVG icons for standalone operation.
pub fn register_bundled() {
    olo_xdg::register_embedded_fonts(BUNDLED_FONTS);
    olo_xdg::register_embedded_icons(BUNDLED_ICONS);
}
