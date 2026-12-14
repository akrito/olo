//! Recovery for a window with one repaint pending. A compositor need
//! not send another frame callback until a buffer has been committed.

use blade_graphics::PresentStatus;
use std::time::{Duration, Instant};

/// Try one replacement immediately. If even that image is stale, yield
/// to the display loop so it can apply any outstanding configure.
pub(super) fn acquire<T>(mut image: impl FnMut(bool) -> Option<T>) -> Option<T> {
    image(false).or_else(|| image(true))
}

#[derive(Default)]
pub(crate) struct Recovery {
    pub(super) reconfigure: bool,
    last_remake: Option<Instant>,
    remake_pending: bool,
}

impl Recovery {
    const REMAKE_INTERVAL: Duration = Duration::from_secs(2);

    /// A suboptimal buffer reached the display. Replace its swapchain
    /// only when the window next has something to show.
    pub(super) fn presented(&mut self, status: PresentStatus) -> bool {
        match status {
            PresentStatus::Ok => true,
            PresentStatus::Suboptimal => {
                self.reconfigure = true;
                true
            }
            PresentStatus::OutOfDate | PresentStatus::Failed => {
                self.reconfigure = true;
                false
            }
            PresentStatus::SurfaceLost => {
                self.remake_pending = true;
                false
            }
        }
    }

    pub(super) fn remake(&mut self, now: Instant) -> bool {
        if !self.remake_pending || !self.wait(now).is_zero() {
            return false;
        }
        self.last_remake = Some(now);
        self.remake_pending = false;
        true
    }

    pub(super) fn waiting_for_remake(&self) -> bool {
        self.remake_pending
    }

    pub(super) fn wait(&self, now: Instant) -> Duration {
        if self.remake_pending
            && let Some(last) = self.last_remake
        {
            return Self::REMAKE_INTERVAL.saturating_sub(now.saturating_duration_since(last));
        }
        Duration::ZERO
    }
}

/// Only a new request or a successful frame replenishes the budget.
/// A timer firing or a compositor callback is neither.
#[derive(Default)]
pub(crate) struct FrameRetry {
    misses: std::cell::Cell<u8>,
}

impl FrameRetry {
    const LIMIT: u8 = 3;

    pub(crate) fn reset(&self) {
        self.misses.set(0);
    }

    pub(crate) fn pending(&self) -> bool {
        self.misses.get() != 0
    }

    pub(crate) fn ready(&self, suspended: bool, width: i32, height: i32) -> bool {
        !suspended && width > 0 && height > 0 && self.misses.get() <= Self::LIMIT
    }

    pub(crate) fn missed(&self, wait: Option<Duration>) -> Option<Duration> {
        let next = self.misses.get().saturating_add(1);
        if next > Self::LIMIT || wait.is_none() {
            self.misses.set(Self::LIMIT + 1);
            return None;
        }
        self.misses.set(next);
        wait.map(|delay| delay.max(Duration::from_millis(16)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FrameRegion;

    #[test]
    fn one_repaint_survives_two_stale_images() {
        let retry = FrameRetry::default();
        let mut acquired = 0;
        let mut presented = 0;
        let mut scheduled = true;
        for _ in 0..3 {
            if !std::mem::take(&mut scheduled) {
                break;
            }
            let region = acquire(|_| {
                acquired += 1;
                (acquired > 2).then_some(FrameRegion::All)
            })
            .unwrap_or(FrameRegion::None);
            if region.present(|_| Some(()), || scheduled = retry.missed(Some(Duration::ZERO)).is_some()).is_some() {
                presented += 1;
                retry.reset();
            }
        }
        assert_eq!((acquired, presented, scheduled), (3, 1, false));
    }

    #[test]
    fn a_missed_present_retries_even_after_a_surface_replacement() {
        use PresentStatus::*;
        for failed in [OutOfDate, Failed, SurfaceLost] {
            let mut recovery = Recovery::default();
            let retry = FrameRetry::default();
            let now = Instant::now();
            let mut scheduled = None;
            let shown = recovery.presented(failed);
            let replaced = recovery.remake(now);
            assert_eq!((replaced, recovery.reconfigure), (failed == SurfaceLost, failed != SurfaceLost));
            let result = FrameRegion::All.present(|_| shown.then_some(()), || scheduled = retry.missed(Some(recovery.wait(now))));
            assert_eq!(result, None);
            let next = now + scheduled.expect("the last repaint needs a wakeup without further input");
            if replaced {
                // The replacement was lost too. Advance by the requested
                // delay instead of sleeping or waiting for another event.
                assert!(!recovery.presented(SurfaceLost));
                assert!(!recovery.remake(next));
                let due = next + retry.missed(Some(recovery.wait(next))).expect("retry a throttled replacement");
                assert!(recovery.remake(due));
            }
            assert!(recovery.presented(Ok));
        }
    }

    #[test]
    fn persistent_failure_parks_until_fresh_damage() {
        let retry = FrameRetry::default();
        let mut attempts = 0;
        for _ in 0..10 {
            if !retry.ready(false, 640, 480) {
                break;
            }
            attempts += 1;
            if retry.missed(Some(Duration::ZERO)).is_none() {
                break;
            }
        }
        assert_eq!(attempts, 4, "initial frame and three retries");
        assert!(!retry.ready(false, 640, 480));
        retry.reset();
        assert!(retry.ready(false, 640, 480));
    }

    #[test]
    fn no_retry_until_the_window_can_show_an_image() {
        let retry = FrameRetry::default();
        for (suspended, w, h) in [(true, 640, 480), (false, 0, 480), (false, 640, 0), (false, -1, 480)] {
            assert!(!retry.ready(suspended, w, h));
        }
        assert!(retry.ready(false, 640, 480));
        assert_eq!(retry.missed(None), None, "the driver refused this size");
        assert!(!retry.ready(false, 640, 480));
        retry.reset();
        assert!(retry.ready(false, 320, 240));
    }

    #[test]
    fn suboptimal_is_presented_once_and_waits_for_demand() {
        let mut recovery = Recovery::default();
        let shown = FrameRegion::All.present(|_| recovery.presented(PresentStatus::Suboptimal).then_some(()), || panic!("unnecessary repaint"));
        assert_eq!(shown, Some(()));
        assert!(recovery.reconfigure);
    }
}
