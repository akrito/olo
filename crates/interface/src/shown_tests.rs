//! A window put out of sight (minimized, on a workspace its display
//! doesn't show) and brought back: its own view is told each time
//! (`View::window_shown`), once, and `is_window_shown` agrees, so a view
//! can stop a camera's preview while nobody can see it. On a real window
//! of a headless program, told as app_server's `suspended` state tells it.

use std::{sync::mpsc, time::Duration};

use crate::{Cx, Element, Styled as _, View, WindowSpec, div};

/// Says each time it is told the window came into sight or left it, with
/// what `is_window_shown` said then.
struct Watching {
    told: mpsc::Sender<(bool, bool)>,
}

impl View for Watching {
    type Message = ();

    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        div().size_full()
    }

    fn window_shown(&mut self, shown: bool, cx: &mut Cx<Self>) {
        let _ = self.told.send((shown, cx.is_window_shown()));
    }
}

#[test]
fn a_window_out_of_sight_and_back_tells_its_view_once_each_way() {
    crate::clock_tests::program();
    let (tx, told) = mpsc::channel();
    let window = crate::open_window(WindowSpec::new("shown", 100.0, 100.0), move |_| Watching { told: tx });
    let next = |what: &str| told.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("hit the hang guard waiting for the view to be told {what}"));

    window.with(|cx| cx.headless_suspended(true));
    assert_eq!(next("the window went out of sight"), (false, false));
    // Said again with nothing changed (another configure while it is
    // away): the view isn't told again.
    window.with(|cx| cx.headless_suspended(true));
    window.with(|cx| cx.headless_suspended(false));
    assert_eq!(next("the window is back"), (true, true), "told once that it went, then that it is back");
    window.close();
}
