//! A host's Rex server, looked after as root: a window of Olo Rex Client's
//! pane, opened from a host's page (Rex ▸ Manage…, or Update…).
//!
//! It was a window of the app's own until 2026-12-02 (Ben: "all the host
//! management etc for olo rex client should have moved under preferences
//! too everything should be in there"). The app still does the work (it
//! holds root's connection to the host) and says where it stands: the
//! manage socket's `server` page, the app's own record of it
//! (`rex_live::server`). The page is drawn by the crate both programs
//! build with (`olo_rex_panels::server_panel`), and what its buttons ask
//! goes back to the app (`rex_live::server_ask`). Closing the window lets
//! go of the host, and of root's connection to it; and the window closes
//! when the app goes (it is not asked for again of an app that comes
//! back, nor brought back when Preferences is: either would sign in as
//! root with nobody having asked).
//!
//! One at a time, as the app looks after one server at a time: opened
//! for another host, the window is of that one.

use std::rc::Rc;

use olo_kit::{
    Child, Cx, Element, InteractiveElement as _, KeyDownEvent, ParentElement as _, Styled as _, View, WindowHandle, WindowOptions, div, style, theme,
    widgets::{self, ListModel, StringView, TextView},
    words,
};
use olo_rex_panels::{
    records::{Managed, Stage},
    server_panel::{self, PersonRow, SERVER_WIDTH, ServerAsk, ServerDo},
};
use olo_sync::Mutex;

use crate::rex_live::{self, Of};

pub enum Msg {
    /// The app said where the server stands.
    Changed,
    /// The app went, and root's connection to the host with it.
    Gone,
    /// The busy bar's step.
    Tick,
    Do(ServerDo),
    Key(usize),
    Page(usize),
    Person(usize),
    Range(usize),
    /// A row of the people's list was chosen.
    Chosen,
}

pub struct ServerWindow {
    list: ListModel,
    /// The list's rows as the host last said, and the one chosen, kept
    /// by its name.
    rows: Rc<Vec<PersonRow>>,
    chosen: Option<String>,
    log: Child<TextView>,
    /// What the log's view was last filled from.
    log_key: u64,
    /// Where a busy bar's block is, and its timer while something is
    /// waited for.
    phase: f32,
    tick: Option<olo_kit::TimerId>,
}

static WINDOW: Mutex<Option<WindowHandle<ServerWindow>>> = Mutex::new(None);

fn title() -> String {
    match rex_live::server() {
        Of::Said(managed) => olo_kit::tr!("Rex Server on {}", managed.name),
        _ => words::tr("Rex Server").into(),
    }
}

/// The window, on the Rex server of the host `key` (`update`: straight
/// to the question of updating it, once it has been looked at).
pub fn open(key: &str, update: bool) {
    let key = key.to_owned();
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(open) = window.as_ref().filter(|w| w.is_open()) {
        open.update(move |_, cx| {
            rex_live::show_server(cx.window_id(), Some(&key), update);
            cx.send(Msg::Changed);
        });
        olo_kit::raise(Some(open));
        return;
    }
    *window = Some(olo_kit::open_window(options(), move |cx| ServerWindow::new(&key, update, cx)));
}

/// The window's own: as tall as what it shows, which is one height at
/// every stage (`server_panel`'s frame).
pub(crate) fn options() -> WindowOptions {
    WindowOptions { fixed: true, ..WindowOptions::new(title(), SERVER_WIDTH, 120.0).dialog() }
}

/// What the window shows changed (`rex_live`).
pub fn redraw() {
    if let Some(window) = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|w| w.is_open()) {
        window.messenger().send(Msg::Changed);
    }
}

/// Olo Rex Client went, and root's connection to the host with it: the
/// window closes. (An app that comes back isn't asked for the server
/// again, which would sign in as root with nobody having asked: the
/// window is opened again by whoever wants it.)
pub fn app_gone() {
    if let Some(window) = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|w| w.is_open()) {
        window.messenger().send(Msg::Gone);
    }
}

impl olo_rex_panels::Holds for ServerWindow {
    fn host_screen_lines(&self) -> &[olo_rex_panels::host_panel::ScreenLine] {
        &[]
    }

    fn server_rows(&self) -> &[PersonRow] {
        &self.rows
    }
}

impl ServerWindow {
    fn new(key: &str, update: bool, cx: &mut Cx<Self>) -> Self {
        rex_live::show_server(cx.window_id(), Some(key), update);
        let log = widgets::text_view(cx, |v| v.mono(true).size(style::SMALL_SIZE).wrap(false).clear_top(true).empty_text("Reading the log…"));
        // (Told as a change is: a stage that waits moves its bar.)
        cx.send(Msg::Changed);
        ServerWindow { list: ListModel::new(false), rows: Rc::new(Vec::new()), chosen: None, log, log_key: 0, phase: 0.0, tick: None }
    }

    /// The window of the host `key`'s server, for the layout lint.
    #[cfg(test)]
    pub(crate) fn of(key: &str, cx: &mut Cx<Self>) -> Self {
        Self::new(key, false, cx)
    }

    /// The page, from the app's record of the server.
    fn page(&mut self, managed: &Managed, cx: &mut Cx<Self>) -> Element {
        self.rows = Rc::new(server_panel::person_rows(managed));
        let chosen = self.chosen.as_ref().and_then(|name| self.rows.iter().position(|r| &r.name == name));
        if chosen.is_none() {
            self.chosen = None;
        }
        if self.list.state().single() != chosen {
            match chosen {
                Some(i) => self.list.state_mut().select(i),
                None => self.list.state_mut().selected.clear(),
            }
        }
        // (Its colours are the look's: set again when that changes.)
        let look = theme::palette();
        let key = style::key((olo_kit::words::current().code, &managed.log, managed.log_of, managed.log_range, managed.log_reading, look.document_text, look.warning, look.failure));
        if key != self.log_key {
            self.log_key = key;
            let (text, runs) = server_panel::log_text(managed.log.as_deref().unwrap_or_default());
            let empty = if managed.log_reading || managed.log.is_none() { "Reading the log…" } else { "Nothing was written in that time." };
            // (The newest last, and shown first.)
            self.log.update(cx, |v, cx| {
                v.set_empty_text(empty, cx);
                let other = v.text() != text;
                v.set_text(text, Some(runs), cx);
                if other {
                    v.scroll_to_end(cx);
                }
            });
        }
        let (list, rows, log) = (self.list.clone(), self.rows.clone(), self.log.element());
        server_panel::render_server_panel(
            cx,
            managed,
            self.phase,
            &list,
            &rows,
            chosen,
            Some(log),
            cx.msg_with(|what: &ServerDo| Msg::Do(what.clone())),
            cx.msg_with(|i: &usize| Msg::Key(*i)),
            cx.msg_with(|i: &usize| Msg::Page(*i)),
            cx.msg_with(|i: &usize| Msg::Person(*i)),
            cx.msg_with(|i: &usize| Msg::Range(*i)),
            cx.msg_with(|_: &()| Msg::Chosen),
        )
    }
}

impl View for ServerWindow {
    type Message = Msg;

    fn window_closing(&mut self, cx: &mut Cx<Self>) {
        // is_open stays true until the looper exits. Stop reusing this window now.
        let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        if window.as_ref().is_some_and(|w| w.id() == cx.window_id()) {
            *window = None;
        }
        drop(window);
        rex_live::show_server(cx.window_id(), None, false);
    }

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Changed => {
                // (The busy bar's timer: begun with a wait and ended with it.)
                let waited_for = matches!(rex_live::server(), Of::Said(managed) if matches!(managed.stage, Stage::Looking | Stage::Working { .. }));
                match (waited_for, self.tick) {
                    (true, None) => {
                        self.phase = 0.0;
                        self.tick = Some(cx.every(std::time::Duration::from_millis(100), || Msg::Tick));
                    }
                    (false, Some(timer)) => {
                        cx.cancel(timer);
                        self.tick = None;
                    }
                    _ => {}
                }
                cx.set_window_title(title());
            }
            Msg::Gone => cx.request_close(),
            // (A turn there and back in two seconds.)
            Msg::Tick => self.phase += 0.05,
            Msg::Do(ServerDo::Close) => cx.request_close(),
            // (Olo Passwords has the keys: opened from here, where the
            // person is; and the log copied here, whole.)
            Msg::Do(ServerDo::OpenPasswords) => {
                let _ = olo_xdg::spawn_detached("olo-passwords");
            }
            Msg::Do(ServerDo::Copy) => {
                if let Of::Said(managed) = rex_live::server()
                    && let Some(lines) = managed.log.filter(|lines| !lines.is_empty())
                {
                    olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(lines.join("\n")));
                }
            }
            Msg::Do(what) => rex_live::server_ask(&ServerAsk::Do(what)),
            Msg::Key(i) => rex_live::server_ask(&ServerAsk::Key(i)),
            Msg::Page(i) => rex_live::server_ask(&ServerAsk::Page(i)),
            Msg::Person(i) => rex_live::server_ask(&ServerAsk::Person(i)),
            Msg::Range(i) => rex_live::server_ask(&ServerAsk::Range(i)),
            Msg::Chosen => {
                let row = self.list.state().single();
                self.chosen = row.and_then(|i| self.rows.get(i)).map(|r| r.name.clone());
            }
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let back = div().w_full().bg(style::c(p.panel_background));
        match rex_live::server() {
            Of::Said(managed) => {
                let page = self.page(&managed, cx);
                back.on_key_down(cx.listener(|_, e: &KeyDownEvent, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        // (Escape leaves what is asked; what is being
                        // done isn't left by a key, nor the page.)
                        match rex_live::server() {
                            Of::Said(managed) => match (&managed.stage, managed.server.is_some()) {
                                (Stage::Confirm { .. } | Stage::Failed { .. }, true) => cx.send(Msg::Do(ServerDo::Back)),
                                (Stage::Working { .. } | Stage::Shown, _) => {}
                                _ => cx.send(Msg::Do(ServerDo::Close)),
                            },
                            _ => cx.send(Msg::Do(ServerDo::Close)),
                        }
                    }
                }))
                .child(page)
            }
            // (No word of it: the app hasn't answered yet, has gone, or
            // is of another build than this window.)
            said => {
                let why = match said {
                    Of::Other => "Olo Rex Client and Preferences are of different releases. Quit both and open them again.",
                    _ if !rex_live::there() => "Olo Rex Client isn’t running. It looks after the host’s Rex server: open it, then open this again.",
                    _ => "Asking Olo Rex Client…",
                };
                back.p(px_inset()).child(StringView::new(words::tr(why)).dim(true).wrap(true))
            }
        }
    }
}

fn px_inset() -> olo_kit::Pixels {
    olo_kit::px(olo_kit::metrics::WINDOW_INSET)
}

#[test]
#[ignore = "live: rendering, headless windows"]
fn closing_an_old_server_window_leaves_the_new_one_its_page() {
    use std::{sync::mpsc, time::Duration};

    const HANG_GUARD: Duration = Duration::from_secs(75);
    let _lint = olo_kit::lint::Lint::new();
    let open = || {
        let (tx, rx) = mpsc::channel();
        let window = olo_kit::open_window(options(), move |cx| {
            let view = ServerWindow::of("dev-box", cx);
            tx.send(()).unwrap();
            view
        });
        rx.recv_timeout(HANG_GUARD).expect("the server window opened");
        assert!(matches!(rex_live::server(), Of::Said(_)));
        window
    };
    let close = |window: WindowHandle<ServerWindow>| {
        let (tx, rx) = mpsc::channel();
        let id = window.id();
        window.looper().post(move |looper| {
            // The closing callback runs before with_window_on returns.
            olo_kit::with_window_on(looper, id, |cx| cx.close_window()).unwrap();
            tx.send(()).unwrap();
        });
        rx.recv_timeout(HANG_GUARD).expect("the server window closed");
    };

    let first = open();
    let second = open();
    close(first);
    assert!(matches!(rex_live::server(), Of::Said(_)), "the first window cleared the second window's page");
    close(second);
    assert!(matches!(rex_live::server(), Of::Nothing), "the last window left the server selected");
}
