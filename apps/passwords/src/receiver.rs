//! Only the copy started by olo-session can receive a screen unlock.
//! The server sends a decision for each caller. A decision never adds
//! a terminal to the list the person has allowed.
use super::*;
use olo_protocol::passwords_link::reload::{Control, Phase};
use olo_protocol::{
    PasswordManager,
    passwords_link::{Link, Message, Method, Policy},
};
use std::{
    io,
    os::fd::{AsFd, AsRawFd},
    sync::atomic::AtomicU64,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const UNLOCK_WITH_SCREEN: bool = false;

/// Before starting the kit, use the same setting as olo-session does
/// when it decides whether to set SSH_AUTH_SOCK.
pub(super) fn dormant() -> bool {
    let path = std::env::var_os("OLO_APP_SERVER_SETTINGS").map(PathBuf::from).unwrap_or_else(|| olo_xdg::config_dir().join("app_server.json"));
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|v| v.pointer("/security/passwords/ssh_agent").and_then(|s| s.as_bool()) == Some(false))
}

/// Until a launch wakes us, the only listener is the one for launches.
/// The session can queue an introduction, but the server gets no Ready.
pub(super) fn listen_for_launch(listening: impl FnOnce()) -> Option<(instance::Listener, bool)> {
    let listener = instance::Listener::new(APP_ID)?;
    listening();
    loop {
        let launch = listener.wait().ok()?;
        let agent = launch.args.first().map(String::as_str) == Some(AGENT_FLAG);
        if !agent || !dormant() {
            return Some((listener, agent));
        }
    }
}

/// The mutex covers one nonblocking packet. The reader waits outside it.
/// A change the reader has seen can already make a queued answer stale
/// even if the looper is still handling an earlier packet.
struct Direct {
    link: Mutex<Link>,
    revision: AtomicU64,
}

impl Direct {
    fn send(&self, msg: Message) -> bool {
        self.link.lock().unwrap().send(msg).is_ok()
    }

    fn current(&self, revision: u64) -> bool {
        self.revision.load(Ordering::Acquire) == revision
    }
}

pub(super) struct Event(u64, Packet);

enum Packet {
    Joined(Arc<Direct>, Option<Box<reload::Resume>>),
    FromServer(u64, Message),
    Lost,
    Interrupted,
}

pub(super) fn start(launch: reload::Launch, proxy: Proxy) -> Arc<reload::Bridge> {
    let reload::Launch { parent, mut record } = launch;
    let handle = reload::Bridge::new(parent);
    let bridge = handle.clone();
    std::thread::Builder::new()
        .name("passwords link".into())
        .spawn(move || {
            let mut last = 0;
            let mut resuming = record.is_some();
            let interrupted = || proxy.send(Event(0, Packet::Interrupted));
            let mut direct: Option<Arc<Direct>> = None;
            let retire = |link: &mut Option<Arc<Direct>>, id| {
                if let Some(peer) = link.take() {
                    peer.revision.fetch_add(1, Ordering::Release);
                    proxy.send(Event(id, Packet::Lost));
                }
            };
            loop {
                let input = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                let mut fds = [input(bridge.fd()), input(direct.as_ref().map_or(-1, |p| p.link.lock().unwrap().as_fd().as_raw_fd()))];
                // SAFETY: both owners outlive this blocking wait. A negative
                // descriptor disables the second entry until Session introduces it.
                if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if fds[0].revents != 0 {
                    let link = match bridge.control() {
                        Ok(Control::Change(x, Phase::Begin, None)) if direct.is_some() && x.old == last => {
                            if let Some(peer) = &direct {
                                peer.revision.fetch_add(1, Ordering::Release);
                            }
                            // Only a failed update returns to the outgoing reader.
                            let outcome = bridge.suspend(x);
                            direct = None;
                            proxy.send(Event(last, Packet::Interrupted));
                            if outcome.is_err() {
                                break;
                            }
                            continue;
                        }
                        Ok(Control::Change(x, Phase::Abort, None)) if record.as_ref().is_some_and(|(expected, _)| x == *expected) => {
                            record = None;
                            resuming = false;
                            interrupted();
                            continue;
                        }
                        Ok(Control::Pair(link)) if link.connection() > last => link,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                        _ => break,
                    };
                    retire(&mut direct, last);
                    last = link.connection();
                    let mut resume = None;
                    if let Some((x, fd)) = record.take() {
                        if last != x.new {
                            break;
                        }
                        let Ok(saved) = reload::Resume::read(x, fd) else {
                            resuming = false;
                            interrupted();
                            if bridge.cancel(x).is_err() {
                                break;
                            }
                            continue;
                        };
                        if bridge.joined(x).is_err() {
                            break;
                        }
                        match bridge.outcome(x, Phase::Commit) {
                            Ok(true) => resume = Some(saved),
                            Ok(false) => {
                                resuming = false;
                                interrupted();
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                    if link.send(Message::Ready).is_err() {
                        // Introductions queued while dormant can already
                        // belong to a server that has since exited.
                        if resume.is_some() {
                            break;
                        }
                        continue;
                    }
                    // Zero asks which interval is live on the fresh pair.
                    // No caller can spend the reply.
                    if link.send(Message::Check(0)).is_err() || bridge.online(last, resume.is_some()).is_err() {
                        break;
                    }
                    resuming = false;
                    let peer = Arc::new(Direct { link: Mutex::new(link), revision: AtomicU64::new(0) });
                    proxy.send(Event(last, Packet::Joined(peer.clone(), resume.map(Box::new))));
                    direct = Some(peer);
                    continue;
                }
                let Some(peer) = direct.as_ref() else { continue };
                let received = {
                    let link = peer.link.lock().unwrap();
                    let received = link.receive();
                    if matches!(received, Ok(Message::State(..) | Message::Approval(..) | Message::End(_))) {
                        peer.revision.fetch_add(1, Ordering::Release);
                    }
                    received
                };
                match received {
                    Ok(message @ (Message::State(..) | Message::Screen(..) | Message::Approval(..) | Message::End(_) | Message::Decision { .. })) => {
                        proxy.send(Event(last, Packet::FromServer(peer.revision.load(Ordering::Acquire), message)));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                    _ => {
                        let _ = bridge.online(0, false);
                        retire(&mut direct, last);
                    }
                }
            }
            bridge.abort();
            if resuming {
                interrupted();
            }
            retire(&mut direct, last);
        })
        .expect("Passwords link");
    handle
}

enum Check {
    Caller(Box<Incoming>),
    Idle(Instant),
}

#[derive(Default)]
pub(super) struct Receiver {
    id: u64,
    direct: Option<Arc<Direct>>,
    cycle: u64,
    policy: Option<Policy>,
    armed: bool,
    manual: bool,
    interval: u64,
    ended: u64,
    opening: Option<u64>,
    next: u64,
    checks: HashMap<u64, (u64, u64, Check)>,
    // When an idle lock comes due, ask the server once. An End packet
    // or a change of settings brings the original deadline back.
    idle: Option<Instant>,
    resume: Option<Instant>,
    pub(super) previous_use: Option<Instant>,
}

impl Receiver {
    fn send(&self, message: Message) -> bool {
        self.direct.as_ref().is_some_and(|d| d.send(message))
    }

    fn current(&self, stamp: u64) -> bool {
        self.direct.as_ref().is_some_and(|d| d.current(stamp))
    }

    pub(super) fn manual(&self) -> bool {
        self.manual
    }

    pub(super) fn file_lock(&mut self) {
        self.manual = true;
        self.resume = None;
        self.armed = false;
        self.send(Message::FileLock);
    }

    pub(super) fn explicit(&mut self) {
        self.manual = false;
        self.armed = false;
        self.send(Message::ExplicitUnlock(self.cycle));
    }

    pub(super) fn cancel_checks(&mut self) {
        self.resume = None;
        self.checks.clear();
        self.idle = None;
    }

    pub(super) fn settings_changed(&mut self) {
        self.armed = false;
        self.opening = None;
    }

    pub(super) fn cancel_idle(&mut self) {
        self.idle = None;
        self.checks.retain(|_, (_, _, c)| !matches!(c, Check::Idle(_)));
    }

    fn check(&mut self, what: Check) -> Result<(), Check> {
        if self.manual || !self.policy.is_some_and(|p| p.olo && !p.manual && !p.locked) {
            return Err(what);
        }
        self.next += 1;
        if !self.send(Message::Check(self.next)) {
            return Err(what);
        }
        self.checks.insert(self.next, (self.cycle, self.interval, what));
        Ok(())
    }

    pub(super) fn idle_due(&self, last_use: Instant) -> bool {
        self.idle != Some(last_use)
    }

    pub(super) fn defer_idle(&mut self, last_use: Instant) -> bool {
        if self.idle_due(last_use) {
            if self.check(Check::Idle(last_use)).is_err() {
                return false;
            }
            self.idle = Some(last_use);
        }
        true
    }

    pub(super) fn permits(&self, source: OpenSource) -> bool {
        match source {
            OpenSource::Screen | OpenSource::Deskbar => self.opening.is_some_and(|r| self.current(r)),
            OpenSource::Reload => !self.manual && self.opening.is_some_and(|r| self.current(r)),
            OpenSource::Biometric => !self.manual,
            OpenSource::Prompt => true,
        }
    }
}

impl Passwords {
    pub(super) fn private_event(&mut self, Event(id, packet): Event) {
        match packet {
            Packet::Joined(peer, resume) => {
                self.receiver.id = id;
                self.receiver.direct = Some(peer);
                if let Some(saved) = resume
                    && self.store.generation == 0
                    && self.lock.locked
                    && !self.unlocked
                    && self.opening.is_none()
                {
                    // Queue the draft and key before the first State. A locked
                    // screen closes the store even before Check(0) returns.
                    let reload::Resume { mut held, manual, last_use } = *saved;
                    self.receiver.manual |= manual;
                    if self.receiver.manual {
                        held.cached = None;
                    }
                    self.lock.cached = held.cached.is_some();
                    self.receiver.resume = (held.open && self.lock.cached).then_some(last_use);
                    self.store.resume(held);
                }
            }
            _ if self.receiver.id != id => return,
            Packet::Interrupted => {
                if id != 0 {
                    self.receiver = Receiver { manual: true, ..Default::default() };
                    self.screen_locked = false;
                    self.close_store(true);
                    self.reload_failed = true;
                } else if self.store.generation == 0 && self.lock.locked && self.opening.is_none() {
                    self.receiver.file_lock();
                    self.reload_failed = true;
                }
            }
            Packet::Lost => {
                let manual = self.receiver.manual;
                self.receiver = Receiver { manual, ..Default::default() };
                self.screen_locked = false;
                self.close_store(true);
            }
            Packet::FromServer(stamp, msg) => self.private_packet(stamp, msg, UNLOCK_WITH_SCREEN),
        }
        self.changed();
    }

    #[cfg(test)]
    pub(super) fn test_screen(&mut self, Event(id, packet): Event, enabled: bool) {
        assert_eq!(id, self.receiver.id);
        let Packet::FromServer(stamp, msg @ Message::Screen(..)) = packet else { panic!("expected a screen proof") };
        self.private_packet(stamp, msg, enabled);
    }

    fn private_packet(&mut self, stamp: u64, msg: Message, screen_enabled: bool) {
        let olo = self.security.manager == PasswordManager::Olo;
        match msg {
            Message::State(cycle, policy) => {
                let r = &mut self.receiver;
                if cycle < r.cycle {
                    return;
                }
                r.armed = r.cycle == cycle && !policy.locked && r.policy.is_some_and(|p| p.locked && p.olo && p.unlock_with_screen && !p.manual);
                r.cycle = cycle;
                r.policy = Some(policy);
                r.idle = None;
                if policy.manual {
                    r.manual = true;
                } else if r.manual {
                    // The replacement server has yet to hear File > Lock.
                    r.send(Message::FileLock);
                }
                if policy.manual && self.lock.cached || self.opening.is_some_and(|s| !self.receiver.permits(s)) {
                    self.close_store(true);
                }
                self.screen_changed(policy.locked);
            }
            Message::Screen(cycle, method) => {
                let r = &mut self.receiver;
                if cycle != r.cycle || !std::mem::take(&mut r.armed) {
                    return;
                }
                if !screen_enabled
                    || !r.current(stamp)
                    || r.manual
                    || !olo
                    || !self.security.unlock_with_screen
                    || !r.policy.is_some_and(|p| !p.locked && !p.manual && p.olo && p.unlock_with_screen)
                    || !self.lock.locked
                    || self.lock.opening
                    || self.lock.checking
                {
                    return;
                }
                r.opening = Some(stamp);
                match method {
                    Method::Password(key) => self.open_verified(key, OpenSource::Screen),
                    Method::Face if self.lock.cached && olo_system::env::face_here() => self.begin_open(Open::ScreenCached, OpenSource::Screen),
                    Method::Finger if self.lock.cached && self.lock.finger != lock::Finger::Off => self.begin_open(Open::ScreenCached, OpenSource::Screen),
                    _ => (),
                }
            }
            Message::Approval(interval, key) => {
                let r = &mut self.receiver;
                if interval <= r.interval.max(r.ended) {
                    return;
                }
                r.interval = interval;
                r.armed = false;
                r.idle = None;
                if !olo || !r.current(stamp) || !r.policy.is_some_and(|p| p.olo && !p.locked && (!r.manual || p.manual)) || !self.lock.locked {
                    return;
                }
                r.opening = Some(stamp);
                self.open_verified(key, OpenSource::Deskbar);
            }
            Message::End(interval) => {
                self.receiver.ended = self.receiver.ended.max(interval);
                if interval >= self.receiver.interval {
                    self.receiver.idle = None;
                    if self.opening == Some(OpenSource::Deskbar) {
                        self.close_store(true);
                    }
                }
            }
            Message::Decision { request: 0, interval, until } => {
                self.receiver.interval = self.receiver.interval.max(interval);
                if let Some(saved) = self.receiver.resume.take() {
                    self.resume_vault(saved, stamp, until);
                }
            }
            Message::Decision { request, interval, until } => {
                let r = &mut self.receiver;
                let Some((cycle, asked, check)) = r.checks.remove(&request) else { return };
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                let approved = olo
                    && r.current(stamp)
                    && !r.manual
                    && r.policy.is_some_and(|p| !p.locked && !p.manual && p.olo)
                    && cycle == r.cycle
                    && interval > r.ended
                    && interval == r.interval
                    && interval == asked
                    && now.is_ok_and(|n| n.as_secs() < until);
                match check {
                    Check::Caller(incoming) => self.checked_request(*incoming, Some(approved)),
                    Check::Idle(last) if r.idle == Some(last) && last == self.last_use && !approved => self.close_store(false),
                    Check::Idle(_) => (),
                }
            }
            _ => unreachable!("the reader accepts only server messages"),
        }
    }

    /// Only the matching request can spend this answer. Preserve explicit
    /// grants, but never turn a server decision into a session grant.
    pub(super) fn ask_server(&mut self, incoming: Incoming) -> Option<Incoming> {
        if self.security.manager != PasswordManager::Olo {
            return Some(incoming);
        }
        match self.receiver.check(Check::Caller(Box::new(incoming))) {
            Err(Check::Caller(i)) => Some(*i),
            _ => None,
        }
    }

    fn resume_vault(&mut self, last_use: Instant, stamp: u64, until: u64) {
        let r = &mut self.receiver;
        if r.manual || !self.lock.cached || self.opening.is_some() || self.unlocked || !self.lock.locked {
            return;
        }
        let elapsed = self.security.lock_minutes != 0 && last_use.elapsed() >= Duration::from_secs(u64::from(self.security.lock_minutes) * 60);
        let approved = r.policy.is_some_and(|p| p.olo) && SystemTime::now().duration_since(UNIX_EPOCH).is_ok_and(|now| now.as_secs() < until);
        let reopen = !self.screen_locked && r.current(stamp) && r.policy.is_some_and(|p| !p.locked && !p.manual) && (!elapsed || approved);
        if reopen {
            r.opening = Some(stamp);
            r.previous_use = Some(last_use);
            self.begin_open(Open::Reload, OpenSource::Reload);
        }
    }

    pub(super) fn screen_changed(&mut self, locked: bool) {
        self.screen_locked = locked;
        if locked {
            if self.lock.locked || self.security.lock_with_screen {
                self.close_store(false);
            } else {
                self.retire_questions();
            }
        } else if self.lock.locked {
            self.ui.clear_lock = true;
        }
        self.changed();
    }
}
