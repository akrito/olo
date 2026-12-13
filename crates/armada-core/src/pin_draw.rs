//! A pin drawn for its agent: what it looks like to the person, asked of the person's own
//! app (the daemon carries no kit, and most hosts have no desktop) and given to the agent
//! that asked, as a PNG in its folder of pins’ pictures and in words.
//!
//! One app is asked at a time for a pin ([`ServerPush::PinDraw`], on that app's channel
//! alone): one that says it draws pins, showing the pin's tree where one is, else the one
//! whose person moved last. Bounded so no agent keeps a person's app drawing: one ask in
//! flight a pin, every app asked at most once a second (across every agent's pins: asks
//! meanwhile are folded into the newest), an ask unanswered in [`ASK_FOR`] let go, and
//! the look a `set` or `data` brings drawn at most [`SET_DRAWS`] times a minute a pin (a
//! pin set on a timer would have the person's app draw and send pictures for as long as
//! it runs; `oa pin look` is bound by the second alone). Every bound is on the engine's
//! clock (`clock_at`), which a test holds and turns. The
//! answer ([`Request::PinDrawn`]) is taken from that app's person alone, never from an
//! agent; its pictures are read no further than their PNG header, and their size bounded.
//! Each waiter writes its own copy in its folder of pins' pictures (`STATE/agents/ID/pins`,
//! beside its own folder and never in it: what a person pastes there keeps its name, and
//! is never written over or removed for a picture), under a name of its own first and then
//! renamed over the last (no link followed); the pictures go with the pin.
//!
//! [`ServerPush::PinDraw`]: olo_armada_proto::ServerPush::PinDraw
//! [`Request::PinDrawn`]: olo_armada_proto::Request::PinDrawn

use std::collections::HashMap;
use std::os::fd::AsRawFd as _;
use std::time::{Duration, Instant};

use base64::Engine as _;
use olo_armada_proto::{PIN_DRAWN_MAX_BYTES, PIN_DRAWN_MOST, PIN_DRAWN_WORDS_MOST, PictureKind, PinDrawnPicture, PinInfo, PinLookPicture, PinLooked, ServerPush, picture_header};
use olo_sync::{Condvar, Mutex};

use super::ArmadaEngine;
use super::presence::Drawer;
use super::runs::HeldDir;
use crate::db::StoredAgent;

/// What asked for a pin's picture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
    /// `oa pin set` or `oa pin data` (unless `--no-look`): waits 2 s at most, and is drawn
    /// at most [`SET_DRAWS`] times a minute a pin.
    Set,
    /// `oa pin look`: waits 5 s at most.
    Look,
}

impl Asked {
    fn waits(self) -> Duration {
        match self {
            Asked::Set => Duration::from_secs(2),
            Asked::Look => Duration::from_secs(5),
        }
    }
}

/// An app is asked at most once in this, whatever pin and whoever asks.
const EVERY: Duration = Duration::from_secs(1);
/// An ask unanswered this long is let go: the next look asks again.
const ASK_FOR: Duration = Duration::from_secs(5);
/// How long a drawing is kept: past the longest wait ([`Asked::Look`]), so that every look
/// it answers (each asked before it was asked of the app) finds it when woken, whenever
/// that is; a look asked after takes none of it, and asks again.
const KEPT_FOR: Duration = Duration::from_secs(10);
/// How many times in [`SET_DRAWS_IN`] a pin's picture is drawn for the looks its `set`
/// and `data` bring (the lead's ruling, 2026-12-09).
const SET_DRAWS: usize = 6;
const SET_DRAWS_IN: Duration = Duration::from_secs(60);
/// The most characters of one of the app's lines kept.
const WORDS_LINE_MOST: usize = 300;
/// The most pixels a side of a picture drawn (the offscreen target's own bound).
const SIDE_MOST: u32 = 4096;

/// The pins being drawn, and the drawings waited for.
pub(crate) struct PinDraws {
    state: Mutex<State>,
    came: Condvar,
}

impl Default for PinDraws {
    fn default() -> Self {
        PinDraws { state: Mutex::new(State::default()), came: Condvar::new() }
    }
}

impl PinDraws {
    /// Every look waiting looks at the clock again (a test turned the one it holds).
    #[cfg(test)]
    pub(crate) fn wake(&self) {
        self.came.notify_all();
    }
}

/// Each part file's own number: two looks writing one name at once never meet.
static PARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Default)]
struct State {
    next_ask: u64,
    /// Each pin's looks asked so far (by tree and name): a drawing answers a look asked
    /// before it was.
    asked_gen: HashMap<(String, String), u64>,
    /// Asks out, by their number.
    out: HashMap<u64, Ask>,
    /// Each app channel's last ask.
    asked_at: HashMap<u64, Instant>,
    /// The newest drawing of each pin, and the look it answers.
    done: HashMap<(String, String), Done>,
    /// When each pin was asked of an app for a `set`'s or a `data`'s look, in the last
    /// [`SET_DRAWS_IN`].
    set_draws: HashMap<(String, String), Vec<Instant>>,
}

struct Ask {
    pin: (String, String),
    /// The person whose app it is: only they answer it.
    user: String,
    generation: u64,
    at: Instant,
}

struct Done {
    generation: u64,
    at: Instant,
    drawn: Result<Vec<Drawn>, String>,
}

#[derive(Clone)]
struct Drawn {
    png: std::sync::Arc<Vec<u8>>,
    picture: PinLookPicture,
}

impl ArmadaEngine {
    /// What pin `pin` looks like to the person ([`PinLooked`]), waited for `wait` at most:
    /// its pictures in `agent`'s folder of pins' pictures (where an agent asks; `bytes`
    /// also gives them whole, as a person's `oa` asks), and what of it was cut. Never fails
    /// for want of a picture: why there is none is said.
    pub(crate) fn pin_look(&self, pin: &PinInfo, agent: Option<&StoredAgent>, bytes: bool, asked: Asked) -> PinLooked {
        let mut looked = PinLooked {
            tree_id: pin.tree_id.clone(),
            name: pin.name.clone(),
            caps: olo_armada_proto::pin_view::cut_by_caps(&pin.view, &pin.data),
            warnings: olo_armada_proto::pin_view::field_warnings(pin),
            ..PinLooked::default()
        };
        let key = (pin.tree_id.clone(), pin.name.clone());
        let wait = asked.waits();
        let deadline = self.clock_at() + wait;
        let draws = &self.pin_draws;
        let mut st = draws.state.lock().unwrap_or_else(|e| e.into_inner());
        // (A set's look past its bound: the words alone, and how to see it.)
        if asked == Asked::Set {
            let now = self.clock_at();
            st.set_draws.retain(|_, at| {
                at.retain(|at| now.saturating_duration_since(*at) < SET_DRAWS_IN);
                !at.is_empty()
            });
            if st.set_draws.get(&key).is_some_and(|at| at.len() >= SET_DRAWS) {
                looked.no_picture = Some(format!("its picture was drawn {SET_DRAWS} times in the last minute: oa pin look {} {} draws it again", pin.tree_id, pin.name));
                return looked;
            }
        }
        let generation = {
            let g = st.asked_gen.entry(key.clone()).or_default();
            *g += 1;
            *g
        };
        let drawn = loop {
            let now = self.clock_at();
            st.done.retain(|_, d| now.duration_since(d.at) < KEPT_FOR);
            st.out.retain(|_, a| now.duration_since(a.at) < ASK_FOR);
            // (An app asked longer ago than that may be asked again: forgotten, so a channel
            // long gone isn't kept.)
            st.asked_at.retain(|_, at| now.duration_since(*at) < EVERY);
            if let Some(done) = st.done.get(&key).filter(|d| d.generation >= generation) {
                break done.drawn.clone();
            }
            let mut until = deadline;
            if !st.out.values().any(|a| a.pin == key) {
                match self.people.drawer(&pin.tree_id, &st.asked_at, EVERY, now) {
                    Drawer::Channel { conn, user } => {
                        st.next_ask += 1;
                        let ask = st.next_ask;
                        // (The pin as it is now: an ask is answered by the newest look
                        // waiting when it was made.)
                        let newest = st.asked_gen.get(&key).copied().unwrap_or(generation);
                        st.out.insert(ask, Ask { pin: key.clone(), user, generation: newest, at: now });
                        st.asked_at.insert(conn, now);
                        if self.people.send_to(conn, ServerPush::PinDraw { ask, pin: Box::new(pin.clone()) }) {
                            if asked == Asked::Set {
                                st.set_draws.entry(key.clone()).or_default().push(now);
                            }
                        } else {
                            st.out.remove(&ask);
                        }
                        continue;
                    }
                    Drawer::Busy(free) => until = until.min(free),
                    Drawer::Older => break Err("the app connected to this host is older than drawing pins for their agents (update Olo Agent Armada where it runs)".into()),
                    Drawer::Nobody => break Err("no app is connected to this host to draw it: the person sees it when they open the Pins tab".into()),
                }
            }
            let left = until.saturating_duration_since(self.clock_at());
            if left.is_zero() && until == deadline {
                break Err(format!("still being drawn after {} s: ask again in a moment with oa pin look {} {}", wait.as_secs(), pin.tree_id, pin.name));
            }
            // (Woken by an answer, or by a test's turn of a clock it holds.)
            st = draws.came.wait_timeout(st, left.max(Duration::from_millis(1))).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        };
        drop(st);
        match drawn {
            Ok(pictures) => {
                for (i, one) in pictures.into_iter().enumerate() {
                    let mut picture = one.picture;
                    if let Some(agent) = agent {
                        let file = if i == 0 { format!("pin-{}.png", pin.name) } else { format!("pin-{}@{:.0}.png", pin.name, picture.width) };
                        match write_own(self, &agent.agent_id, &file, &one.png) {
                            Ok(path) => picture.path = Some(path),
                            Err(why) => {
                                looked.no_picture = Some(format!("it was drawn, and couldn’t be written in your folder: {why}"));
                                continue;
                            }
                        }
                    }
                    if bytes || agent.is_none() {
                        picture.png = Some(base64::engine::general_purpose::STANDARD.encode(one.png.as_slice()));
                    }
                    looked.pictures.push(picture);
                }
            }
            Err(why) => looked.no_picture = Some(why),
        }
        looked
    }

    /// An app's answer to ask `ask` ([`olo_armada_proto::Request::PinDrawn`]), from the
    /// person whose app was asked, never an agent: its pictures (each a PNG by its header,
    /// within bounds) or why it couldn't draw. Whoever waits for it is woken.
    pub(crate) fn pin_drawn(&self, person: Option<&str>, ask: u64, drawn: Vec<PinDrawnPicture>, error: Option<String>) -> Result<(), (String, String)> {
        let draws = &self.pin_draws;
        let mut st = draws.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(asked) = st.out.get(&ask) else {
            return Err(("no_such_ask".into(), format!("no pin is waiting to be drawn as ask {ask} (it was answered, or let go)")));
        };
        if person != Some(asked.user.as_str()) {
            return Err(("pin_forbidden".into(), "a pin's picture is answered by the app it was asked of".into()));
        }
        let Some(asked) = st.out.remove(&ask) else { return Ok(()) };
        let result = match error {
            Some(why) => Err(format!("the app couldn’t draw it: {}", line(&why))),
            None => checked(drawn),
        };
        st.done.insert(asked.pin, Done { generation: asked.generation, at: self.clock_at(), drawn: result });
        drop(st);
        draws.came.notify_all();
        Ok(())
    }

    /// Pin `name` of `tree_id` gone: its pictures too, in the folder of pins' pictures of
    /// each agent of its tree (and nowhere else: a person's file of that name in an agent's
    /// own folder is theirs).
    pub(crate) fn pin_pictures_gone(&self, tree_id: &str, name: &str) {
        {
            let mut st = self.pin_draws.state.lock().unwrap_or_else(|e| e.into_inner());
            let key = (tree_id.to_owned(), name.to_owned());
            st.done.remove(&key);
            st.asked_gen.remove(&key);
            st.set_draws.remove(&key);
        }
        let Ok(agents) = self.db.agents_now(tree_id) else { return };
        let (one, more) = (format!("pin-{name}.png"), format!("pin-{name}@"));
        for agent in agents {
            let Ok(stored) = self.db.get_agent(tree_id, &agent.handle) else { continue };
            let Some(folder) = super::files::pins_folder(self, &stored.agent_id) else { continue };
            for file in folder.names() {
                if (file == one || file.starts_with(&more) && file.ends_with(".png")) && folder.plain_file(&file) {
                    unlink(&folder, &file);
                }
            }
        }
    }
}

/// An app's pictures, checked: at most [`PIN_DRAWN_MOST`], each a PNG by its header of at
/// most [`PIN_DRAWN_MAX_BYTES`] and [`SIDE_MOST`] pixels a side (never decoded here: the
/// daemon holds the Vault's key), its sizes sane and its words lines of the app's, bounded.
fn checked(drawn: Vec<PinDrawnPicture>) -> Result<Vec<Drawn>, String> {
    if drawn.is_empty() {
        return Err("the app drew nothing".into());
    }
    if drawn.len() > PIN_DRAWN_MOST {
        return Err(format!("the app sent {} pictures, and {PIN_DRAWN_MOST} is the most", drawn.len()));
    }
    let mut out = Vec::new();
    for one in drawn {
        // (Its base64 is a third longer than its bytes: one longer than that is refused
        // before it is decoded.)
        if one.png.len() > PIN_DRAWN_MAX_BYTES.div_ceil(3) * 4 + 4 {
            return Err(format!("the app’s picture is larger than {} KiB", PIN_DRAWN_MAX_BYTES / 1024));
        }
        let png = base64::engine::general_purpose::STANDARD.decode(one.png.as_bytes()).map_err(|_| "the app’s picture isn’t base64".to_owned())?;
        if png.len() > PIN_DRAWN_MAX_BYTES {
            return Err(format!("the app’s picture is larger than {} KiB", PIN_DRAWN_MAX_BYTES / 1024));
        }
        let (kind, w, h) = picture_header("pin.png", &png).map_err(|why| format!("the app’s picture isn’t a PNG: {why}"))?;
        if kind != PictureKind::Png {
            return Err("the app’s picture isn’t a PNG".into());
        }
        if w == 0 || h == 0 || w > SIDE_MOST || h > SIDE_MOST {
            return Err(format!("the app’s picture is {w} × {h} pixels, and {SIDE_MOST} a side is the most"));
        }
        let sane = |v: f32, most: f32| v.is_finite() && v > 0.0 && v <= most;
        if !sane(one.width, 4096.0) || !sane(one.height, 4096.0) || !sane(one.scale, 4.0) || one.taller.is_some_and(|t| !sane(t, 1.0e6)) {
            return Err("the app’s picture says a size it can’t be".into());
        }
        let lines = |said: Vec<String>| said.iter().take(PIN_DRAWN_WORDS_MOST).map(|s| line(s)).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        out.push(Drawn {
            png: std::sync::Arc::new(png),
            picture: PinLookPicture {
                path: None,
                png: None,
                width: one.width,
                height: one.height,
                scale: one.scale,
                dark: one.dark,
                taller: one.taller,
                decided: lines(one.decided),
                findings: lines(one.findings),
            },
        });
    }
    Ok(out)
}

/// One of the app's lines as said: one line, what doesn't show as itself out, bounded.
fn line(said: &str) -> String {
    olo_armada_proto::pin_view::shown(&said.replace(['\n', '\r', '\t'], " "), WORDS_LINE_MOST, false).0.trim().to_owned()
}

/// `png` written as `name` in agent `agent_id`'s folder of pins' pictures
/// ([`super::files::AGENT_PINS`], the daemon's alone), through the folder held: under a name
/// of its own first, then renamed over the last (whatever is at `name`, never followed).
/// Its path, as the agent reads it.
fn write_own(engine: &ArmadaEngine, agent_id: &str, name: &str, png: &[u8]) -> Result<String, String> {
    use std::io::Write as _;
    // (Made the first time one is drawn for it.)
    let folder = match super::files::pins_folder(engine, agent_id) {
        Some(folder) => folder,
        None => {
            engine.agent_dir(agent_id, super::files::AGENT_PINS)?;
            super::files::pins_folder(engine, agent_id).ok_or("your folder of pins’ pictures isn’t there")?
        }
    };
    let part = format!(".olo-part-{name}-{}", PARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let fd = folder.at(&part, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600).map_err(|e| e.to_string())?;
    let mut file = std::fs::File::from(fd);
    // (Not synced to the disk: a picture of a moment, for its agent to read now, drawn again
    // at its next look; the part file renamed over keeps a half one from ever showing at
    // its name. Synced, the look waited on the disk: 1.5 s once, on a host busy building.)
    if let Err(e) = file.write_all(png) {
        drop(file);
        unlink(&folder, &part);
        return Err(e.to_string());
    }
    drop(file);
    let (from, to) = (HeldDir::name(&part).map_err(|e| e.to_string())?, HeldDir::name(name).map_err(|e| e.to_string())?);
    let fd = folder.0.as_raw_fd();
    // SAFETY: a descriptor we hold, names of ours.
    if unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), 0) } != 0 {
        let e = std::io::Error::last_os_error();
        unlink(&folder, &part);
        return Err(e.to_string());
    }
    let dir = super::files::agent_pins_dir(engine, agent_id).ok_or("your folder of pins’ pictures isn’t there")?;
    Ok(dir.join(name).to_string_lossy().into_owned())
}

fn unlink(folder: &HeldDir, name: &str) {
    if let Ok(c) = HeldDir::name(name) {
        // SAFETY: a descriptor we hold, a name of ours.
        unsafe { libc::unlinkat(folder.0.as_raw_fd(), c.as_ptr(), 0) };
    }
}
