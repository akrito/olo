//! Camera's window: the preview over a bar of controls, the menus, and
//! what happens when the shutter is pressed or another program asks for
//! a photo or a video.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use olo_camera::{Error, Frame, Info, Source};
use olo_kit::widgets::{Alert, Button, DEFAULT_RING, EmptyState, MenuField, Segment, SegmentedControl, button_width, open_alert, segmented_width};
use olo_kit::{
    Bounds, Cx, Element, InteractiveElement as _, IntoElement as _, KeyDownEvent, LocalWindow, Menu, MenuBar, ParentElement as _, RenderImage, Styled as _, View, div, hsla, metrics as m, point, px,
    size, style, theme, tr, words,
};
use olo_kit::{SightEvent, SightWatch};
use olo_protocol::{CameraSettings, Hidden};
use olo_system::recording::CaptureStart;
use serde::{Deserialize, Serialize};

use crate::{
    file::Provisional,
    record::{CANCELLED, Microphone, Recording, Saved as VideoSaved},
    stream::{self, Event, Shared, Wanted},
};

/// The preview's surround, the same in every look so the picture's
/// colours look the same in each.
const SURROUND: f32 = 0.08;
/// The thumbnail's side (points). The bar is always as tall as it, so a
/// capture's thumbnail coming doesn't make the bar taller.
const THUMB: f32 = 32.0;
/// Below this width the camera picker stays in the Camera menu.
const NO_CAMERA_FIELD: f32 = 660.0;
/// A countdown another program asks for is at least this long, so the
/// person sees the camera on before anything is saved.
pub const LEAST_COUNT: u32 = 3;
const TIMERS: [u32; 3] = [0, 3, 10];
/// The countdown's disc at its largest (points), and its number's size.
const DISC: f32 = 144.0;
/// How long a request another program made waits for the window to be
/// in sight and the camera to open, and then for app_server to say the
/// person sees it, before it is refused.
const GIVE_UP: Duration = Duration::from_secs(15);
/// How long the program waits for a photo or a video being saved before
/// it ends or re-executes (an upgrade, app_server restarting), which
/// would end the worker saving it.
const SAVE_WAIT: Duration = Duration::from_millis(1800);
/// How long the shutter waits for app_server's answer that the window
/// has been seen all through the countdown: it answers at once, so no
/// answer by then means it can't (it restarted, or the window went).
const CHECK_WAIT: Duration = Duration::from_secs(1);

/// Something is under way that an upgrade would cut: a request another
/// program made, a video starting or recording, or a capture being taken
/// or saved. An upgrade of Camera waits while it is
/// (`olo_kit::upgrade_waits_while`).
pub static BUSY: AtomicBool = AtomicBool::new(false);
/// The command line's answer has been printed: once, whatever comes after.
static ANSWERED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Photo,
    Video,
}

/// What Camera remembers: in its store, and across an upgrade.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    pub camera: Option<String>,
    pub mode: Mode,
    pub timer: u32,
    /// The cameras whose preview isn't mirrored.
    pub unmirrored: BTreeSet<String>,
    /// A command line's capture carried over an upgrade or a reconnect,
    /// so it runs once (never in the store).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Kept>,
}

/// Where a command line's capture had got to when the program
/// re-executed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Kept {
    /// Nothing was captured yet: it starts again, countdown and all.
    Again,
    /// It ended: its answer, which the program that comes back prints.
    Answered(serde_json::Value),
    /// Its answer was printed already: the program that comes back ends,
    /// with the same status.
    Ended { failed: bool },
}

/// A capture asked for on the command line (`--photo`, `--video`).
#[derive(Debug, Clone)]
pub struct Asked {
    pub mode: Mode,
    pub timer: u32,
    pub seconds: u32,
    pub to: Option<PathBuf>,
    /// The camera `--camera` named; else the one chosen in Camera.
    pub camera: Option<String>,
}

/// A photo or video another program asked for: on the command line, or
/// by a menu command through the commands socket (an agent's).
struct Outside {
    mode: Mode,
    /// Its countdown: at least [`LEAST_COUNT`].
    count: u32,
    /// The command line's, which the program answers and then ends.
    cli: bool,
    step: Step,
    /// For the time it may wait ([`GIVE_UP`]), and for what the workers
    /// and app_server send back about it.
    number: u64,
    /// A video's sound: the microphone the person agreed to, when they
    /// were asked.
    sound: Microphone,
    /// What hid the window last, while app_server is asked whether the
    /// person sees it.
    unseen: Option<Refused>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// For the window to be in sight and the camera to open.
    Waiting,
    /// For the settings and the screen's power state, read afresh.
    Reading,
    /// For the person's OK (Confirm on Screen).
    Confirming,
    /// For app_server to say the person sees the countdown's first
    /// number and Cancel, on a screen of the computer's: the number is
    /// held until they do.
    Seeing,
    Counting,
    /// The count is over: for app_server's word that the window was seen
    /// all through it, and is now.
    Checking,
    /// The shutter has gone: a photo being saved, or a video recording.
    Captured,
}

/// Why a request another program made was refused, in the words the
/// command line answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    NoDisplay,
    ScreenOff,
    OutOfSight,
    Cancelled,
    Declined,
    Closed,
    NoCamera,
    NoSettings,
    NoPower,
    /// app_server didn't say the window is seen, or couldn't.
    NoSight,
    /// The confirmation couldn't be shown.
    NoConfirmation,
    /// What app_server said hides the window.
    Hidden(Hidden),
    /// Seen only on a headless app_server's virtual screen.
    NotLocal,
    /// The program re-executed without what it saved of the request.
    Restarted,
}

impl Refused {
    fn said(self) -> &'static str {
        match self {
            Refused::NoDisplay => "No display shows Camera's window, so nobody would see the camera come on or the countdown.",
            Refused::ScreenOff => "The screen is locked or asleep, so nobody would see the countdown.",
            Refused::OutOfSight => "Camera's window is out of sight, so nobody would see the countdown.",
            Refused::Cancelled => "The countdown was cancelled in Camera's window.",
            Refused::Declined => "The capture wasn't confirmed in Camera's window.",
            Refused::Closed => "Camera's window was closed before the capture.",
            Refused::NoCamera => "The camera didn't start within 15 seconds.",
            Refused::NoSettings => "Camera couldn't read Olo's settings, so it can't tell whether the person wants to confirm the capture first.",
            Refused::NoPower => "Camera couldn't read whether the screen is on, so it can't tell that anybody would see the countdown.",
            Refused::NoSight => "The desktop didn't say that Camera's window is in view, so Camera can't tell that anybody would see the countdown.",
            Refused::NoConfirmation => "Camera couldn't show its confirmation, so the person couldn't agree to the capture.",
            Refused::NotLocal => "Camera's window is only on a virtual screen (an agent's or a test's), so nobody at the computer would see the countdown.",
            Refused::Restarted => "Camera restarted and couldn't read what it had saved of the request, so the capture wasn't taken.",
            Refused::Hidden(hidden) => match hidden {
                Hidden::NoWindow => "The desktop doesn't show Camera's window, so nobody would see the countdown.",
                Hidden::NotDrawn => "Camera's window wasn't drawn in time, so nobody would see the countdown.",
                Hidden::Minimized => "Camera's window was minimized, so nobody would see the countdown.",
                Hidden::Rolled => "Camera's window was rolled up to its tab, so nobody would see the countdown.",
                Hidden::Away => "Camera's window is on a workspace no display shows, so nobody would see the countdown.",
                Hidden::BehindTab => "Another tab is in front of Camera's window, so nobody would see the countdown.",
                Hidden::Covered => "Another window or a panel covers Camera's window, so the person might not see the countdown or its Cancel button.",
                Hidden::Overlay => "The overview, Twitcher or keyboard hints cover the windows, so nobody would see the countdown.",
                Hidden::OffScreen => "Part of Camera's window is off the screen, so the person might not see the countdown or its Cancel button.",
                Hidden::ScreenOff => "The display showing Camera's window is off, so nobody would see the countdown.",
                Hidden::ScreenSaver => "The screen saver is showing, so nobody would see the countdown.",
                Hidden::Locked => "The screen is locked, so nobody would see the countdown.",
                Hidden::Disconnected => "The display showing Camera's window was disconnected.",
                Hidden::Moved => "Camera's window moved to another display during the countdown, so Camera can't tell that the person saw all of it.",
            },
        }
    }

    /// The person was in front of the computer and the window out of
    /// their sight: the window says so once they're back.
    fn out_of_sight(self) -> bool {
        matches!(self, Refused::OutOfSight | Refused::ScreenOff | Refused::Hidden(_))
    }
}

/// What a worker makes, which the window can wait for too: the program
/// ending or re-executing would end the worker with its file half
/// written.
struct Pending<T>(Arc<(Mutex<Option<T>>, Condvar)>);

impl<T> Clone for Pending<T> {
    fn clone(&self) -> Self {
        Pending(self.0.clone())
    }
}

impl<T> Pending<T> {
    fn new() -> Self {
        Pending(Arc::new((Mutex::new(None), Condvar::new())))
    }

    fn put(&self, made: T) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
        self.0.1.notify_all();
    }

    /// What it made, taken, waited for at most `most`.
    fn take(&self, most: Duration) -> Option<T> {
        let made = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        let (mut made, _) = self.0.1.wait_timeout_while(made, most, |m| m.is_none()).unwrap_or_else(|e| e.into_inner());
        made.take()
    }
}

/// A recording started on a worker, or why it couldn't be.
type Started = Result<(Recording, crate::record::Feed), String>;

/// The microphone a video would record from, for the confirmation: what
/// it records, the name people see, and whether voice processing is on
/// (the video has the microphone's own sound all the same).
#[derive(Clone)]
pub struct MicChoice {
    microphone: Microphone,
    shown: String,
    processed: bool,
}

impl<T: Clone> Pending<T> {
    /// What it made, waited for at most `most`.
    fn wait(&self, most: Duration) -> Option<T> {
        let made = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        let (made, _) = self.0.1.wait_timeout_while(made, most, |m| m.is_none()).unwrap_or_else(|e| e.into_inner());
        made.clone()
    }
}

/// A photo saved: its file, the middle square its thumbnail is made from,
/// and whether it is flipped left to right.
#[derive(Clone)]
pub struct Taken {
    path: PathBuf,
    square: Option<Frame>,
    mirrored: bool,
}

/// The last capture, as the bar's thumbnail shows it.
struct Last {
    /// Its file; none while a video records (it is named once finished).
    path: Option<PathBuf>,
    /// Its middle square, small: what the thumbnail is made from at each
    /// scale.
    square: Option<Frame>,
    /// The thumbnail, and its side in device pixels.
    thumb: Option<(u32, Arc<RenderImage>)>,
}

/// The stream: its number, what it shares with its thread, the camera
/// asked for and, once open, the one it is and its size.
struct Streaming {
    number: u64,
    shared: Arc<Shared>,
    asked: Option<String>,
    opened: Option<(Info, (u32, u32))>,
}

/// A recording being started on a worker.
struct Starting {
    /// The recording's number, and the stream's it records.
    number: u64,
    stream: u64,
    /// What the worker made.
    made: Pending<Started>,
    /// Set when the start is given up: the worker opens no microphone
    /// after it, and lets go of what it made.
    cancelled: CaptureStart,
    /// The sound lost before the recording was under way: why.
    lost: Option<String>,
}

#[derive(Clone)]
pub enum Msg {
    Stream(u64, Event),
    /// A camera was connected or removed.
    Changed,
    Listed(Vec<Info>),
    Shutter,
    /// A second of the countdown `n` has gone by.
    Count(u64),
    /// A second of recording `n` has gone by.
    Clock(u64),
    /// A command-line video's seconds are up.
    Enough(u64),
    FlashOff,
    PhotoSaved(Result<Taken, String>),
    VideoSaved(Result<VideoSaved, String>),
    Choose(String),
    /// Another camera, while the one in use is disconnected: used, not
    /// remembered as chosen.
    Use(String),
    Mode(Mode),
    Timer(u32),
    TryAgain,
    OpenLast,
    Settings(CameraSettings),
    /// The screen is locked, asleep or showing the screen saver, or not.
    ScreenOff(bool),
    /// Request `n` of another program's has waited [`GIVE_UP`].
    GiveUp(u64),
    /// The settings and whether the screen is off, read afresh for
    /// request `n` (None where a read failed).
    Read(u64, Option<CameraSettings>, Option<bool>),
    /// What app_server says of whether the person sees the window, for
    /// request `n`.
    Sight(u64, SightEvent),
    /// app_server hasn't answered the shutter's check for request `n`.
    Unchecked(u64),
    /// The microphone a video for request `n` would record from, for
    /// the confirmation.
    Microphone(u64, Option<MicChoice>),
    /// Recording `n` started on its worker, or couldn't.
    Started(u64),
    /// Recording `n`'s first frame, for its thumbnail.
    Thumb(u64, Frame),
    /// The person's answer to the confirmation of request `n`.
    Confirmed(u64, bool),
    /// The sound stopped reaching recording `n`: why.
    SoundTrouble(u64, String),
    /// A command line's capture that ended before the program
    /// re-executed, or that it can't go on with: its answer, printed now
    /// (null when it was printed before).
    Replay(serde_json::Value),
}

pub struct Camera {
    source: Source,
    /// Where what's remembered is kept (none in tests that don't).
    store: Option<PathBuf>,
    cameras: Vec<Info>,
    /// The cameras have been listed once: until then nothing opens.
    listed: bool,
    /// The camera the person chose (by key), remembered while it's away.
    chosen: Option<String>,
    stream: Option<Streaming>,
    /// The preview's room in device pixels, as last drawn.
    room: Arc<std::sync::atomic::AtomicU64>,
    numbers: u64,
    problem: Option<Error>,
    frame: Option<Arc<RenderImage>>,
    mode: Mode,
    timer: u32,
    unmirrored: BTreeSet<String>,
    settings: CameraSettings,
    /// Counting down: its number and the seconds left.
    countdown: Option<(u64, u32)>,
    flash: bool,
    recording: Option<Recording>,
    starting: Option<Starting>,
    /// The recording's number, for its clock and its sound.
    recorded: u64,
    /// The recording's sound didn't start, or stopped: why.
    no_sound: Option<String>,
    /// The camera the last capture was taken with, for its answer: the
    /// camera may have stopped since.
    captured: Option<Info>,
    /// A video being finished on a worker.
    saving: Option<Pending<Result<VideoSaved, String>>>,
    /// A photo, from the shutter until it is saved: the camera's next
    /// frame, then the file written on a worker.
    photo_saving: Option<Pending<Result<Taken, String>>>,
    /// Closing, or quitting, once what is being saved is saved.
    closing: bool,
    quitting: bool,
    last: Option<Last>,
    /// Said once over the preview: a video saved when its camera went.
    note: Option<String>,
    shown: bool,
    /// The screen is locked, asleep or showing the screen saver.
    screen_off: bool,
    asked: Option<Asked>,
    outside: Option<Outside>,
    /// The confirmation over the window, while it's open.
    confirming: Option<LocalWindow<Alert>>,
    /// app_server telling whether the person sees the window, from the
    /// person's OK (or the request, when they aren't asked) to the shutter.
    sight: Option<SightWatch>,
}

impl Camera {
    pub fn new(source: Source, store: Option<PathBuf>, asked: Option<Asked>, cx: &mut Cx<Self>) -> Camera {
        let restored: Option<Saved> = olo_kit::restored_state().and_then(|s| serde_json::from_str(&s).ok());
        let kept = restored.as_ref().and_then(|s| s.request.clone());
        let mut saved: Saved = restored.or_else(|| store.as_deref().and_then(olo_kit::store::load)).unwrap_or_default();
        // (A capture of the command line's keeps nothing. It uses the
        // camera chosen in Camera unless it names one, and the preview is
        // mirrored or not as the person set that camera.)
        if let Some(a) = &asked {
            let stored = olo_kit::store::load::<Saved>(&crate::store_path()).unwrap_or_default();
            saved.unmirrored = stored.unmirrored;
            saved.camera = a.camera.clone().or(stored.camera);
        }
        let to = cx.messenger();
        if let Err(e) = source.watch(move || to.send(Msg::Changed)) {
            eprintln!("olo-camera: cameras connected later won't be seen: {e}");
        }
        // (Asked now, not left to the watch, so a request another program
        // makes is confirmed from its start when the person wants that.)
        let settings = olo_kit::settings::current().map(|s| s.camera).unwrap_or_default();
        let to = cx.messenger();
        olo_kit::settings::watch(move |s| {
            to.send(Msg::Settings(s.camera));
        });
        let to = cx.messenger();
        olo_kit::settings::watch_power(move |p| {
            to.send(Msg::ScreenOff(p.locked || p.display_asleep || p.screen_saver));
        });
        // (Re-executed with nothing saved of the request, or nothing
        // readable: refused, not begun again without the person.)
        let restarted = olo_kit::restore::restarted();
        let replay = match kept {
            Some(Kept::Answered(said)) => Some(said),
            Some(Kept::Ended { failed }) => {
                ANSWERED.store(true, Ordering::SeqCst);
                crate::FAILED.store(failed, Ordering::Relaxed);
                Some(serde_json::Value::Null)
            }
            None if restarted && asked.is_some() => Some(serde_json::json!({ "error": Refused::Restarted.said() })),
            Some(Kept::Again) | None => None,
        };
        let outside = asked.as_ref().filter(|_| replay.is_none()).map(|a| Outside {
            mode: a.mode,
            count: a.timer.max(LEAST_COUNT),
            cli: true,
            step: Step::Waiting,
            number: 1,
            sound: Microphone::Default,
            unseen: None,
        });
        let mut camera = Camera {
            source,
            store,
            cameras: Vec::new(),
            listed: false,
            chosen: saved.camera,
            stream: None,
            room: Arc::default(),
            numbers: 1,
            problem: None,
            frame: None,
            mode: asked.as_ref().map_or(saved.mode, |a| a.mode),
            timer: if TIMERS.contains(&saved.timer) { saved.timer } else { 0 },
            unmirrored: saved.unmirrored,
            settings,
            countdown: None,
            flash: false,
            recording: None,
            recorded: 0,
            no_sound: None,
            captured: None,
            saving: None,
            photo_saving: None,
            closing: false,
            quitting: false,
            last: None,
            note: None,
            shown: true,
            screen_off: false,
            asked,
            outside,
            confirming: None,
            sight: None,
            starting: None,
        };
        if let Some(said) = replay {
            // (Answered before: said again, the camera left off.)
            cx.messenger().send(Msg::Replay(said));
            return camera;
        }
        if camera.outside.is_some() {
            cx.after(GIVE_UP, Msg::GiveUp(1));
        }
        camera.list(cx);
        camera.mark_busy();
        camera
    }

    fn saved(&self) -> Saved {
        Saved { camera: self.chosen.clone(), mode: self.mode, timer: self.timer, unmirrored: self.unmirrored.clone(), request: None }
    }

    fn remember(&self) {
        if let Some(path) = &self.store {
            olo_kit::store::save(path.clone(), &self.saved());
        }
    }

    fn mark_busy(&self) {
        let busy = self.outside.is_some() || self.recording.is_some() || self.saving_any();
        BUSY.store(busy, Ordering::Relaxed);
    }

    /// The cameras listed again, on a worker.
    fn list(&mut self, cx: &mut Cx<Self>) {
        let source = self.source.clone();
        cx.work(move || source.cameras(), Msg::Listed);
    }

    /// The camera streaming, or being opened (or the one that was, while
    /// it is disconnected).
    fn current(&self) -> Option<&str> {
        let s = self.stream.as_ref()?;
        s.opened.as_ref().map(|(i, _)| i.key.as_str()).or(s.asked.as_deref())
    }

    fn opened(&self) -> Option<&(Info, (u32, u32))> {
        self.stream.as_ref()?.opened.as_ref()
    }

    /// The camera `id` names, as `olo-camera` finds one: by its key, else
    /// its node, else its name.
    fn find(&self, id: &str) -> Option<&Info> {
        let by = |is: fn(&Info, &str) -> bool| self.cameras.iter().find(|c| is(c, id));
        by(|c, id| c.key == id).or_else(|| by(|c, id| c.id == id)).or_else(|| by(|c, id| c.name == id))
    }

    fn listed_key(&self, key: &str) -> bool {
        self.cameras.iter().any(|c| c.key == key)
    }

    /// Which camera should stream: the one chosen while it's connected;
    /// else the one streaming, while it is; else none named, for
    /// `olo-camera` to choose (a plugged-in camera before the computer's
    /// own).
    fn wanted(&self) -> Option<String> {
        let chosen = self.chosen.as_deref().and_then(|k| self.find(k)).map(|c| c.key.clone());
        chosen.or_else(|| self.current().filter(|k| self.listed_key(k)).map(str::to_owned))
    }

    /// Streams what [`Self::wanted`] says, if that isn't streaming already
    /// (or failed). Nothing changes while a video records, a capture is
    /// taken or saved, a countdown runs (a camera that comes back waits
    /// for it) or the window is out of sight. When the camera in use was
    /// disconnected, another opens only once the person says so (or
    /// chooses it), unless the chosen camera or the one that went comes
    /// back.
    fn follow(&mut self, cx: &mut Cx<Self>) {
        let counting = self.countdown.is_some() || self.under_way();
        if self.recording.is_some() || self.saving_any() || counting || !self.shown || !self.listed {
            return;
        }
        // (A camera chosen by its node or name is kept by its key.)
        if let Some(key) = self.chosen.as_deref().and_then(|k| self.find(k)).map(|c| c.key.clone()) {
            self.chosen = Some(key);
        } else if self.asked.is_some()
            && let Some(id) = self.chosen.clone()
        {
            // (A capture asked of one camera isn't taken with another.)
            let named = self.asked.as_ref().is_some_and(|a| a.camera.is_some());
            let said = if named {
                Error::NotFound(format!("{id}: no camera has that key, node or name")).to_string()
            } else {
                format!("The camera chosen in Camera ({id}) isn't connected. Connect it, or name another with --camera.")
            };
            return self.end_request(said, cx);
        }
        let wanted = self.wanted();
        if matches!(self.problem, Some(Error::Gone { .. })) {
            if let Some(key) = wanted {
                self.open(Some(key), cx);
            }
            return;
        }
        if self.stream.is_none() || self.problem.is_some() || wanted.as_deref().is_some_and(|w| Some(w) != self.current()) {
            self.open(wanted, cx);
        }
    }

    /// Opens camera `key` (the first that opens, with none), ending the
    /// stream before.
    fn open(&mut self, key: Option<String>, cx: &mut Cx<Self>) {
        self.end_stream();
        self.numbers += 1;
        let number = self.numbers;
        let shared = Arc::new(Shared::new(self.room.clone()));
        shared.mirrored.store(key.as_deref().is_none_or(|k| !self.unmirrored.contains(k)), Ordering::Relaxed);
        shared.hidden.store(!self.shown, Ordering::Relaxed);
        self.problem = None;
        self.frame = None;
        self.countdown = None;
        let to = cx.messenger();
        stream::start(self.source.clone(), key.clone(), shared.clone(), move |e| {
            to.send(Msg::Stream(number, e));
        });
        self.stream = Some(Streaming { number, shared, asked: key, opened: None });
        cx.invalidate();
    }

    fn end_stream(&mut self) {
        if let Some(s) = self.stream.take() {
            s.shared.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Whether the preview is mirrored.
    fn mirrored(&self) -> bool {
        self.current().is_none_or(|k| !self.unmirrored.contains(k))
    }

    /// Whether a capture is saved mirrored: as the preview shows it, when
    /// the person asked for that in Preferences.
    fn saves_mirrored(&self) -> bool {
        self.settings.saves_as_previewed() && self.mirrored()
    }

    /// A countdown is running, or a request another program made hasn't
    /// reached the shutter yet: the shutter cancels it.
    fn pending(&self) -> bool {
        self.countdown.is_some() || self.outside.as_ref().is_some_and(|o| o.step != Step::Captured)
    }

    /// A request another program made is past waiting for the window and
    /// the camera, and hasn't reached the shutter.
    fn under_way(&self) -> bool {
        self.outside.as_ref().is_some_and(|o| matches!(o.step, Step::Reading | Step::Confirming | Step::Seeing | Step::Counting | Step::Checking))
    }

    fn stream_event(&mut self, number: u64, event: Event, cx: &mut Cx<Self>) {
        let Some(s) = self.stream.as_mut().filter(|s| s.number == number) else { return };
        match event {
            Event::Opened(info, size) => {
                s.shared.mirrored.store(!self.unmirrored.contains(&info.key), Ordering::Relaxed);
                s.opened = Some((info, size));
                self.advance(cx);
            }
            Event::Frame => {
                let img = {
                    let mut l = s.shared.latest.lock().unwrap_or_else(|e| e.into_inner());
                    l.1 = false;
                    l.0.take()
                };
                if let Some(img) = img {
                    self.frame = Some(Arc::new(RenderImage::new([image::Frame::new(img)])));
                }
            }
            Event::Failed(e) => {
                let gone = matches!(e, Error::Gone { .. });
                let recorded = self.recording.is_some();
                if gone && recorded {
                    self.note = Some(tr!("{} was disconnected. The video was saved up to then.", camera_name(&e)).to_string());
                }
                self.stop_recording(cx);
                self.frame = None;
                self.countdown = None;
                // (Kept, its thread ended, as the camera in use: the one the
                // Camera menu shows, and the one that may come back.)
                if let Some(s) = &mut self.stream {
                    let key = s.opened.take().map(|(i, _)| i.key).or(s.asked.take());
                    s.asked = key;
                }
                let why = e.to_string();
                self.problem = Some(e);
                if self.asked.is_some() {
                    // (A capture under way, a video cut short among them,
                    // answers once it is saved or given up, so the answer
                    // says what was saved.)
                    if !self.saving_any() {
                        self.end_request(why, cx);
                    }
                    return;
                }
                // (A request of an agent's ends with its camera.)
                if self.pending() {
                    self.end_request(why, cx);
                }
                if gone {
                    // (What's left, for the person to choose from.)
                    self.list(cx);
                }
            }
        }
    }

    /// Moves a request another program made on, as far as it can go now:
    /// once the window is in sight and the camera open, to reading the
    /// settings and the screen's state.
    fn advance(&mut self, cx: &mut Cx<Self>) {
        if self.outside.as_ref().is_none_or(|o| o.step != Step::Waiting) {
            return;
        }
        match self.unseen() {
            // (Brought forward when asked: it may come into sight yet.)
            Some(Refused::OutOfSight) => return,
            Some(why) => return self.refuse(why, cx),
            None => {}
        }
        if self.opened().is_none() {
            return;
        }
        // (Read now, not taken from the watches: whether to ask the person
        // and whether the screen is on, as app_server says this moment.)
        let Some(o) = &mut self.outside else { return };
        o.step = Step::Reading;
        let n = o.number;
        cx.work(
            || {
                let settings = olo_kit::settings::current().map(|s| s.camera);
                let off = olo_kit::settings::power_now().map(|p| p.locked || p.display_asleep || p.screen_saver);
                (settings, off)
            },
            move |(settings, off)| Msg::Read(n, settings, off),
        );
    }

    /// The settings and the screen's state, read for request `n`: refused
    /// if either couldn't be read or the screen is off; else to the
    /// person's OK, or straight to app_server's word that the person sees
    /// the window.
    fn read(&mut self, n: u64, settings: Option<CameraSettings>, off: Option<bool>, cx: &mut Cx<Self>) {
        if self.outside.as_ref().is_none_or(|o| o.number != n || o.step != Step::Reading) {
            return;
        }
        let Some(settings) = settings else { return self.refuse(Refused::NoSettings, cx) };
        let Some(off) = off else { return self.refuse(Refused::NoPower, cx) };
        self.settings = settings;
        if off {
            return self.refuse(Refused::ScreenOff, cx);
        }
        if !self.settings.confirms() {
            return self.await_sight(cx);
        }
        let Some(o) = &mut self.outside else { return };
        o.step = Step::Confirming;
        if o.mode == Mode::Video {
            // (The microphone, from the sound server, first.)
            let stand_in = self.source != Source::Real;
            cx.work(move || default_microphone(stand_in), move |m| Msg::Microphone(n, m));
        } else {
            self.open_confirmation(None, cx);
        }
    }

    /// Shows the countdown's first number and Cancel, held there, and
    /// asks app_server to say when the person sees them: the count starts
    /// once they do ([`Self::sighted`]).
    fn await_sight(&mut self, cx: &mut Cx<Self>) {
        // (A number of its own, so the request's first wait can't end this one.)
        self.numbers += 1;
        let n = self.numbers;
        let Some(o) = &mut self.outside else { return };
        o.step = Step::Seeing;
        o.unseen = None;
        o.number = n;
        self.countdown = Some((n, o.count));
        let to = cx.messenger();
        let watch = cx.watch_sight(move |e| {
            to.send(Msg::Sight(n, e));
        });
        // (The frame that first shows the number and Cancel is the one
        // app_server must see presented.)
        cx.mark_sight(&watch);
        self.sight = Some(watch);
        cx.after(GIVE_UP, Msg::GiveUp(n));
        cx.invalidate();
    }

    /// What app_server says for request `n`: once the person sees the
    /// number and Cancel, the count; from then until the shutter, the
    /// window hidden even for a frame, or its display off, ends the
    /// request, with why.
    fn sighted(&mut self, n: u64, event: SightEvent, cx: &mut Cx<Self>) {
        let Some(step) = self.outside.as_ref().filter(|o| o.number == n).map(|o| o.step) else { return };
        match (step, event) {
            // (The computer's camera, only where the person is: a stand-in
            // counts on an agent's screen too.)
            (Step::Seeing, SightEvent::Shown { local: false, .. }) if self.source == Source::Real => self.refuse(Refused::NotLocal, cx),
            (Step::Seeing, SightEvent::Shown { .. }) => self.start_count(cx),
            (Step::Seeing, SightEvent::Hidden(why)) => {
                if let Some(o) = &mut self.outside {
                    o.unseen = Some(Refused::Hidden(why));
                }
            }
            (Step::Counting | Step::Checking, SightEvent::Lost(why)) => self.refuse(Refused::Hidden(why), cx),
            (Step::Checking, SightEvent::Checked { serial, seen }) if serial == n as u32 => match seen {
                Ok(()) => {
                    self.countdown = None;
                    self.capture(cx);
                }
                Err(why) => self.refuse(Refused::Hidden(why), cx),
            },
            (Step::Seeing | Step::Counting | Step::Checking, SightEvent::Ended(_)) => self.refuse(Refused::NoSight, cx),
            _ => {}
        }
    }

    /// The count is over: app_server is asked whether the window was seen
    /// all through it and is now, and the shutter goes only if it says
    /// so. The last number stays up meanwhile.
    fn check_sight(&mut self, cx: &mut Cx<Self>) {
        let Some(o) = self.outside.as_mut().filter(|o| o.step == Step::Counting) else { return };
        o.step = Step::Checking;
        let n = o.number;
        let Some(watch) = &self.sight else { return self.refuse(Refused::NoSight, cx) };
        cx.check_sight(watch, n as u32);
        cx.after(CHECK_WAIT, Msg::Unchecked(n));
    }

    /// Why nobody would see the countdown now, if so.
    fn unseen(&self) -> Option<Refused> {
        if self.source == Source::Real && !crate::has_display() {
            Some(Refused::NoDisplay)
        } else if self.screen_off {
            Some(Refused::ScreenOff)
        } else if !self.shown {
            Some(Refused::OutOfSight)
        } else {
            None
        }
    }

    /// Where a capture goes: the file asked for, else the folder, the
    /// home folder as "~".
    fn save_place(&self, mode: Mode) -> String {
        let place = match self.asked.as_ref().and_then(|a| a.to.clone()) {
            Some(to) => to,
            None => match mode {
                Mode::Photo => user_folder("PICTURES", "Pictures"),
                Mode::Video => user_folder("VIDEOS", "Videos"),
            },
        };
        let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| !h.as_os_str().is_empty());
        match home.as_deref().and_then(|h| place.strip_prefix(h).ok()) {
            Some(inside) => Path::new("~").join(inside).display().to_string(),
            None => place.display().to_string(),
        }
    }

    /// Asks the person, over the window, to let the request go ahead:
    /// what it is, with which camera (and microphone), and where the file
    /// goes.
    fn open_confirmation(&mut self, microphone: Option<MicChoice>, cx: &mut Cx<Self>) {
        let Some(mode) = self.outside.as_ref().filter(|o| o.step == Step::Confirming && self.confirming.is_none()).map(|o| o.mode) else { return };
        let camera = self.opened().map(|(i, _)| words::of_text(&i.name).to_string()).unwrap_or_default();
        let place = self.save_place(mode);
        // (The video records from the microphone named here, whichever is
        // the default by then; with none here, it has no sound.)
        if let Some(o) = &mut self.outside {
            o.sound = microphone.as_ref().map_or_else(|| Microphone::Off("there was no microphone".into()), |m| m.microphone.clone());
        }
        let message = match (mode, microphone) {
            (Mode::Photo, _) => tr!("Another program asked Camera for a photo with {}. It will be saved to {}.", camera, place).to_string(),
            (Mode::Video, Some(m)) if m.processed => {
                tr!("Another program asked Camera for a video with {} and {}. The microphone is recorded without voice processing. It will be saved to {}.", camera, m.shown, place).to_string()
            }
            (Mode::Video, Some(m)) => tr!("Another program asked Camera for a video with {} and {}. It will be saved to {}.", camera, m.shown, place).to_string(),
            (Mode::Video, None) => tr!("Another program asked Camera for a video with {}, without sound. It will be saved to {}.", camera, place).to_string(),
        };
        let n = self.outside.as_ref().map_or(0, |o| o.number);
        let answered = cx.msg_with(move |choice: &Option<usize>| Msg::Confirmed(n, *choice == Some(1)));
        self.confirming = open_alert(cx, "Camera", "camera", &message, &["Cancel", "OK"], answered);
        if self.confirming.is_none() {
            self.refuse(Refused::NoConfirmation, cx);
        }
    }

    /// The held number counts down from now.
    fn start_count(&mut self, cx: &mut Cx<Self>) {
        let Some(o) = &mut self.outside else { return };
        o.step = Step::Counting;
        match self.countdown {
            Some((now, _)) => cx.after(Duration::from_secs(1), Msg::Count(now)),
            None => self.check_sight(cx),
        }
    }

    /// A request another program made, refused: the command line's
    /// answered with why, an agent's left (its command already answered).
    fn refuse(&mut self, why: Refused, cx: &mut Cx<Self>) {
        let Some(mode) = self.outside.as_ref().map(|o| o.mode) else { return };
        eprintln!("olo-camera: another program's capture refused: {}", why.said());
        if why.out_of_sight() {
            self.note = Some(
                match mode {
                    Mode::Photo => tr!("Another program’s photo was cancelled because Camera’s window was out of sight."),
                    Mode::Video => tr!("Another program’s video was cancelled because Camera’s window was out of sight."),
                }
                .to_string(),
            );
        }
        self.end_request(why.said().to_owned(), cx);
    }

    /// Ends a request another program made, unanswered; a command line's
    /// prints why, and the program ends.
    fn end_request(&mut self, why: String, cx: &mut Cx<Self>) {
        self.outside = None;
        self.countdown = None;
        self.sight = None;
        if let Some(alert) = self.confirming.take() {
            alert.close(cx);
        }
        if self.asked.is_some() {
            print_answer(serde_json::json!({ "error": why }));
        }
        cx.invalidate();
    }

    /// The person's Cancel: the countdown, or the request it is for.
    fn cancel(&mut self, cx: &mut Cx<Self>) {
        self.countdown = None;
        if self.outside.is_some() {
            self.refuse(Refused::Cancelled, cx);
        }
        cx.invalidate();
    }

    /// A photo or video asked for by a menu command through the commands
    /// socket (an agent's, the command palette's), as the command line's
    /// is: the window brought forward, confirmed first when the person
    /// asked for that, and counted down from at least [`LEAST_COUNT`].
    /// Whether it was taken on.
    fn ask_from_outside(&mut self, mode: Mode, cx: &mut Cx<Self>) -> bool {
        // (Not while a capture is being taken or saved: its menu commands
        // are off until it is.)
        if self.recording.is_some() || self.pending() || self.asked.is_some() || self.saving_any() {
            return false;
        }
        if let Some(why) = self.unseen().filter(|w| *w != Refused::OutOfSight) {
            eprintln!("olo-camera: an agent's request refused: {}", why.said());
            return false;
        }
        cx.activate_window();
        self.mode = mode;
        self.remember();
        self.numbers += 1;
        self.outside = Some(Outside { mode, count: self.timer.max(LEAST_COUNT), cli: false, step: Step::Waiting, number: self.numbers, sound: Microphone::Default, unseen: None });
        cx.after(GIVE_UP, Msg::GiveUp(self.numbers));
        self.advance(cx);
        // (Drawn at once: what the request is for, and Cancel.)
        cx.invalidate();
        true
    }

    /// The shutter: a photo, or a recording started or stopped, after the
    /// timer's countdown; while counting, or while another program's
    /// request waits, Cancel.
    fn shutter(&mut self, cx: &mut Cx<Self>) {
        if self.recording.is_some() {
            return self.stop_recording(cx);
        }
        if self.pending() {
            return self.cancel(cx);
        }
        // (Another capture once the last is saved.)
        if self.opened().is_none() || self.saving_any() {
            return;
        }
        self.count_from(self.timer, cx);
    }

    fn count_from(&mut self, seconds: u32, cx: &mut Cx<Self>) {
        if seconds == 0 {
            return self.capture(cx);
        }
        self.numbers += 1;
        self.countdown = Some((self.numbers, seconds));
        cx.after(Duration::from_secs(1), Msg::Count(self.numbers));
        cx.invalidate();
    }

    fn capture(&mut self, cx: &mut Cx<Self>) {
        self.note = None;
        self.sight = None;
        let sound = self.outside.as_ref().map_or(Microphone::Default, |o| o.sound.clone());
        self.captured = self.opened().map(|(i, _)| i.clone());
        if let Some(o) = &mut self.outside {
            o.step = Step::Captured;
            if !o.cli {
                // (An agent's request is done once the shutter has gone.)
                self.outside = None;
            }
        }
        match self.mode {
            Mode::Photo => self.take_photo(cx),
            Mode::Video => self.start_recording(sound, cx),
        }
    }

    /// The shutter for a photo: the camera's next frame, saved on a worker
    /// straight from the camera's thread. From now until it is saved (or
    /// the camera stops before it gives the frame) the photo is under way:
    /// the shutter, another camera, the window going out of sight,
    /// closing or quitting wait for it ([`Self::saving_any`]), and a
    /// restart waits for its file ([`View::save_state`]).
    fn take_photo(&mut self, cx: &mut Cx<Self>) {
        let pending = Pending::new();
        let put = pending.clone();
        let to = self.asked.as_ref().and_then(|a| a.to.clone());
        let mirrored = self.saves_mirrored();
        let tell = cx.messenger();
        let wanted = Wanted::new(move |got: Result<Frame, String>| {
            olo_kit::pool::run(move || {
                let taken = got.and_then(|frame| save_photo(&frame, mirrored, to).map(|path| Taken { path, square: middle_square(&frame, mirrored), mirrored }));
                put.put(taken.clone());
                tell.send(Msg::PhotoSaved(taken));
            })
            .detach();
        });
        self.photo_saving = Some(pending);
        match &self.stream {
            Some(s) => s.shared.want(wanted),
            None => drop(wanted),
        }
        self.flash = true;
        cx.after(Duration::from_millis(120), Msg::FlashOff);
    }

    /// Starts a recording on a worker (the encoder, the file and the
    /// sound server take a moment); [`Self::started`] takes it from there.
    fn start_recording(&mut self, sound: Microphone, cx: &mut Cx<Self>) {
        let Some((_, size)) = self.opened().cloned() else { return };
        let to = self.asked.as_ref().and_then(|a| a.to.clone());
        let mirrored = self.saves_mirrored();
        let stand_in = self.source != Source::Real;
        let Some(stream) = self.stream.as_ref().map(|s| s.number) else { return };
        self.numbers += 1;
        let number = self.numbers;
        let tell = cx.messenger();
        let trouble = move |why: String| {
            tell.send(Msg::SoundTrouble(number, why));
        };
        let made = Pending::new();
        let put = made.clone();
        let cancelled = CaptureStart::default();
        let cancel = cancelled.clone();
        cx.work(
            move || {
                let started = start_video(to, size, sound, mirrored, stand_in, &cancel, trouble);
                // (Given up meanwhile: let go of, so nothing records and the
                // file, never named, goes with it.)
                if cancel.is_cancelled() {
                    if let Ok((recording, feed)) = started {
                        recording.discard(feed);
                    }
                    put.put(Err(CANCELLED.into()));
                } else {
                    put.put(started);
                }
            },
            move |()| Msg::Started(number),
        );
        self.starting = Some(Starting { number, stream, made, cancelled, lost: None });
        cx.invalidate();
    }

    /// The recording being started is given up: closing, quitting or the
    /// program ending won't wait for a video with nothing in it yet.
    fn cancel_start(&self) {
        if let Some(s) = &self.starting {
            s.cancelled.cancel();
        }
    }

    /// Recording `number` started, or couldn't: under way from now, its
    /// first frame its thumbnail. One given up meanwhile (closing,
    /// quitting), or whose stream is no longer the one it was started for
    /// (its camera stopped as it started), is let go of before anything
    /// reaches it, with nothing recorded.
    fn started(&mut self, number: u64, cx: &mut Cx<Self>) {
        let Some(starting) = self.starting.take_if(|s| s.number == number) else { return };
        let Some(started) = starting.made.take(Duration::ZERO) else { return };
        let n = starting.number;
        let streaming = self.stream.as_ref().filter(|s| s.number == starting.stream && s.opened.is_some() && self.problem.is_none());
        // Close may have arrived after the worker handed over the recorder.
        // Keep the window responsive while the encoder and mixer stop.
        if (starting.cancelled.is_cancelled() || streaming.is_none())
            && let Ok((recording, feed)) = started
        {
            let why = if starting.cancelled.is_cancelled() { CANCELLED } else { STOPPED_AS_STARTED };
            let made = starting.made.clone();
            self.starting = Some(starting);
            cx.work(
                move || {
                    recording.discard(feed);
                    made.put(Err(why.to_owned()));
                },
                move |()| Msg::Started(number),
            );
            return;
        }
        let (recording, feed) = match started {
            Ok(r) => r,
            Err(e) => {
                // (Given up by closing or quitting: nothing to say.)
                if e != CANCELLED {
                    eprintln!("olo-camera: the video couldn't be started: {e}");
                }
                if self.asked.is_some() {
                    self.end_request(e, cx);
                } else if e != CANCELLED {
                    self.note = Some(tr!("The video couldn’t be started: {}", reason(&e)).to_string());
                }
                self.after_saving(cx);
                return cx.invalidate();
            }
        };
        let name = self.opened().map(|(i, _)| i.name.clone()).unwrap_or_default();
        if let Some(why) = &recording.silent {
            eprintln!("olo-camera: recording {name} without sound: {why}");
            self.note = Some(tr!("Recording without sound: {}", reason(why)).to_string());
        }
        self.no_sound = recording.silent.clone();
        let Some(s) = &self.stream else { return };
        *s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()) = Some(feed);
        // (The video's first frame becomes its thumbnail.)
        let tell = cx.messenger();
        s.shared.want(Wanted::new(move |got: Result<Frame, String>| {
            if let Ok(frame) = got {
                tell.send(Msg::Thumb(n, frame));
            }
        }));
        self.last = Some(Last { path: None, square: None, thumb: None });
        self.recording = Some(recording);
        self.recorded = n;
        // (The sound lost as the recording started.)
        if let Some(why) = starting.lost {
            self.sound_lost(why);
        }
        if self.closing || self.quitting {
            return self.stop_recording(cx);
        }
        cx.after(Duration::from_secs(1), Msg::Clock(n));
        if let Some(a) = &self.asked {
            cx.after(Duration::from_secs(u64::from(a.seconds.max(1))), Msg::Enough(n));
        }
        cx.invalidate();
    }

    /// Ends the recording, if one is under way: the camera's thread lets go
    /// of its feed, and the file is finished on a worker (the window keeps
    /// answering meanwhile).
    fn stop_recording(&mut self, cx: &mut Cx<Self>) {
        let Some(recording) = self.recording.take() else { return };
        if let Some(s) = &self.stream {
            s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        let pending = Pending::new();
        let put = pending.clone();
        cx.work(
            move || {
                let saved = recording.finish();
                put.put(saved.clone());
                saved
            },
            Msg::VideoSaved,
        );
        self.saving = Some(pending);
        self.no_sound = None;
        if !self.shown {
            // (Kept on for the recording: off now.)
            self.end_stream();
        }
        cx.invalidate();
    }

    /// The recording finished here and now, or the one being finished
    /// waited for: the program is about to end or re-execute (the
    /// encoder's last frames and the file's index take a moment).
    fn finish_now(&mut self) -> Option<Result<VideoSaved, String>> {
        // (One being started has nothing in it yet: given up. Its worker
        // lets go of what it makes, and its file, never named, goes.)
        if self.starting.is_some() {
            self.cancel_start();
            if let Some(start) = self.starting.take()
                && let Some(Ok((recording, feed))) = start.made.take(SAVE_WAIT)
            {
                recording.discard(feed);
            }
            return Some(Err(CANCELLED.into()));
        }
        if let Some(recording) = self.recording.take() {
            if let Some(s) = &self.stream {
                s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            return Some(recording.finish());
        }
        let saved = self.saving.as_ref()?.wait(SAVE_WAIT);
        if saved.is_none() {
            eprintln!("olo-camera: the video wasn't finished in time");
        }
        saved
    }

    /// A capture is being taken or saved (a video starting, a photo from
    /// its shutter on, either being saved): closing or quitting waits for
    /// it, and neither the shutter nor another camera does anything
    /// meanwhile.
    fn saving_any(&self) -> bool {
        self.starting.is_some() || self.saving.is_some() || self.photo_saving.is_some()
    }

    /// (Not while a video records: it is of the camera it started with;
    /// nor while a capture is taken or saved.)
    fn choose(&mut self, key: String, cx: &mut Cx<Self>) {
        if self.recording.is_some() || self.saving_any() {
            return;
        }
        self.chosen = Some(key);
        self.remember();
        self.follow(cx);
        cx.invalidate();
    }

    /// The camera after the one streaming, in the list's order.
    fn next_camera(&self) -> Option<String> {
        let at = self.current().and_then(|k| self.cameras.iter().position(|c| c.key == k)).map_or(0, |i| i + 1);
        self.cameras.get(at % self.cameras.len().max(1)).map(|c| c.key.clone())
    }

    /// A video's answer for the command line.
    fn video_answer(&self, saved: Result<VideoSaved, String>) -> serde_json::Value {
        answer_json(saved.map(|s| (s.path, self.captured.clone(), Some(s.seconds), s.mirrored)))
    }

    fn photo_answer(&self, taken: Result<Taken, String>) -> serde_json::Value {
        answer_json(taken.map(|t| (t.path, self.captured.clone(), None, t.mirrored)))
    }

    fn menus(&self) -> Vec<Menu> {
        let can = self.opened().is_some() && !self.saving_any();
        let recording = self.recording.is_some();
        let pending = self.pending();
        let record_label = if recording { "Stop Recording" } else { "Start Recording" };
        let mut camera = Menu::new("Camera");
        for c in &self.cameras {
            camera = camera.item(words::of_text(&c.name), format!("camera:{}", c.key)).checked(self.current() == Some(c.key.as_str())).enabled(!recording && !pending && !self.saving_any());
        }
        if self.cameras.is_empty() {
            camera = camera.item("No Camera", "no-camera").enabled(false);
        }
        let timer = Menu::new("Timer")
            .item("Off", "timer-0")
            .checked(self.timer == 0)
            .enabled(!pending)
            .item("3 Seconds", "timer-3")
            .checked(self.timer == 3)
            .enabled(!pending)
            .item("10 Seconds", "timer-10")
            .checked(self.timer == 10)
            .enabled(!pending);
        camera = camera
            .item("Next Camera", "next-camera")
            .shift_key("]")
            .enabled(self.cameras.len() > 1 && !recording && !pending)
            .separator()
            .item("Photo", "mode-photo")
            .checked(self.mode == Mode::Photo)
            .enabled(!recording && !pending)
            .item("Video", "mode-video")
            .checked(self.mode == Mode::Video)
            .enabled(!recording && !pending)
            .submenu(timer)
            .separator()
            .item("Mirror Preview", "mirror")
            .checked(self.mirrored())
            .enabled(self.current().is_some() && !recording);
        vec![
            Menu::new("File")
                .app_items(Some("camera"))
                .item("Take Photo", "take-photo")
                .key("t")
                .enabled(can && !recording && !pending)
                .item(record_label, "record")
                .shift_key("r")
                .enabled((can && !pending) || recording)
                .separator()
                .item("Open Pictures Folder", "open-pictures")
                .item("Open Videos Folder", "open-videos")
                .close_quit(),
            Menu::new("Edit").item("Copy", "copy").key("c").enabled(self.last.as_ref().and_then(|l| l.path.as_deref()).is_some_and(is_photo)),
            camera,
        ]
    }

    fn bar(&mut self, cx: &mut Cx<Self>) -> Element {
        let width = f32::from(cx.viewport_size().width);
        let recording = self.recording.is_some();
        let pending = self.pending();
        let can = self.opened().is_some() && !self.saving_any();
        let label = match (self.mode, recording, pending) {
            (_, true, _) => "Stop Recording",
            (_, false, true) => "Cancel",
            (Mode::Photo, false, false) => "Take Photo",
            (Mode::Video, false, false) => "Start Recording",
        };
        // (As wide as its widest words, so nothing beside it moves as they change.)
        let widest = ["Take Photo", "Start Recording", "Stop Recording", "Cancel"].iter().map(|l| button_width(l, false)).fold(0.0, f32::max);
        let shutter = Button::new(label).min_width(widest).default(true).enabled(can || recording || pending).on_click(cx.msg(Msg::Shutter));
        let segments = [Segment::new("Photo"), Segment::new("Video")];
        let mode_width = segmented_width(&segments);
        let modes = SegmentedControl::new("mode", segments, usize::from(self.mode == Mode::Video)).width(mode_width).enabled(!recording && !pending).on_choose(cx.listener(
            |v: &mut Camera, i: &usize, cx| {
                if v.recording.is_none() && !v.pending() {
                    v.message(Msg::Mode(if *i == 1 { Mode::Video } else { Mode::Photo }), cx);
                }
            },
        ));
        // (The thumbnail made again for this scale: one made for another
        // would be drawn too big or too small.)
        let side = ((THUMB - 2.0) * cx.scale_factor()).round() as u32;
        if let Some(last) = &mut self.last
            && last.thumb.as_ref().is_none_or(|t| t.0 != side)
            && let Some(img) = last.square.as_ref().and_then(|sq| stream::fit(sq, (side, side), false))
        {
            last.thumb = Some((side, Arc::new(RenderImage::new([image::Frame::new(img)]))));
        }
        // (Only once there is a capture to show: an empty well says nothing.)
        let shows = self.last.as_ref().is_some_and(|l| l.thumb.is_some());
        let thumb = shows.then(|| {
            div().w(px(THUMB)).h(px(THUMB)).flex_shrink_0().agent("Button", "Open Last Capture").on_click(cx.msg(Msg::OpenLast)).child(
                cx.canvas(move |v: &Camera, g, b| {
                    let p = theme::palette();
                    style::sunken(g, b, &p, false);
                    if let Some((_, thumb)) = v.last.as_ref().and_then(|l| l.thumb.clone()) {
                        let s = g.scale_factor();
                        let inner = Bounds::new(b.origin + point(px(1.0), px(1.0)), size(b.size.width - px(2.0), b.size.height - px(2.0)));
                        // (Made to fill the well; centred, in case a scale change made it bigger.)
                        let isize = thumb.size(0);
                        let (iw, ih) = (isize.width.0 as f32 / s, isize.height.0 as f32 / s);
                        let at = snap(inner.origin + point((inner.size.width - px(iw)) / 2.0, (inner.size.height - px(ih)) / 2.0), s);
                        g.with_content_mask(Some(olo_kit::ContentMask { bounds: inner }), |g| {
                            let _ = g.paint_image(Bounds::new(at, size(px(iw), px(ih))), Default::default(), thumb, 0, false);
                        });
                    }
                })
                .size_full(),
            )
        });
        // Leave room for the thumbnail before the first photo. The
        // translated timer label and choices can be wider than the shutter.
        let sides = width - 2.0 * m::WINDOW_INSET - 3.0 * m::SPACING - widest - 2.0 * DEFAULT_RING - mode_width;
        let names = vec!["Off".into(), "3 Seconds".into(), "10 Seconds".into()];
        let at = TIMERS.iter().position(|t| *t == self.timer).unwrap_or(0);
        let timer = MenuField::new("timer", names, at).label("Timer:").label_shown_open();
        let timer_width = timer.natural_width();
        let timer = (sides >= THUMB + timer_width).then(|| {
            timer.width(timer_width).enabled(!pending).on_change(cx.listener(|v: &mut Camera, i: &usize, cx| v.message(Msg::Timer(TIMERS[(*i).min(2)]), cx)))
        });
        let picker_fits = width >= NO_CAMERA_FIELD && sides >= THUMB + m::SPACING + m::BUTTON_MIN_WIDTH + timer_width;
        let cameras = (picker_fits && self.cameras.len() > 1).then(|| {
            let names: Vec<olo_kit::SharedString> = self.cameras.iter().map(|c| words::of_text(&c.name)).collect();
            let at = self.current().and_then(|k| self.cameras.iter().position(|c| c.key == k)).unwrap_or(0);
            MenuField::new("camera", names, at).name("Camera").enabled(!recording && !pending).on_change(cx.listener(|v: &mut Camera, i: &usize, cx| {
                if let Some(key) = v.cameras.get(*i).map(|c| c.key.clone()) {
                    v.message(Msg::Choose(key), cx);
                }
            }))
        });
        let side = || div().flex_1().flex().items_center().gap(px(m::SPACING));
        let cameras = cameras.map(|c| div().min_w_0().flex_shrink().child(c));
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(m::SPACING))
            .px(px(m::WINDOW_INSET))
            .py(px(m::SPACING))
            // (As tall as the thumbnail before there is one.)
            .child(side().min_w_0().min_h(px(THUMB)).children(thumb).children(cameras))
            .child(div().flex().flex_shrink_0().items_center().gap(px(m::SPACING)).child(shutter).child(modes))
            .child(side().min_w(px(if timer.is_some() { timer_width } else { 0.0 })).justify_end().children(timer))
            .into_element()
    }

    fn preview(&mut self, cx: &mut Cx<Self>) -> Element {
        if let Some(problem) = &self.problem {
            // (Disconnected: another camera to go on with, if there is one.)
            let gone = matches!(problem, Error::Gone { .. });
            let other = self.cameras.iter().find(|c| gone && Some(c.key.as_str()) != self.current()).cloned();
            let (text, detail, again) = problem_words(problem, other.is_some());
            let mut state = EmptyState::new(text).icon("camera").detail(detail);
            if let Some(other) = other {
                state = state.action(tr!("Use {}", words::of_text(&other.name)), cx.msg(Msg::Use(other.key)));
            } else if again {
                state = state.action("Try Again", cx.msg(Msg::TryAgain));
            }
            return div().flex_1().min_h_0().child(state).into_element();
        }
        let picture = cx
            .canvas(|v: &Camera, g, b| {
                g.paint_quad(olo_kit::fill(b, hsla(0.0, 0.0, SURROUND, 1.0)));
                let s = g.scale_factor();
                stream::set_room(&v.room, (f32::from(b.size.width) * s).round() as u32, (f32::from(b.size.height) * s).round() as u32);
                let Some(frame) = v.frame.clone() else { return };
                let fsize = frame.size(0);
                let (w, h) = (fsize.width.0 as f32 / s, fsize.height.0 as f32 / s);
                let at = snap(b.origin + point((b.size.width - px(w)) / 2.0, (b.size.height - px(h)) / 2.0), s);
                let shown = Bounds::new(at, size(px(w), px(h)));
                g.with_content_mask(Some(olo_kit::ContentMask { bounds: b }), |g| {
                    let _ = g.paint_image(shown, Default::default(), frame, 0, false);
                });
                let name = match v.opened() {
                    Some((info, (cw, ch))) => format!("Camera: {}, {cw} × {ch}{}", info.name, if v.mirrored() { ", mirrored" } else { "" }),
                    None => "Camera".to_owned(),
                };
                olo_kit::agent::record(g, olo_kit::agent::Node { role: "Image", name: Some(name.into()), bounds: shown, enabled: true, ..Default::default() });
            })
            .key_by(|v: &Camera| style::key((v.frame.as_ref().map(Arc::as_ptr), v.mirrored())))
            .size_full();
        let white = hsla(0.0, 0.0, 1.0, 1.0);
        // (The preview's height: the window less its menu bar and the bar
        // under the preview, which is as tall as the thumbnail.)
        let room = f32::from(cx.viewport_size().height) - m::MENU_BAR_HEIGHT - THUMB - 2.0 * m::SPACING;
        let pill = |text: String| div().px(px(m::SPACING)).py(px(2.0)).rounded(px(4.0)).bg(hsla(0.0, 0.0, 0.0, 0.6)).text_color(white).text_center().child(text);
        let count = self.countdown.map(|(_, n)| {
            // (On a dark disc, so it reads over a light picture too; smaller
            // in a short window, so it fits with room round it.)
            let disc = DISC.min((room - 2.0 * m::SPACING).max(48.0)).round();
            div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(
                div()
                    .w(px(disc))
                    .h(px(disc))
                    .rounded(px(disc / 2.0))
                    .bg(hsla(0.0, 0.0, 0.0, 0.45))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px((disc * 2.0 / 3.0).round()))
                    .font_weight(olo_kit::FontWeight::BOLD)
                    .text_color(white)
                    .agent("Status", format!("{n}"))
                    .child(n.to_string()),
            )
        });
        // (Over the countdown, the top of the preview says what it is for
        // and how to call it off; for another program's request, from the
        // moment it comes.)
        let what = self.pending().then(|| {
            let said = match (self.outside.is_some(), self.mode) {
                (false, Mode::Photo) => tr!("Taking a photo. Press Escape to cancel."),
                (false, Mode::Video) => tr!("Starting a video. Press Escape to cancel."),
                (true, Mode::Photo) => tr!("Another program asked for a photo. Press Escape to cancel."),
                (true, Mode::Video) => tr!("Another program asked for a video. Press Escape to cancel."),
            }
            .to_string();
            div().absolute().top(px(m::SPACING)).left_0().w_full().flex().justify_center().px(px(m::SPACING)).child(pill(said.clone()).max_w(px(420.0)).agent("Status", said))
        });
        let clock = self.recording.as_ref().map(|r| {
            let secs = r.started.elapsed().as_secs();
            let time = format!("{}:{:02}", secs / 60, secs % 60);
            // (A video without sound says so for as long as it records.)
            let silent = self.no_sound.is_some().then(|| {
                let said = tr!("No sound").to_string();
                div().text_color(hsla(0.0, 0.0, 1.0, 0.75)).agent("Status", said.clone()).child(said)
            });
            div().absolute().top(px(m::SPACING)).left_0().w_full().flex().justify_center().child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(m::TIGHT))
                    .px(px(m::SPACING))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(hsla(0.0, 0.0, 0.0, 0.55))
                    .text_color(white)
                    .agent("Status", tr!("Recording {}", time.clone()).to_string())
                    .child(div().w(px(10.0)).h(px(10.0)).rounded(px(5.0)).bg(hsla(0.0, 0.8, 0.5, 1.0)))
                    .child(time)
                    .children(silent),
            )
        });
        // (A countdown's words take the place while one runs.)
        let saving = (self.recording.is_none() && self.saving.is_some() && !self.pending()).then(|| {
            let said = tr!("Saving the video…").to_string();
            div().absolute().top(px(m::SPACING)).left_0().w_full().flex().justify_center().child(pill(said.clone()).agent("Status", said))
        });
        let note = self.note.clone().map(|n| div().absolute().bottom(px(m::SPACING)).left_0().w_full().flex().justify_center().px(px(m::SPACING)).child(pill(n).max_w(px(420.0)).py(px(m::TIGHT))));
        let flash = self.flash.then(|| div().absolute().top_0().left_0().size_full().bg(white));
        div().flex_1().min_h_0().relative().child(picture).children(count).children(what).children(clock).children(saving).children(note).children(flash).into_element()
    }

    fn handle(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Stream(n, e) => self.stream_event(n, e, cx),
            Msg::Changed => self.list(cx),
            Msg::Listed(list) => {
                self.cameras = list;
                self.listed = true;
                self.follow(cx);
            }
            Msg::Shutter => self.shutter(cx),
            Msg::Count(n) => {
                if let Some((now, left)) = &mut self.countdown
                    && *now == n
                {
                    if *left > 1 {
                        *left -= 1;
                        cx.after(Duration::from_secs(1), Msg::Count(n));
                    } else if self.outside.as_ref().is_some_and(|o| o.step == Step::Counting) {
                        self.check_sight(cx);
                    } else {
                        self.countdown = None;
                        self.capture(cx);
                    }
                }
            }
            Msg::Clock(n) => {
                if self.recording.is_some() && n == self.recorded {
                    cx.after(Duration::from_secs(1), Msg::Clock(n));
                }
            }
            Msg::Enough(n) => {
                if self.recording.is_some() && n == self.recorded {
                    self.stop_recording(cx);
                }
            }
            Msg::FlashOff => self.flash = false,
            Msg::PhotoSaved(taken) => {
                self.photo_saving = None;
                if self.asked.is_some() {
                    return print_answer(self.photo_answer(taken));
                }
                match taken {
                    Ok(t) => self.last = Some(Last { path: Some(t.path), square: t.square, thumb: None }),
                    Err(e) => self.note = Some(tr!("The photo couldn’t be saved: {}", reason(&e)).to_string()),
                }
                self.after_saving(cx);
            }
            Msg::VideoSaved(saved) => {
                self.saving = None;
                if self.asked.is_some() {
                    return print_answer(self.video_answer(saved));
                }
                match saved {
                    Ok(v) => {
                        if let Some(last) = &mut self.last {
                            last.path = Some(v.path);
                        }
                    }
                    Err(e) => {
                        // (No file: no thumbnail of it either.)
                        self.last = None;
                        self.note = Some(tr!("The video couldn’t be saved: {}", reason(&e)).to_string());
                    }
                }
                self.after_saving(cx);
            }
            Msg::Choose(key) => self.choose(key, cx),
            Msg::Use(key) => {
                if self.recording.is_none() && !self.saving_any() {
                    self.open(Some(key), cx);
                }
            }
            Msg::Mode(mode) => {
                if self.recording.is_none() && !self.pending() {
                    self.mode = mode;
                    self.remember();
                }
            }
            Msg::Timer(t) => {
                if !self.pending() {
                    self.timer = t;
                    self.remember();
                }
            }
            Msg::TryAgain => {
                if self.recording.is_none() && !self.saving_any() {
                    let wanted = self.wanted();
                    self.open(wanted, cx);
                }
            }
            Msg::OpenLast => {
                if let Some(path) = self.last.as_ref().and_then(|l| l.path.as_ref()) {
                    open_in_viewer(path);
                }
            }
            Msg::Settings(settings) => self.settings = settings,
            Msg::ScreenOff(off) => {
                self.screen_off = off;
                if off && self.under_way() {
                    self.refuse(Refused::ScreenOff, cx);
                } else if !off {
                    self.advance(cx);
                }
            }
            Msg::GiveUp(n) => match self.outside.as_ref().filter(|o| o.number == n).map(|o| (o.step, o.unseen)) {
                Some((Step::Waiting, _)) => {
                    let why = self.unseen().unwrap_or(Refused::NoCamera);
                    self.refuse(why, cx);
                }
                Some((Step::Seeing, unseen)) => self.refuse(unseen.unwrap_or(Refused::NoSight), cx),
                _ => {}
            },
            Msg::Read(n, settings, off) => self.read(n, settings, off, cx),
            Msg::Sight(n, event) => self.sighted(n, event, cx),
            Msg::Unchecked(n) => {
                if self.outside.as_ref().is_some_and(|o| o.number == n && o.step == Step::Checking) {
                    self.refuse(Refused::NoSight, cx);
                }
            }
            Msg::Started(n) => self.started(n, cx),
            Msg::Thumb(n, frame) => {
                if self.recording.is_some() && n == self.recorded {
                    let mirrored = self.recording.as_ref().is_some_and(|r| r.mirrored);
                    if let Some(last) = &mut self.last {
                        last.square = middle_square(&frame, mirrored);
                        last.thumb = None;
                    }
                }
            }
            Msg::Microphone(n, name) => {
                if self.outside.as_ref().is_some_and(|o| o.number == n) {
                    self.open_confirmation(name, cx);
                }
            }
            Msg::Confirmed(n, ok) => {
                if self.outside.as_ref().is_some_and(|o| o.number == n && o.step == Step::Confirming) {
                    self.confirming = None;
                    match (ok, self.unseen()) {
                        (false, _) => self.refuse(Refused::Declined, cx),
                        (true, Some(why)) => self.refuse(why, cx),
                        (true, None) => self.await_sight(cx),
                    }
                }
            }
            Msg::SoundTrouble(n, why) => {
                if let Some(starting) = self.starting.as_mut().filter(|s| s.number == n) {
                    // (Said once the recording is under way.)
                    starting.lost.get_or_insert(why);
                } else if n == self.recorded && (self.recording.is_some() || self.saving.is_some()) {
                    self.sound_lost(why);
                }
            }
            // (Null: printed by the program before the restart.)
            Msg::Replay(said) if said.is_null() => olo_kit::quit(),
            Msg::Replay(said) => print_answer(said),
        }
    }

    /// The recording's sound stopped reaching it: said in the window and
    /// on the command line's error output.
    fn sound_lost(&mut self, why: String) {
        eprintln!("olo-camera: the sound stopped: {why}");
        self.note = Some(tr!("The sound stopped reaching the video: {}", reason(&why)).to_string());
        if self.recording.is_some() {
            self.no_sound = Some(why);
        }
    }

    /// A capture saved: kept in mind, and the window closed or the
    /// program ended if that waited for it.
    fn after_saving(&mut self, cx: &mut Cx<Self>) {
        self.remember();
        if self.saving_any() {
            return;
        }
        if !self.shown && self.recording.is_none() {
            // (Kept on for the capture: off now.)
            self.end_stream();
        }
        if self.quitting {
            olo_kit::quit();
        } else if self.closing {
            cx.close_window();
        } else if self.problem.as_ref().is_none_or(|e| matches!(e, Error::Gone { .. })) {
            // (A camera that came or went while it was saved. One that
            // failed otherwise waits for Try Again, as before.)
            self.follow(cx);
        }
    }
}

impl View for Camera {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        self.handle(message, cx);
        self.mark_busy();
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        let taken = self.run_command(command, cx);
        self.mark_busy();
        taken
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let bar = MenuBar::of(self, cx, |v, _| v.menus());
        let p = theme::palette();
        let preview = self.preview(cx);
        let controls = self.bar(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(style::c(p.panel_background))
            .on_key_down(cx.listener(|v: &mut Camera, e: &KeyDownEvent, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "space" | "enter" => v.shutter(cx),
                    "escape" if v.pending() => v.cancel(cx),
                    _ => return,
                }
                cx.stop_propagation();
                v.mark_busy();
            }))
            .child(bar)
            .child(preview)
            .child(controls)
            .into_element()
    }

    /// Out of sight, the camera stops (its light goes off), unless a video
    /// is recording, and a countdown or a confirmation another program
    /// asked for is called off; back in sight, the camera starts again.
    fn window_shown(&mut self, shown: bool, cx: &mut Cx<Self>) {
        self.shown = shown;
        if let Some(s) = &self.stream {
            s.shared.hidden.store(!shown, Ordering::Relaxed);
        }
        if shown {
            self.follow(cx);
            self.advance(cx);
        } else {
            if self.under_way() {
                self.refuse(Refused::OutOfSight, cx);
            }
            // (Kept on for a video starting or recording, or a photo from
            // its shutter until it is saved.)
            if self.recording.is_none() && self.starting.is_none() && self.photo_saving.is_none() {
                self.end_stream();
                self.countdown = None;
            }
        }
        self.mark_busy();
        cx.invalidate();
    }

    /// Closing while a video records stops it, and the window closes once
    /// the file is finished; a request another program made that hasn't
    /// reached the shutter is refused.
    fn close_requested(&mut self, cx: &mut Cx<Self>) -> bool {
        if self.recording.is_some() {
            self.stop_recording(cx);
        }
        self.cancel_start();
        if self.saving_any() {
            self.closing = true;
            self.mark_busy();
            cx.invalidate();
            return false;
        }
        if self.pending() {
            self.refuse(Refused::Closed, cx);
        }
        true
    }

    /// Before the program re-executes (an upgrade, app_server restarting):
    /// a recording finished, what is being saved waited for, and a command
    /// line's capture kept so it runs once.
    fn save_state(&mut self, _cx: &mut Cx<Self>) -> Option<String> {
        let video = self.finish_now();
        self.remember();
        let mut saved = self.saved();
        let answered = self.asked.is_some() && ANSWERED.load(Ordering::SeqCst);
        saved.request = if answered {
            Some(Kept::Ended { failed: crate::FAILED.load(Ordering::Relaxed) })
        } else {
            self.outside.as_ref().filter(|o| o.cli).map(|o| match (o.step, o.mode) {
                (Step::Captured, Mode::Video) => Kept::Answered(self.video_answer(video.clone().unwrap_or_else(|| Err("Camera restarted before the video was saved.".into())))),
                (Step::Captured, Mode::Photo) => {
                    let taken = self.photo_saving.as_ref().and_then(|p| p.wait(SAVE_WAIT));
                    Kept::Answered(self.photo_answer(taken.unwrap_or_else(|| Err("Camera restarted before the photo was saved.".into()))))
                }
                _ => Kept::Again,
            })
        };
        if self.asked.is_none()
            && let Some(Err(e)) = video
            && e != CANCELLED
        {
            eprintln!("olo-camera: the video couldn't be finished: {e}");
        }
        serde_json::to_string(&saved).ok()
    }
}

impl Camera {
    fn run_command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        if let Some(key) = command.strip_prefix("camera:") {
            if !self.pending() {
                self.choose(key.to_owned(), cx);
            }
            return true;
        }
        match command {
            "take-photo" => {
                if olo_kit::agent::invoking() {
                    return self.ask_from_outside(Mode::Photo, cx);
                }
                if self.pending() {
                    self.cancel(cx);
                } else if self.recording.is_none() {
                    self.mode = Mode::Photo;
                    self.shutter(cx);
                }
            }
            "record" => {
                if self.recording.is_some() {
                    // (Stopping is anyone's.)
                    self.stop_recording(cx);
                } else if olo_kit::agent::invoking() {
                    return self.ask_from_outside(Mode::Video, cx);
                } else if self.pending() {
                    self.cancel(cx);
                } else {
                    self.mode = Mode::Video;
                    self.shutter(cx);
                }
            }
            "next-camera" => {
                if !self.pending()
                    && let Some(key) = self.next_camera()
                {
                    self.choose(key, cx);
                }
            }
            "mode-photo" => self.message(Msg::Mode(Mode::Photo), cx),
            "mode-video" => self.message(Msg::Mode(Mode::Video), cx),
            "timer-0" => self.message(Msg::Timer(0), cx),
            "timer-3" => self.message(Msg::Timer(3), cx),
            "timer-10" => self.message(Msg::Timer(10), cx),
            "mirror" => {
                // (A video is mirrored or not from its start to its end.)
                if self.recording.is_none()
                    && let Some(key) = self.current().map(str::to_owned)
                {
                    if !self.unmirrored.remove(&key) {
                        self.unmirrored.insert(key);
                    }
                    if let Some(s) = &self.stream {
                        s.shared.mirrored.store(self.mirrored(), Ordering::Relaxed);
                    }
                    self.remember();
                    cx.invalidate();
                }
            }
            "copy" => {
                if let Some(path) = self.last.as_ref().and_then(|l| l.path.clone()).filter(|p| is_photo(p)) {
                    match std::fs::read(&path) {
                        Ok(jpeg) => olo_kit::clipboard::write(olo_kit::ClipboardItem::from_entries(vec![olo_kit::ClipboardEntry::Image(olo_kit::Image::from_bytes(olo_kit::ImageFormat::Jpeg, jpeg))])),
                        Err(e) => eprintln!("olo-camera: {}: {e}", path.display()),
                    }
                }
            }
            "open-pictures" => open_folder("PICTURES", "Pictures"),
            "open-videos" => open_folder("VIDEOS", "Videos"),
            "close" => {
                if self.close_requested(cx) {
                    cx.close_window();
                }
            }
            "quit" => {
                // (Once a video being saved is saved.)
                if self.recording.is_some() {
                    self.stop_recording(cx);
                }
                self.cancel_start();
                if self.saving_any() {
                    self.quitting = true;
                } else {
                    if self.pending() {
                        self.refuse(Refused::Closed, cx);
                    }
                    olo_kit::quit();
                }
            }
            _ => return false,
        }
        true
    }
}

/// The window gone: its recording finished, its camera off.
impl Drop for Camera {
    fn drop(&mut self) {
        if let Some(Err(e)) = self.finish_now()
            && e != CANCELLED
        {
            eprintln!("olo-camera: the video couldn't be finished: {e}");
        }
        if let Some(p) = &self.photo_saving {
            p.wait(SAVE_WAIT);
        }
        self.end_stream();
    }
}

/// The default microphone, as the confirmation names it: what a video
/// records from, and the name Sound Preferences shows.
fn default_microphone(stand_in: bool) -> Option<MicChoice> {
    use olo_system::audio::Kind;
    // (A stand-in camera's video has a stand-in's sound, or none.)
    if stand_in && !olo_system::audio::stand_in() {
        return None;
    }
    let raw = olo_system::audio::devices_raw().ok()?;
    // (The default source may be the voice service's, processing the
    // microphone the person chose: that microphone is recorded, without
    // the processing, which follows the default wherever it goes.)
    let processed = raw.default_device(Kind::Input).is_some_and(|d| d.name == olo_protocol::voice::NODE);
    let shown = raw.presented();
    let mic = shown.default_device(Kind::Input)?;
    Some(MicChoice { microphone: Microphone::Named(mic.name.clone()), shown: mic.description.clone(), processed })
}

/// Makes a video's file and starts recording into it (on a worker). A
/// stand-in camera's video takes its sound from a stand-in sound server
/// or has none, never the computer's microphone. The file has no name
/// until the video is finished, so a start that fails or is cancelled
/// leaves nothing.
fn start_video(to: Option<PathBuf>, size: (u32, u32), sound: Microphone, mirrored: bool, stand_in: bool, cancelled: &CaptureStart, trouble: impl Fn(String) + Send + 'static) -> Started {
    let sound = match sound {
        Microphone::Default | Microphone::Named(_) if stand_in && !olo_system::audio::stand_in() => Microphone::Off("stand-in cameras record no sound from the computer's own microphone".into()),
        sound => sound,
    };
    let file = new_file(to, "VIDEOS", "Videos", "Video", "mp4")?;
    Recording::start(file, size, sound, mirrored, cancelled, trouble)
}

/// `frame`'s middle square, flipped left to right when `mirrored`, at
/// most 256 pixels a side: enough for the bar's thumbnail at any scale.
fn middle_square(frame: &Frame, mirrored: bool) -> Option<Frame> {
    let s = frame.width.min(frame.height) as usize;
    let (x0, y0) = ((frame.width as usize - s) / 2, (frame.height as usize - s) / 2);
    let row = frame.width as usize * 4;
    let bgra = (y0..y0 + s).flat_map(|y| frame.bgra.get(y * row + x0 * 4..y * row + (x0 + s) * 4).unwrap_or(&[]).iter().copied()).collect();
    let side = (s as u32).min(256);
    let small = stream::fit(&Frame { width: s as u32, height: s as u32, bgra }, (side, side), mirrored)?;
    Some(Frame { width: small.width(), height: small.height(), bgra: small.into_raw() })
}

/// A point at whole device pixels.
fn snap(p: olo_kit::Point<olo_kit::Pixels>, scale: f32) -> olo_kit::Point<olo_kit::Pixels> {
    point(px((f32::from(p.x) * scale).round() / scale), px((f32::from(p.y) * scale).round() / scale))
}

fn camera_name(e: &Error) -> String {
    match e {
        Error::Busy { name } | Error::Denied { name, .. } | Error::Unreadable { name, .. } | Error::Bandwidth { name } | Error::Gone { name } | Error::Other { name, .. } => name.clone(),
        Error::None | Error::NotFound(_) => String::new(),
    }
}

/// What a problem says in the preview's place, and whether Try Again can
/// help. `others`: another camera is connected (a disconnected camera's
/// words offer it).
fn problem_words(e: &Error, others: bool) -> (String, String, bool) {
    let name = words::of_text(&camera_name(e));
    match e {
        Error::None => (tr!("Olo found no camera on this computer.").to_string(), tr!("Connect a camera, and it shows here.").to_string(), false),
        Error::NotFound(_) => (tr!("That camera isn’t connected.").to_string(), tr!("Connect it, or choose another in the Camera menu.").to_string(), false),
        Error::Busy { .. } => (tr!("Another program is using {}.", name).to_string(), tr!("Close the camera there, then try again.").to_string(), true),
        Error::Denied { node, .. } => (tr!("Olo isn’t allowed to open {}.", name).to_string(), tr!("Your account can’t read {}.", node.clone()).to_string(), true),
        Error::Unreadable { sends, .. } => {
            (tr!("Camera can’t read the picture {} sends.", name).to_string(), tr!("It sends {}. Camera reads MJPEG, YUYV and NV12.", sends.join(", ")).to_string(), false)
        }
        Error::Bandwidth { .. } => {
            (tr!("There isn’t enough USB bandwidth for {}.", name).to_string(), tr!("Connect it to a port on the computer itself, or disconnect another camera on the same hub.").to_string(), true)
        }
        Error::Gone { .. } => {
            let detail = if others { tr!("Connect it again, or use another camera.") } else { tr!("Connect it again.") };
            (tr!("{} was disconnected.", name).to_string(), detail.to_string(), false)
        }
        Error::Other { said, .. } => (tr!("Camera couldn’t open {}.", name).to_string(), said.clone(), true),
    }
}

fn is_photo(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg"))
}

/// The user folder `name` ("PICTURES"), or `fallback` in the home folder.
fn user_folder(name: &str, fallback: &str) -> PathBuf {
    olo_xdg::user_dir(name).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback))
}

fn open_folder(name: &str, fallback: &str) {
    let dir = user_folder(name, fallback);
    let _ = std::fs::create_dir_all(&dir);
    if let Err(e) = olo_kit::tracker::open(&dir) {
        eprintln!("olo-camera: {}: {e}", dir.display());
    }
}

fn open_in_viewer(path: &Path) {
    match olo_xdg::find_program("olo-viewer") {
        Some(viewer) => {
            if let Err(e) = olo_xdg::open::spawn(&[viewer.into_os_string(), path.as_os_str().to_owned()]) {
                eprintln!("olo-camera: couldn't open the Viewer: {e}");
            }
        }
        None => eprintln!("olo-camera: no Viewer here"),
    }
}

/// A file for a capture, named once the capture is whole
/// ([`Provisional`]): `to` if asked (refused now if a file has that name),
/// else in the user folder `folder`, named for now ("Photo 2026-12-12 at
/// 14.03.22.jpg"), with " (2)" and on where that is taken.
fn new_file(to: Option<PathBuf>, folder: &str, fallback: &str, what: &str, extension: &str) -> Result<Provisional, String> {
    if let Some(to) = to {
        return Provisional::at(to);
    }
    let dir = user_folder(folder, fallback);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: `tm` is a plain C struct, for which all zeroes is a value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r reads `t` and fills `tm`, both ours.
    unsafe { libc::localtime_r(&t, &mut tm) };
    let stem = format!("{what} {:04}-{:02}-{:02} at {:02}.{:02}.{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec);
    Provisional::in_folder(dir, stem, extension)
}

/// `frame` as a JPEG in a new file, flipped left to right when
/// `mirrored`; the file is named once it is written whole.
fn save_photo(frame: &Frame, mirrored: bool, to: Option<PathBuf>) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let made = new_file(to, "PICTURES", "Pictures", "Photo", "jpg")?;
    let file = made.file();
    let mut rgb = Vec::with_capacity(frame.width as usize * frame.height as usize * 3);
    for row in frame.bgra.chunks_exact(frame.width as usize * 4) {
        let pixels = row.as_chunks::<4>().0;
        if mirrored {
            rgb.extend(pixels.iter().rev().flat_map(|p| [p[2], p[1], p[0]]));
        } else {
            rgb.extend(pixels.iter().flat_map(|p| [p[2], p[1], p[0]]));
        }
    }
    let mut w = std::io::BufWriter::new(file);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 92).encode(&rgb, frame.width, frame.height, image::ExtendedColorType::Rgb8).map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())?;
    drop(w);
    file.sync_all().map_err(|e| e.to_string())?;
    made.name()
}

/// A command line's answer: the file, its size, a video's length, whether
/// it is mirrored and the camera's key and name; or why there is none.
fn answer_json(result: Result<(PathBuf, Option<Info>, Option<f64>, bool), String>) -> serde_json::Value {
    match result {
        Ok((path, info, seconds, mirrored)) => serde_json::json!({
            "path": path,
            "seconds": seconds,
            "bytes": std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
            "mirrored": mirrored,
            "camera": info.as_ref().map(|i| serde_json::json!({ "key": i.key, "name": i.name })),
        }),
        Err(e) => serde_json::json!({ "error": e }),
    }
}

/// Why a recording was let go of: its camera stopped as it started.
const STOPPED_AS_STARTED: &str = "The camera stopped as the video started.";

/// Translate Camera's own messages. Keep paths, source names and
/// operating system errors literal, including any colons inside them.
fn reason(why: &str) -> String {
    if let Some(names) = why.strip_prefix("the sound server opened the microphone “").and_then(|n| n.strip_suffix('”'))
        && let Some((actual, wanted)) = names.split_once("”, not “")
    {
        return tr!("the sound server opened the microphone “{}”, not “{}”", actual, wanted).to_string();
    }
    if let Some(name) = why.strip_prefix("the sound server didn't say which microphone it opened for “").and_then(|n| n.strip_suffix('”')) {
        return tr!("the sound server didn't say which microphone it opened for “{}”", name).to_string();
    }
    if let Some((said, rest)) = why.split_once(": ")
        && matches!(said, "the microphone the person agreed to couldn't be opened" | "the sound server can't be asked about the microphone" | "can't reach the sound server" | "can't record")
    {
        return tr!("{}: {}", words::of_text(said), reason(rest)).to_string();
    }
    words::of_text(why).to_string()
}

/// The command line's answer printed, once, and the program ends (with 1
/// when it failed).
fn print_answer(said: serde_json::Value) {
    if ANSWERED.swap(true, Ordering::SeqCst) {
        return;
    }
    println!("{said}");
    crate::FAILED.store(said.get("error").is_some(), Ordering::Relaxed);
    olo_kit::quit();
}
