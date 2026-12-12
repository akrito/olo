//! The kit's own widgets through the layout lint (`cargo ui-lint`): a
//! form laid out as the kit lays one out is clean in every look at every
//! scale (a box with an action in its top line too), and controls put
//! over each other are found; text the interface cuts is read whole; a
//! view's one timer (`Due`) wakes it once, at its time; Terminal's tab
//! strip, along the top and down the side, is clean; rows with keys are
//! kept as they are when the view says what it shows again; a window
//! that fits what it shows, asked to be taller than the screen has room
//! for, keeps what fills it; a list scrolled, hidden and shown again
//! scrolls from where it was; a list acted on by what's checked
//! (`chosen`) is clean, its button as wide whatever it counts; text
//! measured without a window counts what another font draws; a month to
//! pick a day from under a pair of arrow buttons and a title with a cut
//! status on its line is clean; a check box whose label wraps keeps to its
//! column, and takes a click on its words; a multi-line field's long hint
//! wraps in it, the field as tall as it; a sidebar of sections as wide as
//! `sidebar::width` shows each name whole, and one narrower is found cut;
//! a paragraph of at most three lines (`StringView::lines`) is three lines
//! tall at every scale, its last ending at a word with "…", read whole; a
//! line a tab view's page lays out under its pane, across the window's
//! foot, is found out of the pane, and one out of a plain box in the page
//! out of that box; a line as wide as its words, hung off its row's right
//! edge, ends inside it at every scale, the in-between ones too; a menu
//! open over a window is left out of the review, and reviewed when asked
//! for (its rows that fit, clean; one that doesn't, found, named); a
//! picture dragged out of a web page and dropped on what takes files is
//! handed over as a file, and nothing is saved where nothing takes it; a
//! table's header sorts where its app sorts it, its arrow turned by a
//! second click, and takes no press where the app sorts nothing or the
//! column sorts nothing; a column as wide as its title shows it whole
//! when its list is sorted by it.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use olo_kit::{
    Child, Cx, Element, ParentElement as _, Styled as _, View, WindowOptions, div,
    lint::{Found, Lint, assert_clean},
    metrics as m, px,
    widgets::{BBox, Button, CheckBox, RadioButton, TextControl, TextField, text_field},
};

/// A form: a labelled field, choices in a box with Reset, and buttons
/// along the bottom.
struct Form {
    field: Child<TextField>,
    /// The buttons put over each other (to be found).
    stacked: bool,
}

impl View for Form {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let buttons = if self.stacked {
            div().relative().h(px(m::CONTROL_HEIGHT)).child(div().absolute().left(px(0.0)).child(Button::new("Revert"))).child(div().absolute().left(px(20.0)).child(Button::new("Defaults")))
        } else {
            div().flex().flex_row().gap(px(m::SPACING)).child(Button::new("Revert")).child(Button::new("Defaults"))
        };
        div()
            .size_full()
            .p(px(m::WINDOW_INSET))
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .child(TextControl::new(cx, &self.field).label("Name:").divider(60.0))
            .child(CheckBox::new("Show the date in the menu bar", true))
            .child(BBox::new("Set the Time").action("Reset", |_, _| {}).child(RadioButton::new("Automatically", true)).child(RadioButton::new("By hand", false)))
            .child(buttons)
    }
}

fn form(stacked: bool) -> Vec<Found> {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Form", 360.0, 226.0);
    lint.window(&options, move |cx| Form { field: text_field(cx, |f| f), stacked })
}

#[test]
fn ui_lint_a_kit_form_is_clean() {
    assert_clean("the form", &form(false));
}

#[test]
fn ui_lint_allows_a_wide_small_button_centred_in_the_menu_bar() {
    use olo_kit::{
        IntoElement as _, Menu, canvas,
        menu::{BAR_HEIGHT, MenuBar},
        style, theme,
        widgets::SMALL_BUTTON_HEIGHT,
    };

    #[derive(Clone, Copy, Debug)]
    struct Notice {
        height: f32,
        offset: f32,
        panel: bool,
    }
    impl View for Notice {
        type Message = ();

        fn body(&mut self, cx: &mut Cx<Self>) -> Element {
            let bar = MenuBar::fixed(cx, vec![Menu::new("Notice").app_items(Some("notice")).close_quit()]).into_element().h(px(self.height));
            let top = (self.height - SMALL_BUTTON_HEIGHT) / 2.0;
            let button = Button::new("Start Fresh…").small().min_width(148.0);
            let mut row = div().size_full().relative().child(bar).child(div().absolute().right(px(m::WINDOW_INSET)).top(px(top + self.offset)).child(button));
            if self.panel {
                let frame = canvas(|g, b| style::frame_rect(g, b, style::c(theme::palette().panel_text)));
                row = row.child(frame.absolute().left(px(180.0)).top(px(top)).w(px(148.0)).h(px(SMALL_BUTTON_HEIGHT)));
            }
            row
        }
    }

    let normal = Notice { height: BAR_HEIGHT, offset: 0.0, panel: false };
    let draw = |notice| Lint::new().window(&WindowOptions::new("Notice", 640.0, BAR_HEIGHT + m::WINDOW_INSET), move |_| notice);
    assert_clean("a small button in the menu bar", &draw(normal));
    for notice in [Notice { panel: true, ..normal }, Notice { offset: 1.0, ..normal }, Notice { height: BAR_HEIGHT - 2.0, ..normal }] {
        let found = draw(notice);
        for &scale in olo_kit::lint::SCALES {
            assert!(found.iter().any(|f| f.scale == scale && f.kind == "crowded-lines"), "missed the close edges of {notice:?} at {scale}×: {found:#?}");
        }
    }
}

struct NarrowFields([Child<TextField>; 3]);

impl View for NarrowFields {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        div().size_full().p(px(m::WINDOW_INSET)).flex().flex_col().gap(px(m::SPACING))
            .children(self.0.iter().map(|field| TextControl::new(cx, field).width(76.0)))
    }
}

#[test]
fn ui_lint_names_a_cut_value_without_showing_it() {
    const VALUE: &str = "A field value much wider than the well";
    let found = Lint::new().window(&WindowOptions::new("Narrow fields", 320.0, 240.0), |cx| {
        NarrowFields([
            text_field(cx, |f| f.name("Date").with_text(VALUE)),
            text_field(cx, |f| f.name("Path").with_text(VALUE).may_shorten()),
            text_field(cx, |f| f.name("Password").with_text(VALUE).password(true)),
        ])
    });
    let cuts: Vec<_> = found.iter().filter(|f| f.kind == "field-cut").collect();
    assert_eq!(cuts.len(), 6, "{found:#?}");
    assert!(cuts.iter().all(|f| f.text.contains(olo_kit::words::tr("Date")) && f.text.contains("64.0 pt available") && !f.text.contains(VALUE)), "{cuts:#?}");
}

#[test]
fn ui_lint_finds_controls_over_each_other() {
    let found = form(true);
    // (Its buttons' words as drawn: the lint runs in any language.)
    let said = olo_kit::words::tr;
    assert!(found.iter().any(|f| f.kind == "overlap" && f.text.contains(said("Revert")) && f.text.contains(said("Defaults"))), "{found:#?}");
    // In every look at every scale: the window with no display took each.
    let mut where_found: Vec<(&str, u32)> = found.iter().filter(|f| f.kind == "overlap").map(|f| (f.look, (f.scale * 100.0) as u32)).collect();
    where_found.sort();
    where_found.dedup();
    assert_eq!(where_found, [("dark", 100), ("dark", 150), ("dark", 200), ("light", 100), ("light", 150), ("light", 200)]);
}

/// The interface's own text, some cut: one-line text running past its
/// box, text truncated with "…", a paragraph clamped to two lines; and
/// some not: a line that fits, a paragraph that wraps in full.
struct Texts;

const PAST: &str = "A long line that runs past the side of its box";
const TRUNCATED: &str = "Truncated to the width of its box with an ellipsis";
const CLAMPED: &str = "A paragraph wrapped to its box and clamped to two lines, so the rest of it never shows at all";
const FITS: &str = "Fits";
const WRAPS: &str = "A paragraph that wraps and shows in full";

impl View for Texts {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        div()
            .size_full()
            .p(px(m::WINDOW_INSET))
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .child(div().w(px(90.0)).overflow_hidden().whitespace_nowrap().child(PAST))
            .child(div().w(px(90.0)).truncate().child(TRUNCATED))
            .child(div().w(px(90.0)).line_clamp(2).child(CLAMPED))
            .child(div().w(px(200.0)).child(FITS))
            .child(div().w(px(200.0)).child(WRAPS))
    }
}

/// Text is read whole whether or not all of it shows (agents find each
/// as a label by its whole text; what's cut is shown whole in a tip,
/// `olo_kit::cut`): the interface's own text is in the window's tree,
/// where the GPUI kit's lint read only what GPUI's text elements cut.
#[test]
fn ui_lint_text_is_read_whole() {
    let mut lint = Lint::new();
    let trees = lint.trees(&WindowOptions::new("Texts", 360.0, 300.0), |_| Texts);
    let labels: Vec<String> = trees[0].1.iter().filter(|n| n.role == "Label").filter_map(|n| n.name.clone()).collect();
    for text in [PAST, TRUNCATED, CLAMPED, FITS, WRAPS] {
        assert!(labels.iter().any(|l| l == text), "{text:?} isn't read whole: {labels:#?}");
    }
}

/// A box's label longer than its box, side by side with the next: a plain box, one that
/// folds with a mark after its label, one with an action at the other end of its top line.
struct LongLabels;

/// A pin's title as an agent may give it (Armada's tabs put their pins' boxes side by side).
const LONG_LABEL: &str = "Every region's rounding table, compared against its ledger, as files";
const ITS_MARK: &str = "New since you last looked";
const ITS_ACTION: &str = "Edit…";

impl View for LongLabels {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::StringView;
        let ink = olo_kit::theme::palette().keyboard_navigation;
        let column = |b: BBox| div().flex_1().min_w_0().child(b.child(StringView::new("Inside")));
        div()
            .size_full()
            .flex()
            .flex_row()
            .gap(px(m::SPACING))
            .p(px(m::SPACING))
            .child(column(BBox::new(LONG_LABEL)))
            .child(column(BBox::new(LONG_LABEL).folds("long folds", true, |_, _| {}).marked(ITS_MARK, ink)))
            .child(column(BBox::new(LONG_LABEL).action(ITS_ACTION, |_, _| {})))
    }
}

/// A box's label is cut with "…" inside its box, beside its latch, its mark and its action,
/// and is read whole by agents. (Fault: a box drew its label whole, past its box into the
/// next: an agent's long pin title over the next pin's in Armada's Agent Pins tab, found by
/// the pin gallery's lint, 2026-12-09.)
#[test]
fn ui_lint_a_boxs_label_longer_than_its_box_is_cut_inside_it() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Long labels", 900.0, 92.0);
    assert_clean("boxes whose labels are longer than they are", &lint.window(&options, |_| LongLabels));
    let trees = lint.trees(&options, |_| LongLabels);
    let whole = |role: &str| trees[0].1.iter().filter(|n| n.role == role && n.name.as_deref() == Some(LONG_LABEL)).count();
    assert_eq!((whole("Group"), whole("DisclosureTriangle")), (3, 1), "a label cut for agents: {:#?}", trees[0].1);
}

/// A view with one timer for what it has due.
#[derive(Default)]
struct Waits {
    due: olo_kit::due::Due,
    woke: u32,
}

impl View for Waits {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        div().size_full()
    }
}

/// What `f` says of the window's view, on its looper, answered once the
/// window has drawn what `f` changed (`WindowCx::after_flush`). Answered
/// at once, the next question could reach the looper before it drew:
/// it draws when its queue is dry, and a question sent straight back
/// kept it from being so, read before the drawing ("only the changed
/// row is drawn again" found none drawn, now and then).
fn ask<V: View, R: Send + 'static>(window: &olo_kit::WindowHandle<V>, f: impl FnOnce(&mut V, &mut Cx<V>) -> R + Send + 'static) -> R {
    let (tx, rx) = std::sync::mpsc::channel();
    window.update(move |v, cx| {
        let answer = f(v, cx);
        cx.after_flush(move |_| {
            let _ = tx.send(answer);
        });
    });
    rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the window's looper answers")
}

/// The top two rows trade places while the display thread queues input.
/// A busy looper tries to draw between messages. It must keep the old
/// targets for that input, then draw even if more presses are coming.
#[test]
fn queued_input_reaches_the_row_drawn_before_the_list_moves() {
    use olo_kit::{FileDropEvent, InteractiveElement as _, MouseButton, point, with_window_on};
    use std::{sync::mpsc, time::Duration};

    type Log = Vec<&'static str>;
    struct Rows([&'static str; 2]);
    impl View for Rows {
        type Message = ();

        fn body(&mut self, _: &mut Cx<Self>) -> Element {
            let mut list = div().size_full().flex().flex_col();
            for name in self.0 {
                let row = div()
                    .h(px(30.0))
                    .child(name)
                    .on_mouse_down(MouseButton::Left, move |_, cx| cx.window_state::<Log>().push(name))
                    .on_mouse_up(MouseButton::Left, move |_, cx| cx.window_state::<Log>().push(name))
                    .on_scroll_wheel(move |_, cx| cx.window_state::<Log>().push(name))
                    .on_drop(move |_, cx| cx.window_state::<Log>().push(name));
                list = list.child(row);
            }
            list.on_mouse_down(MouseButton::Right, |_, cx| cx.window_state::<Log>().push("next press"))
        }
    }

    const GUARD: Duration = Duration::from_secs(10);
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Projects", 160.0, 120.0), |_| Rows(["Amber", "Blue"]));
    let at = point(px(12.0), px(12.0));
    let queued = |rx: mpsc::Receiver<()>| rx.recv_timeout(GUARD).expect("input queued");
    let mut results = Vec::new();
    for event in ["press", "release", "wheel", "drop"] {
        ask(&window, |rows, cx| {
            rows.0 = ["Amber", "Blue"];
            cx.invalidate();
        });
        let next = window.clone();
        let (tx, rx) = mpsc::channel();
        window.update(move |rows, cx| {
            match event {
                "press" => queued(cx.headless_button(at, MouseButton::Left, true)),
                "release" => queued(cx.headless_button(at, MouseButton::Left, false)),
                "wheel" => queued(cx.headless_wheel(at, point(px(0.), px(4.)))),
                _ => {
                    let paths = [std::path::PathBuf::from("plan.txt")].into_iter().collect();
                    queued(cx.headless_drop(FileDropEvent::Entered { position: at, paths }));
                    queued(cx.headless_drop(FileDropEvent::Submit { position: at }));
                }
            }
            rows.0.swap(0, 1);
            cx.invalidate();
            cx.after_flush(|cx| cx.window_state::<Log>().push("draw"));
            cx.looper().defer(move |looper| {
                with_window_on(looper, next.id(), |cx| {
                    let _ = cx.flush_now();
                    // Try again after the first input with a second already queued.
                    next.with(|cx| { let _ = cx.flush_now(); });
                    queued(cx.headless_button(at, MouseButton::Right, true));
                    next.with(move |cx| tx.send(std::mem::take(cx.window_state::<Log>())).unwrap());
                }).expect("the list is open");
            });
        });
        results.push((event, rx.recv_timeout(GUARD).expect("the window took both inputs")));
    }
    window.close();
    assert!(results.iter().all(|(_, log)| log.as_slice() == ["Amber", "draw", "next press"]), "{results:?}");
}

/// `Due` wakes its view once, at the time set; set to the same time
/// again it keeps its timer, set to none it's gone, and `by` keeps the
/// soonest. (In real time, on the window's looper: each answer comes
/// with the time it was given at, so a slow machine fails nothing.)
#[test]
fn ui_lint_due_wakes_once_at_its_time() {
    use std::time::{Duration, Instant};
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Waits", 120.0, 60.0), |_| Waits::default());
    let set = |at: Option<Instant>| ask(&window, move |w, cx| w.due.at(at, cx, |w: &mut Waits, _| w.woke += 1));
    let woke = || ask(&window, |w, _| (w.woke, Instant::now()));
    let at = Instant::now() + Duration::from_millis(400);
    set(Some(at));
    set(Some(at));
    // Not before its time.
    let (n, when) = woke();
    assert!(when >= at || n == 0, "woke {n} times before its time");
    // Once, at it: and, set twice to the one time, only once.
    let woken = Instant::now();
    while woke().0 == 0 && woken.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (n, when) = woke();
    assert!(n == 1 && when >= at, "woke {n} times");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(woke().0, 1);
    // None: no timer.
    set(Some(Instant::now() + Duration::from_millis(200)));
    set(None);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(ask(&window, |w, _| (w.woke, w.due.when())), (1, None));
    // `by`: the soonest asked.
    let left = ask(&window, |w, cx| {
        w.due.by(Instant::now() + Duration::from_secs(9), cx);
        w.due.by(Instant::now() + Duration::from_secs(3), cx);
        w.due.by(Instant::now() + Duration::from_secs(6), cx);
        w.due.when().unwrap().saturating_duration_since(Instant::now())
    });
    assert!(left <= Duration::from_secs(3) && left > Duration::from_secs(2), "{left:?}");
    window.close();
}

/// Something pressed that may be dragged out (a banner's picture): a
/// press on it begins a drag while `drags` says so; a click on it counts.
#[derive(Default)]
struct Draggable {
    drags: bool,
    dragged: u32,
    clicks: u32,
}

impl View for Draggable {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{ClickEvent, InteractiveElement as _, MouseButton, MouseDownEvent};
        div().id("card").size_full().on_click(cx.listener(|v: &mut Draggable, _: &ClickEvent, _| v.clicks += 1)).on_mouse_down(
            MouseButton::Left,
            cx.listener(|v: &mut Draggable, _: &MouseDownEvent, cx| {
                if v.drags {
                    v.dragged += 1;
                    let drag = olo_kit::OutgoingDrag { types: vec![("text/plain".into(), std::sync::Arc::from(&b"picture"[..]))], copy: true, move_: false, ask: false, icon: None };
                    olo_kit::dnd::start(cx, drag, |_| ());
                }
            }),
        )
    }
}

/// A drag takes the press that began it with it: the display takes its release (never told to the window),
/// and a later release over what was pressed is no click of it (a banner's picture dragged out and let go
/// of, then a press on its Delete taken off it onto the card, opened the card); a click is still one.
#[test]
fn ui_lint_a_drag_takes_its_press_with_it() {
    use olo_kit::{MouseButton, point};
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Draggable", 120.0, 60.0), |_| Draggable { drags: true, ..Default::default() });
    let at = point(px(30.0), px(20.0));
    let queued = |rx: std::sync::mpsc::Receiver<()>| rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread takes it");
    let on_display = |f: Box<dyn FnOnce(&mut Cx<Draggable>) -> std::sync::mpsc::Receiver<()> + Send>| queued(ask(&window, move |_, cx| f(cx)));
    on_display(Box::new(move |cx| cx.headless_move(at, None, Default::default())));
    on_display(Box::new(move |cx| cx.headless_button(at, MouseButton::Left, true)));
    assert_eq!(ask(&window, |v, cx| (v.dragged, cx.presses_held())), (1, 0), "the drag took its press");
    // (Its release, the display's: as if let go of where it was dropped, then back over the card.)
    ask(&window, |v, _| v.drags = false);
    on_display(Box::new(move |cx| cx.headless_button(at, MouseButton::Left, false)));
    assert_eq!(ask(&window, |v, _| v.clicks), 0, "a release after a drag clicked what began it");
    // A click is one.
    on_display(Box::new(move |cx| cx.headless_button(at, MouseButton::Left, true)));
    on_display(Box::new(move |cx| cx.headless_button(at, MouseButton::Left, false)));
    assert_eq!(ask(&window, |v, cx| (v.clicks, cx.presses_held())), (1, 0));
    window.close();
}

/// A window's menu bar over a tab strip (Terminal's), along the top or
/// down the side: two groups, a tab in none, one tab faded, New Tab.
struct Strip {
    side: bool,
    /// The tab showing: the one last clicked (the lint clicks each, as
    /// it does a tab view's, and waits for it to show).
    active: usize,
}

impl View for Strip {
    type Message = usize;

    fn message(&mut self, tab: usize, cx: &mut Cx<Self>) {
        self.active = tab;
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{
            Hsla,
            menu::{BAR_HEIGHT, Menu, MenuBar},
            widgets::{STRIP_HEIGHT, STRIP_SIDE_WIDTH, StripAction, StripGroup, StripTab, TabStrip},
        };
        let icon: olo_kit::widgets::strip::PaintFn = std::rc::Rc::new(|g, r| {
            olo_kit::icons::paint(g, r, "terminal");
        });
        let tab = |label: &str, group: Option<usize>, faded: bool| StripTab {
            label: label.to_owned().into(),
            icon: Some(icon.clone()),
            group,
            faded: faded.then(|| "hidden when tiled".into()),
            // (One with something unread: its red dot after the title.)
            unread: (label == "kim@aurora:~/web").then_some(None),
            ..Default::default()
        };
        let tabs = vec![tab("kim@aurora:~/src/olo", Some(0), false), tab("kim@aurora:~/notes", Some(0), true), tab("kim@aurora:~/web", Some(1), false), tab("kim@aurora:~", None, false)];
        let color = |h: f32| Hsla { h, s: 0.7, l: 0.55, a: 1.0 };
        let groups = vec![StripGroup { name: "olo".into(), color: color(0.0) }, StripGroup { name: "notes".into(), color: color(0.08) }];
        let chosen = cx.messenger();
        let mut strip = TabStrip::new("lint-strip", tabs, self.active).groups(groups).group_selection(vec![true, false]).on_action(move |action, _| {
            if let StripAction::Select(tab) = action {
                chosen.send(*tab);
            }
        });
        if self.side {
            strip = strip.side();
        }
        let menus = vec![
            Menu::new("Terminal").app_items(Some("terminal")).close_quit(),
            Menu::new("Edit").item("Copy", "copy"),
            Menu::new("View").item("Bigger Text", "bigger"),
            Menu::new("Tabs").item("Close Tab", "close-tab"),
        ];
        let place = if self.side {
            // (Down to an inset over the bottom: the lint's window isn't
            // Terminal's, whose strip runs to its foot.)
            div().absolute().left_0().top(px(BAR_HEIGHT)).bottom(px(m::WINDOW_INSET)).w(px(STRIP_SIDE_WIDTH))
        } else {
            div().absolute().left_0().right_0().top(px(BAR_HEIGHT)).h(px(STRIP_HEIGHT))
        };
        div().size_full().relative().child(place.child(strip)).child(div().absolute().top_0().left_0().right_0().child(MenuBar::fixed(cx, menus)))
    }
}

/// Terminal's tab strip, along the top and down the side, as agents and
/// the review read it: clean at every scale in every look (the side
/// strip's close boxes once crowded its chips and New Tab, its first
/// chip the menu bar's titles, and its icons and chips' names sat off
/// the menu bar's first title).
#[test]
fn ui_lint_a_tab_strip_is_clean() {
    for side in [false, true] {
        let mut lint = Lint::new();
        // (Along the top, as tall as the bar, the strip and an inset.)
        let height = if side { 260.0 } else { olo_kit::menu::BAR_HEIGHT + olo_kit::widgets::STRIP_HEIGHT + m::WINDOW_INSET };
        let found = lint.window(&WindowOptions::new("Strip", 900.0, height), move |_| Strip { side, active: 2 });
        assert_clean(if side { "the side strip" } else { "the strip along the top" }, &found);
    }
}

/// A tab view whose names don't fit its window: each name cut short is
/// found (as French's Network tabs were); in a window wide enough, none.
struct Pages {
    /// The tab showing: the one last clicked (the lint clicks each, and
    /// waits for it to show).
    chosen: usize,
}

impl View for Pages {
    type Message = usize;

    fn message(&mut self, tab: usize, cx: &mut Cx<Self>) {
        self.chosen = tab;
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let names: Vec<olo_kit::SharedString> = ["Wi-Fi", "Ordre des services", "Mise en forme du trafic", "Détails"].into_iter().map(Into::into).collect();
        let chosen = cx.messenger();
        let tabs = olo_kit::widgets::TabView::new("pages", names, self.chosen)
            .on_select(move |i, _| {
                chosen.send(*i);
            })
            .child(div().h(px(40.0)));
        div().size_full().p(px(m::WINDOW_INSET)).child(tabs)
    }
}

#[test]
fn ui_lint_a_tab_view_cut_short_is_found() {
    let mut lint = Lint::new();
    let found = lint.window(&WindowOptions::new("Pages", 300.0, 140.0), |_| Pages { chosen: 0 });
    let cut: Vec<&Found> = found.iter().filter(|f| f.kind == "text-cut").collect();
    assert!(cut.iter().any(|f| f.text.contains("Mise en forme du trafic")), "{found:#?}");
    // As wide as `tabs_width` says (and the window's inset): whole.
    let wide = olo_kit::widgets::tabs_width(&["Wi-Fi", "Ordre des services", "Mise en forme du trafic", "Détails"]) + 2.0 * m::WINDOW_INSET;
    let found = lint.window(&WindowOptions::new("Pages", wide.ceil(), 140.0), |_| Pages { chosen: 0 });
    assert!(found.iter().all(|f| f.kind != "text-cut"), "{wide}: {found:#?}");
}

/// A sidebar of sections (`Sidebar::sections`) `wide` points wide, beside a page: a
/// heading, long names, rows with a value.
struct Sections {
    wide: f32,
}

fn section_rows() -> Vec<olo_kit::widgets::sidebar::Row> {
    use olo_kit::widgets::sidebar::Row;
    vec![Row::heading("Réglages du serveur distant"), Row::new("cpu", "Напоминания").value("12"), Row::new("memory", "При следующем запуске"), Row::new("cpu", "Продолжать работу").value("Вкл.")]
}

impl View for Sections {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let list = olo_kit::widgets::Sidebar::new("sections", section_rows(), 1).sections().build(cx);
        div().size_full().flex().flex_row().child(div().w(px(self.wide)).h_full().flex_shrink_0().child(list)).child(div().flex_1())
    }
}

#[test]
fn ui_lint_a_sidebars_sections_as_wide_as_their_width_are_whole() {
    let mut lint = Lint::new();
    let wide = olo_kit::widgets::sidebar::width(&section_rows());
    let tall = olo_kit::widgets::sidebar::height(&section_rows()) + 2.0 * m::WINDOW_INSET;
    let found = lint.window(&WindowOptions::new("Sections", wide + 200.0, tall), move |_| Sections { wide });
    assert!(found.iter().all(|f| f.kind != "text-cut"), "{wide}: {found:#?}");
    // Narrower than a row needs, that row is found cut: the heading, a long name, one with
    // a value. (The Advanced window's sidebar was as wide as English's names, and cut two
    // of its three in Russian.)
    for row in section_rows() {
        let narrower = olo_kit::widgets::sidebar::width(std::slice::from_ref(&row)) - 4.0;
        let found = lint.window(&WindowOptions::new("Sections", wide + 200.0, tall), move |_| Sections { wide: narrower });
        assert!(found.iter().any(|f| f.kind == "text-cut" && f.text.contains(row.label.as_ref())), "{} at {narrower}: {found:#?}", row.label);
    }
}

/// What a window's looper is sent of the pointer's moves: a box that
/// lights under it (`on_hover`), one that follows it (`on_mouse_move`),
/// one that does only with ⌘ held, one only while a button is, a
/// drawing that notes an edge of its own (and hears moves only across
/// it, `moves_matter_at_edges`), and the window counting every move it's
/// sent (`on_drag_move`).
struct Moves {
    heard: std::rc::Rc<std::cell::Cell<u32>>,
    over: std::rc::Rc<std::cell::Cell<bool>>,
    /// The moves the drawing heard.
    drawn: std::rc::Rc<std::cell::Cell<u32>>,
    /// Where the lit box's top is (moved under a still pointer).
    top: f32,
}

impl View for Moves {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::InteractiveElement as _;
        let (heard, over, drawn) = (self.heard.clone(), self.over.clone(), self.drawn.clone());
        let boxed = |left: f32, top: f32| div().absolute().left(px(left)).top(px(top)).w(px(40.0)).h(px(20.0));
        div()
            .size_full()
            .relative()
            .on_drag_move(move |_, _| heard.set(heard.get() + 1))
            .child(boxed(20.0, self.top).on_hover(move |o, _| over.set(*o)))
            .child(boxed(100.0, 20.0).on_mouse_move(|_, _| {}))
            .child(boxed(20.0, 50.0).moves_matter_with_command().on_mouse_move(|_, _| {}))
            .child(boxed(80.0, 50.0).moves_matter_while_pressed().on_mouse_move(|_, _| {}))
            .child(
                olo_kit::canvas(|g, _| g.note_pointer_edge(olo_kit::Bounds { origin: olo_kit::point(px(150.0), px(60.0)), size: olo_kit::size(px(30.0), px(20.0)) }))
                    .absolute()
                    .left(px(140.0))
                    .top(px(50.0))
                    .w(px(60.0))
                    .h(px(50.0))
                    .moves_matter_at_edges()
                    .on_mouse_move(move |_, _| drawn.set(drawn.get() + 1)),
            )
    }
}

/// Moving inside a field can leave the last picture current. A change
/// held for the next commit must still prevent a stale screenshot.
#[test]
fn window_picture_distinguishes_an_idle_move_from_a_held_draw() {
    use olo_kit::{Modifiers, point};
    use std::time::Duration;

    const GUARD: Duration = Duration::from_secs(30);
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Picture", 200.0, 100.0), |_| Moves { heard: Default::default(), over: Default::default(), drawn: Default::default(), top: 20.0 });
    let ready = || olo_interface::wait_for_window_picture(window.id(), GUARD);
    ask(&window, |_, _| ());
    assert!(ready(), "the initial picture");
    for n in 1..=2 {
        let sent = ask(&window, |_, cx| cx.headless_move(point(px(120.0), px(30.0)), None, Modifiers::default()));
        sent.recv_timeout(GUARD).expect("the display thread queued the move");
        assert_eq!(ask(&window, |v, _| v.heard.get()), n);
    }
    let idle = ready();
    ask(&window, |v, cx| {
        cx.hold_commit(GUARD);
        v.top = 50.0;
        cx.invalidate();
    });
    let held = ready();
    ask(&window, |_, cx| cx.release_commit());
    let released = ready();
    window.close();
    assert_eq!((idle, held, released), (true, false, true), "after the move, with the new drawing held, then released");
}

/// A window's looper is sent the pointer's moves only where they mean
/// something: across the edges of what lights under it (and of what a
/// drawing notes), every move over what follows it, every move while a
/// button is held, and the first after anything else; elsewhere the
/// display thread keeps them, and keeps where the pointer is for when
/// the looper looks again (a box moved under a still pointer lights).
#[test]
fn ui_lint_moves_reach_the_window_only_where_they_matter() {
    use olo_kit::{Modifiers, MouseButton, point};
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Moves", 200.0, 100.0), |_| Moves { heard: Default::default(), over: Default::default(), drawn: Default::default(), top: 20.0 });
    // (Laid out and committed: the stage has where moves matter.)
    ask(&window, |_, _| ());
    ask(&window, |_, _| ());
    let to_with = |x: f32, y: f32, button: Option<MouseButton>, modifiers: Modifiers| {
        let decided = ask(&window, move |_, cx| cx.headless_move(point(px(x), px(y)), button, modifiers));
        decided.recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread decides");
        ask(&window, |v, _| (v.heard.get(), v.over.get()))
    };
    let to = |x: f32, y: f32, button: Option<MouseButton>| to_with(x, y, button, Modifiers::default());
    // The first move: sent. Then over nothing: kept.
    assert_eq!(to(10.0, 80.0, None), (1, false));
    assert_eq!(to(12.0, 80.0, None), (1, false));
    assert_eq!(to(14.0, 82.0, None), (1, false));
    // Over the box that lights: sent, and it's lit; within it, kept.
    assert_eq!(to(40.0, 30.0, None), (2, true));
    assert_eq!(to(42.0, 31.0, None), (2, true));
    // Near its edge: sent (the looper's own edge may be a pixel off).
    assert_eq!(to(59.5, 31.0, None), (3, true));
    // Out of it: sent, and it isn't lit.
    assert_eq!(to(10.0, 80.0, None), (4, false));
    // Over what follows the pointer: every move.
    assert_eq!(to(120.0, 30.0, None), (5, false));
    assert_eq!(to(122.0, 31.0, None), (6, false));
    // Across the edge a drawing noted: sent; within it, kept.
    assert_eq!(to(165.0, 70.0, None), (7, false));
    assert_eq!(to(166.0, 71.0, None), (7, false));
    assert_eq!(to(10.0, 80.0, None), (8, false));
    assert_eq!(to(12.0, 82.0, None), (8, false));
    // A button held: every move, anywhere.
    assert_eq!(to(14.0, 84.0, Some(MouseButton::Left)), (9, false));
    assert_eq!(to(16.0, 86.0, Some(MouseButton::Left)), (10, false));
    // Let go (the first move after): sent; then kept again.
    assert_eq!(to(18.0, 86.0, None), (11, false));
    assert_eq!(to(16.0, 86.0, None), (11, false));
    // Over what follows the pointer with ⌘ held: its edge, then only
    // with ⌘.
    assert_eq!(to(40.0, 60.0, None), (12, false));
    assert_eq!(to(41.0, 61.0, None), (12, false));
    let command = Modifiers { control: true, ..Default::default() };
    assert_eq!(to_with(42.0, 61.0, None, command), (13, false));
    assert_eq!(to_with(43.0, 62.0, None, command), (14, false));
    // Over what follows it only while a button is held: nothing sent
    // without (not even its edges: only a drag's moves matter there).
    assert_eq!(to(16.0, 86.0, None), (15, false));
    assert_eq!(to(100.0, 60.0, None), (15, false));
    assert_eq!(to(101.0, 61.0, None), (15, false));
    assert_eq!(to(102.0, 61.0, Some(MouseButton::Left)), (16, false));
    assert_eq!(to(16.0, 86.0, None), (17, false));
    assert_eq!(to(30.0, 80.0, None), (17, false));
    // The looper is told where the pointer is, kept moves and all.
    assert_eq!(ask(&window, |_, cx| cx.mouse_position()), point(px(30.0), px(80.0)));
    // The box moved under the still pointer (which the looper last saw at
    // 18, 86, beside it): lit, where the pointer is now.
    ask(&window, |v, cx| {
        v.top = 70.0;
        cx.invalidate();
    });
    assert_eq!(ask(&window, |v, _| v.over.get()), true);
    // What hears moves only across the edges its drawing notes: its own
    // edge and the noted one, not the moves between (it heard the one
    // into the noted edge above).
    let drawn = || ask(&window, |v, _| v.drawn.get());
    assert_eq!(drawn(), 1);
    assert_eq!(to(145.0, 55.0, None), (18, false));
    assert_eq!(drawn(), 2);
    assert_eq!(to(147.0, 57.0, None), (18, false));
    assert_eq!(to(165.0, 70.0, None), (19, false));
    assert_eq!(drawn(), 3);
    window.close();
}

/// A hundred rows of a scroller, each a drawing keyed by what it shows;
/// the rows too with `keyed` (`row_key_by`). Which rows are made and
/// which drawn, as they are.
struct Rows {
    keys: Vec<u64>,
    keyed: bool,
    made: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
    drawn: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
}

impl View for Rows {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::InteractiveElement as _;
        let made = self.made.clone();
        let mut rows = olo_kit::uniform_rows(self.keys.len(), px(20.0), move |near| {
            near.map(|row| {
                made.borrow_mut().push(row);
                olo_kit::view_canvas::<Rows>(move |v, _, _| v.drawn.borrow_mut().push(row)).key_by::<Rows>(move |v| v.keys[row]).id(row).w_full()
            })
            .collect()
        });
        if self.keyed {
            rows = rows.row_key_by::<Rows>(|v, row| v.keys[row]);
        }
        div().size_full().overflow_y_scroll().child(rows)
    }
}

/// Rows keyed by what they are: when the view says what it shows again,
/// those whose key is the same are kept, not made again (nor drawn), and
/// a row whose key changed is made and drawn alone. Without keys every
/// row near what shows is made again (and only the changed one drawn).
#[test]
fn ui_lint_keyed_rows_are_kept() {
    let _lint = Lint::new();
    for keyed in [true, false] {
        let window = olo_kit::open_window(WindowOptions::new("Rows", 200.0, 100.0), move |_| Rows { keys: (0..100).collect(), keyed, made: Default::default(), drawn: Default::default() });
        ask(&window, |_, _| ());
        ask(&window, |_, _| ());
        let taken = |v: &mut Rows| (std::mem::take(&mut *v.made.borrow_mut()), std::mem::take(&mut *v.drawn.borrow_mut()));
        let (made, drawn) = ask(&window, move |v, _| taken(v));
        assert!(made.len() >= 5 && drawn.len() >= 5, "the rows that show, at first: made {made:?}, drawn {drawn:?}");
        let near = made.len();
        // Row 3 changes.
        ask(&window, |v, cx| {
            v.keys[3] = 1000;
            cx.invalidate();
        });
        let (made, drawn) = ask(&window, move |v, _| taken(v));
        assert_eq!(drawn, [3], "only the changed row is drawn again (keyed: {keyed})");
        if keyed {
            assert_eq!(made, [3], "only the changed row is made again");
        } else {
            assert_eq!(made.len(), near, "every row near what shows is made again");
        }
        // Nothing changes: with keys nothing is made.
        ask(&window, |_, cx| cx.invalidate());
        let (made, drawn) = ask(&window, move |v, _| taken(v));
        assert!(drawn.is_empty(), "{drawn:?}");
        assert_eq!(made.len(), if keyed { 0 } else { near });
        window.close();
    }
}

/// Rows of their own heights (`sized_rows`): 20 points, and 40 for every
/// fifth (a heading with air over it). Which are made, and where each
/// was drawn and how tall.
#[derive(Default)]
struct Sized {
    scroll: olo_kit::ScrollHandle,
    made: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
    drawn: std::rc::Rc<std::cell::RefCell<Vec<(usize, f32, f32)>>>,
}

impl View for Sized {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::InteractiveElement as _;
        let made = self.made.clone();
        let tops = olo_kit::row_tops((0..1000).map(|row| if row % 5 == 0 { 40.0 } else { 20.0 }));
        let rows = olo_kit::sized_rows(tops, move |near| {
            near.map(|row| {
                made.borrow_mut().push(row);
                olo_kit::view_canvas::<Sized>(move |v, _, b| v.drawn.borrow_mut().push((row, f32::from(b.top()), f32::from(b.size.height)))).id(row).w_full()
            })
            .collect()
        });
        div().size_full().overflow_y_scroll().track_scroll(&self.scroll).child(rows)
    }
}

/// Rows of their own heights are made only near what shows, each where
/// the heights before it put it and as tall as its own, at the list's
/// top and scrolled far down it.
#[test]
fn ui_lint_sized_rows_are_made_where_they_show() {
    use olo_kit::point;
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Sized", 200.0, 100.0), |_| Sized::default());
    let settle = || {
        ask(&window, |_, _| ());
        ask(&window, |_, _| ());
    };
    let taken = |v: &mut Sized| (std::mem::take(&mut *v.made.borrow_mut()), std::mem::take(&mut *v.drawn.borrow_mut()));
    let check = |first: usize, made: &[usize], drawn: &[(usize, f32, f32)]| {
        assert!(made.contains(&first) && made.len() < 100, "only rows near what shows are made: {made:?}");
        let at = |row: usize| drawn.iter().rev().find(|d| d.0 == row).copied().unwrap_or_else(|| panic!("row {row} drawn: {drawn:?}"));
        for row in first..first + 5 {
            let ((_, top, height), (_, next, _)) = (at(row), at(row + 1));
            assert_eq!(height, if row % 5 == 0 { 40.0 } else { 20.0 }, "row {row}'s height");
            assert_eq!(next - top, height, "row {} starts where row {row} ends", row + 1);
        }
    };
    settle();
    let (made, drawn) = ask(&window, move |v, _| taken(v));
    check(0, &made, &drawn);
    // Scrolled to row 500 (a hundred fives of 120 points each down).
    ask(&window, |v, cx| v.scroll.set_offset(cx, point(px(0.0), px(-12_000.0))));
    settle();
    let (made, drawn) = ask(&window, move |v, _| taken(v));
    check(500, &made, &drawn);
    assert!(!made.contains(&0) && !made.contains(&999), "{made:?}");
    window.close();
}

/// A window that fits what it shows whose body fills it over a footer,
/// as Quick Look's picture over its bar.
#[derive(Default)]
struct Fills {
    /// The body's height as last drawn.
    body: std::rc::Rc<std::cell::Cell<f32>>,
}

impl View for Fills {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        let body = self.body.clone();
        div().size_full().flex().flex_col().child(olo_kit::canvas(move |_, b| body.set(f32::from(b.size.height))).w_full().flex_1().min_h(px(0.0))).child(div().w_full().h(px(40.0)).flex_shrink_0())
    }
}

/// A window that fits what it shows, asked by its app to be taller than
/// the screen has room for (Quick Look sized to a picture on a taller
/// screen than the shortest), is brought back to the room and its body
/// still fills it: scrolled, its body was laid out to nothing (Ben,
/// 2026-11-14: Quick Look "i just get an empty window" after ↓, an empty
/// body over a scroll bar).
#[test]
fn ui_lint_a_fitted_window_past_the_screen_keeps_what_fills_it() {
    struct Room;
    impl Drop for Room {
        fn drop(&mut self) {
            olo_kit::lint::set_room_for_tests(None);
        }
    }
    let _lint = Lint::new();
    olo_kit::lint::set_room_for_tests(Some(300.0));
    let _room = Room;
    let window = olo_kit::open_window(WindowOptions::new("Fills", 400.0, 200.0).dialog(), |_| Fills::default());
    ask(&window, |_, _| ());
    // (As the Frame follows: until the window and its body stay put.)
    let settled = || {
        let mut seen = (0.0, 0.0);
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let now = ask(&window, |v, cx| (f32::from(cx.viewport_size().height), v.body.get()));
            if now == seen && now.1 > 0.0 {
                break;
            }
            seen = now;
        }
        seen
    };
    // Twice, as Quick Look sizes itself to each picture it steps to.
    for tall in [500.0, 480.0] {
        ask(&window, move |_, cx| cx.resize_window(olo_kit::size(px(400.0), px(tall))));
        let (height, body) = settled();
        assert!(height <= 300.5, "asked {tall} tall, the window is {height}, past the room (300)");
        assert!(body >= height - 40.5, "asked {tall} tall, its body is {body} of a window {height} tall: laid out to nothing");
    }
    window.close();
}

/// A panel's content, 700 points wide (as its window lays it out) and
/// `height` tall: where it was last drawn, in the window.
struct Wide {
    height: f32,
    drawn: std::rc::Rc<std::cell::Cell<olo_kit::Bounds<olo_kit::Pixels>>>,
}

impl View for Wide {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        let drawn = self.drawn.clone();
        div().w_full().h(px(self.height)).child(olo_kit::canvas(move |_, b| drawn.set(b)).size_full())
    }
}

/// A fixed panel that follows what it shows, wider than the screen has
/// room for across (one made for 1280 points on 1440 × 900 at 2×, 720
/// points across), is as wide as the room, its content laid out at its own
/// width and scrolled across: it had run off the screen, its scroll bar
/// and right column out of reach (QA, 2026-11-28: Preferences ▸ Display
/// after choosing 200%). Scrolled to its end each way, its content ends
/// at the bars, its far edge in view, no blank past it: laid out as tall
/// as the window, the bar across not taken off, it scrolled 14 points
/// further down than it had content for (reviews, 2026-11-28).
#[test]
fn ui_lint_a_fitted_window_wider_than_the_screen_scrolls_across() {
    use olo_kit::{point, widgets::scroll::SCROLL_BAR};
    struct Room;
    impl Drop for Room {
        fn drop(&mut self) {
            olo_kit::lint::set_room_across_for_tests(None);
            olo_kit::lint::set_room_for_tests(None);
        }
    }
    let _lint = Lint::new();
    olo_kit::lint::set_room_across_for_tests(Some(500.0));
    olo_kit::lint::set_room_for_tests(Some(300.0));
    let _room = Room;
    // 290 tall: room down for it, but not for it and the bar across.
    let window = olo_kit::open_window(WindowOptions { fixed: true, ..WindowOptions::new("Wide", 700.0, 200.0).fits_content() }, |_| Wide { height: 290.0, drawn: Default::default() });
    // (Until the size it asked for has come and it has drawn at it, as
    // the Frame follows: a deadline, not two samples alike.)
    let at = |window: &olo_kit::WindowHandle<Wide>| ask(window, |v, cx| (cx.resize_pending(), f32::from(cx.viewport_size().width), f32::from(cx.viewport_size().height), v.drawn.get()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (width, height, content) = loop {
        let (pending, w, h, content) = at(&window);
        if !pending && (w - 500.0).abs() < 0.5 && (h - 300.0).abs() < 0.5 && (f32::from(content.size.width) - 700.0).abs() < 0.5 {
            break (w, h, content);
        }
        assert!(std::time::Instant::now() < deadline, "the window never came to 500 × 300 with its content 700 wide: {w} × {h}, {content:?}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(width <= 500.5, "the window is {width} wide, past the room across (500)");
    assert!(height <= 300.5, "the window is {height} tall, past the room (300)");
    assert!((f32::from(content.size.height) - 290.0).abs() < 0.5, "its content is {} tall, not its own 290", f32::from(content.size.height));
    // To the end each way: as far as there's content past the view, its
    // bottom at the top of the bar across (4 points down, not 14: 10 of
    // nothing), its right edge at the bar down's left, in view.
    let wheel = |window: &olo_kit::WindowHandle<Wide>, by: (f32, f32)| {
        let turned = ask(window, move |_, cx| cx.headless_wheel(point(px(100.0), px(100.0)), point(px(by.0), px(by.1))));
        turned.recv_timeout(std::time::Duration::from_secs(10)).expect("the wheel turns");
        ask(window, |_, _| ());
        ask(window, |_, cx| olo_kit::lint::frame_scroll(cx.window_id())).expect("the Frame scrolls what it shows")
    };
    let (_, most) = wheel(&window, (0.0, 0.0));
    let past = (f32::from(content.size.width) - (width - SCROLL_BAR), f32::from(content.size.height) - (height - SCROLL_BAR));
    assert!((f32::from(most.height) - past.1).abs() < 0.5, "it scrolls {} down, its content {} past the view", f32::from(most.height), past.1);
    assert!((f32::from(most.width) - past.0).abs() < 0.5, "it scrolls {} across, its content {} past the view", f32::from(most.width), past.0);
    let (down, _) = wheel(&window, (0.0, 1000.0));
    assert_eq!(-f32::from(down.y), past.1, "scrolled to its end down");
    let (end, _) = wheel(&window, (1000.0, 0.0));
    assert_eq!((-f32::from(end.x), -f32::from(end.y)), past, "scrolled to its end each way");
    // And back (a wheel turns one way at a time).
    wheel(&window, (0.0, -1000.0));
    let (start, _) = wheel(&window, (-1000.0, 0.0));
    assert_eq!((f32::from(start.x), f32::from(start.y)), (0.0, 0.0));
    window.close();
}

/// Two hundred rows in a scroller that can be hidden (a list on a tab
/// that isn't chosen), kept by its view; which rows are made.
struct Hides {
    shown: bool,
    scroll: olo_kit::ScrollHandle,
    made: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
}

impl View for Hides {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::InteractiveElement as _;
        if !self.shown {
            return div().size_full();
        }
        let made = self.made.clone();
        let rows = olo_kit::uniform_rows(200, px(20.0), move |near| {
            near.map(|row| {
                made.borrow_mut().push(row);
                div().id(row).w_full().h(px(20.0))
            })
            .collect()
        });
        div().size_full().overflow_y_scroll().track_scroll(&self.scroll).child(rows)
    }
}

/// A list scrolled, hidden and shown again, scrolls from where it was:
/// the display thread, which let it go while it wasn't shown, starts it
/// where its looper has it. (It started it at its top, where none of its
/// rows were made, and the looper took all it said of it after for
/// stale: Agent Screens' History, back from another tab, was blank, its
/// scroll bar at the end, and the wheel did nothing; Ben, 2026-11-14.)
#[test]
fn ui_lint_a_list_shown_again_scrolls_from_where_it_was() {
    use olo_kit::point;
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Hides", 200.0, 100.0), |_| Hides { shown: true, scroll: Default::default(), made: Default::default() });
    let settle = || {
        ask(&window, |_, _| ());
        ask(&window, |_, _| ());
    };
    settle();
    let wheel = |down: f32| {
        let turned = ask(&window, move |_, cx| cx.headless_wheel(point(px(100.0), px(50.0)), point(px(0.0), px(down))));
        turned.recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread scrolls");
        ask(&window, |v, _| f32::from(v.scroll.offset().y))
    };
    // Scrolled by its view, then by the wheel: the display thread has it
    // where the looper put it.
    ask(&window, |v, cx| v.scroll.set_offset(cx, point(px(0.0), px(-2000.0))));
    settle();
    assert_eq!(wheel(40.0), -2040.0, "the wheel scrolls on from where the view put it");
    // Hidden (its layer left out of what's committed), then shown again.
    for shown in [false, true] {
        ask(&window, move |v, cx| {
            v.shown = shown;
            cx.invalidate();
        });
        settle();
    }
    let made = ask(&window, |v, _| std::mem::take(&mut *v.made.borrow_mut()));
    assert!(made.contains(&102), "the rows where it was are made: {made:?}");
    // The wheel moves it from there, both ways, and the rows it comes to
    // are made.
    assert_eq!(wheel(-100.0), -1940.0, "the wheel up, shown again");
    assert_eq!(wheel(60.0), -2000.0, "the wheel down, shown again");
    let made = ask(&window, |v, _| std::mem::take(&mut *v.made.borrow_mut()));
    assert!(made.contains(&97), "the rows it came to are made: {made:?}");
    window.close();
}

/// A list acted on by what's checked (`olo_kit::chosen`): three items,
/// each a check box beside its title, and under them Choose and the
/// counted button, `checked` of each kind (of two problems and one
/// suggestion).
struct Picks {
    checked: [usize; 2],
}

const PROBLEM: olo_kit::chosen::Kind = olo_kit::chosen::Kind { verb: "Fix", one: "Problem", many: "Problems", by_default: true };
const SUGGESTION: olo_kit::chosen::Kind = olo_kit::chosen::Kind { verb: "Apply", one: "Suggestion", many: "Suggestions", by_default: false };

impl View for Picks {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::{chosen, style, widgets::StringView};
        let counts = [(&PROBLEM, self.checked[0], 2), (&SUGGESTION, self.checked[1], 1)];
        let item = |title: &'static str, on: bool| {
            div()
                .flex()
                .items_start()
                .gap(px(m::MARK_GAP))
                .child(CheckBox::new(title, on).mark_only().height(style::line_row(style::PLAIN_SIZE)))
                .child(div().flex_1().min_w_0().child(StringView::new(title).bold(true).wrap(true)))
        };
        div()
            .size_full()
            .p(px(m::WINDOW_INSET))
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .child(item("Rtkit isn't running", self.checked[0] > 0))
            .child(item("USB mice may sleep", self.checked[0] > 1))
            .child(item("Install just", self.checked[1] > 0))
            .child(div().flex().child(div().flex_1()).child(chosen::bar("chosen", &counts, true, |_, _| {}, |_, _| {})))
    }
}

/// A list acted on by what's checked is clean in every look at every
/// scale, with nothing, some or everything checked; agents read each
/// item's box by its title, the Choose links and the button by what
/// they say; and the button keeps its width as it counts, so nothing
/// beside it moves.
#[test]
fn ui_lint_a_list_acted_on_by_whats_checked_is_clean() {
    // (Wide enough for the bar in one row, its links set apart by dots,
    // as `chosen::bar_width` measures it in the language the lint runs in:
    // French's was 2 points wider than the 440 English has room in; a
    // narrower window has `chosen::bar_within` fold them, as Doctor's.)
    let lint = Lint::new();
    let bar = olo_kit::chosen::bar_width(&[(&PROBLEM, 0, 2), (&SUGGESTION, 0, 1)]) + 2.0 * m::WINDOW_INSET;
    drop(lint);
    let options = WindowOptions::new("Picks", bar.ceil().max(440.0), 146.0);
    let mut widths = Vec::new();
    for checked in [[0, 0], [2, 0], [1, 1], [2, 1], [0, 1]] {
        let mut lint = Lint::new();
        assert_clean(&format!("{checked:?} checked"), &lint.window(&options, move |_| Picks { checked }));
        let (_, nodes) = lint.trees(&options, move |_| Picks { checked }).remove(0);
        let named =
            |role: &str, name: &str| nodes.iter().find(|n| n.role == role && n.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("{checked:?}: no {role} {name:?} in {nodes:#?}")).clone();
        // (By what they say, in the language the lint runs in.)
        let said = olo_kit::words::tr;
        assert_eq!(named("CheckBox", said("Install just")).checked, Some(checked[1] > 0));
        for link in ["All", "Problems", "Suggestions", "None"] {
            named("Button", said(link));
        }
        let words = olo_kit::chosen::label(&[(&PROBLEM, checked[0]), (&SUGGESTION, checked[1])]);
        let button = named("Button", &words);
        assert_eq!(button.enabled, checked != [0, 0], "{words}: dimmed only with nothing checked");
        widths.push((words, button.x, button.width));
    }
    assert!(widths.iter().all(|w| (w.1, w.2) == (widths[0].1, widths[0].2)), "the button moved or changed width as it counted: {widths:?}");
}

/// The bar takes no more of its row than it says it does (`bar_width`):
/// from "Choose:" to its button's ring, laid out with room to spare
/// (Astra's and Neon's reviews, 2026-11-28: the default button's ring
/// room wasn't counted, and a bar that "fit" ran 6 points over).
#[test]
fn the_bar_is_as_wide_as_it_says() {
    let mut lint = Lint::new();
    let counts = [(&PROBLEM, 2, 2), (&SUGGESTION, 1, 1)];
    let said = olo_kit::chosen::bar_width(&counts);
    let (_, nodes) = lint.trees(&WindowOptions::new("Picks", 700.0, 146.0), |_| Picks { checked: [2, 1] }).remove(0);
    let named = |name: &str| nodes.iter().find(|n| n.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("no {name:?} in {nodes:#?}")).clone();
    let words = olo_kit::chosen::label(&[(&PROBLEM, 2), (&SUGGESTION, 1)]);
    let (choose, button) = (named(olo_kit::words::tr("Choose:")), named(&words));
    // (Never less than it takes, so a row it "fits" holds it; a little
    // more at most: the links' last gap.)
    let laid = button.x + button.width + olo_kit::widgets::DEFAULT_RING - choose.x;
    assert!(laid <= said + 0.5 && said - laid <= 6.0, "laid out {laid}, said {said}");
}

/// Text measured without a window (`style::text_width_app`) counts the
/// characters its font hasn't, drawn from another: Deskbar's "↓12K ↑3K"
/// beside a widget's name was measured without its arrows, and drawn
/// over the name.
#[test]
fn ui_lint_text_measured_without_a_window_counts_every_character() {
    use olo_kit::{FontWeight, style};
    let _lint = Lint::new();
    let font = style::ui_font(FontWeight::NORMAL);
    let digits = style::text_width_app("12K 3K", style::SMALL_SIZE, &font);
    let arrows = style::text_width_app("↓12K ↑3K", style::SMALL_SIZE, &font);
    assert!(arrows >= digits + 6.0, "two arrows add {:.1} pt", arrows - digits);
}

/// A month to pick a day from, under what steps through it: a pair of
/// arrow buttons, Today, a title and a status cut to what room is left,
/// on the title's line.
struct Month;

impl View for Month {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::{
            style,
            widgets::{ArrowButton, MonthGrid, StringView, month::Day},
        };
        let nav = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::SPACING))
            .child(div().flex().flex_row().flex_shrink_0().child(ArrowButton::back("Previous Month")).child(ArrowButton::on("Next Month")))
            .child(Button::new("Today"))
            .child(div().flex_shrink_0().child(StringView::new("November 2026").size(style::LEAD_SIZE).bold(true).height(m::CONTROL_HEIGHT).beside(style::PLAIN_SIZE)))
            .child(div().flex_1().min_w_0().child(StringView::new("Updated a long while ago, longer than there is room to say").small(true).dim(true).cut(true).beside(style::PLAIN_SIZE)));
        let month = MonthGrid::new("Month", 2026, 11, Day::new(2026, 11, 18))
            .week_start(6)
            .chosen(Day::new(2026, 11, 15), Day::new(2026, 11, 21))
            .marked(vec![Day::new(2026, 11, 3), Day::new(2026, 11, 18), Day::new(2026, 11, 20), Day::new(2026, 12, 1)])
            .on_pick(|_, _| {})
            .on_turn(|_, _| {});
        div().size_full().p(px(m::WINDOW_INSET)).flex().flex_col().gap(px(m::SPACING)).child(nav).child(div().flex().child(month))
    }
}

#[test]
fn ui_lint_a_month_and_its_arrows_are_clean() {
    use olo_kit::widgets::month;
    let mut lint = Lint::new();
    let height = 2.0 * m::WINDOW_INSET + m::CONTROL_HEIGHT + m::SPACING + month::HEIGHT;
    let found = lint.window(&WindowOptions::new("Month", 420.0, height), |_| Month);
    assert_clean("a month under its arrows", &found);
}

/// A tab view given every tab's page (`TabView::pages`): a short one, a
/// tall one, and one that fills the panel to its frame with a list longer
/// than the panel (`fill_page`), scrolled there.
struct Paged {
    chosen: usize,
    scroll: olo_kit::ScrollHandle,
}

impl View for Paged {
    type Message = usize;

    fn message(&mut self, tab: usize, cx: &mut Cx<Self>) {
        self.chosen = tab;
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::IntoElement as _;
        use olo_kit::widgets::{ScrollView, StringView, TabView, tabs};
        let names: Vec<olo_kit::SharedString> = ["Short", "Tall", "List"].into_iter().map(Into::into).collect();
        let chosen = cx.messenger();
        let short = div().w_full().p(px(m::SPACING)).child(StringView::new("One line")).into_element();
        let tall =
            div().w_full().p(px(m::SPACING)).flex().flex_col().gap(px(m::SPACING)).children(["First", "Second", "Third", "Fourth", "Fifth", "Sixth"].into_iter().map(StringView::new)).into_element();
        let inset = tabs::fill_reach() + m::SPACING;
        let rows = (0..30).map(|i| StringView::new(format!("Row {i}")));
        let list = ScrollView::new(&self.scroll).border(false).auto_hide(true).child(div().w_full().p(px(inset)).flex().flex_col().gap(px(m::SPACING)).children(rows)).into_element();
        let paged = TabView::new("paged", names, self.chosen)
            .grows()
            .on_select(move |i, _| {
                chosen.send(*i);
            })
            .pages([short, tall, list])
            .fill_page(2);
        div().w_full().p(px(m::WINDOW_INSET)).child(paged)
    }
}

/// Every tab's page laid out: the window as tall with each tab chosen
/// (the tallest page's height: Rex's Host window's foot moved by 290
/// points from tab to tab before, 2026-11-24); nothing of a page not
/// chosen reaches the lint (its words were read over the chosen page's);
/// the page that fills the panel scrolls its list inside the frame, its
/// bar against it, nothing past the pane.
#[test]
fn ui_lint_a_tab_views_pages_keep_one_height_and_show_one() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Paged", 360.0, 120.0).fits_content();
    assert_clean("the pages", &lint.window(&options, |_| Paged { chosen: 0, scroll: olo_kit::ScrollHandle::new() }));
    let window = olo_kit::open_window(options, |_| Paged { chosen: 0, scroll: olo_kit::ScrollHandle::new() });
    let mut heights = Vec::new();
    for tab in [0, 1, 2, 0] {
        ask(&window, move |v, cx| {
            v.chosen = tab;
            cx.invalidate();
        });
        // (As the window follows what it shows: until it stays put.)
        let mut seen = -1.0;
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let now = ask(&window, |_, cx| f32::from(cx.viewport_size().height));
            if now == seen {
                break;
            }
            seen = now;
        }
        heights.push(seen);
    }
    window.close();
    assert!(heights.iter().all(|h| (h - heights[0]).abs() < 0.5), "the window's height with each tab chosen: {heights:?}");
    assert!(heights[0] > 120.0, "as tall as the tall page: {heights:?}");
}

/// A text field with the keyboard and a segmented control beside it.
struct Segments {
    field: Child<TextField>,
    chosen: usize,
}

impl View for Segments {
    type Message = usize;

    fn message(&mut self, i: usize, cx: &mut Cx<Self>) {
        self.chosen = i;
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let chosen = cx.messenger();
        let segments = olo_kit::widgets::SegmentedControl::new("views", ["Sessions", "Activity"], self.chosen).on_choose(move |i, _| {
            chosen.send(*i);
        });
        div().size_full().p(px(m::WINDOW_INSET)).flex().flex_col().gap(px(m::SPACING)).child(segments).child(TextControl::new(cx, &self.field).label("Name:").divider(60.0))
    }
}

/// A click on a segment chooses it and leaves the keyboard where it was,
/// as a button's does (BeOS's controls): Rex's Sessions and Activity, given
/// the keyboard by a click, took the Space typed next from the pane.
#[test]
fn ui_lint_a_segment_clicked_leaves_the_keyboard_where_it_was() {
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Segments", 360.0, 160.0), |cx| Segments { field: text_field(cx, |f| f), chosen: 0 });
    ask(&window, |v, cx| v.field.focus(cx));
    assert!(ask(&window, |v, cx| v.field.is_focused(cx)), "the field has the keyboard to begin with");
    // (The second segment: right of the control's middle.)
    let at = ask(&window, |_, cx| {
        let c = cx
            .agent_nodes()
            .into_iter()
            .find(|n| n.role == "Segment" && n.name.as_ref().is_some_and(|s| s.as_ref() == olo_kit::words::tr("Activity")))
            .map(|n| n.bounds)
            .expect("the Activity segment");
        olo_kit::point(c.origin.x + c.size.width / 2.0, c.origin.y + c.size.height / 2.0)
    });
    ask(&window, move |_, cx| cx.headless_click(at));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(ask(&window, |v, _| v.chosen), 1, "the segment is chosen");
    assert!(ask(&window, |v, cx| v.field.is_focused(cx)), "and the field keeps the keyboard");
    window.close();
}

/// A search field that can't be searched with now (`set_enabled(false)`)
/// holding text: agents read its text input as not enabled and not to be
/// clicked, as it draws (Astra's and Neon's reviews, 2026-11-28: it was
/// still an enabled, clickable `TextInput`, which a click or ⌘F focused).
struct Searches {
    search: Child<olo_kit::search::SearchField>,
}

impl View for Searches {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        div().size_full().p(px(m::WINDOW_INSET)).child(div().w(px(200.0)).child(&self.search))
    }
}

#[test]
fn a_disabled_search_field_is_not_enabled_to_agents() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Searches", 260.0, 80.0);
    let (_, nodes) = lint
        .trees(&options, |cx| {
            let search = olo_kit::search::search_field(cx, "Search");
            search.update(cx, |s, cx| {
                s.set_text("pdf", cx);
                s.set_enabled(false, cx);
            });
            Searches { search }
        })
        .remove(0);
    let input = nodes.iter().find(|n| n.role == "TextInput").unwrap_or_else(|| panic!("no TextInput in {nodes:#?}"));
    assert!(!input.enabled && !input.clickable, "a disabled search's input: {input:#?}");
}

/// A window taller than the room, its menu bar pinned over what it
/// scrolls: its view saying other menus while pinned has the pinned bar
/// say their titles (Astra's and Neon's reviews, 2026-11-28: the frame
/// kept the old titles, and the old Edit opened the new View by its
/// place).
struct Retitled {
    edit: bool,
}

impl View for Retitled {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar, widgets::StringView};
        let bar = MenuBar::of(self, cx, |v: &mut Retitled, _| vec![Menu::new("File").item("Close", "close"), Menu::new(if v.edit { "Edit" } else { "View" }).item("Copy", "copy")]);
        div().size_full().flex().flex_col().child(bar).child(div().flex().flex_col().p(px(m::WINDOW_INSET)).children((1..=90).map(|i| StringView::new(format!("Line {i}")))))
    }
}

#[test]
fn a_pinned_bar_says_its_menus_titles_as_they_change() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Retitled", 300.0, 200.0).fits_content();
    let titles = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().filter(|n| n.role == "MenuBarItem").filter_map(|n| n.name.clone()).collect::<Vec<_>>();
    let before = lint.tree_after(&options, |_| Retitled { edit: true }, |_, _| {});
    // (In the language the lint runs in, `OLO_LANGUAGE`: Astra's review,
    // 2026-11-29, in French "Fichier" and "Édition".)
    let tr = |t: &'static str| olo_kit::words::tr(t).to_owned();
    assert_eq!(titles(&before), [tr("File"), tr("Edit")], "pinned, as it opens");
    let after = lint.tree_after(
        &options,
        |_| Retitled { edit: true },
        |v, cx| {
            v.edit = false;
            cx.invalidate();
        },
    );
    assert_eq!(titles(&after), [tr("File"), tr("View")], "its menus said again while pinned");
}

/// A pinned bar's menus said again as they're used (a key looked up,
/// an agent asking), before its view's body runs again, are drawn so: the
/// shown Edit opened View by its place (Astra's review, 2026-11-29).
#[test]
fn a_pinned_bar_says_its_menus_said_as_theyre_used() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Retitled", 300.0, 200.0).fits_content();
    let titles = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().filter(|n| n.role == "MenuBarItem").filter_map(|n| n.name.clone()).collect::<Vec<_>>();
    let tr = |t: &'static str| olo_kit::words::tr(t).to_owned();
    let after = lint.tree_after(
        &options,
        |_| Retitled { edit: true },
        |v, cx| {
            // (Said otherwise, the body not run again: a key looked up
            // afterwards, the view not in use, asks for the menus as they
            // are.)
            v.edit = false;
            let window = cx.window_id();
            cx.looper().handle().post(move |looper| {
                olo_kit::with_window_on(looper, window, |cx| {
                    let key = olo_kit::Keystroke { modifiers: Default::default(), key: "f13".into(), key_char: None };
                    let _ = olo_kit::menu::shortcut_command(cx, &key);
                });
            });
        },
    );
    assert_eq!(titles(&after), [tr("File"), tr("View")], "drawn as said");
}

/// What has the keyboard in [`Asked`], looking the chords pressed in it
/// up in its window's menu bar itself, as a terminal does to let the
/// bar's go by (`menu::shortcut_command`): what it found, kept.
struct Asker {
    focus: olo_kit::FocusHandle,
    armed: bool,
    found: Vec<Option<String>>,
}

impl View for Asker {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::InteractiveElement as _;
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|a: &mut Asker, e: &olo_kit::KeyDownEvent, cx| a.found.push(olo_kit::menu::shortcut_command(cx, &e.keystroke))))
    }
}

/// A window whose File ▸ Go is on while its [`Asker`] is armed: its menus
/// read a view of its own, as Viewer's Find Again goes by its preview's,
/// and Olo Agent Armada's Agent menu by its terminal's lock. How many
/// times its body ran, kept.
struct Asked {
    asker: Child<Asker>,
    bodies: u32,
}

impl View for Asked {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar};
        self.bodies += 1;
        let bar = MenuBar::of(self, cx, |v: &mut Asked, cx| vec![Menu::new("File").item("Go", "go").key("g").enabled(v.asker.read(cx).armed)]);
        div().size_full().flex().flex_col().child(bar).child(self.asker.element())
    }
}

/// A chord pressed where a view looks it up itself finds the bar's
/// menus as they are when it's pressed, their window's body not run
/// again since what they go by changed: File ▸ Go's ⌘G, on as its view
/// is armed, and the program's once it isn't. And the window lives on.
/// (The menus were said from inside the view that asked, and read it,
/// taken out of the window while its handler ran: the window's thread
/// ended at the first chord. Any chord pressed in Olo Agent Armada's
/// terminal did so, its Agent menu reading the terminal's lock,
/// 2026-12-10.)
#[test]
fn a_chord_a_view_looks_up_itself_finds_the_menus_as_they_are() {
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Asked", 300.0, 200.0), |cx| {
        let asker = cx.new_view(|_| Asker { focus: olo_kit::FocusHandle::new(), armed: false, found: Vec::new() });
        Asked { asker, bodies: 0 }
    });
    // (The keyboard given first, and drawn: the presses change only what
    // the menus go by, which draws nothing.)
    ask(&window, |v, cx| v.asker.focus(cx));
    let press = |armed: bool| {
        let bodies = ask(&window, move |v, cx| {
            v.asker.update(cx, |a, _| a.armed = armed);
            v.bodies
        });
        ask(&window, |_, cx| cx.headless_key("ctrl-g")).recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread takes the chord");
        let (found, after) = ask(&window, |v, cx| (v.asker.read(cx).found.last().cloned().flatten(), v.bodies));
        assert_eq!(after, bodies, "the window's body ran again, and its menus were said by it");
        found
    };
    assert_eq!(press(true).as_deref(), Some("go"), "armed: Go's chord is the bar's");
    assert_eq!(press(false), None, "not armed: it's the view's own");
    window.close();
}

/// A window taller than the room whose view stops making its bar.
struct Unbarred {
    bar: bool,
}

impl View for Unbarred {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar, widgets::StringView};
        let lines = div().flex().flex_col().p(px(m::WINDOW_INSET)).children((1..=90).map(|i| StringView::new(format!("Line {i}"))));
        let mut column = div().size_full().flex().flex_col();
        if self.bar {
            column = column.child(MenuBar::of(self, cx, |_: &mut Unbarred, _| vec![Menu::new("File").item("Close", "close")]));
        }
        column.child(lines)
    }
}

/// A pinned bar whose view makes no bar any more is gone, its menus not
/// drawn nor their keys taken (Astra's review, 2026-11-29: the last ones
/// stayed).
#[test]
fn a_pinned_bar_its_view_no_longer_makes_is_gone() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Unbarred", 300.0, 200.0).fits_content();
    let bars = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().filter(|n| n.role == "MenuBarItem").count();
    let before = lint.tree_after(&options, |_| Unbarred { bar: true }, |_, _| {});
    assert_eq!(bars(&before), 1, "pinned, as it opens");
    let after = lint.tree_after(
        &options,
        |_| Unbarred { bar: true },
        |v, cx| {
            v.bar = false;
            cx.invalidate();
        },
    );
    assert_eq!(bars(&after), 0, "no bar: {after:#?}");
}

/// An inline error is one "Error" to agents, as wide as its mark and its
/// words (Neon's review, 2026-11-28: it was the 12-point mark's box
/// alone).
struct Erred;

impl View for Erred {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        div().size_full().p(px(m::WINDOW_INSET)).child(div().w(px(300.0)).child(olo_kit::widgets::inline_error("That name is taken.")))
    }
}

#[test]
fn an_inline_error_is_one_error_with_its_words() {
    let mut lint = Lint::new();
    let (_, nodes) = lint.trees(&WindowOptions::new("Erred", 340.0, 80.0), |_| Erred).remove(0);
    let errors: Vec<_> = nodes.iter().filter(|n| n.role == "Error").collect();
    assert_eq!(errors.len(), 1, "{nodes:#?}");
    assert_eq!(errors[0].name.as_deref(), Some("That name is taken."));
    assert!(errors[0].width > 100.0, "the mark and its words: {:#?}", errors[0]);
    // (Its words said once in all, as the Error's name: not as a Label
    // too, Astra's review, 2026-11-29.)
    let said = nodes.iter().filter(|n| n.name.as_deref() == Some("That name is taken.")).count();
    assert_eq!(said, 1, "said once across every role: {nodes:#?}");
}

/// A box of marks: check boxes and a radio button under them, each named
/// with the same words.
struct Marks;

impl View for Marks {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        div().p(px(m::WINDOW_INSET)).child(BBox::new("Options").child(CheckBox::new("Wrap lines", true)).child(CheckBox::new("Same words", false)).child(RadioButton::new("Same words", true)))
    }
}

/// A radio button's label starts where a check box's does, so a box's
/// marks' labels line up, its ring a point wider than a check box's well
/// all the same (Neon's look, 2026-11-28: "Automatically" stood a point
/// right of "Wrap lines" over it): the same words take the same width.
#[test]
fn a_radio_buttons_label_starts_where_a_check_boxs_does() {
    let mut lint = Lint::new();
    let (_, nodes) = lint.trees(&WindowOptions::new("Marks", 320.0, 160.0), |_| Marks).remove(0);
    let of = |role: &str| nodes.iter().find(|n| n.role == role && n.name.as_deref() == Some("Same words")).unwrap_or_else(|| panic!("no {role} in {nodes:#?}")).clone();
    let (check, radio) = (of("CheckBox"), of("RadioButton"));
    assert_eq!(radio.x, check.x, "both on the box's inset");
    assert_eq!(radio.width, check.width, "the radio's label {} points right of the check box's", radio.width - check.width);
    assert_eq!(olo_kit::widgets::RadioButton::LABEL_INSET, m::MARK_SIZE + m::MARK_GAP);
}

/// A window with a menu bar of three menus.
struct Barred;

impl View for Barred {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar, widgets::StringView};
        let bar = MenuBar::of(self, cx, |_: &mut Barred, _| vec![Menu::new("File").item("Close", "close"), Menu::new("Edit").item("Copy", "copy"), Menu::new("View").item("As List", "list")]);
        div().size_full().flex().flex_col().child(bar).child(div().p(px(m::WINDOW_INSET)).child(StringView::new("Nothing chosen yet.")))
    }
}

/// A menu of the bar opened by its title (for an agent or a test, no
/// pointer on the bar yet) has its title lit, as a click on it does
/// (review of the menus, 2026-11-28: opened so, the title stayed unlit,
/// and the menu read as nobody's).
#[test]
fn a_bar_menu_opened_by_its_title_lights_the_title() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Barred", 360.0, 200.0);
    let lit = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().filter(|n| n.role == "MenuBarItem" && n.selected == Some(true)).filter_map(|n| n.name.clone()).collect::<Vec<_>>();
    let shut = lint.tree_after(&options, |_| Barred, |_, _| {});
    assert!(lit(&shut).is_empty(), "nothing open: {:?}", lit(&shut));
    let view = olo_kit::words::tr("View");
    let open = lint.tree_after(
        &options,
        |_| Barred,
        move |_, cx| {
            assert!(olo_kit::menu::open_bar_menu_titled(cx, view), "the bar has a View menu");
        },
    );
    assert_eq!(lit(&open), [view], "View lit as its menu opens");
}

/// A bar too narrow for its titles folds the rest into its »: a title
/// shown opens by its name; one folded away doesn't, the » isn't opened
/// in its place, and nothing is lit (Astra's and Neon's reviews,
/// 2026-11-29: the title at the »'s place opened More Menus and said it
/// had opened the one asked for).
/// A window with more menus than its bar has room for.
struct Crowded;

impl View for Crowded {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar};
        let names = ["File", "Edit", "View", "Window", "Help", "Bookmarks", "History", "Develop"];
        div().size_full().child(MenuBar::of(self, cx, move |_: &mut Crowded, _| names.iter().map(|n| Menu::new(*n).item("Do It", "do-it")).collect()))
    }
}

#[test]
fn a_bar_menu_folded_into_the_more_title_isnt_opened_by_its_title() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Crowded", 240.0, 120.0);
    let lit = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().filter(|n| n.role == "MenuBarItem" && n.selected == Some(true)).filter_map(|n| n.name.clone()).collect::<Vec<_>>();
    let shown = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().filter(|n| n.role == "MenuBarItem").filter_map(|n| n.name.clone()).collect::<Vec<_>>();
    let bar = lint.tree_after(&options, |_| Crowded, |_, _| {});
    let titles = shown(&bar);
    let more = olo_kit::words::tr("More Menus");
    assert!(titles.last().is_some_and(|t| t == more) && titles.len() < 8, "a narrow bar: {titles:?}");
    let first = titles[0].clone();
    // (The first title folded away: at the »'s own place.)
    let names = ["File", "Edit", "View", "Window", "Help", "Bookmarks", "History", "Develop"];
    let folded = olo_kit::words::tr(names[titles.len() - 1]);
    assert!(!titles.iter().any(|t| t == folded), "{folded} folded away: {titles:?}");
    let opened = std::sync::Arc::new(std::sync::Mutex::new(None));
    let said = opened.clone();
    let after = lint.tree_after(
        &options,
        |_| Crowded,
        move |_, cx| {
            *said.lock().unwrap() = Some(olo_kit::menu::open_bar_menu_titled(cx, folded));
        },
    );
    assert_eq!(*opened.lock().unwrap(), Some(false), "a folded title isn't opened by its name");
    assert!(lit(&after).is_empty(), "nothing lit, the » not opened: {:?}", lit(&after));
    let said = opened.clone();
    let after = lint.tree_after(
        &options,
        |_| Crowded,
        move |_, cx| {
            let first: &'static str = Box::leak(first.into_boxed_str());
            *said.lock().unwrap() = Some(olo_kit::menu::open_bar_menu_titled(cx, first));
        },
    );
    assert_eq!(*opened.lock().unwrap(), Some(true));
    assert_eq!(lit(&after).len(), 1, "the first title, shown, lit");
}

/// A window whose bar's first settings item is Sound.
struct Sounds;

impl View for Sounds {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar};
        div().size_full().child(MenuBar::of(self, cx, |_: &mut Sounds, _| vec![Menu::new("File").app_items(Some("sound")).close_quit()]))
    }
}

/// A window whose bar's first settings item is Notifications.
struct Notes;

impl View for Notes {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar};
        div().size_full().child(MenuBar::of(self, cx, |_: &mut Notes, _| vec![Menu::new("File").app_items(Some("notifications")).close_quit()]))
    }
}

/// A window whose bar's Settings… is dimmed.
struct DimmedSettings;

impl View for DimmedSettings {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar};
        div().size_full().child(MenuBar::of(self, cx, |_: &mut DimmedSettings, _| vec![Menu::new("File").item("Preferences…", "app-settings:sound").enabled(false).close_quit()]))
    }
}

/// A window with a bar that has no Settings….
struct NoSettings;

impl View for NoSettings {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::{Menu, menu::MenuBar};
        div().size_full().child(MenuBar::of(self, cx, |_: &mut NoSettings, _| vec![Menu::new("File").close_quit()]))
    }
}

/// A window with no bar of its own (a dialog).
struct Barless;

impl View for Barless {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        div().size_full()
    }
}

/// ⌘, asked for by its command (as a two-part chord bound to Settings
/// comes) opens the asking window's own first panel, whatever bar another
/// window put up last; a window with no bar opens the app's (the last
/// bar's). Bound to a key of its own, F6, it's taken by that key with no
/// Ctrl (Astra's and Neon's reviews, 2026-11-29).
#[test]
fn settings_asked_for_by_command_are_the_asking_windows_own() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Settings", 300.0, 120.0);
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ask = |asked: &std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>| {
        let asked = asked.clone();
        move |cx: &mut olo_kit::WindowCx| asked.lock().unwrap().push(olo_kit::app_menu::settings_now(cx))
    };
    let one = ask(&asked);
    lint.tree_after(&options, |_| Sounds, move |_: &mut Sounds, cx| one(cx));
    let two = ask(&asked);
    lint.tree_after(&options, |_| Notes, move |_: &mut Notes, cx| two(cx));
    // (Sound's window open while another window puts up a bar whose
    // first is Notifications, the last bar put up: Sound's asks, its own.)
    let three = ask(&asked);
    lint.tree_after(
        &options,
        |_| Sounds,
        move |_: &mut Sounds, cx| {
            olo_kit::app_menu::note_bar(&[olo_kit::Menu::new("File").app_items(Some("notifications"))]);
            three(cx)
        },
    );
    let four = ask(&asked);
    lint.tree_after(&options, |_| Barless, move |_: &mut Barless, cx| four(cx));
    // (A bar whose Settings… is dimmed, and a bar with none: nothing,
    // not the app's last bar's; and a dimmed one isn't left for the
    // windows with no bar either: Astra's and Neon's reviews, 2026-11-29.)
    let five = ask(&asked);
    lint.tree_after(&options, |_| DimmedSettings, move |_: &mut DimmedSettings, cx| five(cx));
    let six = ask(&asked);
    lint.tree_after(&options, |_| NoSettings, move |_: &mut NoSettings, cx| six(cx));
    let seven = ask(&asked);
    lint.tree_after(&options, |_| Barless, move |_: &mut Barless, cx| seven(cx));
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked[0].as_deref(), Some("sound"));
    assert_eq!(asked[1].as_deref(), Some("notifications"));
    assert_eq!(asked[2].as_deref(), Some("sound"), "its own, not the last bar's");
    assert_eq!(asked[3].as_deref(), Some("notifications"), "no bar: the app's last one's");
    assert_eq!(asked[4], None, "a dimmed Settings…: nothing");
    assert_eq!(asked[5], None, "a bar with no Settings…: nothing");
    assert_eq!(asked[6].as_deref(), Some("notifications"), "no bar: still the last enabled one, not the dimmed Sound");
    // (A key of its own.)
    let mut profile = olo_protocol::shortcuts::KeyboardProfile::builtin(olo_protocol::shortcuts::Platform::Mac);
    profile.shortcuts.insert("app.settings".into(), vec!["F6".into()]);
    olo_kit_base::keys::set(&profile);
    let f6 = olo_kit::Keystroke { modifiers: Default::default(), key: "f6".into(), key_char: None };
    let taken = olo_kit::keys::opens_settings(&f6, false);
    olo_kit_base::keys::set(&olo_protocol::shortcuts::KeyboardProfile::builtin(olo_protocol::shortcuts::Platform::Mac));
    assert!(taken, "F6, bound to Settings, opens them");
}

/// A tab view turned off, three tabs, the second showing.
struct TabsOff;

impl View for TabsOff {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::{
            IntoElement as _,
            widgets::{StringView, TabView},
        };
        let tabs: std::rc::Rc<[olo_kit::SharedString]> = std::rc::Rc::from(vec!["General".into(), "Files".into(), "Updates".into()]);
        div().size_full().p(px(m::WINDOW_INSET)).child(
            TabView::new("off", tabs, 1)
                .enabled(false)
                .pages([StringView::new("In general").into_element(), StringView::new("The files").into_element(), StringView::new("The updates").into_element()])
                .grows(),
        )
    }
}

/// The lint looks at the page a tab view turned off shows, and doesn't
/// click its tabs: it waited out the wait for each and counted the page
/// still showing as theirs (Astra's review, 2026-11-29).
#[test]
fn a_tab_view_turned_off_is_looked_at_as_it_shows() {
    let mut lint = Lint::new();
    let trees = lint.trees(&WindowOptions::new("Tabs off", 320.0, 160.0), |_| TabsOff);
    let pages: Vec<Option<String>> = trees.iter().map(|(tab, _)| tab.clone()).collect();
    assert_eq!(pages, [Some(olo_kit::words::tr("Files").to_owned())], "only the page it shows");
    // (Not one of its tabs clicked, and so none waited for: counted, not
    // timed, which a busy machine failed: Astra's review, 2026-11-29.)
    assert_eq!(lint.tabs_clicked(), 0, "no tab that can't be chosen is clicked");
}

/// Actions as text buttons and a row of glyph buttons, under a box, in a
/// window's inset.
struct Actions;

impl View for Actions {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::{Glyph, GlyphButton, TextButton};
        let row = || div().flex().flex_row().items_center().gap(px(m::SPACING));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(BBox::new("Options").child(CheckBox::new("Wrap lines", true)))
            .child(row().child(TextButton::new("Reset")).child(TextButton::new("Select None").enabled(false)))
            .child(row().child(GlyphButton::new("Close", Glyph::Close).flush()).child(GlyphButton::new("Add", Glyph::Plus)))
    }
}

/// A text button lines up by its words and a flush glyph button by its
/// mark, on the edge the box above them shares, their faces over the
/// margin; the two text buttons' words a gap apart; and the window is
/// clean (Opus's look, 2026-11-29: Reset as a blue link, and the ×
/// five points in from the edge).
#[test]
fn actions_line_up_by_what_they_show() {
    use olo_kit::widgets::{Glyph, TEXT_BUTTON_PAD, glyph_inset, text_button_width};
    let mut lint = Lint::new();
    let options = WindowOptions::new("Actions", 320.0, 152.0);
    assert_clean("the actions", &lint.window(&options, |_| Actions));
    let (_, nodes) = lint.trees(&options, |_| Actions).remove(0);
    let named = |name: &'static str| nodes.iter().find(|n| n.role == "Button" && n.name.as_deref() == Some(olo_kit::words::tr(name))).unwrap_or_else(|| panic!("{name}: {nodes:#?}"));
    let edge = m::WINDOW_INSET;
    // (Agents read each as what it shows at rest: the words, the mark's
    // side.)
    let (reset, none) = (named("Reset"), named("Select None"));
    assert_eq!(reset.x, edge, "Reset's words on the edge");
    assert_eq!(reset.width, text_button_width("Reset"), "read as its words");
    assert_eq!(none.x - (reset.x + reset.width), m::SPACING, "the words a gap apart");
    let close = named("Close");
    assert_eq!(close.x, edge, "the ×'s side on the edge");
    assert_eq!(close.width, olo_kit::widgets::GLYPH_BUTTON.0 - glyph_inset(Glyph::Close));
    let _ = TEXT_BUTTON_PAD;
}

/// A check box whose label is a sentence, in a column too narrow for it on
/// one line (`CheckBox::wrap`), and one beneath it.
struct Wrapped {
    on: bool,
}

const SENTENCE: &str = "Keep b-copy going when it stops with work left";

impl View for Wrapped {
    type Message = bool;

    fn message(&mut self, on: bool, cx: &mut Cx<Self>) {
        self.on = on;
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        div()
            .size_full()
            .p(px(m::WINDOW_INSET))
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .child(div().w(px(150.0)).child(CheckBox::new(SENTENCE, self.on).height(m::CONTROL_HEIGHT).wrap().on_toggle(cx.msg_with(|on: &bool| *on))))
            .child(CheckBox::new("Beneath it", false))
    }
}

/// A check box's label too long for its column wraps within it, clean in
/// every look at every scale (on one line it ran out of its pane: Olo Agent
/// Armada's Keep It Going box, in Russian), and a click on its words checks
/// it, as one on its mark does.
#[test]
fn ui_lint_a_wrapped_check_box_keeps_to_its_column_and_takes_a_click_on_its_words() {
    use olo_kit::point;
    let mut lint = Lint::new();
    let options = WindowOptions::new("Wrapped", 240.0, 122.0);
    assert_clean("a wrapped check box", &lint.window(&options, |_| Wrapped { on: false }));
    let window = olo_kit::open_window(options, |_| Wrapped { on: false });
    let read = |window: &olo_kit::WindowHandle<Wrapped>| {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let found = olo_kit::lint::nodes(window).into_iter().find(|n| n.role == "CheckBox" && n.name.as_deref() == Some(SENTENCE));
            if found.is_some() || std::time::Instant::now() > until {
                break found.expect("the wrapped box is in the window's tree, named by its words");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    let mark = read(&window);
    assert!(mark.width <= 150.5, "it ran out of its column: {} wide", mark.width);
    assert!(mark.height > 1.5 * m::CONTROL_HEIGHT, "its words on one line: {} tall", mark.height);
    assert_eq!(mark.checked, Some(false));
    // (Its last line's first word, well clear of its mark.)
    let at = point(px(mark.x + m::MARK_SIZE + m::MARK_GAP + 6.0), px(mark.y + mark.height - m::CONTROL_HEIGHT / 2.0));
    window.update(move |_, cx| cx.headless_click(at));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while read(&window).checked != Some(true) {
        assert!(std::time::Instant::now() < until, "a click on its words didn't check it");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    window.close();
}

/// A multi-line field in a narrow well, empty, its hint a sentence.
struct Hinted {
    field: Child<TextField>,
    scroll: olo_kit::ScrollHandle,
}

const HINT: &str = "If you have any remaining work please continue, otherwise stand by for further instructions.";

impl View for Hinted {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::ScrollView;
        div().size_full().p(px(m::WINDOW_INSET)).child(div().w(px(180.0)).h(px(90.0)).child(ScrollView::new(&self.scroll).auto_hide(true).child(div().px(px(m::TIGHT)).child(&self.field))))
    }
}

fn hinted(cx: &mut Cx<Hinted>) -> Hinted {
    let scroll = olo_kit::ScrollHandle::new();
    let field = cx.new_view(|_| TextField::new().name("Words").multiline(false).hint(HINT).scrolled_by(&scroll));
    Hinted { field, scroll }
}

/// A multi-line field's hint longer than the field is wide wraps as its
/// text would, the field as tall as it, clean in every look at every scale
/// (on one line it was cut at the field's edge mid-word: Olo Agent
/// Armada's Keep It Going words, Rex's default, 2026-12-08).
#[test]
fn ui_lint_a_multiline_fields_long_hint_wraps_in_it() {
    let mut lint = Lint::new();
    let options = WindowOptions::new("Hinted", 212.0, 122.0);
    assert_clean("a long hint", &lint.window(&options, hinted));
    let field = lint.trees(&options, hinted).into_iter().flat_map(|(_, nodes)| nodes).find(|n| n.role == "TextInput").expect("the field");
    let line = olo_kit::widgets::TextField::line_height_for(1.0, olo_kit::style::PLAIN_SIZE);
    assert!(field.height >= 3.0 * f32::from(line) - 0.5, "its hint isn't on the lines it takes: {} tall", field.height);
}

#[test]
fn a_short_scroll_bar_gives_the_knob_the_whole_track() {
    use olo_kit::{MouseButton, ScrollHandle, point, widgets::ScrollView};

    struct Well {
        vertical: bool,
        length: f32,
        scroll: ScrollHandle,
    }
    impl View for Well {
        type Message = ();

        fn body(&mut self, _: &mut Cx<Self>) -> Element {
            let (w, h) = if self.vertical { (80.0, self.length) } else { (self.length, 80.0) };
            let content = div().flex_shrink_0().w(px(if self.vertical { 40.0 } else { 400.0 })).h(px(if self.vertical { 400.0 } else { 40.0 }));
            let view = ScrollView::new(&self.scroll).border(false).vertical(self.vertical).horizontal(!self.vertical).child(content);
            div().size_full().child(div().w(px(w)).h(px(h)).child(view))
        }
    }

    let _lint = Lint::new();
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);
    let queued = |rx: std::sync::mpsc::Receiver<()>| rx.recv_timeout(HANG_GUARD).expect("the display thread takes the input");
    for vertical in [true, false] {
        for length in [21.0, 46.0, 8.0, 80.0] {
            let window = olo_kit::open_window(WindowOptions::new("Scroll", 128.0, 128.0), move |_| Well { vertical, length, scroll: ScrollHandle::new() });
            ask(&window, |_, _| ());
            let nodes = olo_kit::lint::nodes(&window);
            let arrows = nodes.iter().filter(|n| n.role == "Button").count();
            assert_eq!(arrows, if length > 46.0 { 2 } else { 0 }, "{length} pt bar: {nodes:?}");
            let track = nodes.iter().find(|n| n.role == "ScrollBar").expect("the scroll bar");
            let (from, to) = if length > 46.0 {
                (length - 7.0, length - 7.0)
            } else {
                assert_eq!(if vertical { track.height } else { track.width }, length);
                (3.0, length - 2.0)
            };
            let along = |at| if vertical { point(px(track.x + 7.0), px(at)) } else { point(px(at), px(track.y + 7.0)) };
            let (start, end) = (along(from), along(to));
            queued(ask(&window, move |_, cx| cx.headless_move(start, None, Default::default())));
            queued(ask(&window, move |_, cx| cx.headless_button(start, MouseButton::Left, true)));
            queued(ask(&window, move |_, cx| cx.headless_move(end, Some(MouseButton::Left), Default::default())));
            queued(ask(&window, move |_, cx| cx.headless_button(end, MouseButton::Left, false)));
            let offset = || ask(&window, |v, _| if v.vertical { -v.scroll.offset().y } else { -v.scroll.offset().x });
            match length {
                8.0 => assert_eq!(offset(), px(0.0), "the gutter took a click"),
                80.0 => assert!(offset() > px(0.0), "the forward arrow did nothing"),
                _ => {
                    let last = px(400.0 - length);
                    assert_eq!(offset(), last, "the knob did not reach the end");
                    queued(ask(&window, move |_, cx| cx.headless_button(start, MouseButton::Left, true)));
                    queued(ask(&window, move |_, cx| cx.headless_button(start, MouseButton::Left, false)));
                    assert!(offset() < last, "the track did not page back");
                }
            }
            window.close();
        }
    }
}

#[test]
fn clicking_and_dragging_in_scrolled_text_uses_the_visible_lines() {
    use olo_kit::{MouseButton, point, style};

    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Message", 212.0, 122.0), hinted);
    let lines = [
        "First line",
        "    agent 01a2: the poll finished after journal entry 141",
        "",
        "error[E0308]: expected a build artifact, found a file entry in the output",
        "Build failed",
        "commit",
        "Last line",
    ];
    let expected = lines.join("\n");
    let commit = expected.find("commit").unwrap();
    let error = expected.find("Build failed").unwrap();
    let queued = |rx: std::sync::mpsc::Receiver<()>| rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread takes the input");
    let selection = || ask(&window, |v, cx| v.field.read(cx).selection());
    for ending in ["\n", "\r\n", "\r"] {
        let pasted = lines.join(ending);
        ask(&window, move |v, cx| {
            v.field.update(cx, |f, cx| {
                f.select_all_text(cx);
                f.insert(&pasted, cx);
            });
            v.scroll.scroll_to_bottom(cx);
        });
        assert_eq!(ask(&window, |v, cx| v.field.read(cx).text().to_owned()), expected);
        let (offset, line) = ask(&window, |v, cx| (v.scroll.offset().y, TextField::line_height_for(cx.scale_factor(), style::PLAIN_SIZE)));
        assert!(offset < px(0.0), "the message must overflow the well");
        let field = olo_kit::lint::nodes(&window).into_iter().find(|n| n.role == "TextInput").expect("the message field");
        let start = point(px(field.x + 1.0), px(field.y + field.height) - line * 1.5);
        let end = point(start.x + px(90.0), start.y);

        queued(ask(&window, move |_, cx| cx.headless_move(start, None, Default::default())));
        queued(ask(&window, move |_, cx| cx.headless_button(start, MouseButton::Left, true)));
        queued(ask(&window, move |_, cx| cx.headless_button(start, MouseButton::Left, false)));
        assert_eq!(selection(), commit..commit, "click with {ending:?} line breaks");

        queued(ask(&window, |_, cx| cx.headless_key("up")));
        assert_eq!(selection(), error..error, "Up from the clicked line");
        queued(ask(&window, |_, cx| cx.headless_key("down")));
        assert_eq!(selection(), commit..commit, "Down returns to the clicked line");

        queued(ask(&window, move |_, cx| cx.headless_button(start, MouseButton::Left, true)));
        queued(ask(&window, move |_, cx| cx.headless_move(end, Some(MouseButton::Left), Default::default())));
        queued(ask(&window, move |_, cx| cx.headless_button(end, MouseButton::Left, false)));
        assert_eq!(selection(), commit..commit + "commit".len(), "drag with {ending:?} line breaks");
    }
    window.close();
}

/// A table of decisions `width` wide: in each row words to read, words that
/// wrap over lines, and two buttons.
struct Decisions {
    width: f32,
}

const WHY: &str = "The release's suite needs a machine of its own: an agent's session can't run thirty-eight of its tests.";

impl View for Decisions {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::IntoElement as _;
        use olo_kit::widgets::{StringView, WrapColumn, WrapTable};
        let columns = vec![WrapColumn::share("Decision", 2.0), WrapColumn::share("Why", 3.0), WrapColumn::points("", 172.0)];
        let mut table = WrapTable::new("Decisions", columns, self.width);
        for (key, what) in [("h1", "Run the suite in a machine"), ("l1", "Pi on an endpoint of its own")] {
            let buttons = div().flex().flex_row().flex_wrap().gap(px(m::TIGHT)).child(Button::new("Approve")).child(Button::new("Decline"));
            table = table.row(key, vec![StringView::new(what).wrap(true).bold(true).into_element(), StringView::new(WHY).wrap(true).into_element(), buttons.into_element()]);
        }
        div().size_full().p(px(m::WINDOW_INSET)).child(table)
    }
}

/// A WrapTable keeps every cell in its column and its row, each row as tall
/// as its tallest cell, clean in every look at every scale; narrower than its
/// shared columns need, it folds, each cell under its column's title, and
/// still nothing leaves it.
#[test]
fn ui_lint_a_wrap_table_keeps_its_cells_in_their_columns_and_folds() {
    let mut lint = Lint::new();
    for (width, folded) in [(560.0, false), (300.0, true)] {
        // (As tall as the table: a window of a height guessed for it left 110 points under it.)
        let options = WindowOptions { fixed: true, ..WindowOptions::new("Decisions", width + 2.0 * m::WINDOW_INSET, 100.0).fits_content() };
        let what = if folded { "a folded table" } else { "a table" };
        assert_clean(what, &lint.window(&options, move |_| Decisions { width }));
        let nodes: Vec<_> = lint.trees(&options, move |_| Decisions { width }).into_iter().flat_map(|(_, nodes)| nodes).collect();
        let table = nodes.iter().find(|n| n.role == "Table").expect("the table, to agents");
        let rows: Vec<_> = nodes.iter().filter(|n| n.role == "Row").collect();
        let titles = nodes.iter().filter(|n| n.role == "ColumnHeader").count();
        assert_eq!((rows.len(), titles), (2, if folded { 0 } else { 3 }), "{what}");
        let buttons: Vec<_> = nodes.iter().filter(|n| n.role == "Button").collect();
        assert_eq!(buttons.len(), 4, "{what}");
        for b in buttons {
            let row = rows.iter().find(|r| b.y >= r.y - 0.5 && b.y < r.y + r.height).expect("a button in no row");
            assert!(b.x >= table.x && b.x + b.width <= table.x + table.width + 0.5, "{what}: a button left the table: {b:?}");
            assert!(b.y + b.height <= row.y + row.height + 0.5, "{what}: a button ran out of its row: {b:?} in {row:?}");
        }
    }
}

/// A box that folds (`BBox::folds`): open, its label is a latch and what it holds is under
/// it; closed, the latch and label alone; both clean in every look at every scale, and to
/// agents a disclosure named by its label, checked while open. (Agent Armada's pins fold
/// so: a latch drawn over the label, or a frame's gap too short for both, are found here.)
/// Marked (`BBox::marked`), folding or not, its dot stands after its label in the top
/// line's gap, never over the words, and agents read it by what it says.
#[test]
fn ui_lint_a_box_that_folds_is_a_latch_and_clean() {
    struct Folding {
        open: bool,
        folds: bool,
        marked: bool,
    }
    use olo_kit::IntoElement as _;
    impl View for Folding {
        type Message = bool;

        fn message(&mut self, open: bool, cx: &mut Cx<Self>) {
            self.open = open;
            cx.invalidate();
        }

        fn body(&mut self, cx: &mut Cx<Self>) -> Element {
            let mut boxed = BBox::new("Standup");
            if self.folds {
                boxed = boxed.folds("standup-fold", self.open, cx.msg_with(|open: &bool| *open));
            }
            if self.marked {
                boxed = boxed.marked("Changed since you last looked", [0x5E, 0x6E, 0x84, 0xFF]);
            }
            let boxed = if self.open { boxed.child(CheckBox::new("Shipped the sign-in page", true)) } else { boxed };
            div().w_full().flex().flex_col().p(px(m::WINDOW_INSET)).child(boxed).into_element()
        }
    }
    for (open, folds, marked) in [(true, true, false), (false, true, false), (true, true, true), (false, true, true), (true, false, true)] {
        let options = WindowOptions::new("Fold", 300.0, if open { 92.0 } else { 64.0 }).fits_content();
        let said = format!("a box{}{}", if folds { if open { " open" } else { " folded" } } else { "" }, if marked { ", marked" } else { "" });
        assert_clean(&said, &Lint::new().window(&options, move |_| Folding { open, folds, marked }));
        let trees = Lint::new().trees(&options, move |_| Folding { open, folds, marked });
        let nodes = &trees[0].1;
        if folds {
            let latch = nodes.iter().find(|n| n.role == "DisclosureTriangle").unwrap_or_else(|| panic!("{said}: no latch for agents: {nodes:#?}"));
            assert_eq!((latch.name.as_deref(), latch.checked), (Some("Standup"), Some(open)), "{said}");
        }
        assert_eq!(nodes.iter().any(|n| n.name.as_deref() == Some("Shipped the sign-in page")), open, "{said}");
        let mark = nodes.iter().find(|n| n.role == "Status" && n.name.as_deref() == Some("Changed since you last looked"));
        assert_eq!(mark.is_some(), marked, "{said}: the mark for agents: {nodes:#?}");
        if let Some(mark) = mark {
            // (After the words, as wide as they are bold, and the latch where there is one.)
            let words = olo_kit::style::text_width(olo_kit::SharedString::from("Standup"), olo_kit::style::PLAIN_SIZE, olo_kit::style::ui_font(olo_kit::FontWeight::BOLD));
            let group = nodes.iter().find(|n| n.role == "Group" && n.name.as_deref() == Some("Standup")).unwrap_or_else(|| panic!("{said}: the box"));
            let ends = group.x + m::BOX_INSET + f32::from(words) + if folds { 12.0 + m::MARK_GAP } else { 0.0 };
            assert!(mark.x >= ends + m::MARK_GAP - 0.5, "{said}: the mark at {} over the label, which ends at {ends}", mark.x);
            assert!(mark.y + mark.height <= group.y + m::LABEL_ROW + 0.5, "{said}: the mark under the top line");
        }
    }
}

/// A paragraph of at most `most` lines (`StringView::lines`, or `wrap` where None), between
/// two buttons, in a column `width` wide.
struct Bounded {
    text: &'static str,
    most: Option<usize>,
    width: f32,
}

impl View for Bounded {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::StringView;
        let words = StringView::new(self.text);
        let words = match self.most {
            Some(most) => words.lines(most),
            None => words.wrap(true),
        };
        div()
            .size_full()
            .p(px(m::WINDOW_INSET))
            .child(div().w(px(self.width)).flex().flex_col().child(Button::new("Above")).child(words).child(Button::new("Below")))
    }
}

/// Five lines' worth of words in a column too narrow for them.
const FIVE_LINES: &str = "Every program a folder's settings run, its hooks and status line, five servers more, and what the account's own settings bring";
/// Words that take two lines of the same column.
const TWO_LINES: &str = "Two lines of words, no more";

/// What a `Bounded` shows at a scale.
struct Seen {
    scale: f32,
    /// How tall its paragraph is: from the bottom of Above to the top of Below.
    tall: f32,
    /// The lines it draws, top first.
    lines: Vec<String>,
    /// What agents read.
    read: Vec<String>,
    /// What it noted as cut.
    cut: Vec<String>,
}

/// What a `Bounded` shows at each of 1×, 1.5× and 2×.
fn bounded(view: Bounded) -> Vec<Seen> {
    let window = olo_kit::open_window(WindowOptions::new("Bounded", 300.0, 260.0), move |_| Bounded { ..view });
    let mut out = Vec::new();
    for scale in [1.0f32, 1.5, 2.0] {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ask(&window, move |_, cx| {
            cx.set_headless_scale(scale);
            cx.scale_factor() == scale
        }) {
            assert!(std::time::Instant::now() < until, "{scale}×: the window never took the scale");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        window.with(move |cx| {
            let _ = tx.send((olo_kit::review::drawn_lines(cx), cx.cut_texts().into_iter().map(|(_, whole)| whole.to_string()).collect::<Vec<_>>()));
        });
        let (mut drawn, cut) = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the window's looper answers");
        let nodes = olo_kit::lint::nodes(&window);
        let button = |name: &'static str| nodes.iter().find(|n| n.role == "Button" && n.name.as_deref() == Some(olo_kit::words::tr(name))).unwrap_or_else(|| panic!("{scale}×: no {name}: {nodes:#?}")).clone();
        let (above, below) = (button("Above"), button("Below"));
        drawn.sort_by(|a, b| a.1.total_cmp(&b.1));
        let lines = drawn.into_iter().map(|(words, _, _)| words).filter(|w| w != olo_kit::words::tr("Above") && w != olo_kit::words::tr("Below")).collect();
        let read = nodes.iter().filter(|n| n.role == "Label").filter_map(|n| n.name.clone()).collect();
        out.push(Seen { scale, tall: below.y - (above.y + above.height), lines, read, cut });
    }
    window.close();
    out
}

/// `StringView::lines(3)`: five lines' worth of words is three lines tall and no more at 1×,
/// 1.5× and 2×, its third line ending where a word does, with "…", the whole read by agents
/// and noted as cut (its tip); words that fit are drawn whole, as tall as `wrap` sets them,
/// nothing noted. (Olo Agent Armada's agent head: what a folder brings, which grows with
/// the folder, mustn't push the rest of the window away.)
#[test]
fn ui_lint_a_paragraph_of_at_most_three_lines_ends_at_a_word() {
    let line = olo_kit::style::PLAIN_SIZE * olo_kit::style::LINE_HEIGHT;
    for Seen { scale, tall, lines, read, cut } in bounded(Bounded { text: FIVE_LINES, most: Some(3), width: 120.0 }) {
        assert!((tall - (3.0 * line).ceil()).abs() < 1.0, "{scale}×: {tall} tall, not three lines of {line}: {lines:?}");
        assert_eq!(lines.len(), 3, "{scale}×: {lines:?}");
        let last = lines[2].strip_suffix('…').unwrap_or_else(|| panic!("{scale}×: its last line has no “…”: {lines:?}")).trim_end();
        let shown = format!("{} {} {last}", lines[0], lines[1]);
        assert!(FIVE_LINES.starts_with(&shown) && FIVE_LINES[shown.len()..].starts_with(' '), "{scale}×: cut mid-word, or not the text's beginning: {lines:?}");
        assert!(read.iter().any(|r| r == FIVE_LINES), "{scale}×: agents don't read it whole: {read:?}");
        assert_eq!(cut, [FIVE_LINES], "{scale}×: its cut isn't noted (no tip)");
    }
    let wrapped = bounded(Bounded { text: TWO_LINES, most: None, width: 120.0 });
    for (Seen { scale, tall, lines, read, cut }, Seen { tall: wrap_tall, .. }) in bounded(Bounded { text: TWO_LINES, most: Some(3), width: 120.0 }).into_iter().zip(wrapped) {
        assert!((tall - wrap_tall).abs() < 1.0, "{scale}×: {tall} tall where wrap is {wrap_tall}");
        assert!((tall - (2.0 * line).ceil()).abs() < 1.0, "{scale}×: {tall} tall, not its two lines: {lines:?}");
        assert_eq!(lines.join(" "), TWO_LINES, "{scale}×: not drawn whole: {lines:?}");
        assert!(read.iter().any(|r| r == TWO_LINES), "{scale}×: {read:?}");
        assert!(cut.is_empty(), "{scale}×: noted as cut: {cut:?}");
    }
}

/// A page taller than its tab view's pane, the window's foot under the
/// tab view (Armada's Providers in the smallest tile, 2026-12-09): under
/// a box, a line the kit draws and a paragraph the interface lays out,
/// each laid out under the pane and across the foot. Each starts in no
/// box, and nothing found either. Beside the box, a plain box (a
/// segmented control's slot, a well) with a line run out of its bottom,
/// in the pane.
struct Overfull;

/// The line the kit draws (a text), and the paragraph (a label alone).
const UNDER_THE_PAGE: &str = "Under the page";
const WRAPPED_UNDER_IT: &str = "Wrapped under it";
/// The line out of the plain box.
const OUT_OF_ITS_BOX: &str = "Out of its box";

impl View for Overfull {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::IntoElement as _;
        use olo_kit::widgets::{StringView, TabView};
        // (One tab: the lint clicks each.)
        let names: Vec<olo_kit::SharedString> = vec!["Providers".into()];
        // (The tab view 140 points tall, its page 140 − 22 − 2 × 16 = 86
        // from y 38: the box, about 56, and a block of 44 put the lines at
        // 138 on, under the page's 124, above the foot's own words.)
        // (The plain box 24 tall, its line 18 down: out of it by about 6,
        // at y 56 to 73, in the pane.)
        let plain = div()
            .relative()
            .flex_none()
            .w(px(100.0))
            .h(px(24.0))
            .child(olo_kit::canvas(olo_kit::review::container).absolute().inset_0())
            .child(div().absolute().left(px(0.0)).top(px(18.0)).child(StringView::new(OUT_OF_ITS_BOX)));
        let page = div()
            .flex()
            .flex_col()
            .child(div().flex().flex_row().gap(px(m::SPACING)).child(div().flex_1().min_w_0().child(BBox::new("Accounts").child(StringView::new("One account")))).child(plain))
            .child(div().flex_none().h(px(44.0)))
            .child(StringView::new(UNDER_THE_PAGE))
            .child(StringView::new(WRAPPED_UNDER_IT).wrap(true));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().relative().flex_1().min_h_0().child(TabView::new("pages", names, 0).child(page)))
            .child(div().flex_none().h(px(80.0)).px(px(m::WINDOW_INSET)).pb(px(m::WINDOW_INSET)).flex().flex_col().justify_end().child(StringView::new("Updated 09:41")))
            .into_element()
    }
}

#[test]
fn ui_lint_a_line_under_its_page_is_found() {
    let found = Lint::new().window(&WindowOptions::new("Overfull", 360.0, 220.0), |_| Overfull);
    let over = |words: &str| found.iter().any(|f| f.kind == "overflow" && f.text.contains(words));
    assert!(over(UNDER_THE_PAGE) && over(WRAPPED_UNDER_IT), "{found:#?}");
    // (The box in the page, and its label and group, which its frame says:
    // in the page, not out of the box.)
    assert!(!over("Accounts") && !over("One account"), "{found:#?}");
    // (A line in the pane is still in the plain box it starts in.)
    assert!(over(OUT_OF_ITS_BOX), "{found:#?}");
}

/// A row as wide as `width`, a line as wide as its words at its end.
struct HungOff {
    width: f32,
}

impl View for HungOff {
    type Message = ();

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::StringView;
        div().size_full().child(div().w(px(self.width)).flex().flex_row().child(div().flex_1()).child(StringView::new(HUNG_OFF).small(true)))
    }
}

/// Words whose box, a whole number of points, is a part of a device pixel wider than they are.
const HUNG_OFF: &str = "· 1 blocked";

/// A line as wide as its words, hung off the right edge of its row (Armada's board in a line,
/// at the end of its tab's head): at 1×, 1.25×, 1.5×, 1.75× and 2×, its row's right edge on a
/// device pixel or not, its words end inside the row, and as near its edge as their box
/// allows. (At 1.5× their box began on half a pixel, rounded up: they ran a quarter of a pixel
/// past it, under the window's inset, Armada's “· 1 blocked” in a vertical third of a
/// 1920 × 1200 screen, 2026-12-09.)
#[test]
fn ui_lint_words_hung_off_a_right_edge_end_inside_it_at_every_scale() {
    let window = olo_kit::open_window(WindowOptions::new("Hung off", 460.0, 80.0), |_| HungOff { width: 400.0 });
    for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ask(&window, move |_, cx| {
            cx.set_headless_scale(scale);
            cx.scale_factor() == scale
        }) {
            assert!(std::time::Instant::now() < until, "{scale}×: the window never took the scale");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // (Four widths: the box's left on every part of a pixel each scale has.)
        for width in [400.0f32, 401.0, 402.0, 403.0] {
            ask(&window, move |v, cx| {
                v.width = width;
                cx.invalidate();
            });
            let nodes = olo_kit::lint::nodes(&window);
            let words = nodes.iter().find(|n| n.role == "Label" && n.name.as_deref() == Some(olo_kit::words::tr(HUNG_OFF))).unwrap_or_else(|| panic!("{scale}× in {width}: no “{HUNG_OFF}”: {nodes:#?}"));
            let right = words.x + words.width;
            assert!(right <= width + 1e-3, "{scale}× in {width}: “{HUNG_OFF}” ends at {right}, past its row's right");
            // (Its box is under a point wider than it; drawn a device pixel before it at most.)
            assert!(right >= width - 1.0 - 1.0 / scale - 1e-3, "{scale}× in {width}: “{HUNG_OFF}” ends at {right}, short of where its box does");
        }
    }
    window.close();
}

/// A window for a menu to open over.
struct Under;

impl View for Under {
    type Message = ();

    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        div().size_full()
    }
}

/// The row a menu's review is to name.
const LONG_ROW: &str = "Archive Everything Older Than a Year";

/// A window with a menu open over it. The review as the app answers
/// `{"review":true}` is the window's alone, as it always was (a menu isn't a
/// window's layout), and says nothing of menus; asked with them
/// (`{"review_menus":true}`), the menu is there besides, marked a menu, and as a
/// menu opens (as wide as its widest row) nothing is found in it. Made narrower
/// than its rows, as a screen's edge would leave it, the row that doesn't fit is
/// found, named: the layout lint's look at what a tab whose click opens a menu
/// offers (Telegram's More, 2026-12-09).
#[test]
fn ui_lint_a_menu_is_reviewed_when_asked_and_only_then() {
    use olo_kit::words::tr;
    use olo_kit_base::{commands::WindowReview, review::Level};
    let mut lint = Lint::new();
    let options = WindowOptions::new("Under", 400.0, 300.0);
    let more = tr("More");
    let open = |cx: &mut olo_kit::WindowCx| {
        let menu = olo_kit::menu::Menu::new("More").item(LONG_ROW, "archive").item("Mute", "mute");
        olo_kit::menu::context_menu(cx, menu, olo_kit::point(px(20.0), px(20.0)), |_, _| {}).map(|menu| menu.id())
    };
    // (The program's answer, of its window and its menu: tests that hold no `Lint` open
    // windows of their own meanwhile, "Bounded" and "Hung off", and the answer has them too.)
    let said = |reviews: &[WindowReview]| {
        let mut said: Vec<(String, bool)> = reviews.iter().filter(|r| r.title == "Under" || r.title == more).map(|r| (r.title.clone(), r.menu)).collect();
        said.sort();
        said
    };
    let (plain, asked) = lint.menu_reviews(&options, |_| Under, open, None);
    assert_eq!(said(&plain), [("Under".to_string(), false)], "the review with a menu open: the window's alone");
    assert!(!serde_json::to_string(&plain).expect("an answer").contains("\"menu\""), "the review says nothing of menus: {plain:#?}");
    let mut expected = [(more.to_owned(), true), ("Under".to_owned(), false)];
    expected.sort_unstable();
    assert_eq!(said(&asked), expected, "asked for menus: the menu besides, marked");
    let menu = asked.iter().find(|r| r.menu && r.title == more).expect("the menu's review");
    assert!(menu.findings.is_empty(), "a menu as wide as its rows: {:#?}", menu.findings);
    let (plain, asked) = lint.menu_reviews(&options, |_| Under, open, Some(120.0));
    assert_eq!(said(&plain), [("Under".to_string(), false)], "narrowed, the review: the window's alone");
    let menu = asked.iter().find(|r| r.menu && r.title == more).expect("the narrowed menu's review");
    // (Named as the review names a line of words: by its first 28 characters.)
    let named = format!("\"{}\"", LONG_ROW.chars().take(28).collect::<String>());
    assert!(menu.findings.iter().any(|f| f.level == Level::Error && f.text.starts_with(&named)), "a row that doesn't fit, named {named}: {:#?}", menu.findings);
}

/// Something that takes files (`on_drop`) on its left half, and nothing on its right: what
/// it was handed.
#[derive(Default)]
struct TakesFiles {
    got: Vec<std::path::PathBuf>,
}

impl View for TakesFiles {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::InteractiveElement as _;
        let takes = div().w(px(100.0)).h_full().on_drop(cx.listener(|v: &mut TakesFiles, paths: &olo_kit::ExternalPaths, _| v.got.extend(paths.paths().iter().cloned())));
        div().size_full().flex().flex_row().child(takes).child(div().w(px(100.0)).h_full())
    }
}

/// Test `name` run again in a process of its own, whose home and cache are a folder of its
/// own: that folder, there, where the test goes on; none here, once that run has passed (the
/// folder removed).
fn in_a_home_of_its_own(name: &str) -> Option<std::path::PathBuf> {
    const CHILD_HOME: &str = "OLO_KIT_TEST_HOME";
    if let Some(home) = std::env::var_os(CHILD_HOME) {
        return Some(home.into());
    }
    let scratch = test_dir::new("kit-");
    let home = scratch.path();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads", "1"])
        .env(CHILD_HOME, home)
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.contains("1 passed"), "{name}, in a home of its own:\n{said}");
    None
}

/// A picture dragged out of a web page (Chrome's `application/octet-stream;name="sun.png"`,
/// its bytes, and no `text/uri-list`) and dropped on what takes files is handed over as a
/// file, `sun.png` with its bytes, saved in the cache's `olo/dropped`; dropped where nothing
/// takes files, nothing is saved. (The fault: no element was ever handed one, so a picture
/// dragged from Chrome onto Mail's composer, a chat or a to-do did nothing. In a home of its
/// own: what's dropped is saved in its cache.)
#[test]
fn ui_lint_a_picture_dropped_by_its_contents_is_handed_over_as_a_file() {
    use olo_kit::{DropOffer, FileDropEvent, point};
    let Some(home) = in_a_home_of_its_own("ui_lint_a_picture_dropped_by_its_contents_is_handed_over_as_a_file") else { return };
    let _lint = Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Takes Files", 200.0, 100.0), |_| TakesFiles::default());
    const PICTURE: &[u8] = b"\x89PNG\r\n\x1a\n the picture's bytes";
    let dropped = home.join("cache/olo/dropped");
    let drop_at = |x: f32| {
        let at = point(px(x), px(50.0));
        let types = vec!["text/x-moz-url".to_owned(), "application/octet-stream;name=\"sun.png\"".to_owned(), "text/html".to_owned(), "text/plain;charset=utf-8".to_owned()];
        let events = [
            FileDropEvent::Offered { offer: DropOffer { types, copy: true, ..Default::default() }, position: at },
            FileDropEvent::Entered { position: at, paths: Default::default() },
            FileDropEvent::Pending { position: at },
            FileDropEvent::Contents { position: at, name: "sun.png".into(), data: PICTURE.to_vec() },
        ];
        for event in events {
            let told = ask(&window, move |_, cx| cx.headless_drop(event));
            told.recv_timeout(std::time::Duration::from_secs(10)).expect("the window is told it");
        }
        ask(&window, |_, _| ());
    };
    // Where nothing takes files: nothing saved, nothing handed over.
    drop_at(150.0);
    assert!(ask(&window, |v, _| v.got.is_empty()), "handed a file where nothing takes files");
    assert!(std::fs::read_dir(&dropped).map_or(true, |mut d| d.next().is_none()), "saved where nothing takes files");
    // On what takes files: handed over once it's saved (on a worker), as a file.
    drop_at(50.0);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let got = loop {
        let got = ask(&window, |v, _| v.got.clone());
        if !got.is_empty() || std::time::Instant::now() > until {
            break got;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(got.len(), 1, "handed {got:?}");
    assert!(got[0].starts_with(&dropped) && got[0].file_name().is_some_and(|n| n == "sun.png"), "handed {got:?}");
    assert_eq!(std::fs::read(&got[0]).expect("the file handed over"), PICTURE);
    window.close();
}

/// A table of three columns, Name, Size and a mark with no title that sorts
/// nothing, whose app sorts it (and counts each sort it is told of) or not.
struct Table {
    list: olo_kit::widgets::ListModel,
    sorts: bool,
    told: usize,
}

impl View for Table {
    type Message = ();

    fn message(&mut self, _: (), _: &mut Cx<Self>) {
        self.told += 1;
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::{Column, ColumnListView};
        let columns = vec![Column::new("Name", 120.0), Column::new("Size", 80.0).right(), Column::new("", 24.0).no_sort()];
        let list = ColumnListView::new(cx, "sorting", &self.list, columns, 3, |_: &Table, cell, g| cell.text(g, "x"));
        let list = if self.sorts { list.on_sort(cx.msg(())) } else { list };
        div().size_full().child(list)
    }
}

/// A header sorts where its list's app sorts it: a click on a title sorts
/// by it, up, and its app is told; a second, the other way; the title says
/// so to an agent (selected, "ascending" or "descending"). The mark's
/// column, of no title, takes no press. In a table whose app sorts
/// nothing, no title takes a press: nothing is sorted, no arrow drawn, and
/// an agent reads none as clickable. (Fault: every table's header took a
/// click, drew its arrow and sorted nothing, Activity's in Olo Agent
/// Armada among them: activity-sort.)
#[test]
fn ui_lint_a_header_sorts_only_where_its_list_does() {
    use olo_kit::{MouseButton, point, words::tr};
    let _lint = Lint::new();
    let (name, size) = (tr("Name"), tr("Size"));
    for sorts in [true, false] {
        let window = olo_kit::open_window(WindowOptions::new("Sorting", 300.0, 160.0), move |_| Table { list: olo_kit::widgets::ListModel::new(false), sorts, told: 0 });
        ask(&window, |_, _| ());
        // (Each title: its name, whether it takes a click, whether the list is sorted by
        // it and which way, and its middle.)
        let headers = || {
            olo_kit::lint::nodes(&window)
                .into_iter()
                .filter(|n| n.role == "ColumnHeader")
                .map(|n| (n.name.unwrap_or_default(), n.clickable, n.selected == Some(true), n.value, point(px(n.x + n.width / 2.0), px(n.y + n.height / 2.0))))
                .collect::<Vec<_>>()
        };
        let first = headers();
        assert_eq!(first.iter().map(|h| (h.0.as_str(), h.1, h.2)).collect::<Vec<_>>(), [(name, sorts, false), (size, sorts, false), ("", false, false)], "sorts: {sorts}");
        let at = |name: &str| first.iter().find(|h| h.0 == name).unwrap().4;
        let queued = |rx: std::sync::mpsc::Receiver<()>| rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread takes it");
        let click = |at| {
            queued(ask(&window, move |_, cx| cx.headless_move(at, None, Default::default())));
            queued(ask(&window, move |_, cx| cx.headless_button(at, MouseButton::Left, true)));
            queued(ask(&window, move |_, cx| cx.headless_button(at, MouseButton::Left, false)));
            ask(&window, |v, _| (v.list.state().sort, v.told))
        };
        let shown = || headers().into_iter().filter(|h| h.2).map(|h| (h.0, h.3.unwrap_or_default())).collect::<Vec<_>>();
        if !sorts {
            assert_eq!(click(at(name)), (None, 0), "a title sorted a table its app sorts nothing in");
            assert!(shown().is_empty());
            window.close();
            continue;
        }
        assert_eq!(click(at(name)), (Some((0, true)), 1));
        assert_eq!(shown(), [(name.to_owned(), "ascending".to_owned())]);
        assert_eq!(click(at(name)), (Some((0, false)), 2), "a second click turns it");
        assert_eq!(shown(), [(name.to_owned(), "descending".to_owned())]);
        assert_eq!(click(at("")), (Some((0, false)), 2), "the mark's column, which sorts nothing, took the press");
        assert_eq!(click(at(size)), (Some((1, true)), 3));
        assert_eq!(shown(), [(size.to_owned(), "ascending".to_owned())]);
        window.close();
    }
}

/// A table whose two narrow columns are as wide as their titles (`Column::fits_title`),
/// sorted by `sorted`, its app sorting it.
struct Fitted {
    list: olo_kit::widgets::ListModel,
}

impl View for Fitted {
    type Message = ();

    fn message(&mut self, _: (), _: &mut Cx<Self>) {}

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::{Column, ColumnListView};
        let columns = vec![Column::new("Name", 160.0), Column::new("Hinzugefügt", 10.0).fits_title(), Column::new("Wartend", 10.0).right().fits_title()];
        let list = ColumnListView::new(cx, "fitted", &self.list, columns, 2, |_: &Fitted, cell, g| cell.text(g, "x")).on_sort(cx.msg(()));
        div().size_full().child(list)
    }
}

/// A column as wide as its title (`Column::fits_title`) shows it whole when its list is
/// sorted by it, though the title is then drawn bold with the arrow beside it. (Fault:
/// the title was measured plain, with no room for the arrow, and the Jobs view's
/// "Locks" read "Lo…" once sorted, found by builder-3: activity-sort.)
#[test]
fn ui_lint_a_column_that_fits_its_title_shows_it_whole_sorted_by_it() {
    let _lint = Lint::new();
    for sorted in [(1, true), (2, false)] {
        let window = olo_kit::open_window(WindowOptions::new("Fitted", 420.0, 120.0), move |_| {
            let list = olo_kit::widgets::ListModel::new(false);
            list.state_mut().sort = Some(sorted);
            Fitted { list }
        });
        let cut: Vec<String> = ask(&window, |_, cx| cx.cut_texts().into_iter().map(|(_, whole)| whole.to_string()).collect());
        assert_eq!(cut, Vec::<String>::new(), "sorted by {sorted:?}");
        window.close();
    }
}

/// A table whose app sorts its rows by what each has ([`ListModel::sort_rows`]):
/// names and sizes, one with no size.
struct Sorted {
    list: olo_kit::widgets::ListModel,
    rows: Vec<(&'static str, Option<f64>)>,
}

impl View for Sorted {
    type Message = ();

    fn message(&mut self, _: (), _: &mut Cx<Self>) {}

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        use olo_kit::widgets::{Column, ColumnListView, SortKey};
        let rows = self.rows.clone();
        self.list.sort_rows(cx, rows.len(), move |row, column| match column {
            0 => SortKey::Text(rows[row].0.to_owned()),
            _ => rows[row].1.map_or(SortKey::None, SortKey::Number),
        });
        let columns = vec![Column::new("Name", 120.0), Column::new("Size", 80.0).right()];
        let list = ColumnListView::new(cx, "sorted", &self.list, columns, self.rows.len(), |v: &Sorted, cell, g| {
            let (name, size) = v.rows[v.list.app_row(cell.row)];
            match cell.column {
                0 => cell.text(g, name),
                _ => cell.text(g, size.map_or_else(|| "—".to_owned(), |s| s.to_string())),
            }
        })
        .on_sort(cx.msg(()));
        div().size_full().child(list)
    }
}

/// A list its app sorts with `ListModel::sort_rows` shows its rows as a
/// person means the column clicked: names with case and accents not
/// counting ("Ärger" among the A's) and numbers in them by value ("Host-2"
/// before "host-10"), sizes as numbers,
/// a row with nothing in the column last whichever way it is turned. The
/// row selected stays selected, and the app reads it as its own row, through
/// every sort. (Request 99: every table in Olo Agent Armada but Jobs took a
/// click on a title and left its rows as they were.)
#[test]
fn ui_lint_a_list_its_app_sorts_shows_its_rows_so_and_keeps_the_selection() {
    use olo_kit::{MouseButton, point, words::tr};
    let _lint = Lint::new();
    let rows = vec![("host-10", Some(3.0)), ("Host-2", Some(12.0)), ("alpha", None), ("Ärger", Some(7.0)), ("beta", Some(0.5))];
    let window = olo_kit::open_window(WindowOptions::new("Sorted", 300.0, 200.0), move |_| Sorted { list: olo_kit::widgets::ListModel::new(false), rows });
    ask(&window, |_, _| ());
    let queued = |rx: std::sync::mpsc::Receiver<()>| rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the display thread takes it");
    let click = |at| {
        queued(ask(&window, move |_, cx| cx.headless_move(at, None, Default::default())));
        queued(ask(&window, move |_, cx| cx.headless_button(at, MouseButton::Left, true)));
        queued(ask(&window, move |_, cx| cx.headless_button(at, MouseButton::Left, false)));
        ask(&window, |_, _| ());
    };
    // (The rows' names top to bottom as drawn, and the one drawn selected; a node's middle.)
    let nodes = || olo_kit::lint::nodes(&window);
    let middle = |n: &olo_kit_base::commands::UiNode| point(px(n.x + n.width / 2.0), px(n.y + n.height / 2.0));
    let shown = || {
        let rows: Vec<_> = nodes().into_iter().filter(|n| n.role == "Row").collect();
        let name = |n: &olo_kit_base::commands::UiNode| n.name.clone().unwrap_or_default().split("  ").next().unwrap_or_default().to_owned();
        (rows.iter().map(name).collect::<Vec<_>>(), rows.iter().find(|n| n.selected == Some(true)).map(name))
    };
    let title = |key| middle(&nodes().into_iter().find(|n| n.role == "ColumnHeader" && n.name.as_deref() == Some(tr(key))).expect("no such title"));
    let row = |name: &str| middle(&nodes().into_iter().find(|n| n.role == "Row" && n.name.as_deref().is_some_and(|n| n.starts_with(name))).expect("no such row"));

    assert_eq!(shown(), (vec!["host-10".to_owned(), "Host-2".into(), "alpha".into(), "Ärger".into(), "beta".into()], None), "unsorted, the app's order");
    click(row("Host-2"));
    let host_2 = Some("Host-2".to_owned());
    let said = |names: [&str; 5]| (names.map(str::to_owned).to_vec(), host_2.clone());
    click(title("Name"));
    assert_eq!(shown(), said(["alpha", "Ärger", "beta", "Host-2", "host-10"]), "by name");
    click(title("Name"));
    assert_eq!(shown(), said(["host-10", "Host-2", "beta", "Ärger", "alpha"]), "by name, turned");
    click(title("Size"));
    assert_eq!(shown(), said(["beta", "host-10", "Ärger", "Host-2", "alpha"]), "by size, the one with none last");
    click(title("Size"));
    assert_eq!(shown(), said(["Host-2", "Ärger", "host-10", "beta", "alpha"]), "by size, turned, the one with none still last");
    assert_eq!(ask(&window, |v, _| v.list.selected_row()), Some(1), "the app reads its own row as selected");
    window.close();
}

/// A list its app sorts by words sorts them as each of Olo's languages does:
/// "й" after "и" (Russian's own letter), "ñ" after "n" (Spanish's), and
/// Hindi's vowel signs counted ("कमल" before "काम"), whichever way it is
/// turned. (Request 99: with every accent and mark taken off, "йод" came
/// before "ион", "ñu" before "nube" and "काम" before "कमल".)
#[test]
fn ui_lint_a_list_sorts_words_as_their_language_does() {
    let _lint = Lint::new();
    // (Each pair the wrong way round as the app has them.)
    let rows = vec![("йод", None), ("ион", None), ("काम", None), ("कमल", None), ("ñu", None), ("nube", None)];
    let window = olo_kit::open_window(WindowOptions::new("Sorted", 300.0, 220.0), move |_| Sorted { list: olo_kit::widgets::ListModel::new(false), rows });
    let names = || {
        ask(&window, |_, _| ());
        let rows = olo_kit::lint::nodes(&window).into_iter().filter(|n| n.role == "Row");
        rows.map(|n| n.name.unwrap_or_default().split("  ").next().unwrap_or_default().to_owned()).collect::<Vec<_>>()
    };
    for (up, order) in [(true, ["nube", "ñu", "ион", "йод", "कमल", "काम"]), (false, ["काम", "कमल", "йод", "ион", "ñu", "nube"])] {
        ask(&window, move |v, cx| {
            v.list.state_mut().sort = Some((0, up));
            cx.invalidate();
        });
        assert_eq!(names(), order.map(str::to_owned).to_vec(), "ascending: {up}");
    }
    window.close();
}
