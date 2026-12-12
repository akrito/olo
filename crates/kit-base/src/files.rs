//! Files as every app sees them: what kind a file is (by name, mode and,
//! for extension-less files, a sniff of its start), and sizes and times
//! formatted the Olo way.

use std::{path::Path, time::SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Text,
    Image,
    Audio,
    Video,
    Archive,
    Pdf,
    Application,
    Executable,
    Document,
    /// Word processing (Word, OpenDocument text, RTF).
    WordDocument,
    Spreadsheet,
    Presentation,
    Font,
    /// A backup of Olo's settings (Preferences ▸ Backup).
    SettingsBackup,
}

impl Kind {
    pub fn icon(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::Text => "text",
            Kind::Image => "image",
            Kind::Audio => "audio",
            Kind::Video => "video",
            Kind::Archive => "archive",
            Kind::Pdf => "pdf",
            Kind::Application => "application",
            Kind::Executable => "executable",
            Kind::Document => "document",
            Kind::WordDocument => "word-document",
            Kind::Spreadsheet => "spreadsheet",
            Kind::Presentation => "presentation",
            Kind::Font => "font",
            Kind::SettingsBackup => "backup",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Folder => "Folder",
            Kind::Text => "Text",
            Kind::Image => "Image",
            Kind::Audio => "Audio",
            Kind::Video => "Video",
            Kind::Archive => "Archive",
            Kind::Pdf => "PDF Document",
            Kind::Application => "Application",
            Kind::Executable => "Executable",
            Kind::Document => "Document",
            Kind::WordDocument => "Word Document",
            Kind::Spreadsheet => "Spreadsheet",
            Kind::Presentation => "Presentation",
            Kind::Font => "Font",
            Kind::SettingsBackup => "Olo Settings Backup",
        }
    }
}

/// Pure name-and-mode file classifier (never touches local disk): safe for
/// remote `rex://` entries, archives, and UI-thread painting.
pub fn kind_for_name(name: &str, is_dir: bool, mode: u32) -> Kind {
    if is_dir {
        return Kind::Folder;
    }
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    // Executable scripts run when opened, so show them as executables.
    if mode & 0o111 != 0 && matches!(ext.as_str(), "sh" | "py" | "pl" | "rb" | "lua" | "") {
        return Kind::Executable;
    }
    match ext.as_str() {
        "txt" | "md" | "rs" | "toml" | "json" | "yaml" | "yml" | "c" | "h" | "cpp" | "hpp" | "py" | "sh" | "js" | "ts" | "html" | "css" | "xml" | "conf" | "ini" | "log" | "csv" | "go" | "java"
        | "lua" | "rb" | "desktop" => Kind::Text,
        "png" | "jpg" | "jpeg" | "jxl" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg" | "heic" | "heif" | "hif" | "avif" | "ico" => Kind::Image,
        "mp3" | "flac" | "ogg" | "oga" | "wav" | "m4a" | "aac" | "opus" | "aiff" | "aif" => Kind::Audio,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => Kind::Video,
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "tgz" | "tbz2" | "tbz" | "txz" | "tzst" | "iso" | "cpio" | "rpm" | "deb" => Kind::Archive,
        "pdf" => Kind::Pdf,
        "docx" | "doc" | "odt" | "rtf" | "pages" => Kind::WordDocument,
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" | "numbers" => Kind::Spreadsheet,
        "pptx" | "ppsx" | "potx" | "ppt" | "odp" | "key" => Kind::Presentation,
        "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2" => Kind::Font,
        "tsv" => Kind::Text,
        "appimage" => Kind::Application,
        "olo-backup" => Kind::SettingsBackup,
        _ if mode & 0o111 != 0 => Kind::Executable,
        _ => Kind::Document,
    }
}

pub fn kind_for(path: &Path, is_dir: bool, mode: u32) -> Kind {
    if is_dir {
        return Kind::Folder;
    }
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let kind = kind_for_name(&name, false, mode);
    // Skip content sniffing for special files (FIFOs, sockets, devices) when
    // `mode` carries file-type bits; `sniff_text` also opens `O_NONBLOCK` and
    // checks the opened descriptor before reading.
    let fmt = mode & 0o170000;
    let may_be_regular = fmt == 0 || fmt == 0o100000;
    if kind == Kind::Document && may_be_regular && path.extension().is_none() && sniff_text(path) { Kind::Text } else { kind }
}

/// Extension-less regular files that look like text (README, Makefile, …).
/// Opens nonblocking and verifies the opened handle is a regular file so an
/// extensionless FIFO or device in a folder never blocks directory listing.
fn sniff_text(path: &Path) -> bool {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(mut f) = opts.open(path) else { return false };
    let Ok(meta) = f.metadata() else { return false };
    if !meta.is_file() {
        return false;
    }
    let mut buf = [0u8; 512];
    let n = f.read(&mut buf).unwrap_or(0);
    n > 0 && std::str::from_utf8(&buf[..n]).is_ok() && !buf[..n].contains(&0)
}

/// Several files chosen, put in the order they're handed to a program:
/// by name as lists sort them ([`natural_cmp`]: "Shot 2" before "Shot
/// 10"), files of one name by when they were made, oldest first (when
/// last changed, where the file system doesn't say), then by where they
/// are. Whatever order they were clicked in: a row of screenshots added
/// to a message comes out in sequence (Ben, 2026-11-18).
pub fn in_handing_order(paths: &mut [std::path::PathBuf]) {
    let name = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let made = |p: &std::path::Path| std::fs::metadata(p).ok().and_then(|m| m.created().or_else(|_| m.modified()).ok());
    let mut keyed: Vec<(String, Option<std::time::SystemTime>, std::path::PathBuf)> = paths.iter().map(|p| (name(p), made(p), p.clone())).collect();
    keyed.sort_by(|a, b| natural_cmp(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    for (slot, (.., path)) in paths.iter_mut().zip(keyed) {
        *slot = path;
    }
}

/// Make one comparator for a list in the chosen language. A stable sort
/// preserves the order of equal names, including “2” and “02”.
#[cfg(feature = "collation")]
pub fn name_comparison(language: &str) -> impl Fn(&str, &str) -> std::cmp::Ordering {
    use icu_collator::{Collator, CollatorPreferences, preferences::CollationNumericOrdering};
    let mut prefs = language.parse::<icu_locale_core::Locale>().map(CollatorPreferences::from).unwrap_or_default();
    prefs.numeric_ordering = Some(CollationNumericOrdering::True);
    let collator = Collator::try_new(prefs, Default::default()).ok();
    move |a, b| match &collator {
        Some(c) => c.compare(a, b),
        None => natural_cmp(a, b),
    }
}

/// Names in the order people expect: ignoring case, and runs of digits
/// by their value ("file-2" before "file-10", "cpuhp/9" before
/// "cpuhp/10"), as Finder and modern file managers sort. Equal names
/// otherwise (leading zeros, case) fall back to plain order.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                // Each run of digits as a number: without its leading
                // zeros, the longer is the bigger, else digit by digit.
                let run = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(&c) = it.peek().filter(|c| c.is_ascii_digit()) {
                        digits.push(c);
                        it.next();
                    }
                    digits.trim_start_matches('0').to_owned()
                };
                let (m, n) = (run(&mut x), run(&mut y));
                let o = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// What Chrome writes a download to until it is done (`NAME.crdownload`,
/// renamed to `NAME` then): Tracker shows such a file as being written,
/// under the name it will have.
pub const DOWNLOADING: &str = ".crdownload";

/// The extended attribute a file being written carries with the size it
/// will be, in bytes (decimal digits): olo-chrome marks Chrome's
/// downloads so, and Tracker shows how far along they are.
pub const EXPECTED_SIZE: &str = "user.olo.expected_size";

/// The size `path` will be, if it is being written and says
/// ([`EXPECTED_SIZE`]).
pub fn expected_size(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let (path, name) = (std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?, std::ffi::CString::new(EXPECTED_SIZE).ok()?);
    let mut buf = [0u8; 24];
    // SAFETY: two C strings and a buffer of the length given, alive for the call.
    let n = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    std::str::from_utf8(buf.get(..usize::try_from(n).ok()?)?).ok()?.trim().parse().ok()
}

/// Mark `path`, being written, with the size it will be
/// ([`EXPECTED_SIZE`]); true once it is.
pub fn set_expected_size(path: &Path, size: u64) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (Ok(path), Ok(name)) = (std::ffi::CString::new(path.as_os_str().as_bytes()), std::ffi::CString::new(EXPECTED_SIZE)) else { return false };
    let value = size.to_string();
    // SAFETY: two C strings and a buffer of the length given, alive for the call.
    unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) == 0 }
}

/// "3.1 of 10 MB" (both in `total`'s unit, short enough for a Size
/// column), for a file being written.
pub fn format_progress(done: u64, total: u64) -> String {
    let whole = format_size(total);
    let Some((_, unit)) = whole.split_once(' ') else { return whole };
    let scale = match unit {
        "KB" => 1024f64,
        "MB" => 1024f64.powi(2),
        "GB" => 1024f64.powi(3),
        "TB" => 1024f64.powi(4),
        _ => return format!("{done} of {whole}"),
    };
    let figure = |v: f64| if v >= 10.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} of {} {unit}", figure(done as f64 / scale), figure(total as f64 / scale))
}

pub fn format_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if n == 1 {
        return "1 byte".into();
    }
    if n < 1024 {
        return format!("{n} bytes");
    }
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 100.0 { format!("{v:.0} {}", UNITS[u]) } else { format!("{v:.1} {}", UNITS[u]) }
}

pub fn format_time(t: Option<SystemTime>) -> String {
    let Some(t) = t else { return String::new() };
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    // SAFETY: localtime_r fills the zeroed tm we own.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t = secs as libc::time_t;
        libc::localtime_r(&t, &mut tm);
        tm
    };
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let h = tm.tm_hour % 12;
    format!("{} {}, {}, {}:{:02} {}", MONTHS[tm.tm_mon as usize % 12], tm.tm_mday, tm.tm_year + 1900, if h == 0 { 12 } else { h }, tm.tm_min, if tm.tm_hour < 12 { "AM" } else { "PM" })
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "collation")]
    #[test]
    fn name_comparison_follows_the_language_and_keeps_numeric_ties_in_place() {
        let sorted = |language, mut names: [&'static str; 4]| {
            let compare = super::name_comparison(language);
            names.sort_by(|a, b| compare(a, b));
            names
        };
        let letters = ["Ö", "Z", "Ä", "Å"];
        assert_eq!([sorted("de", letters), sorted("sv", letters), sorted("ja", ["い", "ア", "う", "え"])], [["Å", "Ä", "Ö", "Z"], ["Z", "Å", "Ä", "Ö"], ["ア", "い", "う", "え"]]);
        assert_eq!(sorted("de", ["A10", "A2", "A02", "A1"]), ["A1", "A2", "A02", "A10"]);
    }

    #[test]
    fn progress_and_expected_sizes() {
        assert_eq!(super::format_progress(3 * 1024 * 1024 + 100_000, 10 * 1024 * 1024), "3.1 of 10 MB");
        assert_eq!(super::format_progress(512 * 1024 * 1024, 4 * 1024 * 1024 * 1024 + 300 * 1024 * 1024), "0.5 of 4.3 GB");
        assert_eq!(super::format_progress(10, 500), "10 of 500 bytes");
        let dir = crate::test_dir::new("kit-expected-");
        let p = dir.path().join("a.zip.crdownload");
        std::fs::write(&p, b"..").unwrap();
        assert_eq!(super::expected_size(&p), None);
        // (Where the file system takes user attributes.)
        if super::set_expected_size(&p, 123_456) {
            assert_eq!(super::expected_size(&p), Some(123_456));
        }
    }

    #[test]
    fn several_files_are_handed_over_in_order() {
        let dir = crate::test_dir::new("kit-order-");
        std::fs::create_dir_all(dir.path().join("b")).unwrap();
        // (Made in this order: the two "same.png" by when they were made.)
        let made = ["b/same.png", "Shot 10.png", "shot 2.png", "Shot 1.png", "same.png", "Zebra.txt", "apple.txt"];
        for name in made {
            std::fs::write(dir.path().join(name), name).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        // Clicked in no order at all.
        let mut chosen: Vec<std::path::PathBuf> = ["Zebra.txt", "same.png", "Shot 10.png", "b/same.png", "apple.txt", "Shot 1.png", "shot 2.png"].iter().map(|n| dir.path().join(n)).collect();
        super::in_handing_order(&mut chosen);
        let names: Vec<String> = chosen.iter().map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["apple.txt", "b/same.png", "same.png", "Shot 1.png", "shot 2.png", "Shot 10.png", "Zebra.txt"]);
        // (One that's gone keeps its place by its name.)
        std::fs::remove_file(dir.path().join("Shot 1.png")).unwrap();
        super::in_handing_order(&mut chosen);
        assert_eq!(chosen[3], dir.path().join("Shot 1.png"));
    }

    #[test]
    fn natural_order() {
        use std::cmp::Ordering::*;
        assert_eq!(super::natural_cmp("file-2", "file-10"), Less);
        assert_eq!(super::natural_cmp("cpuhp/10", "cpuhp/9"), Greater);
        assert_eq!(super::natural_cmp("Apple", "banana"), Less);
        assert_eq!(super::natural_cmp("a01", "a1"), Less);
        assert_eq!(super::natural_cmp("a", "a1"), Less);
        assert_eq!(super::natural_cmp("x", "x"), Equal);
    }

    #[test]
    fn rex_uris_round_trip_through_uri_list_and_written_path() {
        let rp = crate::tracker::RexPath::new("dev-box", "/home/dev/my folder/notes.txt").to_path_buf();
        let uri = super::file_uri(&rp);
        assert_eq!(uri, "rex://dev-box/home/dev/my%20folder/notes.txt");
        let parsed = super::uri_list_paths(&format!("{uri}\r\nfile:///tmp/a%20b\r\n"));
        assert_eq!(parsed, vec![rp.clone(), std::path::PathBuf::from("/tmp/a b")]);
        let (shown, wp) = super::written_path("rex://dev-box/home/dev/src").unwrap();
        assert_eq!(shown, "rex://dev-box/home/dev/src");
        assert_eq!(wp, std::path::PathBuf::from("rex://dev-box/home/dev/src"));
    }
}

/// `file:///path` (or `rex://HOST/path` for a Rex host path), with what
/// URIs can't hold percent-encoded.
pub fn file_uri(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    if let Some(rex) = crate::tracker::RexPath::from_path(path) {
        let mut out = format!("{}//", crate::tracker::REX_SCHEME.trim_end_matches('/'));
        let uri = rex.to_uri();
        let rest = uri.strip_prefix(crate::tracker::REX_SCHEME).unwrap_or("");
        for &b in rest.as_bytes() {
            if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@%".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        return out;
    }
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The paths in a `text/uri-list`: one URI a line (`file://` or `rex://`),
/// `#` comments.
pub fn uri_list_paths(list: &str) -> Vec<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let decode = |raw: &str| -> Option<Vec<u8>> {
        let bytes = raw.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16)
            {
                out.push(b);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Some(out)
    };
    list.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            if l.starts_with(crate::tracker::REX_SCHEME) {
                return crate::tracker::RexPath::parse(l).map(|r| r.to_path_buf());
            }
            let rest = l.strip_prefix("file://")?;
            // file://host/path: only this computer's.
            let path = if rest.starts_with('/') { rest } else { &rest[rest.find('/')?..] };
            Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(decode(path)?)))
        })
        .collect()
}

/// The path `text` names written whole, as it's copied or typed:
/// absolute, from home (`~`, `~/…`) or a `file://` URI; quoted, or with
/// a trailing newline, as copied. With how it's to be shown: as written
/// (`~/…` kept), a URI's as its path. None for anything else (a word that
/// could be a name anywhere, more than a line).
pub fn written_path(text: &str) -> Option<(String, std::path::PathBuf)> {
    let t = text.trim();
    if t.is_empty() || t.contains('\n') {
        return None;
    }
    let t = ['"', '\''].iter().find_map(|q| t.strip_prefix(*q).and_then(|t| t.strip_suffix(*q))).unwrap_or(t);
    let home = || std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(|| "/".into());
    if t.starts_with("file://") {
        let p = uri_list_paths(t).into_iter().next()?;
        return Some((p.to_string_lossy().into_owned(), p));
    }
    if t.starts_with(crate::tracker::REX_SCHEME) {
        if let Some(rp) = crate::tracker::RexPath::parse(t) {
            return Some((t.to_owned(), rp.to_path_buf()));
        }
        return Some((t.to_owned(), std::path::PathBuf::from(t)));
    }
    if t.starts_with('/') {
        Some((t.to_owned(), t.into()))
    } else if t == "~" {
        Some((t.to_owned(), home()))
    } else {
        t.strip_prefix("~/").map(|rest| (t.to_owned(), home().join(rest)))
    }
}

/// A link dragged from a browser (`text/x-moz-url`: its address, a new
/// line, its text; UTF-16 from Firefox, UTF-8 from Chrome): the address
/// and the text.
pub fn moz_url(data: &[u8]) -> Option<(String, String)> {
    let utf16 = data.len() >= 2 && data.len().is_multiple_of(2) && data.iter().skip(1).step_by(2).filter(|b| **b == 0).count() * 2 >= data.len() / 2;
    let text = if utf16 { String::from_utf16_lossy(&data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()) } else { String::from_utf8_lossy(data).into_owned() };
    let text = text.trim_matches(char::from(0));
    let mut lines = text.lines();
    let url = lines.next()?.trim().to_owned();
    let title = lines.next().unwrap_or("").trim().to_owned();
    (!url.is_empty()).then_some((url, title))
}

#[cfg(test)]
mod rex_and_kind_tests {
    use super::*;

    #[test]
    fn rex_clipboard_uri_does_not_double_decode_percent_names() {
        let literal_pct = crate::tracker::RexPath::new("dev-box", "/home/dev/café%20draft.txt").to_path_buf();
        let literal_space = crate::tracker::RexPath::new("dev-box", "/home/dev/café draft.txt").to_path_buf();
        let uri_pct = file_uri(&literal_pct);
        let uri_space = file_uri(&literal_space);
        assert_eq!(uri_pct, "rex://dev-box/home/dev/caf%C3%A9%2520draft.txt");
        assert_eq!(uri_space, "rex://dev-box/home/dev/caf%C3%A9%20draft.txt");
        assert_ne!(uri_pct, uri_space);
        assert_eq!(uri_list_paths(&uri_pct), vec![literal_pct.clone()]);
        assert_eq!(uri_list_paths(&uri_space), vec![literal_space.clone()]);
        assert_eq!(crate::tracker::RexPath::from_path(&uri_list_paths(&uri_pct)[0]).unwrap().path, "/home/dev/café%20draft.txt");
        assert_eq!(crate::tracker::RexPath::from_path(&uri_list_paths(&uri_space)[0]).unwrap().path, "/home/dev/café draft.txt");

        // Round-trip through clipboard::files + clipboard::copied_files.
        let clip = crate::clipboard::files(&[literal_pct.clone(), literal_space.clone()], true);
        let (mime, data) = clip.iter().find(|(m, _)| m == "x-special/gnome-copied-files").unwrap();
        let (paths, cut) = crate::clipboard::copied_files(mime, data).unwrap();
        assert!(cut);
        assert_eq!(paths, vec![literal_pct, literal_space]);
    }

    #[test]
    fn kind_for_name_classifies_without_touching_local_disk() {
        assert_eq!(kind_for_name("deploy.sh", false, 0o755), Kind::Executable);
        assert_eq!(kind_for_name("deploy.sh", false, 0o644), Kind::Text);
        // Extensionless non-executable file never sniffs CWD ("Cargo.toml" or "README").
        assert_eq!(kind_for_name("README", false, 0o644), Kind::Document);
        assert_eq!(kind_for_name("src", true, 0o755), Kind::Folder);
    }

    #[test]
    fn sniff_text_and_kind_for_never_block_on_extensionless_fifo() {
        let dir = crate::test_dir::new("fifo-");
        let fifo = dir.path().join("pipe");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path for mkfifo.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let probe = fifo.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let a = kind_for(&probe, false, 0o010600);
            let b = kind_for(&probe, false, 0o600);
            let _ = tx.send((a, b));
        });
        // (A sniff that blocks never answers: 30 s is only how long a thread may be kept
        // waiting for its turn on a busy computer.)
        let res = rx.recv_timeout(std::time::Duration::from_secs(30));
        if res.is_err() {
            // Unblock any hung reader before removing the scratch dir.
            let _ = std::fs::OpenOptions::new().write(true).open(&fifo);
        }
        assert_eq!(res.expect("kind_for hung on an extensionless FIFO"), (Kind::Document, Kind::Document));
    }
}
