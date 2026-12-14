//! A sight watch's mark (`WindowCx::mark_sight`) goes out right before the
//! commit of the first frame drawn from what the view showed at the mark
//! or later: never with a frame drawn from what it showed before, even
//! when that frame is drawn after the mark was made; a commit drawn over
//! before its frame hands its mark on; and a mark with nothing changed
//! still gets its frame. On a real window of a headless program, which in
//! the kit's tests takes watches and notes each mark and each frame in
//! turn, as a compositor would be sent them.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use crate::{Cx, Element, ParentElement as _, SIGHT_NOTES, SightNote, Styled as _, View, WindowCx, WindowSpec, div, px};

const HANG_GUARD: Duration = Duration::from_secs(20);

/// As many squares as `shown` says, each one quad in a frame.
struct Squares {
    shown: Arc<AtomicUsize>,
}

impl View for Squares {
    type Message = ();

    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        let n = self.shown.load(Ordering::SeqCst);
        div().size_full().flex().children((0..n).map(|_| div().w(px(10.0)).h(px(10.0)).bg(crate::hsla(0.0, 0.8, 0.5, 1.0))))
    }
}

/// The window's stage draws a frame now, as a compositor's callback would
/// have it: from the latest commit it has.
fn draw_now(cx: &WindowCx) {
    let id = cx.window_id();
    crate::display::display().ask(move |on| on.stage(id).map(|stage| stage.picture_ready(0)));
}

#[test]
fn a_mark_goes_with_the_first_frame_that_shows_the_view_as_marked() {
    crate::clock_tests::program();
    let shown = Arc::new(AtomicUsize::new(0));
    let window = crate::open_window(WindowSpec::new("sight", 100.0, 100.0), {
        let shown = shown.clone();
        move |_| Squares { shown }
    });
    let (tx, done) = mpsc::channel();
    window.with(move |cx| {
        let watch = cx.watch_sight(|_| {});
        let show = |cx: &mut WindowCx, n: usize| {
            shown.store(n, Ordering::SeqCst);
            cx.invalidate_main_view();
        };
        // One square, committed and not yet drawn.
        show(cx, 1);
        assert!(cx.flush_now());
        // Marked, two squares; a frame comes before the looper commits
        // them. It shows one square, and the mark isn't its.
        cx.mark_sight(&watch);
        show(cx, 2);
        draw_now(cx);
        // Two committed with the mark, three after it, then a frame.
        assert!(cx.flush_now());
        show(cx, 3);
        assert!(cx.flush_now());
        draw_now(cx);
        // Marked with nothing changed: a frame all the same.
        cx.mark_sight(&watch);
        assert!(cx.flush_now());
        draw_now(cx);
        let _ = tx.send(watch.id);
    });
    let watch = done.recv_timeout(HANG_GUARD).expect("hit the hang guard waiting for the window's frames");
    window.close();
    let notes: Vec<SightNote> = SIGHT_NOTES.lock().unwrap().iter().filter(|(w, _)| *w == watch).map(|(_, note)| *note).collect();
    assert_eq!(notes, [SightNote::Frame(1), SightNote::Mark, SightNote::Frame(3), SightNote::Mark, SightNote::Frame(3)]);
}
