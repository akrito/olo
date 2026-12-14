//! A recording's sound: what the computer plays (the default output's
//! monitor) and the microphone, either or both, mixed into stereo at
//! 48 kHz and encoded as AAC as it comes ([`crate::aac`]), its access
//! units handed to the MP4 ([`Sound::units`]). Screenshot's screen
//! recordings and Camera's videos record with it (feature `sound`). The streams' pieces come on the
//! sound client's thread; a thread of its own mixes and encodes them,
//! woken by each piece (nothing polled). While the recording is paused
//! the sound is dropped too, so the two stay together.

use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};

use crate::aac::{self, Aac};
use olo_system::recording::{COMPUTER, Capture, CaptureStart, RATE};

/// Bits a second of the sound.
pub const BITRATE: u32 = 160_000;

/// Frames (of `aac::FRAME`) every stream has before the mixer is woken:
/// the sound only goes into a file, so it's taken in batches (85 ms), not
/// a wakeup for every piece.
const BATCH: usize = 4;

/// What's recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Nothing,
    Computer,
    Microphone,
    Both,
}

impl Which {
    pub fn parse(s: &str) -> Option<Which> {
        Some(match s {
            "none" | "off" => Which::Nothing,
            "computer" => Which::Computer,
            "microphone" | "mic" => Which::Microphone,
            "both" => Which::Both,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Which::Nothing => "none",
            Which::Computer => "computer",
            Which::Microphone => "microphone",
            Which::Both => "both",
        }
    }
}

/// Each stream's samples (stereo, interleaved) not mixed yet, and how
/// many it has had in all (silence it was filled with too), from the
/// recording's start; and why the microphone was lost, not yet told.
struct Bufs {
    data: Vec<Vec<f32>>,
    had: Vec<usize>,
    lost: Option<String>,
    done: bool,
}

impl Bufs {
    /// Stream `i` filled with silence to `len` samples not yet mixed.
    fn fill(&mut self, i: usize, len: usize) {
        let now = self.data[i].len();
        if len > now {
            self.data[i].resize(len, 0.0);
            self.had[i] += len - now;
        }
    }
}

struct Shared {
    bufs: Mutex<Bufs>,
    woken: Condvar,
}

/// The sound being recorded.
pub struct Sound {
    streams: Vec<Capture>,
    shared: Arc<Shared>,
    /// Access units encoded, not yet in the file.
    out: Arc<Mutex<Vec<Vec<u8>>>>,
    track: aac::Track,
    worker: Option<JoinHandle<()>>,
}

impl Sound {
    /// Start recording `which` from now (`start`, the video's first
    /// moment: a stream that comes later is lined up with silence);
    /// `paused` says when to drop what comes. `what` names the streams in
    /// the sound server ("Recording the screen": "Recording the screen:
    /// the microphone"). `trouble` hears, on the mixer's thread, when the
    /// sound stops reaching the file after it started (its encoder
    /// failed, or [`Sound::start_from`]'s microphone was lost), once.
    pub fn start(which: Which, what: &str, start: Instant, paused: &'static AtomicBool, trouble: impl Fn(String) + Send + 'static) -> Result<Sound, String> {
        Self::start_from(&CaptureStart::default(), which, None, what, start, paused, trouble)
    }

    /// [`Sound::start`] with the microphone the sound server names
    /// `microphone` (`Device::name`), not whichever is the default: the
    /// one a person agreed to. It fails if that microphone isn't there,
    /// or is lost before the recording has started, and the recording
    /// stays on it ([`Capture::start_fixed`]): if the sound server then
    /// moves it elsewhere, the microphone goes away or the server stops,
    /// its sound stops there (filled with silence beside the computer's,
    /// with [`Which::Both`]) and `trouble` hears why, in words a person
    /// can read. (A loss that comes while the other streams start is kept
    /// for the mixer, and told as soon as it runs.)
    pub fn start_from(
        opening: &CaptureStart,
        which: Which,
        microphone: Option<&str>,
        what: &str,
        start: Instant,
        paused: &'static AtomicBool,
        trouble: impl Fn(String) + Send + 'static,
    ) -> Result<Sound, String> {
        let (computer, named) = (format!("{what}: the computer's sound"), format!("{what}: the microphone"));
        // (Each source, and whether it stays fixed: the microphone named.)
        let mic = (microphone, named.as_str(), microphone.is_some());
        let sources: Vec<(Option<&str>, &str, bool)> = match which {
            Which::Nothing => return Err("no sound asked for".into()),
            Which::Computer => vec![(Some(COMPUTER), &computer, false)],
            Which::Microphone => vec![mic],
            Which::Both => vec![(Some(COMPUTER), &computer, false), mic],
        };
        let aac = Aac::new(RATE, 2, BITRATE)?;
        let track = aac.track();
        let n = sources.len();
        let shared = Arc::new(Shared { bufs: Mutex::new(Bufs { data: vec![Vec::new(); n], had: vec![0; n], lost: None, done: false }), woken: Condvar::new() });
        let mut streams = Vec::new();
        for (i, (source, name, fixed)) in sources.into_iter().enumerate() {
            let sh = shared.clone();
            let mut first = true;
            let got = move |samples: &[f32]| {
                if paused.load(Ordering::Relaxed) {
                    return;
                }
                let mut bufs = sh.bufs.lock().unwrap_or_else(|e| e.into_inner());
                if bufs.done {
                    return;
                }
                // Lined up with the video: silence for the time before
                // this stream's first sound (less the piece itself), but
                // what it was given already while it was late.
                if std::mem::take(&mut first) {
                    let before = (start.elapsed().as_secs_f64() * f64::from(RATE)) as usize;
                    let lead = before.saturating_sub(samples.len() / 2) * 2;
                    let missing = lead.saturating_sub(bufs.had[i]);
                    let len = bufs.data[i].len() + missing;
                    bufs.fill(i, len);
                }
                bufs.data[i].extend_from_slice(samples);
                bufs.had[i] += samples.len();
                // (Woken once every stream has a batch, or one has run a
                // second ahead.)
                let have = bufs.data.iter().map(Vec::len).min().unwrap_or(0);
                let ahead = bufs.data[i].len() > have + RATE as usize * 2;
                drop(bufs);
                if have >= BATCH * aac::FRAME * 2 || ahead {
                    sh.woken.notify_one();
                }
            };
            // (The microphone named stays the one recorded; its loss goes
            // to the mixer, which tells `trouble`.)
            let capture = match source {
                Some(mic) if fixed => {
                    let sh = shared.clone();
                    let lost = move |why: String| {
                        sh.bufs.lock().unwrap_or_else(|e| e.into_inner()).lost = Some(why);
                        sh.woken.notify_one();
                    };
                    Capture::start_fixed(opening, mic, 2, name, got, lost)?
                }
                _ => Capture::start_cancellable(opening, source, 2, name, got)?,
            };
            streams.push(capture);
        }
        let out: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let worker = {
            let (shared, out) = (shared.clone(), out.clone());
            std::thread::Builder::new().name("recording sound".into()).spawn(move || mix(aac, &shared, &out, trouble)).map_err(|e| e.to_string())?
        };
        Ok(Sound { streams, shared, out, track, worker: Some(worker) })
    }

    /// The MP4's description of the sound.
    pub fn track(&self) -> &aac::Track {
        &self.track
    }

    /// A handle on the access units encoded so far, for the file.
    pub fn units(&self) -> Arc<Mutex<Vec<Vec<u8>>>> {
        self.out.clone()
    }

    /// Stop: what's left mixed, encoded and handed over.
    pub fn finish(self) {
        drop(self);
    }
}

// The recorder can fail before its worker starts, or return early from
// encoding. In each case close the inputs before draining the mixer.
impl Drop for Sound {
    fn drop(&mut self) {
        self.streams.clear();
        {
            let mut bufs = self.shared.bufs.lock().unwrap_or_else(|e| e.into_inner());
            bufs.done = true;
            self.shared.woken.notify_one();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// The mixer and encoder: whole frames as both streams have them (one
/// falling more than a second behind is filled with silence), the rest
/// at the end.
fn mix(mut aac: Aac, shared: &Shared, out: &Mutex<Vec<Vec<u8>>>, trouble: impl Fn(String)) {
    let mut told = false;
    let frame = aac::FRAME * 2;
    let mut pcm: Vec<i16> = Vec::with_capacity(frame);
    loop {
        let (ready, done, lost) = {
            let mut bufs = shared.bufs.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                // (The microphone lost: told outside the lock.)
                if let Some(why) = bufs.lost.take() {
                    break (Vec::new(), false, Some(why));
                }
                let done = bufs.done;
                let longest = bufs.data.iter().map(Vec::len).max().unwrap_or(0);
                // (A stream that has stalled, or not started: silence for
                // it, a second behind.)
                for i in 0..bufs.data.len() {
                    if longest > bufs.data[i].len() + RATE as usize * 2 || (done && bufs.data[i].len() < longest) {
                        bufs.fill(i, longest);
                    }
                }
                let have = bufs.data.iter().map(Vec::len).min().unwrap_or(0);
                let whole = have / frame * frame;
                if whole >= BATCH * frame || done {
                    let take = if done { have } else { whole };
                    let mut mixed = vec![0f32; take];
                    for b in bufs.data.iter_mut() {
                        for (m, s) in mixed.iter_mut().zip(b.drain(..take)) {
                            *m += s;
                        }
                    }
                    break (mixed, done, None);
                }
                bufs = shared.woken.wait(bufs).unwrap_or_else(|e| e.into_inner());
            }
        };
        if let Some(why) = lost
            && !std::mem::replace(&mut told, true)
        {
            trouble(why);
        }
        let mut units = Vec::new();
        for chunk in ready.chunks(frame) {
            pcm.clear();
            pcm.extend(chunk.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
            // (The last, short, made whole with silence.)
            pcm.resize(frame, 0);
            match aac.encode(&pcm) {
                Ok(Some(au)) => units.push(au),
                Ok(None) => {}
                Err(e) => {
                    if !std::mem::replace(&mut told, true) {
                        trouble(e);
                    }
                }
            }
        }
        if done {
            units.extend(aac.flush().unwrap_or_default());
        }
        out.lock().unwrap_or_else(|e| e.into_inner()).extend(units);
        if done {
            return;
        }
    }
}
