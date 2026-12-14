//! Recording a microphone and playing sound back, over the PulseAudio
//! native protocol (which PipeWire serves too), as [`audio`](crate::audio)
//! talks to the sound server: mono, 48 kHz, 32-bit float, in memory only
//! (nothing is written out). For trying things on the person's own voice
//! (Preferences ▸ Sound ▸ Voice Processing ▸ Try It…): a few seconds
//! recorded ([`Recording`]), then played as one of several takes of the
//! same length, switching between them at the same place ([`Player`]).
//!
//! The streams run on the client's own thread; starting and stopping one
//! is a round trip to the server, so callers do it off their UI thread.

use std::{
    ffi::CString,
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_lite::future::{block_on, or};
use olo_sync::Mutex;
use pulseaudio::{
    AsPlaybackSource, Client, PlaybackStream, RecordSink, RecordStream,
    protocol::{
        self, ChannelMap, PlaybackStreamParams, RecordStreamParams, SampleFormat, SampleSpec,
        stream::{BufferAttr, StreamFlags},
    },
};

/// Samples a second.
pub const RATE: u32 = 48_000;

fn spec() -> SampleSpec {
    SampleSpec { format: SampleFormat::Float32Le, channels: 1, sample_rate: RATE }
}

/// `ms` of sound, in bytes.
fn bytes(ms: u32) -> u32 {
    RATE / 1000 * ms * 4
}

/// The sound server, found as [`audio`](crate::audio) finds it (the
/// crate's own lookup gives up at the first place it isn't).
fn connect() -> Result<Client, String> {
    let path = crate::audio::socket_path().ok_or("no sound server")?;
    let socket = std::os::unix::net::UnixStream::connect(path).map_err(|e| format!("can't reach the sound server: {e}"))?;
    Client::new_unix(c"Olo", socket, Some(crate::audio::cookie())).map_err(|e| format!("can't reach the sound server: {e}"))
}

fn props(name: &str) -> protocol::Props {
    let mut p = protocol::Props::new();
    p.set(protocol::Prop::ApplicationName, CString::new("Olo").unwrap_or_default());
    p.set(protocol::Prop::MediaName, CString::new(name).unwrap_or_default());
    p
}

/// A microphone being recorded.
pub struct Recording {
    got: Arc<Mutex<Vec<f32>>>,
    stream: Option<RecordStream>,
    _client: Client,
}

impl Recording {
    /// Start recording `source` (a source's name, as the sound server has
    /// it; None: the default).
    pub fn start(source: Option<&str>) -> Result<Recording, String> {
        let client = connect()?;
        let got: Arc<Mutex<Vec<f32>>> = Arc::default();
        let sink = {
            let got = got.clone();
            #[cfg(test)]
            let listener = std::thread::current();
            move |data: &[u8]| {
                let mut g = got.lock().unwrap();
                g.extend(data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                #[cfg(test)]
                listener.unpark();
            }
        };
        let params = RecordStreamParams {
            sample_spec: spec(),
            channel_map: ChannelMap::mono(),
            source_name: Some(match source {
                Some(s) => CString::new(s).map_err(|e| e.to_string())?,
                None => protocol::DEFAULT_SOURCE.to_owned(),
            }),
            // 20 ms at a time: a live view keeps up.
            buffer_attr: BufferAttr { fragment_size: bytes(20), ..Default::default() },
            flags: StreamFlags { adjust_latency: true, ..Default::default() },
            props: props("Trying voice processing"),
            ..Default::default()
        };
        let stream = futures_lite::future::block_on(client.create_record_stream(params, sink)).map_err(|e| format!("can't record: {e}"))?;
        Ok(Recording { got, stream: Some(stream), _client: client })
    }

    /// How many samples have come.
    pub fn len(&self) -> usize {
        self.got.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The last `n` samples (fewer at first): for a live view.
    pub fn tail(&self, n: usize) -> Vec<f32> {
        let g = self.got.lock().unwrap();
        g[g.len().saturating_sub(n)..].to_vec()
    }

    /// Stop, with everything recorded.
    pub fn finish(mut self) -> Vec<f32> {
        if let Some(s) = self.stream.take() {
            let _ = futures_lite::future::block_on(s.delete());
        }
        std::mem::take(&mut *self.got.lock().unwrap())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(s) = self.stream.take() {
            let _ = futures_lite::future::block_on(s.delete());
        }
    }
}

/// The default output's monitor: what the computer is playing.
pub const COMPUTER: &str = "@DEFAULT_MONITOR@";

/// Cancel an opening microphone from the window without waiting for a reply.
/// Closing the channel wakes the worker even when the server has gone quiet.
#[derive(Clone)]
pub struct CaptureStart {
    cancel: async_channel::Sender<()>,
    cancelled: async_channel::Receiver<()>,
}

impl Default for CaptureStart {
    fn default() -> Self {
        let (cancel, cancelled) = async_channel::bounded(1);
        Self { cancel, cancelled }
    }
}

const REPLY_LIMIT: Duration = Duration::from_secs(5);

impl CaptureStart {
    pub fn cancel(&self) {
        self.cancel.close();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_closed()
    }

    fn wait<T, E: std::fmt::Display>(&self, reply: impl Future<Output = Result<T, E>>) -> Result<T, String> {
        let stop = async {
            let _ = self.cancelled.recv().await;
            Err("microphone startup cancelled".to_owned())
        };
        let expired = async {
            async_io::Timer::after(REPLY_LIMIT).await;
            Err("the sound server did not answer".to_owned())
        };
        block_on(or(stop, or(expired, async { reply.await.map_err(|e| e.to_string()) })))
    }
}

/// Each capture has its own connection. Shut down both directions on a
/// failed start or an unanswered delete, even if the reactor is still alive.
struct Abort(Option<UnixStream>);

impl Drop for Abort {
    fn drop(&mut self) {
        if let Some(socket) = self.0.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

/// A source recorded as it comes (a screen recording's sound): float
/// samples at [`RATE`], `channels` interleaved, each piece handed to the
/// callback on the client's thread. Stopped when dropped.
pub struct Capture {
    stream: Option<RecordStream>,
    abort: Abort,
    _client: Client,
}

/// The pieces of a record stream as floats.
fn floats(data: &[u8]) -> Vec<f32> {
    data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// A record stream of `source` on a connection of its own: at `rate`, a
/// fragment every `ms`, kept on that source when `no_move`.
fn open(source: Option<&str>, channels: u8, format: (u32, u32), name: &str, start: &CaptureStart, fixed: bool, sink: impl RecordSink) -> Result<Capture, String> {
    let (rate, ms) = format;
    if start.is_cancelled() {
        return Err("microphone startup cancelled".into());
    }
    let path = crate::audio::socket_path().ok_or("no sound server")?;
    let socket = UnixStream::connect(path).map_err(|e| format!("can't reach the sound server: {e}"))?;
    socket.set_read_timeout(Some(REPLY_LIMIT)).map_err(|e| e.to_string())?;
    socket.set_write_timeout(Some(REPLY_LIMIT)).map_err(|e| e.to_string())?;
    let abort = Abort(Some(socket.try_clone().map_err(|e| e.to_string())?));
    let client = Client::new_unix(c"Olo", socket, Some(crate::audio::cookie())).map_err(|e| format!("can't reach the sound server: {e}"))?;
    let params = RecordStreamParams {
        sample_spec: SampleSpec { format: SampleFormat::Float32Le, channels, sample_rate: rate },
        channel_map: if channels == 2 { ChannelMap::stereo() } else { ChannelMap::mono() },
        source_name: Some(match source {
            Some(s) => CString::new(s).map_err(|e| e.to_string())?,
            None => protocol::DEFAULT_SOURCE.to_owned(),
        }),
        buffer_attr: BufferAttr { fragment_size: (rate / 1000 * ms * 4).max(4) * u32::from(channels), ..Default::default() },
        flags: StreamFlags { adjust_latency: true, no_move: fixed, ..Default::default() },
        props: props(name),
        ..Default::default()
    };
    let stream = start.wait(client.create_record_stream(params, sink)).map_err(|e| format!("can't record: {e}"))?;
    Ok(Capture { stream: Some(stream), abort, _client: client })
}

/// Where a fixed capture is.
enum Fixed {
    /// Opened, and not yet checked: its sound is dropped, and a loss is
    /// kept here for [`Capture::start_fixed`] to fail with.
    Checking(Option<String>),
    /// Started: its sound goes to its owner, and a loss to `lost`.
    Recording,
    /// Lost after it started, or refused: nothing more is said.
    Done,
}

/// A fixed capture's sink: its samples go to `got` only while it records
/// the source asked for, and `lost` hears once if that ends after it
/// started.
struct FixedSink<G, L> {
    got: G,
    lost: Option<L>,
    state: Arc<Mutex<Fixed>>,
}

impl<G, L> FixedSink<G, L>
where
    L: FnOnce(String),
{
    fn lose(&mut self, why: &str) {
        let mut state = self.state.lock().unwrap();
        match &mut *state {
            // (Lost before it started: `start_fixed` fails with the first
            // reason.)
            Fixed::Checking(early) => {
                early.get_or_insert_with(|| why.to_owned());
            }
            Fixed::Recording => {
                *state = Fixed::Done;
                drop(state);
                if let Some(lost) = self.lost.take() {
                    lost(why.to_owned());
                }
            }
            Fixed::Done => {}
        }
    }
}

impl<G, L> RecordSink for FixedSink<G, L>
where
    G: FnMut(&[f32]) + Send + 'static,
    L: FnOnce(String) + Send + 'static,
{
    fn write(&mut self, data: &[u8]) {
        // (Before the source is checked, and after it is lost, nothing:
        // never another source's sound. Only this thread ends
        // `Recording`, so it can't end between the look and the call.)
        let recording = matches!(*self.state.lock().unwrap(), Fixed::Recording);
        if recording {
            (self.got)(&floats(data));
        }
    }

    fn moved(&mut self, _to: &protocol::RecordStreamMovedParams) {
        self.lose("the sound server moved the recording to another microphone");
    }

    fn killed(&mut self) {
        self.lose("the microphone was disconnected");
    }

    fn uncertain(&mut self) {
        self.lose("the sound server could not confirm the microphone");
    }

    fn disconnected(&mut self) {
        self.lose("the sound server stopped");
    }
}

impl Capture {
    /// Record `source` (a source's name, [`COMPUTER`], or None for the
    /// default microphone).
    pub fn start(source: Option<&str>, channels: u8, name: &str, got: impl FnMut(&[f32]) + Send + 'static) -> Result<Capture, String> {
        // A fragment every 40 ms: few wakeups, little lag.
        Capture::start_as(source, channels, RATE, 40, name, got)
    }

    /// The same at `rate` samples a second (the server resamples), a
    /// fragment every `ms` (fewer wakeups the longer; a live stream's
    /// lag the shorter).
    pub fn start_as(source: Option<&str>, channels: u8, rate: u32, ms: u32, name: &str, mut got: impl FnMut(&[f32]) + Send + 'static) -> Result<Capture, String> {
        open(source, channels, (rate, ms), name, &CaptureStart::default(), false, move |data: &[u8]| got(&floats(data)))
    }

    /// Like `start`, with cancellation while the server opens the stream.
    pub fn start_cancellable(start: &CaptureStart, source: Option<&str>, channels: u8, name: &str, mut got: impl FnMut(&[f32]) + Send + 'static) -> Result<Capture, String> {
        open(source, channels, (RATE, 40), name, start, false, move |data: &[u8]| got(&floats(data)))
    }

    /// Record the source the sound server names `source` and no other,
    /// as [`Capture::start`] does: a microphone a person agreed to. The
    /// server is asked not to move the stream, and it fails if the server
    /// opens another source, or if the stream is moved or ended before it
    /// returns (with why, in words a person can read; `lost` doesn't hear
    /// of that). Once it has returned, if the server moves the stream all
    /// the same, ends it (the microphone unplugged) or stops, nothing more
    /// reaches `got`, and `lost` hears why once, on the client's thread.
    /// `lost` must not wait for the stream or drop the capture: the
    /// client's thread runs it.
    pub fn start_fixed(start: &CaptureStart, source: &str, channels: u8, name: &str, got: impl FnMut(&[f32]) + Send + 'static, lost: impl FnOnce(String) + Send + 'static) -> Result<Capture, String> {
        let state = Arc::new(Mutex::new(Fixed::Checking(None)));
        let sink = FixedSink { got, lost: Some(lost), state: state.clone() };
        let mut capture = open(Some(source), channels, (RATE, 40), name, start, true, sink)?;
        // Keep an unconfirmed stream out of the normal delete path. On
        // refusal its own connection closes without waiting for the server.
        let stream = capture.stream.take().unwrap();
        let opened = stream.source_name().map(|n| n.to_string_lossy().into_owned());
        if opened.as_deref() != Some(source) {
            return Err(match opened {
                Some(other) => format!("the sound server opened the microphone “{other}”, not “{source}”"),
                None => format!("the sound server didn't say which microphone it opened for “{source}”"),
            });
        }
        // A round trip on the stream's own connection, which carries the
        // earlier notifications in order. An error cannot confirm a source.
        let checked = start.wait(stream.timing_info());
        let mut gate = state.lock().unwrap();
        if let Fixed::Checking(Some(why)) = &mut *gate {
            return Err(std::mem::take(why));
        }
        checked?;
        if start.is_cancelled() {
            return Err("microphone startup cancelled".into());
        }
        *gate = Fixed::Recording;
        drop(gate);
        capture.stream = Some(stream);
        Ok(capture)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(s) = self.stream.take() {
            let expired = async {
                async_io::Timer::after(Duration::from_secs(1)).await;
                false
            };
            if block_on(or(expired, async { s.delete().await.is_ok() })) {
                self.abort.0.take();
            }
        }
    }
}

/// What a [`Player`] and its stream share.
struct Playing {
    takes: Vec<Arc<[f32]>>,
    which: AtomicUsize,
    /// The next sample handed to the server (of every take: they line up).
    at: AtomicUsize,
    done: AtomicBool,
}

/// One of several takes of the same sound playing, switchable at the same
/// place.
pub struct Player {
    playing: Arc<Playing>,
    stream: Option<PlaybackStream>,
    _client: Client,
}

impl Player {
    /// Play take `which` of `takes` from sample `from`, to the default
    /// output.
    pub fn start(takes: Vec<Arc<[f32]>>, which: usize, from: usize) -> Result<Player, String> {
        Player::start_to(
            None,
            takes,
            which,
            from,
            #[cfg(test)]
            None,
        )
    }

    /// [`Player::start`] to output `sink` (a sink's name; None: the
    /// default).
    pub fn start_to(sink: Option<&str>, takes: Vec<Arc<[f32]>>, which: usize, from: usize, #[cfg(test)] mut gate: Option<tests::Switch>) -> Result<Player, String> {
        let client = connect()?;
        let playing = Arc::new(Playing { takes, which: AtomicUsize::new(which), at: AtomicUsize::new(from), done: AtomicBool::new(false) });
        let source = {
            let p = playing.clone();
            move |buf: &mut [u8]| {
                #[cfg(test)]
                if gate.as_ref().is_some_and(|g| p.at.load(Ordering::Relaxed) >= g.sample) {
                    gate.take().unwrap().wait();
                }
                let take = &p.takes[p.which.load(Ordering::Relaxed).min(p.takes.len().saturating_sub(1))];
                let at = p.at.load(Ordering::Relaxed);
                let n = (buf.len() / 4).min(take.len().saturating_sub(at));
                if n == 0 {
                    p.done.store(true, Ordering::Relaxed);
                    return 0;
                }
                for (i, s) in take[at..at + n].iter().enumerate() {
                    buf[i * 4..i * 4 + 4].copy_from_slice(&s.to_le_bytes());
                }
                p.at.store(at + n, Ordering::Relaxed);
                n * 4
            }
        };
        let params = PlaybackStreamParams {
            sample_spec: spec(),
            channel_map: ChannelMap::mono(),
            sink_name: Some(match sink {
                Some(s) => CString::new(s).map_err(|e| e.to_string())?,
                None => protocol::DEFAULT_SINK.to_owned(),
            }),
            // 60 ms ahead at most: a switch is heard at once.
            buffer_attr: BufferAttr { target_length: bytes(60), minimum_request_length: bytes(10), pre_buffering: bytes(20), ..Default::default() },
            flags: StreamFlags { adjust_latency: true, ..Default::default() },
            props: props("Trying voice processing"),
            ..Default::default()
        };
        let stream = futures_lite::future::block_on(client.create_playback_stream(params, source.as_playback_source())).map_err(|e| format!("can't play: {e}"))?;
        Ok(Player { playing, stream: Some(stream), _client: client })
    }

    /// Go on with take `which`, from where it is.
    pub fn choose(&self, which: usize) {
        self.playing.which.store(which, Ordering::Relaxed);
    }

    /// The sample being handed to the server now (heard a moment later).
    pub fn position(&self) -> usize {
        self.playing.at.load(Ordering::Relaxed)
    }

    /// Every sample has been handed over.
    pub fn finished(&self) -> bool {
        self.playing.done.load(Ordering::Relaxed)
    }

    /// Stop at once.
    pub fn stop(mut self) {
        if let Some(s) = self.stream.take() {
            let _ = futures_lite::future::block_on(s.delete());
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(s) = self.stream.take() {
            let _ = futures_lite::future::block_on(s.delete());
        }
    }
}

/// In a private sound server only (`tools/dev/pw-sandbox`, its "talk"
/// sink heard by its "mic"): `eval "$(tools/dev/pw-sandbox DIR env)";
/// cargo test --release -p olo-system recording -- --ignored`.
#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    const HANG_GUARD: Duration = Duration::from_secs(75);

    pub struct Switch {
        pub sample: usize,
        reached: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    }

    impl Switch {
        pub fn wait(self) {
            self.reached.send(()).unwrap();
            self.resume.recv_timeout(HANG_GUARD).expect("waiting for the test to choose a take");
        }
    }

    fn tone(hz: f32, seconds: f32) -> Arc<[f32]> {
        (0..(RATE as f32 * seconds) as usize).map(|i| 0.3 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    /// How much of `hz` is in `x` (its correlation with a sine there).
    fn at(x: &[f32], hz: f32) -> f32 {
        let (mut re, mut im) = (0.0f32, 0.0f32);
        for (i, v) in x.iter().enumerate() {
            let t = std::f32::consts::TAU * hz * i as f32 / RATE as f32;
            re += v * t.cos();
            im += v * t.sin();
        }
        (re * re + im * im).sqrt() / x.len().max(1) as f32
    }

    #[test]
    #[ignore]
    fn records_what_plays_and_switches_takes_in_place() {
        assert!(std::env::var("PULSE_RUNTIME_PATH").is_ok_and(|s| s.starts_with("/var/tmp/")), "only in a pw-sandbox");
        let rec = Recording::start(Some("mic")).expect("recording");
        // Hold the first buffer after the halfway sample until choose
        // returns, even if the test thread missed several buffers.
        let (reached, halfway) = mpsc::channel();
        let (resume, next) = mpsc::channel();
        let gate = Switch { sample: RATE as usize, reached, resume: next };
        let player = Player::start_to(Some("talk"), vec![tone(440.0, 2.0), tone(880.0, 2.0)], 0, 0, Some(gate)).expect("playing");
        halfway.recv_timeout(HANG_GUARD).expect("playback never reached the switch");
        player.choose(1);
        let switched = player.position();
        let recorded = rec.len();
        resume.send(()).unwrap();
        assert!((RATE as usize..RATE as usize * 12 / 10).contains(&switched), "{switched}");

        // The microphone can record silence before playback starts and
        // while the player waits at the gate. Count each take from the
        // earliest sample where we could hear it.
        let guard = std::time::Instant::now();
        let wait = || std::thread::park_timeout(HANG_GUARD.checked_sub(guard.elapsed()).expect("the microphone never recorded both takes"));
        let start = loop {
            if let Some(i) = rec.got.lock().unwrap().iter().position(|v| v.abs() > 0.05) {
                break i;
            }
            wait();
        };
        let next = (start + switched).max(recorded);
        let end = next + 2 * RATE as usize - switched;
        while !player.finished() || rec.len() < end {
            wait();
        }
        let got = rec.finish();
        eprintln!("recorded {} samples; switched at {switched}", got.len());
        // The first half the one tone, the second the other.
        let first = &got[start + 4800..start + switched - 9600];
        let second = &got[next + 9600..end - 4800];
        let (a1, b1, a2, b2) = (at(first, 440.0), at(first, 880.0), at(second, 440.0), at(second, 880.0));
        eprintln!("first: 440 {a1:.3}, 880 {b1:.3}; second: 440 {a2:.3}, 880 {b2:.3}");
        assert!(a1 > 10.0 * b1 && b2 > 10.0 * a2);
    }
}
