//! Whether a person sees a window: olo-surface-sight-v1, Olo's own
//! Wayland protocol (`protocols/olo-surface-sight-v1.xml`). A program
//! marks the frame that first shows what the person must see, hears when
//! app_server presented that frame with the window seen, and asks at the
//! moment that matters whether the window has been seen since without a
//! break. Camera counts down for another program's photo only while its
//! countdown and Cancel button are seen.
//!
//! A mark goes with the looper's next commit (`Commit::marks`), and the
//! stage sends it right before the frame drawn from that commit (or a
//! later one) is committed: never with a frame drawn from what the views
//! showed before the mark. Nothing runs while no watch exists.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use crate::{WindowCx, WindowId, display::display};

/// What app_server says about a window's sight watch
/// (olo-surface-sight-v1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SightEvent {
    /// What was marked was presented with the window seen. `at`: the
    /// frame's presentation time, CLOCK_MONOTONIC. `local`: on one of
    /// the computer's own screens, not a headless, nested or test
    /// display. Sent once a mark.
    Shown { local: bool, at: Duration },
    /// Not seen yet since the mark, and why. Sent when the reason
    /// changes.
    Hidden(olo_protocol::Hidden),
    /// No longer seen since Shown, and why. The run is over until the
    /// next mark.
    Lost(olo_protocol::Hidden),
    /// The answer to `check_sight(watch, serial)`: seen without a break
    /// since Shown and now, or what hid it (`NoWindow` when nothing was
    /// shown since the latest mark).
    Checked { serial: u32, seen: Result<(), olo_protocol::Hidden> },
    /// The watch can tell nothing more.
    Ended(SightEnd),
}

/// Why a sight watch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SightEnd {
    /// The window's surface was destroyed: it closed.
    SurfaceGone,
    /// app_server found the surface isn't a toplevel's.
    NotAWindow,
    /// The program held 4 watches already, or app_server 32.
    TooMany,
    /// No compositor support (no Wayland, an older app_server, a popup
    /// or layer surface).
    Unsupported,
}

/// What hears a watch's events, on the display thread: the program's
/// `f`, told `Ended` once and nothing after it, whichever platform says
/// so.
pub(crate) type SightCallback = Arc<dyn Fn(SightEvent) + Send + Sync>;

/// A sight watch: dropped (or its window closed), it ends (the protocol
/// object destroyed).
#[derive(Debug)]
pub struct SightWatch {
    window: WindowId,
    pub(crate) id: u64,
    /// `Ended` was told: marks and checks do nothing (no frame drawn for
    /// a mark nobody will hear of).
    ended: Arc<AtomicBool>,
}

impl Drop for SightWatch {
    fn drop(&mut self) {
        let (window, id) = (self.window, self.id);
        display().post(move |on| {
            if let Some(stage) = on.stage(window) {
                stage.with_window(|w| w.end_sight(id));
            }
        });
    }
}

impl WindowCx<'_> {
    /// Starts watching whether a person sees this window. `f` hears each
    /// [`SightEvent`] on the display thread, so it must be cheap: send a
    /// message. Where the window can't be watched (no compositor that
    /// supports it, the kit's headless platform, a window that isn't a
    /// toplevel) `f` hears `Ended(Unsupported)` once, and marks and
    /// checks do nothing. A window that closed first is
    /// `Ended(SurfaceGone)`.
    pub fn watch_sight(&self, f: impl Fn(SightEvent) + Send + Sync + 'static) -> SightWatch {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let window = self.core.id;
        let ended = Arc::new(AtomicBool::new(false));
        let f: SightCallback = Arc::new({
            let ended = ended.clone();
            move |event| {
                let over = match event {
                    SightEvent::Ended(_) => ended.swap(true, Ordering::AcqRel),
                    _ => ended.load(Ordering::Acquire),
                };
                if !over {
                    f(event);
                }
            }
        });
        display().post(move |on| {
            let started = on.stage(window).and_then(|stage| {
                let f = f.clone();
                stage.with_window(|w| w.watch_sight(id, f))
            });
            if started.is_none() {
                f(SightEvent::Ended(SightEnd::SurfaceGone));
            }
        });
        SightWatch { window, id, ended }
    }

    /// The next frame drawn for this window from the view's state as it
    /// is now (or later) is the one marked: the protocol's `mark` request
    /// goes out right before that frame's commit, never before an earlier
    /// frame's. Views kept for the next frame
    /// ([`crate::Cx::invalidate_at_frame`]) are drawn in it, and a frame
    /// is drawn though nothing changed. What was shown or lost before the
    /// mark no longer counts. Once the watch has ended, it does nothing.
    pub fn mark_sight(&mut self, watch: &SightWatch) {
        if watch.ended.load(Ordering::Acquire) {
            return;
        }
        if watch.window != self.core.id {
            log::warn!("a sight watch marked on a window it doesn't watch: ignored");
            return;
        }
        if !self.core.sight_marks.contains(&watch.id) {
            self.core.sight_marks.push(watch.id);
        }
        self.core.needs_commit = true;
    }

    /// Asks whether the window has been seen without a break since
    /// Shown, and is seen now; answered by [`SightEvent::Checked`] with
    /// this serial. With a mark not yet sent (its frame not drawn), the
    /// answer is at once not seen (`NoWindow`), as app_server would give
    /// it for that mark. Once the watch has ended, nothing is asked.
    pub fn check_sight(&self, watch: &SightWatch, serial: u32) {
        if watch.ended.load(Ordering::Acquire) {
            return;
        }
        let marked = watch.window == self.core.id && self.core.sight_marks.contains(&watch.id);
        let (window, id) = (watch.window, watch.id);
        display().post(move |on| {
            if let Some(stage) = on.stage(window) {
                stage.check_sight(id, serial, marked);
            }
        });
    }
}
