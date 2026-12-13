//! A video being recorded: H.264 from OpenH264 on the processor, with the
//! microphone in AAC, into an MP4. It runs on a thread of its own, so the
//! camera's thread never waits for the encoder: a frame that comes while
//! the encoder is busy is passed over, and the frame before it is shown
//! for longer.

use std::{
    fs::File,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use olo_camera::Frame;

/// Milliseconds: the MP4's ticks.
const TIMESCALE: u32 = 1000;
/// The last frame's length, a 30th of a second.
const LAST: u32 = 33;

/// Never set: Camera's recordings aren't paused.
static NEVER: AtomicBool = AtomicBool::new(false);

/// Where the camera's thread puts frames for the recorder.
pub struct Feed {
    frames: SyncSender<(Instant, Frame)>,
}

impl Feed {
    /// `f`, taken now, unless the recorder is still busy with the last.
    pub fn give(&self, f: &Frame) {
        let _ = self.frames.try_send((Instant::now(), f.clone()));
    }
}

/// A recording under way.
pub struct Recording {
    pub path: PathBuf,
    pub started: Instant,
    /// Frames in the file so far.
    pub frames: Arc<AtomicU32>,
    /// Recorded without sound: why.
    pub silent: Option<String>,
    /// Flipped left to right.
    pub mirrored: bool,
    worker: JoinHandle<Result<(), String>>,
}

/// What a recording left: its file, how long it is, and whether it is
/// flipped left to right.
#[derive(Debug, Clone)]
pub struct Saved {
    pub path: PathBuf,
    pub seconds: f64,
    pub mirrored: bool,
}

impl Recording {
    /// Starts a recording into `file` (made new at `path`), `size` as the
    /// camera streams, with the microphone when `sound`, flipped left to
    /// right when `mirrored`. The feed goes to the camera's thread;
    /// dropping it ends the recording. `trouble` hears, on another
    /// thread, if the sound stops reaching the file once it has started.
    pub fn start(path: PathBuf, file: File, size: (u32, u32), sound: bool, mirrored: bool, trouble: impl Fn(String) + Send + 'static) -> Result<(Recording, Feed), String> {
        let (w, h) = size;
        let mut encoder = olo_video::H264::for_camera(w, h, 30)?;
        encoder.mirror(mirrored);
        let mut mp4 = olo_video::Mp4::create_in(file, w, h, TIMESCALE, olo_video::Codec::H264).map_err(|e| e.to_string())?;
        mp4.mark_olo();
        let started = Instant::now();
        let (sound, silent) = if sound {
            match olo_video::sound::Sound::start(olo_video::sound::Which::Microphone, "Camera", started, &NEVER, trouble) {
                Ok(s) => (Some(s), None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, None)
        };
        let (tx, rx) = sync_channel(1);
        let frames = Arc::new(AtomicU32::new(0));
        let counted = frames.clone();
        let worker = std::thread::Builder::new().name("camera-recording".into()).spawn(move || encode(rx, encoder, mp4, sound, &counted)).map_err(|e| e.to_string())?;
        Ok((Recording { path, started, frames, silent, mirrored, worker }, Feed { frames: tx }))
    }

    /// Waits for the file to be finished (its feed dropped first).
    pub fn finish(self) -> Result<Saved, String> {
        let Recording { path, frames, mirrored, worker, .. } = self;
        worker.join().map_err(|_| "the recorder stopped".to_owned())??;
        let seconds = if frames.load(Ordering::Relaxed) > 0 { olo_video::read::Video::open(&path).map(|v| v.seconds()).unwrap_or_default() } else { 0.0 };
        Ok(Saved { path, seconds, mirrored })
    }
}

/// The recorder: each frame encoded as it comes, added to the file when
/// the next comes (its length is the time between them), the sound's
/// access units beside them; the file finished once the feed is gone.
fn encode(rx: Receiver<(Instant, Frame)>, mut encoder: olo_video::H264, mut mp4: olo_video::Mp4, sound: Option<olo_video::sound::Sound>, frames: &AtomicU32) -> Result<(), String> {
    let (w, h) = encoder.size();
    let units = sound.as_ref().map(|s| s.units());
    if let Some(s) = &sound {
        mp4.with_sound(s.track(), olo_system::recording::RATE, olo_video::sound::BITRATE);
    }
    let add_sound = |mp4: &mut olo_video::Mp4| -> Result<(), String> {
        let Some(units) = &units else { return Ok(()) };
        let got = std::mem::take(&mut *units.lock().unwrap_or_else(|e| e.into_inner()));
        got.iter().try_for_each(|au| mp4.add_sound(au).map_err(|e| e.to_string()))
    };
    // The frame encoded and waiting for its length.
    let mut held: Option<(Instant, Vec<u8>, bool)> = None;
    loop {
        let (at, f) = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(got) => got,
            // (No frame for a second: the sound goes on into the file.)
            Err(RecvTimeoutError::Timeout) => {
                add_sound(&mut mp4)?;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if (f.width, f.height) != (w, h) {
            continue;
        }
        let (coded, key) = encoder.encode(&f.bgra, w as usize * 4, olo_video::Order::Bgra)?;
        if coded.is_empty() {
            continue;
        }
        if let Some((then, data, key)) = held.replace((at, coded, key)) {
            let ms = at.duration_since(then).as_millis().clamp(1, u128::from(u32::MAX)) as u32;
            mp4.add(&data, key, ms).map_err(|e| e.to_string())?;
            frames.fetch_add(1, Ordering::Relaxed);
        }
        add_sound(&mut mp4)?;
    }
    if let Some((_, data, key)) = held {
        mp4.add(&data, key, LAST).map_err(|e| e.to_string())?;
        frames.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(s) = sound {
        s.finish();
    }
    add_sound(&mut mp4)?;
    mp4.finish().map_err(|e| e.to_string())
}
