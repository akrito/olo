//! Camera's window: the preview over a bar of controls, the menus, and
//! what happens when the shutter is pressed.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use olo_camera::{Error, Frame, Info, Source};
use olo_kit::widgets::{Button, EmptyState, MenuField, Segment, SegmentedControl, button_width};
use olo_kit::{
    Bounds, Cx, Element, InteractiveElement as _, IntoElement as _, KeyDownEvent, Menu, MenuBar, ParentElement as _, RenderImage, Styled as _, View, div, hsla, metrics as m, point, px, size, style,
    theme, tr, words,
};
use serde::{Deserialize, Serialize};

use crate::{
    record::{Recording, Saved as VideoSaved},
    stream::{self, Event, Shared},
};

/// The preview's surround, the same in every look so the picture's
/// colours look the same in each.
const SURROUND: f32 = 0.08;
/// The thumbnail's side (points).
const THUMB: f32 = 32.0;
/// Below these widths (points) the camera's field, then the timer leave
/// the bar (the Camera menu has them both). The camera's field is cut
/// first where its name is long.
const NO_CAMERA_FIELD: f32 = 660.0;
const NO_TIMER: f32 = 480.0;
/// A countdown asked for on the command line is at least this long, so
/// the person sees the camera on before anything is saved.
pub const LEAST_COUNT: u32 = 3;
const TIMERS: [u32; 3] = [0, 3, 10];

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
}

/// A capture asked for on the command line (`--photo`, `--video`).
#[derive(Debug, Clone)]
pub struct Asked {
    pub mode: Mode,
    pub timer: u32,
    pub seconds: u32,
    pub to: Option<PathBuf>,
}

/// The last capture, as the bar's thumbnail shows it.
struct Last {
    path: PathBuf,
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

/// What a photo's frame is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PhotoFor {
    Saving,
    /// The thumbnail of the video that has just started.
    Thumb,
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
    PhotoSaved(Result<(PathBuf, Option<Frame>), String>),
    VideoSaved(Result<VideoSaved, String>),
    Choose(String),
    Mode(Mode),
    Timer(u32),
    TryAgain,
    OpenLast,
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
    /// Counting down: its number and the seconds left.
    countdown: Option<(u64, u32)>,
    photo_for: PhotoFor,
    flash: bool,
    recording: Option<Recording>,
    last: Option<Last>,
    /// Said once over the preview: a video saved when its camera went.
    note: Option<String>,
    shown: bool,
    asked: Option<Asked>,
    /// A capture of the command line's has begun.
    began: bool,
}

impl Camera {
    pub fn new(source: Source, store: Option<PathBuf>, asked: Option<Asked>, cx: &mut Cx<Self>) -> Camera {
        let mut saved: Saved = olo_kit::restored_state().and_then(|s| serde_json::from_str(&s).ok()).or_else(|| store.as_deref().and_then(olo_kit::store::load)).unwrap_or_default();
        // (A capture of the command line's keeps nothing, but is mirrored
        // or not as the person set that camera.)
        if asked.is_some() {
            saved.unmirrored = olo_kit::store::load::<Saved>(&crate::store_path()).map(|s| s.unmirrored).unwrap_or_default();
        }
        let to = cx.messenger();
        if let Err(e) = source.watch(move || to.send(Msg::Changed)) {
            eprintln!("olo-camera: cameras connected later won't be seen: {e}");
        }
        let mut camera = Camera {
            source,
            store,
            cameras: Vec::new(),
            listed: false,
            chosen: saved.camera,
            stream: None,
            room: Arc::default(),
            numbers: 0,
            problem: None,
            frame: None,
            mode: asked.as_ref().map_or(saved.mode, |a| a.mode),
            timer: if TIMERS.contains(&saved.timer) { saved.timer } else { 0 },
            unmirrored: saved.unmirrored,
            countdown: None,
            photo_for: PhotoFor::Saving,
            flash: false,
            recording: None,
            last: None,
            note: None,
            shown: true,
            asked,
            began: false,
        };
        camera.list(cx);
        camera
    }

    fn saved(&self) -> Saved {
        Saved { camera: self.chosen.clone(), mode: self.mode, timer: self.timer, unmirrored: self.unmirrored.clone() }
    }

    fn remember(&self) {
        if let Some(path) = &self.store {
            olo_kit::store::save(path.clone(), &self.saved());
        }
    }

    /// The cameras listed again, on a worker.
    fn list(&mut self, cx: &mut Cx<Self>) {
        let source = self.source.clone();
        cx.work(move || source.cameras(), Msg::Listed);
    }

    /// The camera streaming, or being opened.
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

    /// Which camera should stream: the one chosen while it's connected;
    /// else the one streaming, while it is; else none named, for
    /// `olo-camera` to choose (a plugged-in camera before the computer's
    /// own).
    fn wanted(&self) -> Option<String> {
        let listed = |k: &str| self.cameras.iter().any(|c| c.key == k);
        let chosen = self.chosen.as_deref().and_then(|k| self.find(k)).map(|c| c.key.clone());
        chosen.or_else(|| self.current().filter(|k| listed(k)).map(str::to_owned))
    }

    /// Streams what [`Self::wanted`] says, if that isn't streaming already
    /// (or failed). Nothing changes while a video records or the window
    /// is out of sight.
    fn follow(&mut self, cx: &mut Cx<Self>) {
        if self.recording.is_some() || !self.shown || !self.listed {
            return;
        }
        // (A camera chosen by its node or name is kept by its key.)
        if let Some(key) = self.chosen.as_deref().and_then(|k| self.find(k)).map(|c| c.key.clone()) {
            self.chosen = Some(key);
        } else if self.asked.is_some()
            && let Some(id) = &self.chosen
        {
            // (A capture asked of one camera isn't taken with another.)
            return answer(Err(Error::NotFound(format!("{id}: no camera has that key, node or name")).to_string()));
        }
        let wanted = self.wanted();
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
        let shared = Arc::new(Shared { room: self.room.clone(), ..Shared::default() });
        shared.mirrored.store(key.as_deref().is_none_or(|k| !self.unmirrored.contains(k)), Ordering::Relaxed);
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

    fn mirrored(&self) -> bool {
        self.current().is_none_or(|k| !self.unmirrored.contains(k))
    }

    fn stream_event(&mut self, number: u64, event: Event, cx: &mut Cx<Self>) {
        let Some(s) = self.stream.as_mut().filter(|s| s.number == number) else { return };
        match event {
            Event::Opened(info, size) => {
                s.shared.mirrored.store(!self.unmirrored.contains(&info.key), Ordering::Relaxed);
                s.opened = Some((info, size));
                if self.asked.is_some() && !std::mem::replace(&mut self.began, true) {
                    let least = self.asked.as_ref().map_or(0, |a| a.timer.max(LEAST_COUNT));
                    self.count_from(least, cx);
                }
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
            Event::Photo(frame) => self.photo(frame, cx),
            Event::Failed(e) => {
                let gone = matches!(e, Error::Gone { .. });
                let recorded = self.recording.is_some();
                if gone && recorded {
                    self.note = Some(tr!("{} was disconnected. The video was saved up to then.", camera_name(&e)).to_string());
                }
                self.stop_recording(cx);
                if self.asked.is_some() {
                    // (A video cut short is answered once it's finished.)
                    if !recorded {
                        answer(Err(e.to_string()));
                    }
                    return;
                }
                self.frame = None;
                self.countdown = None;
                if gone {
                    // (The next camera, once the list says what's left.)
                    self.stream = None;
                    self.list(cx);
                } else {
                    // (Kept, its thread ended: the camera it asked for is
                    // still the one shown as chosen.)
                    if let Some(s) = &mut self.stream {
                        s.opened = None;
                    }
                    self.problem = Some(e);
                }
            }
        }
        cx.invalidate();
    }

    /// The shutter: a photo, or a recording started or stopped, after the
    /// timer's countdown.
    fn shutter(&mut self, cx: &mut Cx<Self>) {
        if self.recording.is_some() {
            return self.stop_recording(cx);
        }
        if self.countdown.is_some() {
            // (Pressed again while counting: the count is called off.)
            self.countdown = None;
            return cx.invalidate();
        }
        if self.opened().is_none() {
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
        match self.mode {
            Mode::Photo => {
                if let Some(s) = &self.stream {
                    self.photo_for = PhotoFor::Saving;
                    s.shared.photo.store(true, Ordering::Relaxed);
                }
            }
            Mode::Video => self.start_recording(cx),
        }
    }

    fn photo(&mut self, frame: Frame, cx: &mut Cx<Self>) {
        match self.photo_for {
            PhotoFor::Thumb => {
                let mirrored = self.mirrored();
                if let Some(last) = &mut self.last {
                    last.square = middle_square(&frame, mirrored);
                    last.thumb = None;
                }
            }
            PhotoFor::Saving => {
                self.flash = true;
                cx.after(Duration::from_millis(120), Msg::FlashOff);
                let to = self.asked.as_ref().and_then(|a| a.to.clone());
                let mirrored = self.mirrored();
                cx.work(
                    move || {
                        let path = save_photo(&frame, mirrored, to)?;
                        Ok((path, middle_square(&frame, mirrored)))
                    },
                    Msg::PhotoSaved,
                );
            }
        }
    }

    fn start_recording(&mut self, cx: &mut Cx<Self>) {
        let Some((info, size)) = self.opened().cloned() else { return };
        let to = self.asked.as_ref().and_then(|a| a.to.clone());
        let mirrored = self.mirrored();
        let started = new_file(to, "VIDEOS", "Videos", "Video", "mp4").and_then(|(path, file)| Recording::start(path, file, size, true, mirrored));
        let (recording, feed) = match started {
            Ok(r) => r,
            Err(e) => {
                if self.asked.is_some() {
                    return answer(Err(e));
                }
                self.note = Some(tr!("The video couldn’t be started: {}", e).to_string());
                return cx.invalidate();
            }
        };
        if let Some(why) = &recording.silent {
            eprintln!("olo-camera: recording {} without sound: {why}", info.name);
        }
        let Some(s) = &self.stream else { return };
        *s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()) = Some(feed);
        // (The video's first frame becomes its thumbnail.)
        self.photo_for = PhotoFor::Thumb;
        s.shared.photo.store(true, Ordering::Relaxed);
        self.last = Some(Last { path: recording.path.clone(), square: None, thumb: None });
        self.recording = Some(recording);
        self.numbers += 1;
        cx.after(Duration::from_secs(1), Msg::Clock(self.numbers));
        if let Some(a) = &self.asked {
            cx.after(Duration::from_secs(u64::from(a.seconds.max(1))), Msg::Enough(self.numbers));
        }
        cx.invalidate();
    }

    /// Ends the recording, if one is under way: the camera's thread lets go
    /// of its feed, and the file is finished on a worker.
    fn stop_recording(&mut self, cx: &mut Cx<Self>) {
        let Some(recording) = self.recording.take() else { return };
        if let Some(s) = &self.stream {
            s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        cx.work(move || recording.finish(), Msg::VideoSaved);
        if !self.shown {
            // (Kept on for the recording: off now.)
            self.end_stream();
        }
        cx.invalidate();
    }

    /// The recording finished here and now, the program about to end
    /// (the encoder's last frames and the file's index take a moment).
    fn finish_now(&mut self) {
        let Some(recording) = self.recording.take() else { return };
        if let Some(s) = &self.stream {
            s.shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        if let Err(e) = recording.finish() {
            eprintln!("olo-camera: the video couldn't be finished: {e}");
        }
    }

    /// (Not while a video records: it is of the camera it started with.)
    fn choose(&mut self, key: String, cx: &mut Cx<Self>) {
        if self.recording.is_some() {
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

    fn menus(&self) -> Vec<Menu> {
        let can = self.opened().is_some();
        let recording = self.recording.is_some();
        let record_label = if recording { "Stop Recording" } else { "Start Recording" };
        let mut camera = Menu::new("Camera");
        for c in &self.cameras {
            camera = camera.item(words::of_text(&c.name), format!("camera:{}", c.key)).checked(self.current() == Some(c.key.as_str())).enabled(!recording);
        }
        if self.cameras.is_empty() {
            camera = camera.item("No Camera", "no-camera").enabled(false);
        }
        let timer = Menu::new("Timer").item("Off", "timer-0").checked(self.timer == 0).item("3 Seconds", "timer-3").checked(self.timer == 3).item("10 Seconds", "timer-10").checked(self.timer == 10);
        camera = camera
            .item("Next Camera", "next-camera")
            .shift_key("]")
            .enabled(self.cameras.len() > 1 && !recording)
            .separator()
            .item("Photo", "mode-photo")
            .checked(self.mode == Mode::Photo)
            .enabled(!recording)
            .item("Video", "mode-video")
            .checked(self.mode == Mode::Video)
            .enabled(!recording)
            .submenu(timer)
            .separator()
            .item("Mirror Preview", "mirror")
            .checked(self.mirrored())
            .enabled(self.current().is_some() && !recording);
        vec![
            Menu::new("File")
                .app_items(None)
                .item("Take Photo", "take-photo")
                .key("t")
                .enabled(can && !recording)
                .item(record_label, "record")
                .shift_key("r")
                .enabled(can || recording)
                .separator()
                .item("Open Pictures Folder", "open-pictures")
                .item("Open Videos Folder", "open-videos")
                .close_quit(),
            Menu::new("Edit").item("Copy", "copy").key("c").enabled(self.last.as_ref().is_some_and(|l| is_photo(&l.path))),
            camera,
        ]
    }

    fn bar(&mut self, cx: &mut Cx<Self>) -> Element {
        let width = f32::from(cx.viewport_size().width);
        let recording = self.recording.is_some();
        let can = self.opened().is_some();
        let label = match (self.mode, recording) {
            (_, true) => "Stop Recording",
            (Mode::Photo, false) => "Take Photo",
            (Mode::Video, false) => "Start Recording",
        };
        // (As wide as its widest words, so nothing beside it moves as they change.)
        let widest = ["Take Photo", "Start Recording", "Stop Recording"].iter().map(|l| button_width(l, false)).fold(0.0, f32::max);
        let shutter = Button::new(label).min_width(widest).default(true).enabled(can || recording).on_click(cx.msg(Msg::Shutter));
        let modes = SegmentedControl::new("mode", [Segment::new("Photo"), Segment::new("Video")], usize::from(self.mode == Mode::Video)).enabled(self.recording.is_none()).on_choose(cx.listener(
            |v: &mut Camera, i: &usize, cx| {
                if v.recording.is_none() {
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
        let timer = (width >= NO_TIMER).then(|| {
            let names = vec!["Off".into(), "3 Seconds".into(), "10 Seconds".into()];
            let at = TIMERS.iter().position(|t| *t == self.timer).unwrap_or(0);
            MenuField::new("timer", names, at).label("Timer:").on_change(cx.listener(|v: &mut Camera, i: &usize, cx| v.message(Msg::Timer(TIMERS[(*i).min(2)]), cx)))
        });
        let cameras = (width >= NO_CAMERA_FIELD && self.cameras.len() > 1).then(|| {
            let names: Vec<olo_kit::SharedString> = self.cameras.iter().map(|c| words::of_text(&c.name)).collect();
            let at = self.current().and_then(|k| self.cameras.iter().position(|c| c.key == k)).unwrap_or(0);
            MenuField::new("camera", names, at).name("Camera").enabled(self.recording.is_none()).on_change(cx.listener(|v: &mut Camera, i: &usize, cx| {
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
            .child(side().min_w_0().children(thumb).children(cameras))
            .child(div().flex().flex_shrink_0().items_center().gap(px(m::SPACING)).child(shutter).child(modes))
            .child(side().justify_end().children(timer))
            .into_element()
    }

    fn preview(&mut self, cx: &mut Cx<Self>) -> Element {
        if let Some(problem) = &self.problem {
            let (text, detail, again) = problem_words(problem);
            let mut state = EmptyState::new(text).icon("camera").detail(detail);
            if again {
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
        let count = self.countdown.map(|(_, n)| {
            // (On a dark disc, so it reads over a light picture too.)
            div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(
                div()
                    .w(px(144.0))
                    .h(px(144.0))
                    .rounded(px(72.0))
                    .bg(hsla(0.0, 0.0, 0.0, 0.45))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(96.0))
                    .font_weight(olo_kit::FontWeight::BOLD)
                    .text_color(white)
                    .agent("Status", format!("{n}"))
                    .child(n.to_string()),
            )
        });
        let clock = self.recording.as_ref().map(|r| {
            let secs = r.started.elapsed().as_secs();
            let time = format!("{}:{:02}", secs / 60, secs % 60);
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
                    .child(time),
            )
        });
        let note = self.note.clone().map(|n| {
            div()
                .absolute()
                .bottom(px(m::SPACING))
                .left_0()
                .w_full()
                .flex()
                .justify_center()
                .px(px(m::SPACING))
                .child(div().max_w(px(420.0)).px(px(m::SPACING)).py(px(m::TIGHT)).rounded(px(4.0)).bg(hsla(0.0, 0.0, 0.0, 0.6)).text_color(white).text_center().child(n))
        });
        let flash = self.flash.then(|| div().absolute().top_0().left_0().size_full().bg(white));
        div().flex_1().min_h_0().relative().child(picture).children(count).children(clock).children(note).children(flash).into_element()
    }
}

impl View for Camera {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Stream(n, e) => return self.stream_event(n, e, cx),
            Msg::Changed => return self.list(cx),
            Msg::Listed(list) => {
                self.cameras = list;
                self.listed = true;
                self.follow(cx);
            }
            Msg::Shutter => self.shutter(cx),
            Msg::Count(n) => match &mut self.countdown {
                Some((now, left)) if *now == n => {
                    *left -= 1;
                    if *left == 0 {
                        self.countdown = None;
                        self.capture(cx);
                    } else {
                        cx.after(Duration::from_secs(1), Msg::Count(n));
                    }
                }
                _ => return,
            },
            Msg::Clock(n) => {
                if self.recording.is_none() || n != self.numbers {
                    return;
                }
                cx.after(Duration::from_secs(1), Msg::Clock(n));
            }
            Msg::Enough(n) => {
                if n == self.numbers {
                    self.stop_recording(cx);
                }
            }
            Msg::FlashOff => self.flash = false,
            Msg::PhotoSaved(saved) => {
                if self.asked.is_some() {
                    return answer(saved.map(|(p, _)| (p, self.opened().map(|(i, _)| i.clone()), None, self.mirrored())));
                }
                match saved {
                    Ok((path, square)) => self.last = Some(Last { path, square, thumb: None }),
                    Err(e) => self.note = Some(tr!("The photo couldn’t be saved: {}", e).to_string()),
                }
                self.remember();
            }
            Msg::VideoSaved(saved) => {
                if self.asked.is_some() {
                    return answer(saved.map(|s| (s.path, self.opened().map(|(i, _)| i.clone()), Some(s.seconds), self.mirrored())));
                }
                if let Err(e) = saved {
                    self.note = Some(tr!("The video couldn’t be saved: {}", e).to_string());
                }
                self.remember();
            }
            Msg::Choose(key) => self.choose(key, cx),
            Msg::Mode(mode) => {
                if self.recording.is_some() {
                    return;
                }
                self.mode = mode;
                self.remember();
            }
            Msg::Timer(t) => {
                self.timer = t;
                self.remember();
            }
            Msg::TryAgain => {
                let wanted = self.wanted();
                self.open(wanted, cx);
            }
            Msg::OpenLast => {
                if let Some(last) = &self.last {
                    open_in_viewer(&last.path);
                }
            }
        }
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        if let Some(key) = command.strip_prefix("camera:") {
            self.choose(key.to_owned(), cx);
            return true;
        }
        match command {
            "take-photo" => {
                if self.recording.is_none() {
                    self.mode = Mode::Photo;
                    self.shutter(cx);
                }
            }
            "record" => {
                if self.recording.is_none() {
                    self.mode = Mode::Video;
                }
                self.shutter(cx);
            }
            "next-camera" => {
                if let Some(key) = self.next_camera() {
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
                if let Some(path) = self.last.as_ref().map(|l| l.path.clone()).filter(|p| is_photo(p)) {
                    match std::fs::read(&path) {
                        Ok(jpeg) => olo_kit::clipboard::write(olo_kit::ClipboardItem::from_entries(vec![olo_kit::ClipboardEntry::Image(olo_kit::Image::from_bytes(olo_kit::ImageFormat::Jpeg, jpeg))])),
                        Err(e) => eprintln!("olo-camera: {}: {e}", path.display()),
                    }
                }
            }
            "open-pictures" => open_folder("PICTURES", "Pictures"),
            "open-videos" => open_folder("VIDEOS", "Videos"),
            "close" => cx.close_window(),
            "quit" => {
                self.finish_now();
                olo_kit::quit();
            }
            _ => return false,
        }
        true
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
                if e.keystroke.modifiers.modified() || !matches!(e.keystroke.key.as_str(), "space" | "enter") {
                    return;
                }
                cx.stop_propagation();
                v.shutter(cx);
            }))
            .child(bar)
            .child(preview)
            .child(controls)
            .into_element()
    }

    /// Out of sight, the camera stops (its light goes off), unless a video
    /// is recording; back in sight, it starts again.
    fn window_shown(&mut self, shown: bool, cx: &mut Cx<Self>) {
        self.shown = shown;
        if shown {
            self.follow(cx);
        } else if self.recording.is_none() {
            self.end_stream();
            self.countdown = None;
        }
        cx.invalidate();
    }

    /// Closing while a video records finishes the video first.
    fn close_requested(&mut self, _cx: &mut Cx<Self>) -> bool {
        self.finish_now();
        true
    }

    /// Before an upgrade: a recording is finished first.
    fn save_state(&mut self, _cx: &mut Cx<Self>) -> Option<String> {
        self.finish_now();
        self.remember();
        serde_json::to_string(&self.saved()).ok()
    }
}

/// The window gone: its recording finished, its camera off.
impl Drop for Camera {
    fn drop(&mut self) {
        self.finish_now();
        self.end_stream();
    }
}

/// `frame`'s middle square, as saved (not mirrored), at most 256 pixels
/// a side: enough for the bar's thumbnail at any scale.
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
/// help.
fn problem_words(e: &Error) -> (String, String, bool) {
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
        Error::Gone { .. } => (tr!("{} was disconnected.", name).to_string(), tr!("Connect it again, or choose another in the Camera menu.").to_string(), false),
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

/// A file made new for a capture: `to` if asked, else in the user folder
/// `folder`, named for now ("Photo 2026-12-12 at 14.03.22.jpg"), with
/// " (2)" and on where that is taken.
pub fn new_file(to: Option<PathBuf>, folder: &str, fallback: &str, what: &str, extension: &str) -> Result<(PathBuf, std::fs::File), String> {
    let create = |p: &Path| std::fs::OpenOptions::new().write(true).create_new(true).open(p);
    if let Some(to) = to {
        return create(&to).map(|f| (to.clone(), f)).map_err(|e| format!("{}: {e}", to.display()));
    }
    let dir = user_folder(folder, fallback);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: `tm` is a plain C struct, for which all zeroes is a value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r reads `t` and fills `tm`, both ours.
    unsafe { libc::localtime_r(&t, &mut tm) };
    let stem = format!("{what} {:04}-{:02}-{:02} at {:02}.{:02}.{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec);
    for n in 1..1000 {
        let name = if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} ({n}).{extension}") };
        let path = dir.join(name);
        match create(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err(format!("{}: no free name for {stem}", dir.display()))
}

/// `frame` as a JPEG in a new file, flipped left to right when
/// `mirrored`, as the preview shows it.
fn save_photo(frame: &Frame, mirrored: bool, to: Option<PathBuf>) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let (path, file) = new_file(to, "PICTURES", "Pictures", "Photo", "jpg")?;
    let mut rgb = Vec::with_capacity(frame.width as usize * frame.height as usize * 3);
    for row in frame.bgra.chunks_exact(frame.width as usize * 4) {
        let pixels = row.as_chunks::<4>().0;
        if mirrored {
            rgb.extend(pixels.iter().rev().flat_map(|p| [p[2], p[1], p[0]]));
        } else {
            rgb.extend(pixels.iter().flat_map(|p| [p[2], p[1], p[0]]));
        }
    }
    let written = (|| -> Result<(), String> {
        let mut w = std::io::BufWriter::new(&file);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 92).encode(&rgb, frame.width, frame.height, image::ExtendedColorType::Rgb8).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;
        drop(w);
        file.sync_all().map_err(|e| e.to_string())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// A command-line capture's answer, printed as JSON, and the program ends
/// (with 1 when it failed).
fn answer(result: Result<(PathBuf, Option<Info>, Option<f64>, bool), String>) {
    let line = match &result {
        Ok((path, info, seconds, mirrored)) => serde_json::json!({
            "path": path,
            "seconds": seconds,
            "bytes": std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
            "mirrored": mirrored,
            "camera": info.as_ref().map(|i| serde_json::json!({ "key": i.key, "name": i.name })),
        }),
        Err(e) => serde_json::json!({ "error": e }),
    };
    println!("{line}");
    crate::FAILED.store(result.is_err(), Ordering::Relaxed);
    olo_kit::quit();
}
