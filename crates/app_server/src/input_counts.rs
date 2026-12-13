//! What the person does with each kind of input, the last minute back:
//! clicks, scrolls, gestures and keys pressed (how many, never which),
//! for Activity Monitor ▸ Inputs (`InputActivity` in `Reply::Frames`).
//! A new event discards timestamps older than a minute for its kind.
//! In three release runs with a million keys spaced 5 ms apart, recording
//! a key took 22.8, 26.9 and 12.5 ns on average (commit 6b552409b).

use std::{collections::VecDeque, time::Instant};

use olo_protocol::InputActivity;

/// What's counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Click,
    Scroll,
    Gesture,
    Key,
}

const MINUTE: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Default)]
pub struct InputCounts {
    clicks: VecDeque<Instant>,
    scrolls: VecDeque<Instant>,
    gestures: VecDeque<Instant>,
    keys: VecDeque<Instant>,
}

impl InputCounts {
    pub fn note(&mut self, what: Input, at: Instant) {
        let q = match what {
            Input::Click => &mut self.clicks,
            Input::Scroll => &mut self.scrolls,
            Input::Gesture => &mut self.gestures,
            Input::Key => &mut self.keys,
        };
        while q.front().is_some_and(|t| at.duration_since(*t) > MINUTE) {
            q.pop_front();
        }
        q.push_back(at);
    }

    /// Each kind in the minute to `now`.
    pub fn activity(&self, now: Instant) -> InputActivity {
        let n = |q: &VecDeque<Instant>| q.iter().filter(|t| now.duration_since(**t) <= MINUTE).count() as u32;
        InputActivity { clicks_minute: n(&self.clicks), scrolls_minute: n(&self.scrolls), gestures_minute: n(&self.gestures), keys_minute: n(&self.keys) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_of_keys_keeps_only_the_last_minute() {
        let mut counts = InputCounts::default();
        let start = Instant::now();
        // At 5 ms per key the window includes both endpoints.
        for i in 0..=24_000 {
            counts.note(Input::Key, start + std::time::Duration::from_millis(i * 5));
        }
        assert_eq!(counts.keys.len(), 12_001);
        // The first key after a pause retires the whole previous minute.
        counts.note(Input::Key, start + MINUTE * 4);
        assert_eq!(counts.keys.len(), 1);
    }

    #[test]
    fn counts_the_last_minute() {
        let mut c = InputCounts::default();
        let t0 = Instant::now();
        c.note(Input::Click, t0);
        c.note(Input::Key, t0);
        c.note(Input::Key, t0 + std::time::Duration::from_secs(30));
        let a = c.activity(t0 + std::time::Duration::from_secs(45));
        assert_eq!((a.clicks_minute, a.keys_minute, a.scrolls_minute), (1, 2, 0));
        let b = c.activity(t0 + std::time::Duration::from_secs(75));
        assert_eq!((b.clicks_minute, b.keys_minute), (0, 1));
    }
}
