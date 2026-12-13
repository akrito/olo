//! The window's copy of an agent's terminal (or a job's, in the Jobs view), kept the host's:
//! what the host pushes of its screen is numbered (each write of its program, each change of
//! its size, `seq`), and so is the snapshot an attach answers with (the number of the last
//! change it holds). The copy loads the snapshot, applies what was pushed after it in order,
//! and asks for the snapshot again where a number is missing. (Unnumbered, output pushed between the host's
//! snapshot and the app's load of it was lost, output the app had before it was applied
//! twice, and a size another window set was never the copy's: a program drawing only what
//! changed left the picture wrong until a resize had it draw everything, request 56.)
//!
//! One attach is asked at a time (one asked meanwhile is asked when it is answered), and
//! only the latest asked is loaded: an older answer, come late, is passed over. A daemon
//! that doesn't number what it pushes is followed as before, its output written as it
//! comes.

use std::collections::VecDeque;

/// The most of what is pushed of a terminal that is kept while its snapshot is asked for.
/// Past it the oldest go; where what went was after the snapshot, the snapshot is asked
/// for again once it is answered (never before: one at a time).
pub const KEPT_MOST: usize = 8 << 20;

/// A change of the host's screen, as pushed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// What its program wrote.
    Out(Vec<u8>),
    /// Its size, columns and rows.
    Size(u16, u16),
}

impl Change {
    fn len(&self) -> usize {
        match self {
            Change::Out(bytes) => bytes.len(),
            Change::Size(..) => 4,
        }
    }
}

/// What an attach was answered with.
#[derive(Debug)]
pub enum Answer {
    /// The terminal's snapshot, and the number of the last change it holds (none from a
    /// daemon that doesn't number them).
    Snapshot { pty_id: String, seq: Option<u64>, bytes: Vec<u8> },
    /// Refused: its program in the middle of a sequence a second and more.
    Refused,
    /// Anything else (no answer, the agent not running): nothing to load.
    Failed,
}

/// What the window does to the copy, in this order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    /// Load this snapshot, at the host's size (`numbered`: from a daemon that numbers its
    /// changes, whose size the copy follows from here).
    Load { bytes: Vec<u8>, numbered: bool },
    /// Apply this change.
    Apply(Change),
    /// Ask the host for the terminal's snapshot (attach), as ask number `n`.
    Attach(u64),
}

/// Where the copy of the terminal shown stands with its host.
#[derive(Default)]
pub struct TermSync {
    /// The agent shown (tree, handle).
    shown: Option<(String, String)>,
    /// Asks made, and the one waiting for its answer.
    asks: u64,
    asked: Option<u64>,
    /// Asked again while one was waiting: asked when that one is answered.
    again: bool,
    /// The terminal the copy is of and the number of the last change it holds: none till a
    /// numbered snapshot of it is loaded, or where one is missing.
    at: Option<(String, u64)>,
    /// Older hosts send a snapshot without a sequence number.
    unnumbered: Option<String>,
    /// Pushed while the copy had no place, or while a snapshot is asked for (applied to
    /// the copy in step as well): applied after the snapshot, from its number on.
    kept: VecDeque<(String, u64, Change)>,
    kept_bytes: usize,
    /// The last let go of from `kept` past [`KEPT_MOST`].
    let_go: Option<(String, u64)>,
    /// The last attach was refused (its program in the middle of a sequence): asked again
    /// at the terminal's next push.
    refused: bool,
}

impl TermSync {
    /// The agent shown now: whether it is another, whose copy is to be emptied (what was
    /// known of the last one holds nothing for it).
    pub fn show(&mut self, who: Option<(String, String)>) -> bool {
        if self.shown == who {
            return false;
        }
        *self = TermSync { shown: who, asks: self.asks, ..TermSync::default() };
        true
    }

    /// The connection made again: nothing it was asked or told holds. (The copy shown stays
    /// till the snapshot asked over the new connection is loaded.)
    pub fn connected_again(&mut self) {
        *self = TermSync { shown: self.shown.take(), asks: self.asks, ..TermSync::default() };
    }

    /// Ask for the snapshot: the ask's number, or none where one is waiting (asked again
    /// when it is answered).
    pub fn ask(&mut self) -> Option<u64> {
        if self.asked.is_some() {
            self.again = true;
            return None;
        }
        self.asks += 1;
        self.asked = Some(self.asks);
        Some(self.asks)
    }

    pub fn attached_to(&self, pty: &str) -> bool {
        self.at.as_ref().map(|(id, _)| id.as_str()).or(self.unnumbered.as_deref()) == Some(pty)
    }

    /// Changes on every attach, even when the same agent comes back.
    pub fn attachment(&self) -> u64 {
        self.asks
    }

    /// Whether ask `n` is the one waiting for its answer.
    pub fn asking(&self, n: u64) -> bool {
        self.asked == Some(n)
    }

    /// Whether the last attach was refused, and none is asked since.
    pub fn refused(&self) -> bool {
        self.refused && self.asked.is_none()
    }

    /// Ask `n` answered: what the window does.
    pub fn answered(&mut self, n: u64, answer: Answer) -> Vec<Do> {
        if self.asked != Some(n) {
            return Vec::new();
        }
        self.asked = None;
        let mut again = std::mem::take(&mut self.again);
        let mut out = Vec::new();
        match answer {
            Answer::Snapshot { pty_id, seq: Some(seq), bytes } => {
                self.unnumbered = None;
                self.refused = false;
                out.push(Do::Load { bytes, numbered: true });
                // (What was let go of after the snapshot's last change is missing from it.)
                let mut whole = !self.let_go.take().is_some_and(|(p, q)| p == pty_id && q > seq);
                let mut at = seq;
                for (p, q, change) in std::mem::take(&mut self.kept) {
                    if p != pty_id || q <= at {
                        continue;
                    }
                    if !whole || q != at + 1 {
                        whole = false;
                        continue;
                    }
                    at = q;
                    out.push(Do::Apply(change));
                }
                self.kept_bytes = 0;
                if whole {
                    self.at = Some((pty_id, at));
                } else {
                    // (No place till it is asked again: the copy in step when it was asked
                    // kept the place of the last change applied to it, not the snapshot's,
                    // and the next push was applied to a copy without one.)
                    self.at = None;
                    again = true;
                }
            }
            // (From a daemon that numbers nothing: loaded, and what comes written as it comes.)
            Answer::Snapshot { pty_id, seq: None, bytes } => {
                self.unnumbered = Some(pty_id);
                self.refused = false;
                out.push(Do::Load { bytes, numbered: false });
                self.clear_kept();
            }
            // (The copy in step, asked again (the same agent shown again): it holds its
            // place, what was kept meanwhile is in it, and nothing is said over it. Said,
            // the words stayed over a screen in step, its pushes applied with nothing
            // asked.)
            Answer::Refused | Answer::Failed if self.at.is_some() => self.clear_kept(),
            Answer::Refused => self.refused = true,
            Answer::Failed => {}
        }
        if again && let Some(n) = self.ask() {
            out.push(Do::Attach(n));
        }
        out
    }

    /// A change of the shown terminal pushed (`pty_id` and `seq` none from a daemon that
    /// doesn't number them): what the window does.
    pub fn pushed(&mut self, pty_id: Option<&str>, seq: Option<u64>, change: Change) -> Vec<Do> {
        let (Some(pty_id), Some(seq)) = (pty_id, seq) else {
            // (Unnumbered: written as it comes, as before. A size isn't pushed unnumbered.)
            return match change {
                Change::Out(_) => vec![Do::Apply(change)],
                Change::Size(..) => Vec::new(),
            };
        };
        if let Some((at_pty, at)) = &mut self.at
            && at_pty == pty_id
        {
            if seq <= *at {
                return Vec::new();
            }
            if seq == *at + 1 {
                *at = seq;
                // (A snapshot asked for may hold less than this: the same agent shown again
                // in step, this written after the host took it and come first. Kept as
                // well, it is applied again after that snapshot; applied alone, the
                // snapshot was loaded over it and it was lost, with nothing asking.)
                if self.asked.is_some() {
                    self.keep(pty_id, seq, change.clone());
                }
                return vec![Do::Apply(change)];
            }
        }
        // (No place for it: another terminal, a number missing, or none known yet. Kept for
        // the snapshot, which is asked for where none is waiting. One waiting is not asked
        // again for it: what it pushed after that snapshot is applied from the kept, and
        // asked again only where a number is missing then. Asked again for each, a
        // terminal streaming while its snapshot came asked for it without end.)
        self.at = None;
        self.keep(pty_id, seq, change);
        if self.asked.is_some() {
            return Vec::new();
        }
        self.ask().map(Do::Attach).into_iter().collect()
    }

    fn keep(&mut self, pty_id: &str, seq: u64, change: Change) {
        self.kept_bytes += change.len();
        self.kept.push_back((pty_id.to_owned(), seq, change));
        while self.kept_bytes > KEPT_MOST
            && let Some((p, q, gone)) = self.kept.pop_front()
        {
            self.kept_bytes -= gone.len();
            self.let_go = Some((p, q));
        }
    }

    fn clear_kept(&mut self) {
        self.kept.clear();
        self.kept_bytes = 0;
        self.let_go = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(seq: u64) -> Answer {
        Answer::Snapshot { pty_id: "p1".into(), seq: Some(seq), bytes: b"x".to_vec() }
    }

    fn out(bytes: &[u8]) -> Change {
        Change::Out(bytes.to_vec())
    }

    /// The same agent shown again while its copy is in step (a press on its row, Show
    /// Agent): a change written after the host took the new snapshot, come before it, is
    /// applied again after the snapshot; and an ask in step refused leaves the copy in
    /// step, nothing said over it. (The snapshot was loaded over change 5 and nothing asked
    /// for it, the lead's proof; refused, the pane said its screen was still to come over a
    /// screen in step, for as long as nothing asked again.)
    #[test]
    fn the_same_agent_asked_again_in_step_loses_nothing_pushed_meanwhile() {
        let mut s = TermSync::default();
        assert!(s.show(Some(("t".into(), "a".into()))));
        let n = s.ask().expect("the first ask");
        assert_eq!(s.answered(n, snapshot(4)), [Do::Load { bytes: b"x".to_vec(), numbered: true }]);
        assert!(!s.show(Some(("t".into(), "a".into()))), "the same agent was another");
        let n = s.ask().expect("the second ask");
        assert_eq!(s.pushed(Some("p1"), Some(5), out(b"!")), [Do::Apply(out(b"!"))]);
        assert_eq!(s.answered(n, snapshot(4)), [Do::Load { bytes: b"x".to_vec(), numbered: true }, Do::Apply(out(b"!"))], "change 5 is in the copy no longer, and nothing asks for it");
        let n = s.ask().expect("the third ask");
        assert_eq!(s.pushed(Some("p1"), Some(6), out(b"?")), [Do::Apply(out(b"?"))]);
        assert!(s.answered(n, Answer::Refused).is_empty());
        assert!(!s.refused(), "a copy in step was said to be still to come");
        assert_eq!(s.pushed(Some("p1"), Some(7), out(b".")), [Do::Apply(out(b"."))]);
    }

    /// Past what is kept while the snapshot of a copy in step is asked again, the snapshot
    /// that comes isn't whole: the copy has no place till it is asked once more, and what is
    /// pushed meanwhile waits for that answer. (It kept the place of the last change applied
    /// to it, and the next was applied to a copy without those let go of.)
    #[test]
    fn a_copy_in_step_past_what_is_kept_has_no_place_till_asked_again() {
        let mut s = TermSync::default();
        s.show(Some(("t".into(), "a".into())));
        let n = s.ask().expect("the first ask");
        s.answered(n, snapshot(4));
        let n = s.ask().expect("the second ask");
        let mib = vec![b'.'; 1 << 20];
        for seq in 5..14 {
            s.pushed(Some("p1"), Some(seq), Change::Out(mib.clone()));
        }
        let dos = s.answered(n, snapshot(4));
        assert!(matches!(dos.last(), Some(Do::Attach(_))), "what was let go of wasn't asked for: {:?}", dos.iter().map(|d| matches!(d, Do::Apply(_))).collect::<Vec<_>>());
        assert!(s.pushed(Some("p1"), Some(14), out(b"!")).is_empty(), "a push was applied to a copy without the changes let go of");
    }
}

#[cfg(test)]
mod window_tests;
