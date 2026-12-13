//! `oa wait` and `oa last` (ARMADA-HOST-5): a lead waits for its agents with the daemon.
//!
//! A wait is held on its connection's own thread (the daemon serves each connection on one),
//! asleep in `poll` on an eventfd of its own and on the pidfd of the process that asked:
//! every event appended wakes the waits it is news to ([`Waits::wake`], told by
//! [`crate::db::Db::on_appended`] whatever road made it), and nothing else does. A wait held costs nothing at rest: no timer, no asking again. Its asker gone (a
//! harness's tool timed out and killed `oa`), it ends, and nothing is taken. At most
//! [`PER_CALLER`] waits of one asker are held (a newer ends the oldest) and [`HELD_MAX`] in
//! all.
//!
//! Each happening is given to an asker once. Its cursor of each agent (`wait_cursors`) moves
//! only once the answer that gave it was written to its connection
//! ([`ArmadaEngine::waits_answered`], told as D's roads are), and while one answer of its is
//! being written, none of its other waits takes that agent's happenings: they come to the
//! next where that answer wasn't written. A first wait on an agent is given what stands now
//! (its last turn's end where it is at rest after it, its box, its end), never what came
//! before.
//!
//! The turn's last words whole: an agent's record and its events keep their first 4096
//! characters ([`crate::harness::preview`]); [`Waits::said`] keeps the whole beside, and
//! where an event of a turn's end is made with words cut so, the whole go into `turn_words`
//! with it. Where they were read from (its harness's record, or its screen's last lines) is
//! said on the event (`words_from`), so every wait and `oa last` says the same.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use olo_armada_proto::{
    AgentState, ArmadaEvent, AtRest, AutoModeRefused, CallerContext, CliKind, EventKind, Happening, MessageEnvelope, RefusedCall, ResponseData, WAIT_DEFAULT_SECS, WAIT_MAX_SECS, WAITED_KINDS, WaitFor,
    Waited,
};
use olo_sync::Mutex;

use super::ArmadaEngine;
use super::access::Who;
use crate::db::StoredAgent;
use crate::harness::FROM_SCREEN;

type Refusal = (String, String);

/// The most waits one asker holds at once: a newer ends the oldest.
pub(crate) const PER_CALLER: usize = 4;
/// The most waits held at once, of all askers.
pub(crate) const HELD_MAX: usize = 256;
/// About how many characters of words one answer carries: past them, the rest of what
/// happened comes with the next (`more`). One happening is given whatever its length.
const ANSWER_CHARS: usize = 1 << 20;
/// An agent's events read at once, and the most read of it in one look (state changes that
/// are no news to a wait among them): a wait reads on from there before it sleeps.
const READ_AT_ONCE: usize = 100;
const READ_MOST: usize = 2000;
/// A claim on an agent's happenings by an answer being written, past which it is taken
/// for one never told written (a connection's thread that never said).
const CLAIM_STALE: Duration = Duration::from_secs(60);

/// The waits held, and the whole words of agents' last turns.
pub(crate) struct Waits {
    reg: Mutex<Registry>,
    next: AtomicU64,
    /// By agent id: its last turn's words as its look said them.
    words: Mutex<HashMap<String, Said>>,
}


/// An agent's last turn's words as its look said them: what its record keeps of them, the
/// whole where that is cut, and where they were read from.
struct Said {
    preview: String,
    whole: Option<String>,
    from: &'static str,
}

#[derive(Default)]
struct Registry {
    held: Vec<Held>,
    /// (asker, agent id): the wait whose answer, being written, gave that agent's.
    taking: HashMap<(String, String), (u64, Instant)>,
}

struct Held {
    id: u64,
    /// Whose: an agent's id, or `@` and a person's handle. None: a watch (`oa watch`).
    caller: Option<String>,
    tree: String,
    /// The agents it is woken for (by id); none: every agent of its tree.
    on: Option<HashSet<String>>,
    fd: Arc<OwnedFd>,
    /// The agents woken for since it last looked (by id; "" for the tree's own events).
    dirty: HashSet<String>,
    /// The agent asking, by id, and the handles its row says it waits for, once it is held
    /// (asleep): never for a wait answered at once.
    shown: Option<(String, Vec<String>)>,
    replaced: bool,
}

/// What `poll` came back with.
enum Slept {
    Woken,
    Timeout,
    AskerGone,
}

thread_local! {
    /// The happenings an answer of this thread gives, by asker, wait, tree and agent (to the
    /// last event given): taken once its connection says whether it was written.
    static ANSWERING: RefCell<Vec<Answering>> = const { RefCell::new(Vec::new()) };
    #[cfg(test)]
    static AFTER_MEMBERS: std::cell::Cell<Option<fn(&ArmadaEngine)>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static BEFORE_CLAIM: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

struct Answering {
    caller: String,
    wait: u64,
    tree: String,
    given: Vec<(String, u64)>,
}

impl Waits {
    pub(crate) fn new() -> Self {
        Waits { reg: Mutex::new(Registry::default()), next: AtomicU64::new(1), words: Mutex::new(HashMap::new()) }
    }

    fn reg(&self) -> olo_sync::MutexGuard<'_, Registry> {
        self.reg.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An event of `tree` (of agent `agent`, if any) was made: every wait it may be news to
    /// is woken. (The registry's lock is taken last and alone: nothing else is locked under it.)
    pub(crate) fn wake(&self, tree: &str, agent: Option<&str>) {
        let mut reg = self.reg();
        for held in reg.held.iter_mut().filter(|h| h.tree == tree) {
            let ours = match (&held.on, agent) {
                (None, _) => true,
                (Some(ids), Some(agent)) => ids.contains(agent),
                (Some(_), None) => false,
            };
            if ours {
                held.dirty.insert(agent.unwrap_or_default().to_owned());
                signal(&held.fd);
            }
        }
    }

    /// How many waits are held now (not watches).
    pub(crate) fn held(&self) -> usize {
        self.reg().held.iter().filter(|h| h.caller.is_some()).count()
    }

    /// The agents agent `agent_id` waits for now, by handle, while a wait of its is held.
    pub(crate) fn waiting_on(&self, agent_id: &str) -> Vec<String> {
        let reg = self.reg();
        let mut on: Vec<String> = Vec::new();
        for (_, handles) in reg.held.iter().filter_map(|h| h.shown.as_ref()).filter(|(by, _)| by == agent_id) {
            for handle in handles {
                if !on.contains(handle) {
                    on.push(handle.clone());
                }
            }
        }
        on
    }

    /// `words`, a turn's last of `stored`'s, said, read `from` its record or its screen
    /// ([`crate::harness::FROM_RECORD`], [`FROM_SCREEN`]): its record keeps their first 4096 characters, and
    /// the whole and where they came from are kept here for the event of its turn's end.
    pub(crate) fn said(&self, stored: &mut StoredAgent, from: &'static str, words: String) {
        let preview = crate::harness::preview(&words);
        let whole = (preview.len() != words.len()).then_some(words);
        self.words.lock().unwrap_or_else(|e| e.into_inner()).insert(stored.agent_id.clone(), Said { preview: preview.clone(), whole, from });
        stored.last_message = Some(preview);
    }

    /// Of agent `agent_id`'s last turn's words, where `preview` is what its event keeps of
    /// them: the whole (where that is cut), and where they were read from. None of either for
    /// words its look didn't say (an earlier daemon's).
    pub(crate) fn said_of(&self, agent_id: &str, preview: &str) -> (Option<String>, Option<&'static str>) {
        let kept = self.words.lock().unwrap_or_else(|e| e.into_inner());
        kept.get(agent_id).filter(|said| said.preview == preview).map_or((None, None), |said| (said.whole.clone(), Some(said.from)))
    }

    /// Held: `caller`'s wait (none: a watch) of `tree`'s agents `on` (none: all of them). A
    /// wait beyond [`PER_CALLER`] of one asker's ends its oldest; beyond [`HELD_MAX`], it is
    /// refused.
    fn hold(&self, caller: Option<&str>, tree: &str, on: Option<HashSet<String>>) -> Result<(u64, Arc<OwnedFd>), Refusal> {
        // SAFETY: eventfd takes a count and flags, and gives a new descriptor of ours or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(("wait_not_held".into(), format!("the daemon couldn’t hold a wait: {}", std::io::Error::last_os_error())));
        }
        // SAFETY: a descriptor just made, owned by nothing else.
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut reg = self.reg();
        if let Some(caller) = caller {
            if reg.held.iter().filter(|h| h.caller.is_some()).count() >= HELD_MAX {
                return Err(("too_many_waits".into(), format!("the daemon holds {HELD_MAX} waits already: try again once some have ended")));
            }
            // (The oldest by when it began: `held`'s order is not that, `release` moves its last
            // into the place it frees.)
            let mine = |h: &Held| h.caller.as_deref() == Some(caller) && !h.replaced;
            if reg.held.iter().filter(|h| mine(h)).count() >= PER_CALLER
                && let Some(oldest) = reg.held.iter_mut().filter(|h| mine(h)).min_by_key(|h| h.id)
            {
                oldest.replaced = true;
                signal(&oldest.fd);
            }
        }
        reg.held.push(Held { id, caller: caller.map(str::to_owned), tree: tree.to_owned(), on, fd: Arc::clone(&fd), dirty: HashSet::new(), shown: None, replaced: false });
        Ok((id, fd))
    }

    /// Wait `id`'s agents woken for since it last looked, and whether a newer wait took its place.
    fn woken(&self, id: u64) -> (HashSet<String>, bool) {
        let mut reg = self.reg();
        reg.held.iter_mut().find(|h| h.id == id).map_or_else(|| (HashSet::new(), true), |h| (std::mem::take(&mut h.dirty), h.replaced))
    }

    /// Wait `id` shown on agent `by`'s row as waiting for `handles`.
    fn show(&self, id: u64, by: &str, handles: Vec<String>) {
        if let Some(held) = self.reg().held.iter_mut().find(|h| h.id == id) {
            held.shown = Some((by.to_owned(), handles));
        }
    }

    /// Wait `id` ended: whether it was shown.
    fn release(&self, id: u64) -> bool {
        let mut reg = self.reg();
        let Some(at) = reg.held.iter().position(|h| h.id == id) else { return false };
        reg.held.swap_remove(at).shown.is_some()
    }

    /// Of `agents`, those whose happenings `caller`'s wait `id` may give: none that an answer
    /// of another of its waits is being written with. `take`: claimed for this one.
    fn claim(&self, caller: &str, id: u64, agents: &[String], take: bool) -> Vec<String> {
        let mut reg = self.reg();
        let now = Instant::now();
        let free: Vec<String> = agents
            .iter()
            .filter(|a| reg.taking.get(&(caller.to_owned(), (*a).clone())).is_none_or(|(by, at)| *by == id || now.duration_since(*at) > CLAIM_STALE))
            .cloned()
            .collect();
        if take {
            for agent in &free {
                reg.taking.insert((caller.to_owned(), agent.clone()), (id, now));
            }
        }
        free
    }

    /// `caller`'s claims of wait `id` on `agents` let go: its other waits are woken for them.
    fn unclaim(&self, caller: &str, id: u64, agents: &[String]) {
        let mut reg = self.reg();
        for agent in agents {
            let key = (caller.to_owned(), agent.clone());
            if reg.taking.get(&key).is_some_and(|(by, _)| *by == id) {
                reg.taking.remove(&key);
            }
        }
        for held in reg.held.iter_mut().filter(|h| h.caller.as_deref() == Some(caller)) {
            held.dirty.extend(agents.iter().cloned());
            signal(&held.fd);
        }
    }
}

/// `fd`, an eventfd, told something came.
fn signal(fd: &OwnedFd) {
    let one = 1u64.to_ne_bytes();
    // SAFETY: eight bytes from a live array to a descriptor of ours. (Full, which it can't
    // be: its count is read at each wake.)
    let _ = unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), one.len()) };
}

/// Asleep till `fd` is told something, `asker` (a pidfd) has ended, or `until`.
fn sleep(fd: &OwnedFd, asker: Option<&OwnedFd>, until: Instant) -> Slept {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Slept::Timeout;
        }
        let ms = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        let mut fds: Vec<libc::pollfd> = std::iter::once(fd.as_raw_fd()).chain(asker.map(|a| a.as_raw_fd())).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        // SAFETY: `fds` is a live array of `fds.len()` pollfds.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Slept::Timeout;
        }
        if fds.get(1).is_some_and(|a| a.revents != 0) {
            return Slept::AskerGone;
        }
        if fds[0].revents != 0 {
            let mut count = [0u8; 8];
            // SAFETY: eight bytes into a live array, from a descriptor of ours.
            let _ = unsafe { libc::read(fd.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) };
            return Slept::Woken;
        }
    }
}

/// The process that asked a wait, to end the wait when it has ended: the pidfd its
/// connection gave (`SO_PEERPIDFD`, Linux 6.5), else one opened by its pid as the listener
/// read it (`pidfd_open`, Linux 5.3: it is connected and waiting for its answer, so the pid is
/// its own). None before 5.3: a wait there is held till news or its time, its asker gone or
/// not (a harness's tool that kills `oa` at its limit leaves it).
fn asker_of(caller: &CallerContext) -> Option<Arc<OwnedFd>> {
    if let Some(asker) = &caller.asker {
        return Some(Arc::clone(&asker.0));
    }
    let pid = caller.peer_pid.filter(|_| caller.verified_from_socket)?;
    // SAFETY: pidfd_open takes a pid and flags, and gives a new descriptor of ours (close on
    // exec) or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as libc::c_int;
    // SAFETY: a descriptor just made, owned by nothing else.
    (fd >= 0).then(|| Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// A watch's hold ([`ArmadaEngine::hold_watch`]): let go as it ends.
pub(crate) struct WatchHold<'a> {
    waits: &'a Waits,
    held: Option<(u64, Arc<OwnedFd>)>,
}

impl WatchHold<'_> {
    /// Asleep till an event of its tree is made, or `until`.
    pub(crate) fn sleep_until(&self, until: Instant) {
        match &self.held {
            Some((_, fd)) => {
                sleep(fd, None, until);
            }
            // (No eventfd to be had: looked at again in a moment, as before.)
            None => std::thread::sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(120))),
        }
    }
}

impl Drop for WatchHold<'_> {
    fn drop(&mut self) {
        if let Some((id, _)) = self.held {
            self.waits.release(id);
        }
    }
}

/// A wait held: let go as it ends, its row told where it showed it.
struct Holding<'a> {
    eng: &'a ArmadaEngine,
    id: u64,
    fd: Arc<OwnedFd>,
    /// The asking agent's tree and handle, where it is one.
    by: Option<(String, String)>,
}

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        if self.eng.waits.release(self.id)
            && let Some((tree, handle)) = &self.by
        {
            self.eng.waiting_told(tree, handle);
        }
    }
}

/// Whom a wait waits for.
enum Whom {
    /// These agents, by id.
    Named(Vec<String>),
    /// The agents below this one (by handle).
    Below(String),
    /// Every agent of the tree but people's terminals (a person's wait).
    All,
}

impl ArmadaEngine {
    /// The payload of a turn's end told again with its words (its record wrote them after
    /// its screen showed it at rest): its state, and the event it corrects.
    pub(super) fn correcting(&self, stored: &StoredAgent) -> serde_json::Value {
        let mut payload = serde_json::to_value(&stored.state).unwrap_or_default();
        let before = self.db.agent_events_latest(&stored.agent_id, &[EventKind::AgentIdle, EventKind::AgentDone], 1).ok().and_then(|e| e.first().map(|e| e.seq));
        if let (Some(seq), Some(fields)) = (before, payload.as_object_mut()) {
            fields.insert("corrects".into(), seq.into());
        }
        payload
    }

    /// A watch of `tree` held: woken by its events (`oa watch` no longer looks every 120 ms).
    pub(super) fn hold_watch(&self, tree: &str) -> WatchHold<'_> {
        WatchHold { waits: &self.waits, held: self.waits.hold(None, tree, None).ok() }
    }

    /// `events` (a watch's), each turn's end with its words whole where they are kept.
    pub(super) fn whole_words_in(&self, events: &mut [ArmadaEvent]) {
        let seqs: Vec<u64> = events.iter().filter(|e| e.last_message.is_some()).map(|e| e.seq).collect();
        let Ok(whole) = self.db.turn_words_of(&seqs) else { return };
        for ev in events.iter_mut() {
            if let Some(words) = whole.get(&ev.seq) {
                ev.last_message = Some(words.clone());
            }
        }
    }

    /// Agent `tree`/`handle`'s row told again: what it waits for changed.
    fn waiting_told(&self, tree: &str, handle: &str) {
        // (Saved, its time later than any view of it told before: one told while the wait
        // began is never taken for newer than this.)
        if let Ok(saved) = self.db.update_agent(tree, handle, |_| {}) {
            self.told(&saved);
        }
    }

    /// Whose cursors a wait of `caller`'s moves: an agent's by its id; a person's by their
    /// handle, as their connection says it (two people, two cursors).
    fn wait_key(&self, caller: &CallerContext) -> Result<(String, Option<StoredAgent>), Refusal> {
        Ok(match self.who(caller)? {
            Who::Agent(me) => (me.agent_id.clone(), Some(*me)),
            Who::Person => (format!("@{}", caller.user.as_ref().map_or("operator", |u| u.handle.as_str())), None),
        })
    }

    /// The agents a wait waits for now.
    fn wait_members(&self, tree: &str, whom: &Whom) -> Vec<StoredAgent> {
        match whom {
            Whom::Named(ids) => ids.iter().filter_map(|id| self.db.get_agent_by_id(id).ok()).collect(),
            Whom::Below(me) => self.db.list_stored_agents(Some(tree)).unwrap_or_default().into_iter().filter(|a| self.is_below(tree, &a.manifest.handle, me)).collect(),
            Whom::All => self.db.list_stored_agents(Some(tree)).unwrap_or_default().into_iter().filter(|a| !self.is_persons_terminal(tree, &a.manifest.handle)).collect(),
        }
    }

    /// A first wait starts at the sequence it saw before registering. Back up if the
    /// agent is still at rest after a turn, asking, stopped or stuck on an unknown screen.
    fn first_cursor(&self, agent: &StoredAgent, kinds: &[WaitFor], mut start: u64) -> u64 {
        if let Some(standing) = WaitFor::standing(&agent.state).filter(|w| kinds.contains(w)) {
            let of: Vec<EventKind> = WAITED_KINDS.iter().filter(|(_, w)| *w == standing).map(|(k, _)| *k).collect();
            let recent = self.db.agent_events_latest(&agent.agent_id, &of, 8).unwrap_or_default();
            // (Not a turn's words told again, nor a state's change that is no news: the event
            // that put it where it stands.)
            if let Some(ev) = recent.iter().find(|e| WaitFor::of(e.kind, &e.payload) == Some(standing) && e.payload.get("corrects").is_none()) {
                start = start.min(ev.seq - 1);
            }
        }
        if kinds.contains(&WaitFor::Asking) && self.with_run(&(agent.manifest.tree_id.clone(), agent.manifest.handle.clone()), |m| m.unknown_screen_told) {
            let recent = self.db.agent_events_latest(&agent.agent_id, &[EventKind::DaemonNotice], 8).unwrap_or_default();
            if let Some(ev) = recent.iter().find(|e| WaitFor::of(e.kind, &e.payload) == Some(WaitFor::Asking)) {
                start = start.min(ev.seq - 1);
            }
        }
        start
    }

    /// Agent `agent_id`'s happenings of `kinds` after `cursor`, oldest first: a turn's end
    /// whose words a later one of them tells again left out. With none, where it read
    /// [`READ_MOST`] events and there are more: the last it read (no news to `kinds`).
    fn news_of(&self, agent_id: &str, cursor: u64, kinds: &[WaitFor]) -> (Vec<ArmadaEvent>, Option<u64>) {
        let of: Vec<EventKind> = WAITED_KINDS.iter().filter(|(_, w)| kinds.contains(w)).map(|(k, _)| *k).collect();
        let (mut from, mut read, mut news) = (cursor, 0, Vec::new());
        loop {
            let batch = self.db.agent_events_since(agent_id, from, &of, READ_AT_ONCE).unwrap_or_default();
            read += batch.len();
            let full = batch.len() == READ_AT_ONCE;
            from = batch.last().map_or(from, |e| e.seq);
            news.extend(batch.into_iter().filter(|e| WaitFor::of(e.kind, &e.payload).is_some_and(|w| kinds.contains(&w))));
            if !news.is_empty() || !full {
                break;
            }
            if read >= READ_MOST {
                return (news, Some(from));
            }
        }
        let corrected: HashSet<u64> = news.iter().filter_map(|e| e.payload.get("corrects").and_then(|c| c.as_u64())).collect();
        news.retain(|e| !corrected.contains(&e.seq));
        (news, None)
    }

    /// `oa wait` ([`olo_armada_proto::Request::Wait`]).
    pub(super) fn wait(&self, caller: &CallerContext, tree_id: String, handles: Vec<String>, waits_for: Vec<WaitFor>, timeout_secs: u64, peek: bool) -> Result<ResponseData, Refusal> {
        let (key, me) = self.wait_key(caller)?;
        // (A fork's cursors are its own, its id another than its original's; but a wait moves
        // them, and a read-only fork moves nothing: it looks.)
        if let Some(me) = &me
            && me.lineage.read_only_fork
            && !peek
        {
            return Err((
                "fork_read_only".into(),
                format!("`{}` is a read-only fork: it may look with `oa wait --peek`, which takes nothing, but not wait (`oa tree adopt {} --from-fork` hands it the tree)", me.manifest.handle, me.manifest.tree_id),
            ));
        }
        let kinds: Vec<WaitFor> = match waits_for.iter().copied().filter(|w| *w != WaitFor::Unknown).collect::<Vec<_>>() {
            asked if asked.is_empty() => WaitFor::ALL.to_vec(),
            asked => asked,
        };
        let whom = if handles.is_empty() {
            me.as_ref().map_or(Whom::All, |me| Whom::Below(me.manifest.handle.clone()))
        } else {
            let mut ids = Vec::new();
            for handle in &handles {
                let agent = self.db.get_agent(&tree_id, handle).map_err(|_| ("not_found".to_owned(), format!("`{tree_id}` has no agent `{handle}`")))?;
                if me.as_ref().is_some_and(|me| me.agent_id == agent.agent_id) {
                    return Err(("forbidden".into(), "an agent can’t wait for itself".into()));
                }
                ids.push(agent.agent_id);
            }
            Whom::Named(ids)
        };
        if self.wait_members(&tree_id, &whom).is_empty() {
            return Err((
                "nothing_to_wait_for".into(),
                match &me {
                    Some(me) => format!("`{}` has no agents below it to wait for: name the ones to wait for (`oa wait {tree_id} HANDLE…`)", me.manifest.handle),
                    None => format!("`{tree_id}` has no agents to wait for"),
                },
            ));
        }
        let held_for = if peek {
            0
        } else if timeout_secs == 0 {
            WAIT_DEFAULT_SECS
        } else {
            timeout_secs.min(WAIT_MAX_SECS)
        };
        let until = Instant::now() + Duration::from_secs(held_for);
        let on = match &whom {
            Whom::Named(ids) => Some(ids.iter().cloned().collect()),
            Whom::Below(_) | Whom::All => None,
        };
        // An end can wake this wait while it reads the agents. Reading the sequence
        // afterwards would put the first cursor past the very event that woke it.
        let before_hold = self.db.latest_seq(&tree_id).map_err(dbe)?;
        // (A peek looks and never sleeps: it isn't held, so it takes no held wait's place and
        // isn't refused for the waits held. Its id is no wait's.)
        let holding = match peek {
            true => None,
            false => {
                let (id, fd) = self.waits.hold(Some(&key), &tree_id, on)?;
                Some(Holding { eng: self, id, fd, by: me.as_ref().map(|m| (m.manifest.tree_id.clone(), m.manifest.handle.clone())) })
            }
        };
        let id = holding.as_ref().map_or(0, |h| h.id);
        let asker = holding.as_ref().and_then(|_| asker_of(caller));
        let mut dirty: Option<HashSet<String>> = None;
        let mut shown = false;
        // (By agent: how far this wait has read with no news to it, past its cursor; and the
        // agents it stopped reading at a look's most, read on before it sleeps.)
        let mut looked: HashMap<String, u64> = HashMap::new();
        let mut read_on: HashSet<String> = HashSet::new();
        loop {
            let members = self.wait_members(&tree_id, &whom);
            #[cfg(test)]
            if let Some(after) = AFTER_MEMBERS.take() {
                after(self);
            }
            let mut news: Vec<(StoredAgent, Vec<ArmadaEvent>)> = Vec::new();
            for agent in members.iter().filter(|a| dirty.as_ref().is_none_or(|d| d.contains(&a.agent_id))) {
                let cursor = match self.db.wait_cursor(&key, &agent.agent_id).map_err(dbe)? {
                    Some(cursor) => cursor,
                    None => {
                        let first = self.first_cursor(agent, &kinds, before_hold);
                        if peek {
                            first
                        } else {
                            self.db.set_wait_cursor(&key, &agent.agent_id, &tree_id, first, true).map_err(dbe)?;
                            self.db.wait_cursor(&key, &agent.agent_id).map_err(dbe)?.unwrap_or(first)
                        }
                    }
                };
                let from = looked.get(&agent.agent_id).copied().filter(|l| *l > cursor).unwrap_or(cursor);
                let (found, read_to) = self.news_of(&agent.agent_id, from, &kinds);
                if let Some(to) = read_to {
                    looked.insert(agent.agent_id.clone(), to);
                    read_on.insert(agent.agent_id.clone());
                }
                if !found.is_empty() {
                    news.push((agent.clone(), found));
                }
            }
            if !news.is_empty() {
                let ids: Vec<String> = news.iter().map(|(a, _)| a.agent_id.clone()).collect();
                #[cfg(test)]
                if let Some(before) = BEFORE_CLAIM.take() {
                    before();
                }
                let free = self.waits.claim(&key, id, &ids, !peek);
                news.retain(|(a, _)| free.contains(&a.agent_id));
                if !peek {
                    // Another wait may have written its reply and released its claim
                    // since we read these events. Check again while we hold the claim.
                    let mut empty = Vec::new();
                    for (agent, events) in &mut news {
                        let cursor = self.db.wait_cursor(&key, &agent.agent_id).map_err(|err| {
                            self.waits.unclaim(&key, id, &free);
                            dbe(err)
                        })?;
                        events.retain(|ev| cursor.is_some_and(|seq| ev.seq > seq));
                        if events.is_empty() {
                            empty.push(agent.agent_id.clone());
                        }
                    }
                    if !empty.is_empty() {
                        self.waits.unclaim(&key, id, &empty);
                        news.retain(|(_, events)| !events.is_empty());
                    }
                }
            }
            let waited_on: Vec<String> = members.iter().map(|a| a.manifest.handle.clone()).collect();
            if !news.is_empty() {
                return Ok(ResponseData::Waited(self.answer(&key, id, &tree_id, me.as_ref(), news, waited_on, peek)));
            }
            if !read_on.is_empty() {
                dirty = Some(std::mem::take(&mut read_on));
                continue;
            }
            let Some(holding) = &holding else {
                return Ok(ResponseData::Waited(Waited { waited_on, peek, ..Waited::default() }));
            };
            if Instant::now() >= until {
                let at_rest = self.at_rest(&key, &members);
                return Ok(ResponseData::Waited(Waited { waited_on, timed_out: true, at_rest, ..Waited::default() }));
            }
            // (Shown on its row once it is held, never for a wait answered at once.)
            if !shown {
                shown = true;
                if let Some(me) = &me {
                    self.waits.show(id, &me.agent_id, waited_on.clone());
                    self.waiting_told(&me.manifest.tree_id, &me.manifest.handle);
                }
            }
            // (What came since the look began has told its eventfd already: asleep only
            // till then.)
            if let Slept::AskerGone = sleep(&holding.fd, asker.as_deref(), until) {
                return Err(("asker_gone".into(), "the process that asked has ended: nothing was taken".into()));
            }
            let (woken, replaced) = self.waits.woken(id);
            if replaced {
                return Ok(ResponseData::Waited(Waited { waited_on, ended: Some(format!("a newer wait of yours took its place: {PER_CALLER} are held at most")), ..Waited::default() }));
            }
            dirty = Some(woken);
        }
    }

    /// The answer of `caller`'s wait `id` with `news`, its happenings oldest first, as many
    /// as [`ANSWER_CHARS`] carries; what it gives taken once it is written (not a look's).
    #[allow(clippy::too_many_arguments)]
    fn answer(&self, caller: &str, id: u64, tree: &str, me: Option<&StoredAgent>, news: Vec<(StoredAgent, Vec<ArmadaEvent>)>, waited_on: Vec<String>, peek: bool) -> Waited {
        let mut all: Vec<(&StoredAgent, &ArmadaEvent)> = news.iter().flat_map(|(a, evs)| evs.iter().map(move |e| (a, e))).collect();
        all.sort_by_key(|(_, e)| e.seq);
        let whole = self.db.turn_words_of(&all.iter().map(|(_, e)| e.seq).collect::<Vec<_>>()).unwrap_or_default();
        let (mut happenings, mut chars, mut more) = (Vec::new(), 0usize, false);
        let mut given: HashMap<String, u64> = HashMap::new();
        // (How many of the asker's messages each is still kept for: asked once an agent.)
        let kept: HashMap<&str, u32> = news.iter().map(|(a, _)| (a.agent_id.as_str(), self.kept_from(a, caller, me))).collect();
        for (agent, ev) in all {
            let happening = self.happening(agent, ev, whole.get(&ev.seq), kept.get(agent.agent_id.as_str()).copied().unwrap_or(0), me.is_some());
            let size = happening.words.as_ref().map_or(0, |w| w.chars().count()) + happening.approval.as_ref().and_then(|b| b.command.as_ref()).map_or(0, |c| c.chars().count());
            if !happenings.is_empty() && chars + size > ANSWER_CHARS {
                more = true;
                break;
            }
            chars += size;
            given.insert(agent.agent_id.clone(), ev.seq);
            happenings.push(happening);
        }
        let claimed: Vec<String> = news.iter().map(|(a, _)| a.agent_id.clone()).collect();
        if !peek {
            // (An agent none of whose happenings it carries is let go now: the next gives them.)
            let unused: Vec<String> = claimed.iter().filter(|a| !given.contains_key(*a)).cloned().collect();
            if !unused.is_empty() {
                self.waits.unclaim(caller, id, &unused);
            }
            ANSWERING.with(|a| a.borrow_mut().push(Answering { caller: caller.to_owned(), wait: id, tree: tree.to_owned(), given: given.into_iter().collect() }));
        }
        Waited { happenings, more, waited_on, peek, ..Waited::default() }
    }

    /// Whether this thread's answer was written to its connection: what its waits gave is
    /// taken (its askers' cursors moved), or left for their next. Asked by the connection
    /// after each answer, as [`ArmadaEngine::request_answered`] is.
    pub(crate) fn waits_answered(&self, written: bool) {
        let answering = ANSWERING.with(|a| std::mem::take(&mut *a.borrow_mut()));
        for Answering { caller, wait, tree, given } in answering {
            if written {
                for (agent, seq) in &given {
                    let _ = self.db.set_wait_cursor(&caller, agent, &tree, *seq, false);
                }
            }
            let agents: Vec<String> = given.into_iter().map(|(a, _)| a).collect();
            self.waits.unclaim(&caller, wait, &agents);
        }
    }

    /// Of `members`, those at rest whose last turn's end `caller` has been given, and since when.
    fn at_rest(&self, caller: &str, members: &[StoredAgent]) -> Vec<AtRest> {
        members
            .iter()
            .filter(|a| matches!(a.state, AgentState::Idle | AgentState::Done))
            .filter_map(|a| {
                let ended = self.db.agent_events_latest(&a.agent_id, &[EventKind::AgentIdle, EventKind::AgentDone], 1).ok()?.into_iter().next()?;
                let given = self.db.wait_cursor(caller, &a.agent_id).ok().flatten()?;
                (given >= ended.seq).then(|| AtRest { handle: a.manifest.handle.clone(), since_ms: ended.ts })
            })
            .collect()
    }

    /// Event `ev` of `agent`, as a wait gives it, its turn's words whole where `whole` has
    /// them; `kept_from_you` of its asker's messages are kept for it still; `to_agent`:
    /// its asker is an agent (a lead), not a person.
    fn happening(&self, agent: &StoredAgent, ev: &ArmadaEvent, whole: Option<&String>, kept_from_you: u32, to_agent: bool) -> Happening {
        let what = WaitFor::of(ev.kind, &ev.payload);
        let mut h = Happening {
            seq: ev.seq,
            ts: ev.ts,
            handle: agent.manifest.handle.clone(),
            what,
            kind: Some(ev.kind),
            summary: ev.summary.clone(),
            state_now: agent.state.short_label().to_owned(),
            kept_from_you,
            ..Happening::default()
        };
        let words = whole.cloned().or_else(|| ev.last_message.clone());
        if let Some(words) = words.filter(|_| matches!(what, Some(WaitFor::Turn) | Some(WaitFor::Exit))) {
            let chars = words.chars().count();
            h.words_cut = match whole {
                Some(_) => chars >= olo_armada_proto::WORDS_MAX,
                None => chars >= crate::harness::PREVIEW_CHARS && words.ends_with('…'),
            };
            // (As its event says, from where its look read them; an earlier daemon's event says
            // nothing, and only a harness whose record is never read is known to be its screen.)
            h.words_from = ev.payload.get("words_from").and_then(|f| f.as_str()).map(str::to_owned).or_else(|| matches!(agent.manifest.cli, CliKind::Pi | CliKind::Command).then(|| FROM_SCREEN.to_owned()));
            h.words = Some(words);
        }
        h.corrects = ev.payload.get("corrects").and_then(|c| c.as_u64());
        match ev.kind {
            EventKind::ApprovalNeeded | EventKind::QuestionNeeded => match serde_json::from_value::<AgentState>(ev.payload.clone()) {
                Ok(AgentState::WaitingApproval(asked)) => {
                    h.still_standing = Some(matches!(&agent.state, AgentState::WaitingApproval(now) if now.approval_id == asked.approval_id));
                    h.approval = Some(asked);
                }
                Ok(AgentState::WaitingQuestion(asked) | AgentState::QueuedQuestion(asked)) => {
                    h.still_standing = Some(matches!(&agent.state, AgentState::WaitingQuestion(now) | AgentState::QueuedQuestion(now) if now.question_id == asked.question_id));
                    // A folded question can acquire its words or a countdown
                    // without a second event. Show the live question by ID.
                    h.question = Some(match &agent.state {
                        AgentState::QueuedQuestion(now) if now.question_id == asked.question_id => now.clone(),
                        _ => asked,
                    });
                }
                _ => {}
            },
            EventKind::AutoModeRefused => {
                let said = |k: &str| ev.payload.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
                let first = RefusedCall { at_ms: ev.ts, tool: said("tool"), call: said("call"), reason: said("reason") };
                // (Said as its record has the turn now, how many and the latest, where the turn
                // is still this event's (its latest refusal's: a later turn's first raised
                // another); else as the event had it, the turn's first.)
                let this_turn = || self.db.agent_events_latest(&agent.agent_id, &[EventKind::AutoModeRefused], 1).ok().and_then(|l| l.into_iter().next()).is_some_and(|latest| latest.seq == ev.seq);
                let now = agent.refused.clone().filter(|r| r.count > 0 && this_turn()).unwrap_or_else(|| AutoModeRefused { count: 1, calls: vec![first.clone()] });
                h.summary = now.told(&agent.manifest.handle, to_agent);
                h.refused = Some(first);
            }
            EventKind::AgentExited => h.code = ev.payload.get("code").and_then(|c| c.as_i64()).map(|c| c as i32),
            EventKind::StateChanged | EventKind::ResumeMismatch => h.became = serde_json::from_value(ev.payload.clone()).ok(),
            EventKind::DaemonNotice if ev.payload.get("unknown_screen_hold").and_then(|v| v.as_bool()) == Some(true) => {
                h.words = ev.payload.get("screen_tail").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned);
            }
            _ => {}
        }
        h
    }

    /// How many of `caller`'s messages to `agent` are kept for it still, not yet given (of
    /// those not given, however old: not of its newest 200).
    fn kept_from(&self, agent: &StoredAgent, caller: &str, me: Option<&StoredAgent>) -> u32 {
        let Ok(kept) = self.db.list_undelivered_inbox(&agent.manifest.tree_id, &agent.manifest.handle) else { return 0 };
        let person = caller.strip_prefix('@');
        kept.iter()
            .filter(|item| item.delivered_at.is_none() && !item.pinned)
            .filter(|item| match (&item.envelope, me, person) {
                (MessageEnvelope::Peer { sender_agent, sender_tree, .. }, Some(me), _) => *sender_agent == me.manifest.handle && *sender_tree == me.manifest.tree_id,
                (MessageEnvelope::Human { user, .. }, None, Some(person)) => user.handle == person,
                _ => false,
            })
            .count() as u32
    }

    /// `oa last` ([`olo_armada_proto::Request::Last`]): agent `handle`'s latest turn's end,
    /// its words whole, its state now and any box it stands on. Nothing is taken.
    pub(super) fn last(&self, caller: &CallerContext, tree_id: &str, handle: &str) -> Result<ResponseData, Refusal> {
        let (key, me) = self.wait_key(caller)?;
        let agent = self.db.get_agent(tree_id, handle).map_err(|_| ("not_found".to_owned(), format!("`{tree_id}` has no agent `{handle}`")))?;
        let ended = self.db.agent_events_latest(&agent.agent_id, &[EventKind::AgentIdle, EventKind::AgentDone], 1).map_err(dbe)?;
        let mut h = match ended.first() {
            Some(ev) => {
                let whole = self.db.turn_words_of(&[ev.seq]).map_err(dbe)?;
                self.happening(&agent, ev, whole.get(&ev.seq), self.kept_from(&agent, &key, me.as_ref()), me.is_some())
            }
            None => Happening {
                handle: agent.manifest.handle.clone(),
                summary: format!("{} hasn’t ended a turn yet", agent.manifest.handle),
                state_now: agent.state.short_label().to_owned(),
                kept_from_you: self.kept_from(&agent, &key, me.as_ref()),
                ..Happening::default()
            },
        };
        match &agent.state {
            AgentState::WaitingApproval(asked) => (h.approval, h.still_standing) = (Some(asked.clone()), Some(true)),
            AgentState::WaitingQuestion(asked) | AgentState::QueuedQuestion(asked) => (h.question, h.still_standing) = (Some(asked.clone()), Some(true)),
            _ => {}
        }
        Ok(ResponseData::Last(h))
    }
}

fn dbe(e: crate::db::DbError) -> Refusal {
    e.refusal()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use olo_armada_proto::{AgentManifest, Request};

    use super::super::tests::{CLAUDE_IDLE, SHOWS, agent_caller, ask, bash_box, person, show, test_engine, until, with_fake_claude};
    use super::*;

    /// Tree `site`: its lead, and `b-1` and `b-2` below it, none started: their states are
    /// what a test makes them, as their monitor would.
    fn fleet(eng: &Arc<ArmadaEngine>, dir: &std::path::Path) {
        let work = with_fake_claude(eng, dir, "exec cat", Default::default(), Vec::new());
        let mut b2 = AgentManifest::minimal("site", "b-2", CliKind::Claude, work.to_string_lossy());
        b2.parent_handle = Some("lead".into());
        assert!(ask(eng, &CallerContext::operator(), Request::AgentUpsert { manifest: b2, start_now: false }).ok);
    }

    /// `handle`'s turn ended with `words`, told as its monitor tells it.
    fn ended(eng: &ArmadaEngine, handle: &str, words: &str) {
        let ag = eng.db.update_agent("site", handle, |a| a.state = AgentState::Idle).unwrap();
        eng.emit("site", Some(&ag.agent_id), Some(handle), EventKind::AgentIdle, format!("{handle} -> idle"), serde_json::to_value(&ag.state).unwrap(), Some(words.into())).unwrap();
    }

    fn wait_for(handles: &[&str], secs: u64, peek: bool) -> Request {
        Request::Wait { tree_id: "site".into(), handles: handles.iter().map(|h| (*h).to_owned()).collect(), waits_for: Vec::new(), timeout_secs: secs, peek }
    }

    /// What `caller`'s wait for `handles` (none: those below it) answered within `secs`, its
    /// answer written, as a connection says.
    fn waited(eng: &Arc<ArmadaEngine>, caller: &CallerContext, handles: &[&str], secs: u64) -> Waited {
        let reply = ask(eng, caller, wait_for(handles, secs, false));
        eng.request_answered(true);
        match reply.data {
            Some(ResponseData::Waited(waited)) => waited,
            other => panic!("{other:?} {:?}", reply.error),
        }
    }

    /// Who said what, as a wait gave it.
    fn said(waited: &Waited) -> Vec<(String, String)> {
        waited.happenings.iter().map(|h| (h.handle.clone(), h.words.clone().unwrap_or_default())).collect()
    }

    fn by(handle: &str, words: &str) -> (String, String) {
        (handle.to_owned(), words.to_owned())
    }

    /// A turn's end is given once, to the next wait, though nobody waited as it came; two
    /// ended together are both given, oldest first; a wait held is woken by one, its row
    /// saying whom it waits for while it is held; and with nothing new a wait times out,
    /// saying who is at rest with nothing owed.
    #[test]
    fn a_turns_end_is_given_once_to_the_next_wait() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let lead = agent_caller(&eng, "site", "lead");
        assert!(waited(&eng, &lead, &[], 1).timed_out);
        ended(&eng, "b-1", "First.");
        let asked = Instant::now();
        let first = waited(&eng, &lead, &[], 60);
        assert!(asked.elapsed() < Duration::from_secs(5), "what came while nobody waited wasn't given at once");
        assert_eq!(said(&first), [by("b-1", "First.")]);
        let again = waited(&eng, &lead, &[], 1);
        assert!(again.timed_out && again.happenings.is_empty(), "given twice: {again:?}");
        assert_eq!(again.at_rest.iter().map(|r| r.handle.as_str()).collect::<Vec<_>>(), ["b-1"]);
        ended(&eng, "b-2", "Two.");
        ended(&eng, "b-1", "One.");
        assert_eq!(said(&waited(&eng, &lead, &[], 60)), [by("b-2", "Two."), by("b-1", "One.")]);
        let (e, l) = (eng.clone(), lead.clone());
        let held = std::thread::spawn(move || waited(&e, &l, &["b-2"], 60));
        let row = || eng.view_of(&eng.db.get_agent("site", "lead").unwrap()).waiting_on;
        until("its row says whom it waits for", 10, &|| row() == ["b-2"]);
        ended(&eng, "b-2", "Woken.");
        assert_eq!(said(&held.join().unwrap()), [by("b-2", "Woken.")]);
        assert!(row().is_empty(), "its row still says it waits");
    }

    #[test]
    fn a_first_wait_gets_a_turn_that_ends_as_it_reads_its_agents() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let lead = agent_caller(&eng, "site", "lead");
        ended(&eng, "b-1", "Earlier turn.");
        eng.db.update_agent("site", "b-1", |a| a.state = AgentState::Working).unwrap();
        // The standing end lets the wait answer even if it misses the new one.
        ended(&eng, "b-2", "Already idle.");
        AFTER_MEMBERS.set(Some(|eng| ended(eng, "b-1", "Just finished.")));
        let first = waited(&eng, &lead, &[], 60);
        assert_eq!(said(&first), [by("b-2", "Already idle."), by("b-1", "Just finished.")]);
        let peek = ask(&eng, &lead, wait_for(&[], 0, true));
        let Some(ResponseData::Waited(next)) = peek.data else { panic!("{:?}", peek.error) };
        assert!(next.happenings.is_empty(), "given again after the answer was written: {next:?}");
    }

    #[test]
    fn a_wait_omits_a_turn_another_wait_delivered_after_the_read() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let lead = agent_caller(&eng, "site", "lead");
        let race = |words: &'static str, only_turn: bool| {
            ended(&eng, "b-1", words);
            let (e, l) = (eng.clone(), lead.clone());
            // Another connection delivers b-1 after the first wait read it.
            BEFORE_CLAIM.set(Some(Box::new(move || {
                let other = std::thread::spawn(move || waited(&e, &l, &["b-1"], 60)).join().unwrap();
                assert_eq!(said(&other), [by("b-1", words)]);
                if only_turn {
                    // The next turn ends only once the first wait looks again.
                    AFTER_MEMBERS.set(Some(|eng| ended(eng, "b-1", "Next turn.")));
                }
            })));
            said(&waited(&eng, &lead, &[], 60))
        };
        ended(&eng, "b-2", "Still owed.");
        let partial = race("Once.", false);
        let empty = race("Also taken.", true);
        assert_eq!((partial, empty), (vec![by("b-2", "Still owed.")], vec![by("b-1", "Next turn.")]));
    }

    /// One end goes to one of a caller's waits, never two: while the answer that gave it is
    /// being written, another wait of the same caller doesn't take it, and where that answer
    /// wasn't written (its connection gone), it comes to the other. Written, it is given no more.
    #[test]
    fn one_end_goes_to_one_of_a_callers_waits() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let lead = agent_caller(&eng, "site", "lead");
        let (gave, given) = mpsc::channel();
        let (write, written) = mpsc::channel::<bool>();
        let (e, l) = (eng.clone(), lead.clone());
        // (Its answer held as it is written, till the test says whether it was.)
        let first = std::thread::spawn(move || {
            gave.send(ask(&e, &l, wait_for(&["b-1"], 60, false))).unwrap();
            e.request_answered(written.recv().unwrap());
        });
        until("the first held", 10, &|| eng.waits.held() == 1);
        ended(&eng, "b-1", "Once.");
        let reply = given.recv_timeout(Duration::from_secs(10)).expect("the first wasn't woken");
        let Some(ResponseData::Waited(to_first)) = reply.data else { panic!("{:?}", reply.error) };
        assert_eq!(said(&to_first), [by("b-1", "Once.")]);
        let (e, l) = (eng.clone(), lead.clone());
        let second = std::thread::spawn(move || waited(&e, &l, &["b-1"], 60));
        until("the second held", 10, &|| eng.waits.held() == 1);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!second.is_finished(), "given to two waits while the first's answer was written");
        write.send(false).unwrap();
        first.join().unwrap();
        assert_eq!(said(&second.join().unwrap()), [by("b-1", "Once.")], "not given where the first's answer wasn't written");
        assert!(waited(&eng, &lead, &["b-1"], 1).timed_out, "given again once written");
    }

    /// A wait for one kind of happening finds it past any number of others: an agent stuck
    /// on its quota after 2,100 changes of state that are no news to `--for exit` is given,
    /// not slept past till the wait times out.
    #[test]
    fn a_wait_finds_its_news_past_many_that_are_not() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let lead = agent_caller(&eng, "site", "lead");
        let exits = |secs| Request::Wait { tree_id: "site".into(), handles: vec!["b-1".into()], waits_for: vec![WaitFor::Exit], timeout_secs: secs, peek: false };
        assert!(ask(&eng, &lead, exits(1)).ok);
        eng.request_answered(true);
        let b1 = eng.db.get_agent("site", "b-1").unwrap().agent_id;
        let working = serde_json::to_value(AgentState::Working).unwrap();
        for _ in 0..2100 {
            eng.emit("site", Some(&b1), Some("b-1"), EventKind::StateChanged, "b-1 -> working".into(), working.clone(), None).unwrap();
        }
        let stuck = AgentState::QuotaExhausted { provider: "anthropic".into(), account: None, reset_at: None, detail: "weekly limit".into(), dialog: None };
        eng.emit("site", Some(&b1), Some("b-1"), EventKind::StateChanged, "b-1 -> quota exhausted".into(), serde_json::to_value(&stuck).unwrap(), None).unwrap();
        let reply = ask(&eng, &lead, exits(5));
        eng.request_answered(true);
        let Some(ResponseData::Waited(got)) = reply.data else { panic!("{:?}", reply.error) };
        assert!(!got.timed_out, "slept past it: {got:?}");
        assert_eq!(got.happenings.iter().map(|h| h.summary.as_str()).collect::<Vec<_>>(), ["b-1 -> quota exhausted"]);
    }

    /// A person's cursor is theirs: two people waiting on one tree each get its end, once.
    #[test]
    fn two_people_each_get_an_end() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let (ann, bob) = (person("ann"), person("bob"));
        ended(&eng, "b-1", "For both.");
        for who in [&ann, &bob] {
            assert_eq!(said(&waited(&eng, who, &["b-1"], 60)), [by("b-1", "For both.")]);
        }
        assert!(waited(&eng, &ann, &["b-1"], 1).timed_out);
    }

    /// A wait, and `oa last`, only of the agents its caller may read: an agent's of those
    /// below it, never a peer's, its lead's or its own; with nothing below it, it is told so.
    /// A read-only fork looks (`--peek`), never waits: a wait moves its asker's cursors.
    #[test]
    fn a_wait_only_of_what_its_caller_may_read() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let b1 = agent_caller(&eng, "site", "b-1");
        let refused = |request: Request| {
            let reply = ask(&eng, &b1, request);
            eng.request_answered(true);
            assert!(!reply.ok, "{:?}", reply.data);
            reply.error_code.unwrap_or_default()
        };
        for whom in ["b-2", "lead", "b-1"] {
            assert_eq!(refused(wait_for(&[whom], 1, false)), "forbidden", "a wait for {whom}");
        }
        assert_eq!(refused(Request::Last { tree_id: "site".into(), handle: "b-2".into() }), "forbidden");
        assert_eq!(refused(wait_for(&[], 1, false)), "nothing_to_wait_for");
        let mut b3 = AgentManifest::minimal("site", "b-3", CliKind::Claude, dir.join("work").to_string_lossy());
        b3.parent_handle = Some("b-1".into());
        assert!(ask(&eng, &CallerContext::operator(), Request::AgentUpsert { manifest: b3, start_now: false }).ok);
        eng.db.update_agent("site", "b-1", |a| a.lineage.read_only_fork = true).unwrap();
        assert_eq!(refused(wait_for(&["b-3"], 1, false)), "fork_read_only");
        let looked = ask(&eng, &b1, wait_for(&["b-3"], 1, true));
        assert!(matches!(looked.data, Some(ResponseData::Waited(Waited { peek: true, .. }))), "{:?}", looked.error);
    }

    /// `oa watch --handle --kind` gives only those agents' events of those kinds.
    #[test]
    fn a_watch_gives_only_the_agents_and_kinds_asked() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        ended(&eng, "b-1", "One.");
        ended(&eng, "b-2", "Two.");
        eng.emit("site", None, Some("b-1"), EventKind::DaemonNotice, "b-1 noticed".into(), serde_json::Value::Null, None).unwrap();
        let watched = ask(
            &eng,
            &CallerContext::operator(),
            Request::Watch { tree_id: "site".into(), since: Some(0), role_cursor: None, kinds: vec![EventKind::AgentIdle], timeout_secs: 0, limit: 100, ack_seq: None, auto_ack: false, handles: vec!["b-1".into()], full: false },
        );
        let Some(ResponseData::Events { events, .. }) = watched.data else { panic!("{:?}", watched.error) };
        assert_eq!(events.iter().map(|e| e.summary.as_str()).collect::<Vec<_>>(), ["b-1 -> idle"]);
    }

    /// An approval is typed only into the box it answers: its screen is read again first,
    /// and where the box has gone from it (answered in its terminal, drawn over) since its
    /// record was read, nothing is typed and that is said. (Its monitor looks every 600 ms:
    /// where it looked first, the box is gone from its record too, and it is drawn again.)
    /// `oa watch` is woken by every event of its tree, whatever road made it: a job's end and
    /// a pin's change, appended where `emit` isn't, answered a watch held over a quiet tree at
    /// its deadline, not at once (the lead's reading, 2026-12-08).
    #[test]
    fn a_watch_is_answered_at_once_for_a_jobs_end_and_a_pins_change() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let op = CallerContext::operator();
        let watch = |since: u64| {
            let e = eng.clone();
            std::thread::spawn(move || {
                let asked = Instant::now();
                let request = Request::Watch { tree_id: "site".into(), since: Some(since), role_cursor: None, kinds: Vec::new(), timeout_secs: 60, limit: 50, ack_seq: None, auto_ack: false, handles: Vec::new(), full: false };
                match ask(&e, &CallerContext::operator(), request).data {
                    Some(ResponseData::Events { events, .. }) => (asked.elapsed(), events.into_iter().map(|e| e.kind).collect::<Vec<_>>()),
                    other => panic!("{other:?}"),
                }
            })
        };
        // A job of the tree's, ending two seconds after it starts: the watch asked as it starts.
        let job = Request::JobRun { tree_id: "site".into(), name: "check".into(), command: vec!["/bin/sh".into(), "-c".into(), "sleep 2".into()], cwd: dir.to_string_lossy().into_owned(), lock_name: None, slot_name: None, output_path: None, retry_on_capacity: false, quiet: false, no_tty: false };
        assert!(ask(&eng, &op, job).ok);
        until("its job started", 10, &|| !eng.db.list_events_since("site", 0, &[EventKind::JobStarted], 10).unwrap_or_default().is_empty());
        let (waited, kinds) = watch(eng.db.latest_seq("site").unwrap()).join().unwrap();
        assert!(kinds.contains(&EventKind::JobFinished) && waited < Duration::from_secs(10), "a job's end: {kinds:?} after {waited:?}");
        // A pin's first change, written at once: the watch asleep as it is.
        let pin = Request::PinSet {
            tree_id: "site".into(),
            name: "build".into(),
            title: Some("Build".into()),
            view: Some(serde_json::json!({ "type": "column", "children": [{ "type": "stat", "label": "Done", "value": "{{n}}" }] })),
            data: Some(serde_json::json!({ "n": 0 })),
            owner: None,
            wide: None,
            pictures: None,
            look: false,
            kind: None,
        };
        assert!(ask(&eng, &op, pin).ok);
        let held = watch(eng.db.latest_seq("site").unwrap());
        std::thread::sleep(Duration::from_millis(500));
        assert!(ask(&eng, &op, Request::PinData { tree_id: "site".into(), name: "build".into(), data: serde_json::json!({ "n": 1 }), merge: false, look: false }).ok);
        let (waited, kinds) = held.join().unwrap();
        assert!(kinds == [EventKind::PinChanged] && waited < Duration::from_secs(10), "a pin's change: {kinds:?} after {waited:?}");
    }

    /// A peek looks and takes nothing, so it takes no held wait's place: with four of its
    /// caller's held, all four go on. And a fifth ends the first of them begun, though
    /// another's wait ending since moved them about in the waits held.
    #[test]
    fn a_peek_ends_no_wait_and_a_fifth_ends_the_first() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let lead = agent_caller(&eng, "site", "lead");
        let (tx, rx) = mpsc::channel();
        let hold = |n: usize, caller: CallerContext, secs: u64| {
            let (e, tx) = (eng.clone(), tx.clone());
            // (Left to end by themselves, past the test: a wait isn't ended from outside.)
            std::thread::spawn(move || {
                let _ = tx.send((n, waited(&e, &caller, &["b-1"], secs)));
            });
        };
        hold(0, person("ana"), 3);
        until("ana's wait held", 10, &|| eng.waits.held() == 1);
        for n in 1..=PER_CALLER {
            hold(n, lead.clone(), 120);
            until("the lead's wait held", 10, &|| eng.waits.held() == 1 + n);
        }
        let (n, ana) = rx.recv_timeout(Duration::from_secs(30)).expect("ana's wait never ended");
        assert!(n == 0 && ana.timed_out, "{n}: {ana:?}");
        let peeked = ask(&eng, &lead, wait_for(&["b-1"], 0, true));
        assert!(peeked.ok, "{:?}", peeked.error);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(eng.waits.held(), PER_CALLER, "a peek ended a wait");
        assert!(rx.try_recv().is_err(), "a peek ended a wait");
        hold(PER_CALLER + 1, lead.clone(), 120);
        let (n, first) = rx.recv_timeout(Duration::from_secs(10)).expect("a fifth wait ended none");
        assert_eq!(n, 1, "the fifth ended another than the first begun: {first:?}");
        assert!(first.ended.is_some(), "{first:?}");
    }

    /// Words a harness's record had none of, read off its screen, are said to be its screen's:
    /// a lead told "record" takes them for whole (the lead's reading, 2026-12-08).
    #[test]
    fn words_read_off_a_screen_are_said_to_be_its_screens() {
        let (eng, dir) = test_engine();
        let script = r#"idle() { printf '\033[2J\033[H● The screen'"'"'s last lines.\r\n\r\n────────────────────────────────────────\r\n❯ \r\n────────────────────────────────────────\r\n  ? for shortcuts\r\n'; }
work() { printf '\033[2J\033[H✶ Thinking… (2s · esc to interrupt)\r\n'; }
for step in go idle; do
  while [ ! -f "$PWD/$step" ]; do sleep 0.1; done
  case $step in go) work;; *) idle;; esac
done
exec cat"#;
        let work = with_fake_claude(&eng, &dir, script, Default::default(), Vec::new());
        assert!(ask(&eng, &CallerContext::operator(), Request::AgentStart { tree_id: "site".into(), handle: "b-1".into() }).ok);
        let state = || eng.db.get_agent("site", "b-1").unwrap().state;
        std::fs::write(work.join("go"), "").unwrap();
        until("working", 15, &|| matches!(state(), AgentState::Working));
        std::fs::write(work.join("idle"), "").unwrap();
        let lead = agent_caller(&eng, "site", "lead");
        let given = waited(&eng, &lead, &["b-1"], 30);
        let ended = given.happenings.first().unwrap_or_else(|| panic!("no turn's end: {given:?}"));
        assert!(ended.words.as_deref().is_some_and(|w| w.contains("The screen's last lines.")), "{ended:?}");
        assert_eq!(ended.words_from.as_deref(), Some("screen"), "{ended:?}");
        let Some(ResponseData::Last(last)) = ask(&eng, &lead, Request::Last { tree_id: "site".into(), handle: "b-1".into() }).data else { panic!() };
        assert_eq!(last.words_from.as_deref(), Some("screen"), "oa last says otherwise: {last:?}");
        let _ = ask(&eng, &CallerContext::operator(), Request::AgentStop { tree_id: "site".into(), handle: "b-1".into(), tree_subtree: false });
    }

    /// Of an agent's messages kept for it, those from its asker are counted however many
    /// others it was given since: not of its newest 200 entries alone.
    #[test]
    fn a_message_kept_is_counted_behind_two_hundred_given() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let from = |agent: &str| MessageEnvelope::Peer { sender_agent: agent.into(), sender_tree: "site".into(), sender_session_id: String::new(), msg_id: String::new(), reply_to: None };
        eng.db.add_inbox_entry("site", "b-1", "Kept for you.", &from("lead"), false, Default::default(), None).unwrap();
        for n in 0..200 {
            eng.db.add_inbox_entry("site", "b-1", &format!("Given {n}."), &from("b-2"), false, Default::default(), Some(olo_armada_proto::DeliveryRoad::TurnEnd)).unwrap();
        }
        let lead = agent_caller(&eng, "site", "lead");
        let Some(ResponseData::Last(last)) = ask(&eng, &lead, Request::Last { tree_id: "site".into(), handle: "b-1".into() }).data else { panic!() };
        assert_eq!(last.kept_from_you, 1);
    }

    /// A wait whose asker's connection gave no pidfd (a kernel before 6.5) ends when the
    /// process that asked does, by one opened from its pid: not held till news or its time,
    /// its lead's row saying "Waiting for…" all the while.
    #[test]
    fn a_wait_ends_with_its_asker_where_no_pidfd_was_given() {
        let (eng, dir) = test_engine();
        fleet(&eng, &dir);
        let mut asker = std::process::Command::new("sleep").arg("120").spawn().unwrap();
        let mut lead = agent_caller(&eng, "site", "lead");
        (lead.peer_pid, lead.verified_from_socket, lead.asker) = (Some(asker.id()), true, None);
        let e = eng.clone();
        let held = std::thread::spawn(move || ask(&e, &lead, wait_for(&["b-1"], 120, false)));
        until("its wait held", 10, &|| eng.waits.held() == 1);
        asker.kill().unwrap();
        let _ = asker.wait();
        let gone = Instant::now();
        let reply = held.join().unwrap();
        assert!(gone.elapsed() < Duration::from_secs(10), "held {:?} after its asker ended", gone.elapsed());
        assert_eq!(reply.error_code.as_deref(), Some("asker_gone"), "{reply:?}");
        assert_eq!(eng.waits.held(), 0);
    }

    #[test]
    fn approve_types_nothing_where_its_box_is_gone() {
        let (eng, dir) = test_engine();
        let work = with_fake_claude(&eng, &dir, SHOWS, Default::default(), Vec::new());
        let op = CallerContext::operator();
        assert!(ask(&eng, &op, Request::AgentStart { tree_id: "site".into(), handle: "b-1".into() }).ok);
        let standing = || match eng.db.get_agent("site", "b-1").unwrap().state {
            AgentState::WaitingApproval(asked) => Some(asked),
            _ => None,
        };
        let screen = || eng.ptys.get("site", "b-1").map(|s| s.plain_text(40)).unwrap_or_default();
        let mut caught = false;
        for n in 0..6 {
            let step = format!("make step-{n}");
            show(&work, 2 * n, &bash_box(&step));
            until("its box stands", 30, &|| standing().is_some_and(|b| b.command.as_deref().is_some_and(|c| c.contains(&step))));
            let asked = standing().unwrap();
            show(&work, 2 * n + 1, CLAUDE_IDLE);
            until("its prompt drawn", 10, &|| screen().contains("? for shortcuts"));
            let reply = ask(&eng, &op, Request::Approve { tree_id: "site".into(), handle: "b-1".into(), approval_id: asked.approval_id, choice_index: 1, allow_mode_change: false, reason: None });
            assert!(!reply.ok, "approved into a box no longer on its screen");
            if reply.error_code.as_deref() == Some("box_changed") {
                caught = true;
                break;
            }
            until("its box gone from its record", 10, &|| standing().is_none());
        }
        assert!(caught, "its monitor looked first six times");
        assert_eq!(std::fs::read_to_string(work.join("keys")).unwrap_or_default(), "", "a key typed");
        let _ = ask(&eng, &op, Request::AgentStop { tree_id: "site".into(), handle: "b-1".into(), tree_subtree: false });
    }
}
