//! Open in which window? (Ben, 2026-11-17: "when something is opening
//! with the default app, e.g. a url opening in chrome, and that app has >
//! 1 windows open and the url would normally open as a tab in that app,
//! then i want olo to show me a dialog where i can choose which window to
//! open it in -- each window should have a live thumbnail in it to pick
//! from (as well as the window title or some subpart of it) and it should
//! also have a kb shortcut for each one so i can just hit a letter to
//! choose if i want (or click it if i'd rather)".)
//!
//! A link handed to a Chrome running with two browser windows or more
//! (app_server's windows of its browser process: not Slack's or another
//! app's, not DevTools or a picture in picture) asks first: the windows as
//! live thumbnails (`olo_capture::thumbnails`, as Share Screen's) with
//! their titles (" - Google Chrome" left off) and a letter each, A, B, …
//! (a key cap on each, as keyboard hints and Twitcher letter what they
//! offer). Its letter or a click opens the link there; Return, in the one
//! chosen (the one used last, first); New Window, in a new one; Escape or
//! Cancel, nowhere. The window chosen is brought forward
//! (`Request::Activate`), and once app_server has it in front Olo's
//! extension opens the link in a new tab of the window Chrome last had
//! the focus in: that one (`open_in_front`). Chrome's own hand-over of a
//! link won't do: it opens it in the window it last opened one in,
//! whichever is in front.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use olo_capture::{
    Source,
    thumbnails::{self, Live},
};
use olo_kit::{
    ClickEvent, Cx, Element, InteractiveElement as _, KeyDownEvent, ParentElement as _, RenderImage, SharedString, Styled as _, View, WindowOptions, div, metrics as m, px,
    widgets::{
        AlertFrame, Button, Thumbnail, ThumbnailPicker,
        alert::{alert_title, button_row, paragraph},
        thumbs,
    },
};
use olo_protocol::{Client, Reply, Request, WindowInfo};
use olo_sync::Mutex;

/// What was chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Window(u64),
    NewWindow,
    Cancel,
}

/// The app ids Chrome's browser windows have (its channels', Chromium's).
const BROWSERS: &[&str] = &["google-chrome", "google-chrome-beta", "google-chrome-unstable", "chromium", "chromium-browser"];

/// A window's picture (16:10, as Share Screen's windows: whole device
/// pixels at every quarter scale), and how many go side by side.
const PICTURE: (f32, f32) = (160.0, 100.0);
const COLUMNS: usize = 3;

/// The web link `args` ask to open, if they ask only that: Chrome's own
/// options aside, one http or https link, and nothing said of a new
/// window. (A file isn't asked about: the extension can't open one in a
/// tab, so the window chosen couldn't be honoured.)
pub fn link_of(args: &[String]) -> Option<&str> {
    if args.iter().any(|a| matches!(a.as_str(), "--new-window" | "--incognito" | "--app") || a.starts_with("--app=")) {
        return None;
    }
    let mut links = args.iter().filter(|a| !a.starts_with('-'));
    let link = links.next()?;
    let web = ["http://", "https://"].iter().any(|p| link.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p)));
    (web && links.next().is_none()).then_some(link.as_str())
}

/// Chrome's browser windows on this display, the one used last first: of
/// its browser process (`pid`, when known), not DevTools or a picture in
/// picture.
pub fn windows(pid: Option<u32>) -> Vec<WindowInfo> {
    let Ok(mut c) = Client::connect() else { return Vec::new() };
    let Ok(Reply::Windows { windows }) = c.request(&Request::ListWindows) else { return Vec::new() };
    browsers(windows, pid)
}

fn browsers(windows: Vec<WindowInfo>, pid: Option<u32>) -> Vec<WindowInfo> {
    let mut w: Vec<WindowInfo> = windows
        .into_iter()
        .filter(|w| BROWSERS.contains(&w.app_id.as_str()) && pid.is_none_or(|p| w.pid == Some(p as i32)) && !w.title.starts_with("DevTools") && w.title != "Picture in picture")
        .collect();
    // (The front one first: it's the one Chrome would have used.)
    w.sort_by_key(|w| (w.minimized, w.stack.unwrap_or(u32::MAX), w.id));
    w
}

/// A window's title without its app's name.
fn short_title(title: &str) -> String {
    for tail in [" - Google Chrome", " – Google Chrome", " - Chromium"] {
        if let Some(t) = title.strip_suffix(tail) {
            return t.to_owned();
        }
    }
    title.to_owned()
}

/// The letter for the `i`th window: A to Z, then none.
fn letter(i: usize) -> Option<String> {
    (i < 26).then(|| char::from(b'A' + i as u8).to_string())
}

/// Bring window `id` forward, and wait (a second at most) until app_server
/// has it in front, then a moment for Chrome to have taken it as its
/// active window.
pub fn bring_forward(id: u64) {
    let Ok(mut c) = Client::connect() else { return };
    if c.request(&Request::Activate { id }).is_err() {
        return;
    }
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        if let Ok(Reply::Windows { windows }) = c.request(&Request::ListWindows)
            && windows.iter().any(|w| w.id == id && w.focused)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(CHROME_TAKES);
}

/// How long Chrome is given to take a window brought forward as the one
/// it has the focus in (only what tells two windows alike apart).
const CHROME_TAKES: Duration = Duration::from_millis(150);

/// Have Chrome (its browser process `pid`) open `link` in a new tab of
/// `window` (the one just brought forward), through Olo's extension (the
/// host's `open-in-front`): whether it was asked. The extension knows
/// Chrome's windows by its own ids, so it's told this one's title and
/// size, as Agent Screens pairs them; of two alike, the one Chrome has
/// the focus in. Chrome's own hand-over of a link opens it in a window of
/// its choosing, whichever is in front (tried: always the window it last
/// opened a link in).
pub fn open_in_front(pid: u32, link: &str, window: &WindowInfo) -> bool {
    let (width, height) = window.content.as_ref().map_or((0, 0), |c| (c.width, c.height));
    let ask = serde_json::json!({ "url": link, "title": window.title, "width": width, "height": height });
    olo_kit_base::commands::invoke(pid, &format!("open-in-front {ask}"))
}

/// Have Chrome (its browser process `pid`) open `link` in a new tab of
/// `window`, whichever of its profiles the window is of: each profile's
/// extension is asked, through its host's own socket (`host::hosts_dir`),
/// to open it only if the window is its own, and says whether it did.
/// First only where Chrome has the focus in it (`focused_first`: after
/// the window was brought forward, two profiles' windows that are alike
/// are told apart so), then wherever it's found. False: none did (no
/// extension that can be asked so, or the window is none of theirs, a
/// private one), and nothing was opened.
pub fn open_in_window(pid: u32, link: &str, window: &WindowInfo, focused_first: bool) -> bool {
    open_in_window_at(&crate::host::hosts_dir(), pid, link, window, focused_first)
}

fn open_in_window_at(dir: &std::path::Path, pid: u32, link: &str, window: &WindowInfo, focused_first: bool) -> bool {
    use std::io::{BufRead as _, Write as _};
    let (width, height) = window.content.as_ref().map_or((0, 0), |c| (c.width, c.height));
    let prefix = format!("{pid}-");
    let mut hosts: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".sock")))
        .collect();
    hosts.sort();
    let passes: &[bool] = if focused_first { &[true, false] } else { &[false] };
    for &focused in passes {
        for host in &hosts {
            let Ok(mut s) = std::os::unix::net::UnixStream::connect(host) else {
                // (A host that has gone: its socket with it.)
                let _ = std::fs::remove_file(host);
                continue;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let ask = serde_json::json!({ "url": link, "title": window.title, "width": width, "height": height, "must_match": true, "focused": focused });
            if s.write_all(format!("{ask}\n").as_bytes()).is_err() {
                continue;
            }
            let mut answer = String::new();
            if std::io::BufReader::new(&s).read_line(&mut answer).is_ok() && serde_json::from_str::<serde_json::Value>(&answer).is_ok_and(|a| a["ok"] == true) {
                return true;
            }
        }
    }
    false
}

/// Bring window `id` forward, without waiting for it.
pub fn activate(id: u64) {
    if let Ok(mut c) = Client::connect() {
        let _ = c.request(&Request::Activate { id });
    }
}

/// Query each running profile's native host for Chrome process `pid` and map
/// each `WindowInfo.id` to its signed-in Google account email (when signed in).
pub fn window_emails(pid: u32, windows: &[WindowInfo]) -> HashMap<u64, String> {
    window_emails_at(&crate::host::hosts_dir(), pid, windows)
}

fn window_emails_at(dir: &std::path::Path, pid: u32, windows: &[WindowInfo]) -> HashMap<u64, String> {
    use std::io::{BufRead as _, Write as _};
    let prefix = format!("{pid}-");
    let mut hosts: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".sock")))
        .collect();
    hosts.sort();
    if hosts.is_empty() || windows.is_empty() {
        return HashMap::new();
    }
    let ask = |host: &std::path::Path| -> Option<crate::host::ProfileWindows> {
        let Ok(mut s) = std::os::unix::net::UnixStream::connect(host) else {
            let _ = std::fs::remove_file(host);
            return None;
        };
        let _ = s.set_read_timeout(Some(Duration::from_millis(1000)));
        if s.write_all(b"{\"windows\":true}\n").is_err() {
            return None;
        }
        let mut answer = String::new();
        std::io::BufReader::new(&s).read_line(&mut answer).ok()?;
        serde_json::from_str(&answer).ok()
    };
    let profiles: Vec<crate::host::ProfileWindows> = std::thread::scope(|scope| {
        let handles: Vec<_> = hosts.iter().map(|h| scope.spawn(|| ask(h))).collect();
        handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
    });
    match_window_emails(windows, &profiles)
}

/// Pair each `WindowInfo` to a `ProfileWindow` and return `window.id -> email`
/// for windows whose Chrome profile is signed into a Google account.
fn match_window_emails(windows: &[WindowInfo], profiles: &[crate::host::ProfileWindows]) -> HashMap<u64, String> {
    let mut candidates: Vec<(&str, &crate::host::ProfileWindow)> = Vec::new();
    for p in profiles {
        let email = p.email.trim();
        for w in &p.windows {
            candidates.push((email, w));
        }
    }
    if candidates.is_empty() {
        return HashMap::new();
    }
    // Score every (window, profile_window) pair by title, size and focus.
    let mut scored: Vec<(i32, usize, usize)> = Vec::new();
    for (wi, w) in windows.iter().enumerate() {
        let w_short = short_title(&w.title);
        let (ww, wh) = w.content.as_ref().map_or((0, 0), |c| (c.width, c.height));
        for (pi, &(_, pw)) in candidates.iter().enumerate() {
            let pw_short = short_title(&pw.title);
            let title_score = if !pw.title.is_empty() && (w.title == pw.title || w_short == pw_short) {
                100
            } else if !pw_short.is_empty() && !w_short.is_empty() && (w_short.starts_with(&pw_short) || pw_short.starts_with(&w_short)) {
                50
            } else {
                0
            };
            let size_score = if ww > 0 && wh > 0 && ww == pw.width && wh == pw.height { 20 } else { 0 };
            let focus_score = if w.focused == pw.focused { 5 } else { 0 };
            if title_score > 0 {
                scored.push((title_score + size_score + focus_score, wi, pi));
            }
        }
    }
    // Highest score first, deterministic tiebreak by indices.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut matched_w = vec![false; windows.len()];
    let mut matched_p = vec![false; candidates.len()];
    let mut out = HashMap::new();
    for (_, wi, pi) in scored {
        if matched_w[wi] || matched_p[pi] {
            continue;
        }
        matched_w[wi] = true;
        matched_p[pi] = true;
        let email = candidates[pi].0;
        if !email.is_empty() {
            out.insert(windows[wi].id, email.to_owned());
        }
    }
    // Fallback pass: if a window's active tab title changed between queries,
    // pair unmatched windows with a unique unmatched exact-size candidate.
    for (wi, w) in windows.iter().enumerate() {
        if matched_w[wi] {
            continue;
        }
        let (ww, wh) = w.content.as_ref().map_or((0, 0), |c| (c.width, c.height));
        if ww <= 0 || wh <= 0 {
            continue;
        }
        let size_matches: Vec<usize> = candidates.iter().enumerate().filter(|&(pi, &(_, pw))| !matched_p[pi] && pw.width == ww && pw.height == wh).map(|(pi, _)| pi).collect();
        let chosen = match size_matches.as_slice() {
            [pi] => Some(*pi),
            many if many.len() > 1 => {
                let focus_matches: Vec<usize> = many.iter().copied().filter(|&pi| candidates[pi].1.focused == w.focused).collect();
                if let [pi] = focus_matches.as_slice() {
                    Some(*pi)
                } else {
                    let first = candidates[many[0]].0;
                    many.iter().all(|&pi| candidates[pi].0 == first).then_some(many[0])
                }
            }
            _ => None,
        };
        if let Some(pi) = chosen {
            matched_w[wi] = true;
            matched_p[pi] = true;
            let email = candidates[pi].0;
            if !email.is_empty() {
                out.insert(w.id, email.to_owned());
            }
        }
    }
    out
}

/// Ask which of `windows` to open `link` in, in a dialog that's this
/// program's only window: the answer once it's gone.
pub fn ask(pid: Option<u32>, link: &str, windows: Vec<WindowInfo>) -> Choice {
    let out = Arc::new(Mutex::new(Choice::Cancel));
    let (answer, link) = (out.clone(), link.to_owned());
    olo_kit::run(crate::APP_ID, move |_| {
        let k = windows.len().clamp(1, COLUMNS);
        let width = olo_kit::widgets::alert::ALERT_TEXT_X + grid_width(k) + m::WINDOW_INSET;
        olo_kit::open_window(WindowOptions::alert("Open Link", width.ceil(), 300.0), move |cx| {
            cx.activate_window();
            Chooser::new(pid, link, windows, answer, cx)
        });
    });
    out.lock().unwrap().clone()
}

/// The grid's width with `k` pictures side by side.
fn grid_width(k: usize) -> f32 {
    let cell = thumbs::cell_size(PICTURE).0;
    k as f32 * cell + (k.saturating_sub(1)) as f32 * m::SPACING
}

/// Messages arriving asynchronously for [`Chooser`].
pub enum ChooserMsg {
    /// A window's live thumbnail image arrived.
    Thumb { id: u64, image: Arc<RenderImage> },
    /// Signed-in Google account emails resolved for Chrome windows.
    Emails(HashMap<u64, String>),
}

struct Chooser {
    link: String,
    windows: Vec<WindowInfo>,
    pictures: HashMap<u64, Arc<RenderImage>>,
    emails: HashMap<u64, String>,
    selected: usize,
    answer: Arc<Mutex<Choice>>,
    /// The pictures' size in device pixels, and the worker making them.
    pixels: (u32, u32),
    live: Option<Live>,
    /// Whether its window was the active one when last drawn: its
    /// pictures are live only while it is.
    looking: bool,
}

impl Chooser {
    fn new(pid: Option<u32>, link: String, windows: Vec<WindowInfo>, answer: Arc<Mutex<Choice>>, cx: &mut Cx<Self>) -> Chooser {
        let s = cx.scale_factor();
        let pixels = ((PICTURE.0 * s).round() as u32, (PICTURE.1 * s).round() as u32);
        let items = windows
            .iter()
            .map(|w| thumbnails::Item { key: w.id.to_string(), source: Source::Window { id: w.id, app_id: w.app_id.clone(), title: w.title.clone() }, every: Duration::from_secs(1), size: pixels })
            .collect();
        let to_ui = cx.messenger();
        let live = Live::start(items, move |p| {
            if let (Ok(id), Some(image)) = (p.key.parse(), olo_kit::pictures::from_bgra(p.width, p.height, p.bgra)) {
                to_ui.send(ChooserMsg::Thumb { id, image });
            }
        });
        if let Some(chrome_pid) = pid.or_else(|| windows.first().and_then(|w| w.pid).map(|p| p as u32)) {
            let to_ui = cx.messenger();
            let wins = windows.clone();
            let _ = std::thread::Builder::new().name("chrome-window-emails".into()).spawn(move || {
                let emails = window_emails(chrome_pid, &wins);
                if !emails.is_empty() {
                    to_ui.send(ChooserMsg::Emails(emails));
                }
            });
        }
        Chooser { link, windows, pictures: HashMap::new(), emails: HashMap::new(), selected: 0, answer, pixels, live: Some(live), looking: true }
    }

    /// Answered: the window goes (and with it the program, which then acts
    /// on the answer).
    fn finish(&mut self, choice: Choice, cx: &mut Cx<Self>) {
        *self.answer.lock().unwrap() = choice;
        self.live = None;
        cx.close_window();
    }

    fn open_in(&mut self, i: usize, cx: &mut Cx<Self>) {
        if let Some(w) = self.windows.get(i) {
            let id = w.id;
            self.finish(Choice::Window(id), cx);
        }
    }

    /// What the dialog says of the link: the address shortened (a long one
    /// to its start and its site).
    fn said(&self) -> String {
        let mut shown: String = self.link.chars().take(80).collect();
        if self.link.chars().count() > 80 {
            shown.push('…');
        }
        format!("Chrome has {} windows. Choose the one to open “{shown}” in: press its letter, or click it.", self.windows.len())
    }
}

impl View for Chooser {
    type Message = ChooserMsg;

    fn message(&mut self, msg: ChooserMsg, cx: &mut Cx<Self>) {
        match msg {
            ChooserMsg::Thumb { id, image } => {
                self.pictures.insert(id, image);
            }
            ChooserMsg::Emails(emails) => {
                self.emails = emails;
            }
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        // (The pictures' device size again, the scale having changed.)
        let s = cx.scale_factor();
        let now = ((PICTURE.0 * s).round() as u32, (PICTURE.1 * s).round() as u32);
        if now != self.pixels {
            self.pixels = now;
            if let Some(live) = &self.live {
                for w in &self.windows {
                    live.set_size(&w.id.to_string(), now);
                }
            }
        }
        // (Behind other windows, nobody is choosing: nothing is asked of
        // the windows it shows until it is looked at again.)
        let looking = cx.is_window_active();
        if looking != self.looking {
            self.looking = looking;
            if let Some(live) = &self.live {
                live.set_live(looking);
            }
        }
        let items: Vec<Thumbnail> = self
            .windows
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let label = self.emails.get(&w.id).filter(|e| !e.is_empty()).cloned().unwrap_or_else(|| short_title(&w.title));
                Thumbnail { picture: self.pictures.get(&w.id).cloned(), color: None, label: SharedString::from(label), key: letter(i).map(SharedString::from) }
            })
            .collect();
        let k = self.windows.len().clamp(1, COLUMNS);
        let grid = ThumbnailPicker::new("windows", items, Some(self.selected))
            .picture_size(PICTURE.0, PICTURE.1)
            .width(grid_width(k))
            .click_opens()
            .on_select(cx.listener(|c: &mut Chooser, i: &usize, cx| {
                c.selected = *i;
                cx.invalidate();
            }))
            .on_open(cx.listener(|c: &mut Chooser, i: &usize, cx| c.open_in(*i, cx)));
        let cancel = Button::new("Cancel").on_click(cx.listener(|c: &mut Chooser, _: &ClickEvent, cx| c.finish(Choice::Cancel, cx)));
        let new_window = Button::new("New Window").on_click(cx.listener(|c: &mut Chooser, _: &ClickEvent, cx| c.finish(Choice::NewWindow, cx)));
        // (Return opens it in the one chosen: the default button.)
        let open = Button::new("Open").default(true).on_click(cx.listener(|c: &mut Chooser, _: &ClickEvent, cx| {
            let i = c.selected;
            c.open_in(i, cx);
        }));
        div()
            .size_full()
            .on_window_key_down(cx.listener(|c: &mut Chooser, e: &KeyDownEvent, cx| {
                let k = &e.keystroke;
                if k.modifiers.modified() {
                    return;
                }
                if k.key == "escape" {
                    c.finish(Choice::Cancel, cx);
                    return;
                }
                // A window's letter, wherever the keyboard is.
                if let [b] = k.key.as_bytes()
                    && b.is_ascii_lowercase()
                {
                    let i = usize::from(b - b'a');
                    if i < c.windows.len() {
                        c.open_in(i, cx);
                    }
                }
            }))
            .child(
                AlertFrame::new("google-chrome")
                    .child(alert_title("Open the Link in Which Window?"))
                    .child(div().mt(px(m::TIGHT)).child(paragraph(self.said())))
                    .child(div().h(px(m::SPACING * 2.0)))
                    .child(grid)
                    .child(div().h(px(m::SPACING * 2.0)))
                    .child(div().flex_1())
                    .child(button_row().child(cancel).child(new_window).child(open)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, app_id: &str, title: &str, pid: i32, stack: Option<u32>) -> WindowInfo {
        serde_json::from_value(serde_json::json!({"id": id, "app_id": app_id, "title": title, "pid": pid, "workspace": 0, "minimized": false, "focused": false, "stack": stack})).unwrap()
    }

    /// Each profile's host is asked in turn, first for the window Chrome
    /// has the focus in, then for the window wherever it is; the first
    /// that says it opened the link ends it; another Chrome's hosts
    /// aren't asked, and a socket nobody answers is cleared away.
    #[test]
    fn each_profiles_host_is_asked_until_one_opens_it() {
        use std::io::{BufRead as _, Write as _};
        let scratch = crate::test_dir::with_limit("hosts-", 107 - "/700-1.sock".len());
        let dir = scratch.path();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        // A host: answers each asking by `opens(focused)`, noting it.
        let host = |name: &str, opens: fn(bool) -> bool| {
            let listener = std::os::unix::net::UnixListener::bind(dir.join(name)).unwrap();
            let (asked, name) = (asked.clone(), name.to_owned());
            std::thread::spawn(move || {
                for s in listener.incoming().flatten() {
                    let mut line = String::new();
                    std::io::BufReader::new(&s).read_line(&mut line).unwrap();
                    let ask: serde_json::Value = serde_json::from_str(&line).unwrap();
                    assert_eq!((ask["url"].as_str(), ask["title"].as_str(), ask["must_match"].as_bool()), (Some("https://example.org/a"), Some("Inbox - Google Chrome"), Some(true)));
                    let focused = ask["focused"].as_bool().unwrap();
                    asked.lock().unwrap().push(format!("{name} focused={focused}"));
                    let _ = (&s).write_all(format!("{}\n", serde_json::json!({ "ok": opens(focused) })).as_bytes());
                }
            });
        };
        host("700-1.sock", |_| false);
        // (The window is this profile's, but Chrome hasn't the focus in it.)
        host("700-2.sock", |focused| !focused);
        host("900-1.sock", |_| true);
        // A host that ended: its socket left, nobody behind it.
        drop(std::os::unix::net::UnixListener::bind(dir.join("700-3.sock")).unwrap());
        let window = window(1, "google-chrome", "Inbox - Google Chrome", 700, None);
        assert!(open_in_window_at(dir, 700, "https://example.org/a", &window, true));
        assert_eq!(*asked.lock().unwrap(), ["700-1.sock focused=true", "700-2.sock focused=true", "700-1.sock focused=false", "700-2.sock focused=false"]);
        assert!(!dir.join("700-3.sock").exists());
        // One window in all: asked once each, wherever the focus is.
        asked.lock().unwrap().clear();
        assert!(open_in_window_at(dir, 700, "https://example.org/a", &window, false));
        assert_eq!(*asked.lock().unwrap(), ["700-1.sock focused=false", "700-2.sock focused=false"]);
        // No host for that Chrome (an older extension): nothing opened, said so.
        assert!(!open_in_window_at(dir, 701, "https://example.org/a", &window, false));
        assert!(!open_in_window_at(&dir.join("none"), 700, "https://example.org/a", &window, true));
    }

    #[test]
    fn the_link_and_the_windows() {
        assert_eq!(link_of(&["https://example.com".into()]), Some("https://example.com"));
        assert_eq!(link_of(&["--ozone-platform=wayland".into(), "https://example.com".into()]), Some("https://example.com"));
        assert_eq!(link_of(&["--new-window".into(), "https://example.com".into()]), None);
        assert_eq!(link_of(&[]), None);
        assert_eq!(link_of(&["file:///tmp/a.html".into()]), None, "a file goes to Chrome as it is");
        assert_eq!(link_of(&["/home/me/a.html".into()]), None);
        assert_eq!(link_of(&["https://a.example".into(), "https://b.example".into()]), None);
        let all = vec![
            window(1, "google-chrome", "Inbox - Google Chrome", 40, Some(3)),
            window(2, "google-chrome", "Docs - Google Chrome", 40, Some(0)),
            window(3, "olo.slack", "Slack", 40, Some(1)),
            window(4, "google-chrome", "DevTools - example.com", 40, Some(2)),
            window(5, "google-chrome", "Other profile - Google Chrome", 41, Some(4)),
        ];
        let got: Vec<u64> = browsers(all, Some(40)).iter().map(|w| w.id).collect();
        assert_eq!(got, [2, 1], "the browser's windows, the front one first");
        assert_eq!(short_title("Docs - Google Chrome"), "Docs");
        assert_eq!((letter(0).as_deref(), letter(25).as_deref(), letter(26)), (Some("A"), Some("Z"), None));
    }

    /// Each Chrome profile's host reports its signed-in Google account email and
    /// open windows; windows in signed-in profiles get their email as label while
    /// unsigned profiles leave the window unmatched (falling back to its title).
    #[test]
    fn window_emails_match_each_profiles_windows() {
        use std::io::{BufRead as _, Write as _};
        let scratch = crate::test_dir::with_limit("emails-", 107 - "/700-1.sock".len());
        let dir = scratch.path();
        let serve = |name: &str, reply: crate::host::ProfileWindows| {
            let listener = std::os::unix::net::UnixListener::bind(dir.join(name)).unwrap();
            let text = serde_json::to_string(&reply).unwrap();
            std::thread::spawn(move || {
                for s in listener.incoming().flatten() {
                    let mut line = String::new();
                    if std::io::BufReader::new(&s).read_line(&mut line).is_ok() {
                        let _ = (&s).write_all(format!("{text}\n").as_bytes());
                    }
                }
            });
        };
        serve(
            "700-1.sock",
            crate::host::ProfileWindows {
                email: "kim@example.org".into(),
                name: "Work".into(),
                windows: vec![crate::host::ProfileWindow { title: "ShiftUp, Inc. - Calendar".into(), width: 1200, height: 800, focused: true }],
            },
        );
        serve(
            "700-2.sock",
            crate::host::ProfileWindows {
                email: "kim.home@example.org".into(),
                name: "Personal".into(),
                windows: vec![crate::host::ProfileWindow { title: "Usage".into(), width: 1000, height: 700, focused: false }],
            },
        );
        // Unsigned / guest-like profile: empty email -> must not receive another profile's email.
        serve(
            "700-3.sock",
            crate::host::ProfileWindows {
                email: String::new(),
                name: "Local".into(),
                windows: vec![crate::host::ProfileWindow { title: "Something went wrong".into(), width: 900, height: 600, focused: false }],
            },
        );
        let wins = vec![
            window(10, "google-chrome", "Something went wrong - Google Chrome", 700, Some(0)),
            window(11, "google-chrome", "Usage - Google Chrome", 700, Some(1)),
            window(12, "google-chrome", "ShiftUp, Inc. - Calendar - Google Chrome", 700, Some(2)),
        ];
        let emails = window_emails_at(dir, 700, &wins);
        assert_eq!(emails.get(&10), None, "unsigned profile falls back to window title");
        assert_eq!(emails.get(&11).map(String::as_str), Some("kim.home@example.org"));
        assert_eq!(emails.get(&12).map(String::as_str), Some("kim@example.org"));
    }
}
