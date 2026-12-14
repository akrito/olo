//! Exercise Twitcher through the same key dispatch as a physical keyboard.
use super::touch_input_tests::Window;
use crate::{
    shell::WindowElement,
    test_panels::{Rig, isolated},
};
use olo_protocol::SyntheticEvent as Input;

const COMMAND: u32 = 125;
const TAB: u32 = 15;
const DOWN: u32 = 108;
const ESC: u32 = 1;
const LEFT: u32 = 105;
const HOME: u32 = 102;
const BLUE: &str = "olo.test.touch-2";

fn key(rig: &mut Rig, key: u32, pressed: bool) {
    assert!(rig.state.synthetic_input(Input::Key { key, pressed }));
}

fn tap(rig: &mut Rig, code: u32) {
    key(rig, code, true);
    key(rig, code, false);
}

fn pair(rig: &mut Rig) -> ([Window; 2], WindowElement, WindowElement) {
    let mut first = Window::framed(rig, 0);
    // A non-kit client receives Home for Command + Left.
    first.app_id(rig, "org.example.amber");
    let second = Window::framed(rig, 2);
    let windows = rig.state.all_windows();
    let find = |app: &str| windows.iter().find(|w| w.app_id() == app).unwrap().clone();
    let (amber, blue) = (find("org.example.amber"), find(BLUE));
    rig.state.restore(&amber);
    ([first, second], amber, blue)
}

fn switch(rig: &mut Rig) {
    key(rig, COMMAND, true);
    tap(rig, TAB);
    assert!(rig.state.twitch.is_some());
    tap(rig, DOWN);
}

#[test]
fn escape_after_down_returns_keys_to_the_original_window() {
    isolated("input_handler::twitch_input_tests::escape_after_down_returns_keys_to_the_original_window", || {
        let mut rig = Rig::start();
        let ([mut first, _second], amber, blue) = pair(&mut rig);
        switch(&mut rig);
        assert_eq!(rig.state.overview_info().app.as_deref(), Some(BLUE));
        tap(&mut rig, ESC);
        assert_eq!(rig.state.focused_window().as_ref(), Some(&amber));
        first.take_keys(&mut rig);
        tap(&mut rig, LEFT);
        let keys = first.take_keys(&mut rig);
        assert_eq!(keys.iter().filter(|&&k| k == HOME).count(), 2, "missing Home press and release after Escape: {keys:?}");

        tap(&mut rig, TAB);
        assert!(rig.state.twitch.is_some());
        key(&mut rig, COMMAND, false);
        assert!(rig.state.twitch.is_none());
        assert_eq!(rig.state.focused_window().as_ref(), Some(&blue));
    });
}

#[test]
fn down_keeps_a_minimized_preview_until_there_is_another_window() {
    isolated("input_handler::twitch_input_tests::down_keeps_a_minimized_preview_until_there_is_another_window", || {
        let mut rig = Rig::start();
        let (_clients, amber, blue) = pair(&mut rig);
        rig.state.minimize_window(&blue);
        switch(&mut rig);
        assert!(rig.state.twitch.is_some(), "Down dismissed a minimized-only app");
        assert!(!rig.state.overview_info().shown);
        key(&mut rig, COMMAND, false);
        assert_eq!(rig.state.focused_window().as_ref(), Some(&blue));

        // Make the same minimized window the most recent of two siblings.
        let mut sibling = Window::framed(&mut rig, 4);
        for w in rig.state.all_windows() {
            *w.meta().grouping.borrow_mut() = crate::shell::groups::Grouping::Alone;
        }
        sibling.app_id(&mut rig, BLUE);
        rig.state.restore(&blue);
        rig.state.tick();
        rig.state.minimize_window(&blue);
        rig.state.restore(&amber);
        key(&mut rig, COMMAND, true);
        tap(&mut rig, TAB);
        assert!(!blue.meta().minimized.get(), "the minimized sibling must be the preview");
        tap(&mut rig, DOWN);
        key(&mut rig, COMMAND, false);
        let info = rig.state.overview_info();
        assert_eq!(info.app.as_deref(), Some(BLUE));
        assert!(blue.meta().minimized.get());
        assert_eq!(info.windows.len(), 1);
        assert_ne!(info.windows[0].id, blue.id());
    });
}

#[test]
fn lifting_a_paused_swipe_after_down_keeps_the_chosen_app() {
    isolated("input_handler::twitch_input_tests::lifting_a_paused_swipe_after_down_keeps_the_chosen_app", || {
        let mut rig = Rig::start();
        let (_clients, _, _) = pair(&mut rig);
        let panel = rig.panels[0].clone();
        rig.state.synthetic_input(Input::Move { x: 120.0, y: 120.0 });
        rig.state.synthetic_input(Input::SwipeBegin { fingers: 4 });
        rig.state.synthetic_input(Input::SwipeMove { dx: -0.75 * crate::swipe::WORKSPACE_TRAVEL, dy: 0.0, ms: None });
        switch(&mut rig);
        assert_eq!(rig.state.overview_info().app.as_deref(), Some(BLUE));
        rig.state.synthetic_input(Input::SwipeEnd { cancelled: false, ms: None });
        assert_eq!(rig.state.showing(&panel), 0, "lifting after Down switched workspace");
        key(&mut rig, COMMAND, false);
        assert_eq!(rig.state.overview_info().app.as_deref(), Some(BLUE));
    });
}
