// A single control in a headless window sends the same message to the
// attached Agent tab that the panel will send. The host holds each reply.
use super::*;
use crate::projects::test_host::press_key;
use crate::quick_answers::Action;
use olo_kit::{KeyDownEvent, KeyUpEvent, Keystroke, Point, widgets::button_width_of};

struct Target {
    to: olo_kit::Messenger<Msg>,
    action: Option<Action>,
    label: String,
    left: f32,
    top: Pixels,
    seen: Vec<(String, Option<bool>)>,
}

impl Target {
    fn for_window(d: &Desktop, left: f32) -> Self {
        Self::at(d, size(px(300.0), px(96.0)), left, 16.0, 56.0, None)
    }

    fn at(d: &Desktop, window: olo_kit::Size<Pixels>, left: f32, y: f32, next_y: f32, write_y: Option<f32>) -> Self {
        ask(&d.window, move |app, cx| {
            let frame = |label: &str, x, top| Bounds::new(point(px(x), px(top)), size(px(button_width_of(label.to_owned(), false)), px(m::CONTROL_HEIGHT)));
            let choice = frame("Other", left, y);
            let next = frame("Next", left, next_y);
            let write = write_y.map(|top| frame("Write", 160.0, top));
            let visible = app.quick.place_buttons(window, &[choice], write, next);
            let (label, top) = if app.quick.next().is_some() { ("Next", next.origin.y) } else { ("Other", choice.origin.y) };
            let action = app.quick.next().or_else(|| app.quick.action(1));
            assert_eq!(action.is_some(), visible);
            Self { to: cx.messenger(), action, label: label.into(), left, top, seen: Vec::new() }
        })
    }
}

impl View for Target {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let Some(action) = &self.action else { return div().into_element() };
        div()
            .flex()
            .pl(px(self.left))
            .pt(self.top)
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _| {
                view.seen.push((event.keystroke.key.clone(), Some(event.is_held)));
            }))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, _| {
                view.seen.push((event.keystroke.key.clone(), None));
            }))
            .child(action.clone().button(self.label.clone(), self.to.clone()))
            .into_element()
    }
}

struct Control(WindowHandle<Target>);

impl Drop for Control {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl Control {
    fn new(d: &Desktop) -> Self {
        let target = Target::for_window(d, 16.0);
        let w = open_window(WindowOptions::new("Gesture", 300.0, 96.0), move |_| target);
        ask(&w, |_, _| ());
        Self(w)
    }

    fn draw(&self, d: &Desktop, left: f32) {
        assert!(self.layout(d, left, 16.0, 56.0, None));
    }

    fn layout(&self, d: &Desktop, left: f32, choice: f32, next: f32, write: Option<f32>) -> bool {
        let window = ask(&self.0, |_, cx| cx.viewport_size());
        let target = Target::at(d, window, left, choice, next, write);
        ask(&self.0, move |view, cx| {
            *view = target;
            cx.invalidate();
        });
        ask(&self.0, |_, cx| cx.agent_nodes().iter().any(|n| n.role == "Button"))
    }

    fn resize(&self, height: f32) {
        let window = size(px(300.0), px(height));
        if ask(&self.0, move |_, cx| cx.viewport_size() == window) {
            return;
        }
        ask(&self.0, move |_, cx| cx.resize_window(window));
        let until = std::time::Instant::now() + WAIT;
        while !ask(&self.0, move |_, cx| !cx.resize_pending() && cx.viewport_size() == window) {
            assert!(std::time::Instant::now() < until, "resize the private window");
        }
    }

    fn node(&self) -> (usize, Bounds<Pixels>, bool) {
        ask(&self.0, |view, cx| {
            let nodes = cx.agent_nodes();
            let (i, n) = nodes.iter().enumerate().find(|(_, n)| n.role == "Button" && n.enabled && n.name.as_ref().is_some_and(|s| s.as_str() == view.label)).unwrap();
            (i, n.bounds, n.focused)
        })
    }

    fn click(&self, at: Point<Pixels>) {
        self.pointer(at, true);
        self.pointer(at, false);
    }

    fn focus(&self) {
        let i = self.node().0;
        assert!(ask(&self.0, move |_, cx| cx.focus_agent_node(i)));
        assert!(self.node().2);
    }

    fn move_to(&self, at: Point<Pixels>, held: bool) {
        ask(&self.0, move |_, cx| cx.headless_move(at, held.then_some(MouseButton::Left), Default::default())).recv_timeout(WAIT).unwrap();
    }

    fn pointer(&self, at: Point<Pixels>, down: bool) {
        self.move_to(at, !down);
        ask(&self.0, move |_, cx| cx.headless_button(at, MouseButton::Left, down)).recv_timeout(WAIT).unwrap();
        ask(&self.0, |_, _| ());
    }

    fn repeats_and_releases(&self) {
        for key in ["enter", "space"] {
            let keystroke = Keystroke::parse(key).unwrap();
            let held = KeyDownEvent { keystroke: keystroke.clone(), is_held: true };
            ask(&self.0, move |_, cx| cx.headless_key_event(held)).recv_timeout(WAIT).unwrap();
            ask(&self.0, move |_, cx| cx.headless_key_event(KeyUpEvent { keystroke })).recv_timeout(WAIT).unwrap();
            let events = ask(&self.0, |view, _| std::mem::take(&mut view.seen));
            assert_eq!(events, [(key.to_owned(), Some(true)), (key.to_owned(), None)]);
        }
    }
}

fn offered() -> (Desktop, u64, u64) {
    let d = show();
    d.ready();
    let seq = d.snapshot(Some(82));
    let visit = d.visible(seq);
    d.offer(visit, seq, "first");
    (d, visit, seq)
}

// Return to the same token so a change of token can't be what
// protects the new visit from the old gesture.
pub(super) fn hold_across_visit(d: &Desktop, visit: u64, seq: u64, reflow: bool) -> impl FnOnce(u64) + '_ {
    d.offer(visit, seq, "same");
    let c = Control::new(d);
    if reflow {
        d.offer(visit, seq, "before-relock");
        c.draw(d, 16.0);
        c.click(c.node().1.center());
        assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
    }
    let at = c.node().1.center();
    c.focus();
    c.pointer(at, true);
    let old = ask(&c.0, |view, _| view.action.clone().unwrap());
    move |back| {
        d.offer(back, seq, "same");
        if reflow {
            // The first Write rectangle after relock touches the row of
            // the last Next. The choice by itself would be clear.
            assert!(c.layout(d, 16.0, 16.0, 47.0, Some(72.0)));
            assert_eq!(c.node().1.top(), px(47.0));
        } else {
            c.draw(d, 16.0);
        }
        c.pointer(at, false);
        assert!(!c.node().2);
        press_key(&c.0, "space");
        press_key(&c.0, "enter");
        ask(&d.window, move |app, cx| app.message(Msg::QuickAction(old), cx));
        assert_eq!(d.status(), None);
        if reflow {
            assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
            c.click(c.node().1.center());
            assert!(c.layout(d, 16.0, 16.0, 47.0, Some(72.0)));
            assert_eq!(c.node().1.top(), px(16.0));
        }
        assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
        d.check_requests(&[]);
    }
}

pub(super) fn open_next(d: &Desktop) {
    let c = Control::new(d);
    assert!(ask(&d.window, |app, _| app.quick.next().is_some() && app.quick.action(1).is_none()));
    c.click(c.node().1.center());
    assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
}

fn finish_one(d: &Desktop, token: &str) {
    assert_eq!(d.status(), Some(Status::Sending));
    let (a, reply) = d.replies.recv_timeout(WAIT).unwrap();
    assert!(a.token == token);
    assert_eq!(a.choice, Choice::Pick { option: [2; 32] });
    d.finish(reply, Status::Refused);
    d.check_requests(&[a.number]);
}

#[test]
fn a_held_press_cannot_follow_a_new_offer_or_layout() {
    let _lint = olo_kit::lint::Lint::new();
    for (replace, shift) in [(false, false), (false, true), (true, false), (true, true)] {
        let (d, v, seq) = offered();
        let c = Control::new(&d);
        let (_, before, _) = c.node();
        let at = before.center();
        let outside = point(px(260.0), px(72.0));
        c.pointer(at, false);
        c.pointer(at, true);
        c.pointer(outside, false);
        assert_eq!(d.status(), None);
        c.pointer(at, true);
        c.move_to(outside, true);
        let token = if replace { "second" } else { "first" };
        d.offer(v, seq, token);
        let left = if shift { 26.0 } else { 16.0 };
        c.draw(&d, left);
        if replace {
            assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
            // Keep the pointer down even while a separate key opens Next.
            c.focus();
            press_key(&c.0, "enter");
            c.draw(&d, left);
        }
        let (_, after, _) = c.node();
        assert_eq!(before != after, shift);
        assert!(after.contains(&at));
        c.pointer(at, false);
        if replace || shift {
            assert_eq!(d.status(), None);
            d.check_requests(&[]);
            c.pointer(at, true);
            c.pointer(at, false);
        }
        finish_one(&d, token);
    }
}

#[test]
fn saved_action_and_focus_cannot_select_an_identical_successor() {
    let _lint = olo_kit::lint::Lint::new();
    for (replace, shift) in [(false, true), (true, false), (true, true)] {
        let (d, v, seq) = offered();
        let c = Control::new(&d);
        let (index, before, _) = c.node();
        c.focus();
        let old = ask(&c.0, |view, _| view.action.clone().unwrap());
        let token = if replace { "second" } else { "first" };
        d.offer(v, seq, token);
        let left = if shift { 26.0 } else { 16.0 };
        c.draw(&d, left);
        if replace {
            assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
            assert!(!c.node().2);
            c.focus();
            press_key(&c.0, "space");
            c.draw(&d, left);
        }
        let (next, after, focused) = c.node();
        assert_eq!(index, next);
        assert_eq!(before != after, shift);
        assert!(!focused);
        press_key(&c.0, "space");
        press_key(&c.0, "enter");
        if !replace {
            c.draw(&d, 16.0);
        }
        ask(&d.window, move |app, cx| app.message(Msg::QuickAction(old), cx));
        c.focus();
        assert_eq!(d.status(), None);
        d.check_requests(&[]);
        press_key(&c.0, "space");
        finish_one(&d, token);
    }
}

#[test]
fn only_a_visible_choice_requires_next_on_replacement() {
    let _lint = olo_kit::lint::Lint::new();
    for withdraw in [false, true] {
        let (d, v, seq) = offered();
        // The first offer never reached the window.
        d.offer(v, seq, "visible");
        let c = Control::new(&d);
        let (index, choice, _) = c.node();
        assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
        c.focus();
        d.offer(v, seq, "visible");
        c.draw(&d, 16.0);
        assert!(c.node().2);
        if withdraw {
            d.current(v, seq, None);
        }
        d.offer(v, seq, "replacement");
        assert!(ask(&d.window, |app, _| app.quick.next().is_none() && app.quick.action(1).is_none()), "a replacement was actionable before layout");
        c.draw(&d, 16.0);
        let (now, next, focused) = c.node();
        assert_eq!(now, index);
        assert!(!focused);
        assert!(!choice.intersects(&next), "an old choice covers Next");
        c.click(choice.center());
        assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
        if withdraw {
            c.click(next.center());
        } else {
            // The kit resolves a saved node index against the current tree.
            assert!(ask(&c.0, move |_, cx| cx.focus_agent_node(index)));
            let down = KeyDownEvent { keystroke: Keystroke::parse("space").unwrap(), is_held: false };
            ask(&c.0, move |_, cx| cx.headless_key_event(down)).recv_timeout(WAIT).unwrap();
            ask(&c.0, |_, _| ());
        }
        c.draw(&d, 16.0);
        assert_eq!(c.node(), (index, choice, false));
        if !withdraw {
            let keystroke = Keystroke::parse("space").unwrap();
            let held = KeyDownEvent { keystroke: keystroke.clone(), is_held: true };
            ask(&c.0, move |_, cx| cx.headless_key_event(held)).recv_timeout(WAIT).unwrap();
            ask(&c.0, move |_, cx| cx.headless_key_event(KeyUpEvent { keystroke })).recv_timeout(WAIT).unwrap();
            assert!(!c.node().2);
        }
        // Even two separate clicks reported as singles must be safe.
        c.click(next.center());
        press_key(&c.0, "space");
        press_key(&c.0, "enter");
        assert_eq!(d.status(), None);
        d.check_requests(&[]);
        if withdraw {
            c.click(choice.center());
        } else {
            c.focus();
            ask(&c.0, |view, _| view.seen.clear());
            c.repeats_and_releases();
            assert_eq!(d.status(), None);
            press_key(&c.0, "space");
        }
        finish_one(&d, "replacement");
    }
}

#[test]
fn next_follows_the_window_when_tiled_and_maximized() {
    let _lint = olo_kit::lint::Lint::new();
    let (d, v, seq) = offered();
    let first = Target::at(&d, size(px(300.0), px(900.0)), 16.0, 820.0, 860.0, None);
    let c = Control(open_window(WindowOptions::new("Gesture", 300.0, 900.0), move |_| first));
    ask(&c.0, |_, _| ());
    c.resize(900.0);
    assert!(c.layout(&d, 16.0, 820.0, 860.0, None));
    assert_eq!(c.node().1.top(), px(820.0));
    d.offer(v, seq, "second");
    let positions = [900.0, 500.0, 1200.0].map(|height| {
        if height != 900.0 {
            c.resize(height);
        }
        let visible = c.layout(&d, 16.0, height - 80.0, height - 40.0, None);
        visible.then(|| c.node().1.top())
    });
    assert_eq!(positions, [860.0, 460.0, 1160.0].map(|y| Some(px(y))));
    c.click(c.node().1.center());
    c.resize(500.0);
    assert!(c.layout(&d, 16.0, 420.0, 460.0, None));
    assert_eq!(c.node().1.top(), px(420.0));
    c.click(c.node().1.center());
    finish_one(&d, "second");
}

#[test]
fn a_second_click_on_next_misses_even_after_a_resize() {
    let _lint = olo_kit::lint::Lint::new();
    let (d, v, seq) = offered();
    let c = Control::new(&d);
    c.focus();
    let down = c.node().1.center();
    c.pointer(down, true);
    d.current(v, seq, None);
    d.offer(v, seq, "second");
    assert!(c.layout(&d, 16.0, 56.0, 16.0, None));
    let stale = ask(&c.0, |view, _| view.action.clone().unwrap());
    c.pointer(down, false);
    c.draw(&d, 16.0);
    assert!(!c.node().2);
    let centre = point(px(56.0), px(68.0));
    assert_eq!(c.node().1.center(), centre);
    let saved = ask(&c.0, |view, _| view.action.clone().unwrap());
    ask(&d.window, move |app, cx| app.message(Msg::QuickAction(stale), cx));
    assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
    c.click(centre);
    assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
    // Both layouts fit separately, but Other would cover the old Next.
    assert!(c.layout(&d, 16.0, 56.0, 16.0, None));
    assert_eq!(c.node().1.top(), px(16.0));
    c.click(centre);
    assert_eq!(d.status(), None);
    ask(&d.window, move |app, cx| app.message(Msg::QuickAction(saved), cx));
    assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
    c.click(c.node().1.center());
    assert!(c.layout(&d, 16.0, 56.0, 16.0, None));
    assert_eq!(c.node().1.center(), centre);
    assert!(!c.node().2);
    c.focus();
    let before = ask(&c.0, |view, _| view.action.clone().unwrap());
    c.resize(79.0);
    assert!(!c.layout(&d, 16.0, 16.0, 56.0, None));
    c.resize(96.0);
    assert!(c.layout(&d, 16.0, 56.0, 16.0, None));
    assert!(!c.node().2);
    ask(&d.window, move |app, cx| app.message(Msg::QuickAction(before), cx));
    d.check_requests(&[]);
    assert_eq!(d.status(), None);
    c.click(c.node().1.center());
    finish_one(&d, "second");
}

#[test]
fn even_the_edge_of_a_submit_button_must_miss_the_next_band() {
    let _lint = olo_kit::lint::Lint::new();
    let (d, _, _) = offered();
    let c = Control::new(&d);
    // The kit includes both edges in a hit. Write is beside Next.
    assert!(!c.layout(&d, 16.0, 32.0, 56.0, None));
    assert!(!c.layout(&d, 16.0, 16.0, 56.0, Some(32.0)));
    assert!(!c.layout(&d, 16.0, 16.0, 56.0, Some(56.0)));
    assert!(!c.layout(&d, 16.0, 31.0, 55.0, None));
    assert!(!c.layout(&d, 16.0, 16.0, 55.0, Some(31.0)));
    assert!(c.layout(&d, 16.0, 31.0, 56.0, Some(31.0)));
    assert_eq!(c.node().1.bottom(), px(55.0));
    c.focus();
    press_key(&c.0, "space");
    finish_one(&d, "first");
}

#[test]
fn next_and_the_choice_each_need_a_new_press() {
    let _lint = olo_kit::lint::Lint::new();
    let (d, v, seq) = offered();
    d.draft();
    let grid = d.check_draft();
    let c = Control::new(&d);
    c.focus();
    d.offer(v, seq, "first");
    c.draw(&d, 16.0);
    assert!(c.node().2);
    c.repeats_and_releases();
    assert_eq!(d.status(), None);
    press_key(&c.0, "space");
    press_key(&c.0, "space");
    finish_one(&d, "first");
    d.offer(v, seq, "next");
    c.draw(&d, 16.0);
    assert!(!c.node().2);
    c.focus();
    c.repeats_and_releases();
    assert!(ask(&d.window, |app, _| app.quick.next().is_some()));
    press_key(&c.0, "enter");
    assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
    c.draw(&d, 16.0);
    assert!(!c.node().2);
    c.focus();
    c.repeats_and_releases();
    assert_eq!(d.status(), None);
    d.check_requests(&[]);
    press_key(&c.0, "enter");
    finish_one(&d, "next");
    assert_eq!(d.check_draft(), grid);
}

#[test]
fn return_with_no_choice_focused_stays_in_chat() {
    let _lint = olo_kit::lint::Lint::new();
    let (d, _, _) = offered();
    let _control = Control::new(&d);
    ask(&d.window, |app, cx| {
        app.agent_message.field.update(cx, |field, cx| field.set_text("Mint for Sam", cx));
        app.agent_message.field.focus(cx);
        cx.invalidate();
    });
    ask(&d.window, |app, cx| assert!(app.agent_message.field.is_focused(cx)));
    press_key(&d.window, "enter");
    ask(&d.window, |app, cx| {
        assert!(app.agent_message.field.read(cx).text().is_empty());
        assert!(app.terminal.read(cx).is_locked());
        assert!(app.quick.action(1).is_some());
    });
    loop {
        match d.asked.recv_timeout(WAIT).unwrap() {
            Request::Send { text, selector, .. } => {
                assert_eq!(text, "Mint for Sam");
                assert_eq!(selector.handles, ["sam"]);
                break;
            }
            Request::PtyInput { .. } | Request::AnswerQuestion { .. } | Request::AnswerCurrent(_) => panic!("Return left chat"),
            _ => {}
        }
    }
    d.check_requests(&[]);
}
