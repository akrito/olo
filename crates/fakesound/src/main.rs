//! A sound server for tests: speaks enough of the PulseAudio protocol for
//! Olo's players (olo-preview's `audio`, the sound panel, the AirPods
//! service), plays nothing, and reports
//! what it hears on stderr, a line a second per stream: bytes consumed,
//! whether it's corked, and how loud the samples were (RMS of S16LE, 0 to
//! 32767). Samples are consumed in real time, so positions and latency
//! behave as with a real server.
//!
//! Record streams hear a steady tone, 16-bit or float: 440 Hz from the
//! microphone, 660 Hz from the speaker's monitor (`@DEFAULT_MONITOR@`,
//! what the computer plays), each at about a quarter of full scale (RMS
//! about 5700 of 32767), and the server has one speaker and one
//! microphone, both called "Fake". `FAKESOUND_MIC=FILE` (16-bit
//! little-endian mono at 48 kHz: speech, say) is what the microphone
//! hears instead, from each stream's start, then silence.
//! `FAKESOUND_AIRPODS=AA:BB:CC:DD:EE:FF` adds a pair of AirPods as
//! PipeWire shows them (a Bluetooth output playing AAC at music quality,
//! the default, and their card with its profiles), for Preferences ▸
//! Sound and the AirPods service.
//!
//! The speaker's volume is full, or `FAKESOUND_VOLUME=44` (percent, on
//! the volume's own scale); `FAKESOUND_MUTED=1` mutes it,
//! `FAKESOUND_HARDWARE=1` says its volume is the card's own, and
//! `FAKESOUND_VOLUME_THEN=20@1500` changes it to 20% a second and a
//! half after a client connects (a subscribed client is told, as a
//! server tells it). Each playback stream's own volume is kept (as it
//! was made, and as set since), and its line says what comes out of the
//! speaker: the samples' loudness times the stream's and the speaker's
//! volumes ("out"), and "clipped" where a stream louder than its samples
//! have room for goes to a card whose volume is its own. Subscriptions
//! are taken: a subscribed client is told when the speaker's volume or
//! the default microphone changes, and of nothing else. A client can set
//! the speaker's volume (said, and kept from then on).
//!
//! `FAKESOUND_MICS=2` adds a second microphone, `fake-mic-2` ("Second
//! Fake Microphone"), which hears 880 Hz. `FAKESOUND_VOICE=1` adds Olo's
//! voice processing source (`olo_voice`, as the voice service makes it)
//! and makes it the default microphone. A client can make another
//! microphone the default (said, and kept from then on). Each record
//! stream's line names the microphone it records, the default's name
//! where it asked for the default.
//!
//! A record stream records a source the server has: a microphone, by its
//! name or `@DEFAULT_SOURCE@`, or an output's monitor (`fake.monitor`, or
//! `@DEFAULT_MONITOR@` for the default output's). One asking for any
//! other source is refused (`NoEntity`), and the reply names the source
//! opened. A stream made with `no_move` stays on its source. A test
//! changes the microphones with lines on stdin, one command each, and
//! each change is said on stderr:
//!
//! - `move SOURCE` moves every record stream of another microphone to
//!   microphone SOURCE (it hears SOURCE's tone from then on, and its
//!   client is told), except a stream made with `no_move`, which stays.
//! - `force-move SOURCE` moves those too, as a server that disregards the
//!   flag would.
//! - `unplug SOURCE` takes that microphone away. A stream on it made
//!   with `no_move` is ended (`RecordStreamKilled`), and any other moves
//!   to the default microphone, which becomes `fake-mic` if it was
//!   SOURCE.
//! - `kill-next SOURCE` ends the next record stream of microphone SOURCE
//!   straight after its reply, before the server reads the client's next
//!   request; `move-next SOURCE TO` moves it to microphone TO there,
//!   `no_move` or not. Both test what a client does when its stream is
//!   ended or moved as it opens.
//!
//! A record stream's latency is answered (all zero), and refused for a
//! stream the server ended, as a server does.
//!
//! Stdin at its end, or never open, leaves the server running. A
//! terminal's lines aren't read: a job in the background that read its
//! terminal would be stopped.
//!
//! ```text
//! olo-fakesound /var/tmp/me/fake.sock &
//! PULSE_SERVER=unix:/var/tmp/me/fake.sock olo-viewer song.mp3
//! ```

use olo_sync::Mutex;
use std::{
    collections::HashMap,
    ffi::CString,
    io::{Cursor, IsTerminal, Read},
    os::unix::net::{UnixListener, UnixStream},
    sync::{Arc, Weak},
    time::{Duration, Instant, SystemTime},
};

use pulseaudio::protocol::{self, Command};

const TICK: Duration = Duration::from_millis(10);

struct Stream {
    spec: protocol::SampleSpec,
    attr: protocol::stream::BufferAttr,
    corked: bool,
    buffer: Vec<u8>,
    /// Bytes asked for and not yet sent.
    requested: usize,
    written: i64,
    read: i64,
    drain: Option<u32>,
    /// This second's bytes and sum of squares.
    heard: (usize, f64, u64),
    reported: Instant,
    /// A record stream, and where its tone has got to (in samples).
    record: Option<u64>,
    /// The source it records, and whether it asked to stay on it.
    source: String,
    no_move: bool,
    /// Its tone's pitch.
    hz: f64,
    /// A playback stream's own volume (1.0 as it is).
    level: f64,
    /// This second's loudest sample.
    peak: f64,
}

/// The speaker's volume as a client set it, if one has.
static SET: Mutex<Option<f64>> = Mutex::new(None);
/// The default microphone as a client set it, if one has.
static DEFAULT_MIC: Mutex<Option<String>> = Mutex::new(None);
/// The microphones a line on stdin unplugged.
static UNPLUGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// What lines on stdin armed for the next record stream of a microphone.
static NEXT: Mutex<Vec<(String, Next)>> = Mutex::new(Vec::new());
/// Every client, for the lines on stdin.
static CLIENTS: Mutex<Vec<Weak<Mutex<Client>>>> = Mutex::new(Vec::new());

/// What becomes of a record stream straight after its reply: it is ended,
/// or moved to another microphone.
enum Next {
    End,
    Move(String),
}

/// The default microphone's name: as a client set it, else the voice
/// processing source with `FAKESOUND_VOICE`, else `fake-mic`.
fn default_mic() -> String {
    DEFAULT_MIC.lock().unwrap().clone().unwrap_or_else(|| if set("FAKESOUND_VOICE") { "olo_voice" } else { "fake-mic" }.to_owned())
}

/// The microphones plugged in: index, name, description and the pitch
/// each hears.
fn mics() -> Vec<(u32, &'static str, &'static str, f64)> {
    let mut mics = vec![("fake-mic", "Fake Microphone", 440.0)];
    if std::env::var("FAKESOUND_MICS").is_ok_and(|n| n == "2") {
        mics.push(("fake-mic-2", "Second Fake Microphone", 880.0));
    }
    if set("FAKESOUND_VOICE") {
        mics.push(("olo_voice", "Voice Processing", 440.0));
    }
    let unplugged = UNPLUGGED.lock().unwrap();
    mics.into_iter().enumerate().filter(|(_, m)| !unplugged.iter().any(|u| u == m.0)).map(|(i, (name, description, hz))| (i as u32, name, description, hz)).collect()
}

/// A microphone plugged in, by name: its index and pitch.
fn mic(name: &str) -> Option<(u32, f64)> {
    mics().into_iter().find(|m| m.1 == name).map(|m| (m.0, m.3))
}

/// The default output's name: the AirPods with `FAKESOUND_AIRPODS`.
fn default_sink() -> String {
    airpods().map_or_else(|| "fake".to_owned(), |(_, name, _)| name)
}

/// A source the server has, by name: its index and the pitch it hears (a
/// microphone, or an output's monitor at 660 Hz).
fn source(name: &str) -> Option<(u32, f64)> {
    let sinks = std::iter::once("fake".to_owned()).chain(airpods().map(|(_, name, _)| name));
    mic(name).or_else(|| sinks.zip(100..).find(|(sink, _)| format!("{sink}.monitor") == name).map(|(_, index)| (index, 660.0)))
}

/// A volume's level (1.0 full).
fn level_of(v: &protocol::ChannelVolume) -> f64 {
    let ch = v.channels();
    if ch.is_empty() { 1.0 } else { ch.iter().map(|v| f64::from(v.as_u32())).sum::<f64>() / ch.len() as f64 / f64::from(protocol::Volume::NORM.as_u32()) }
}

/// The speaker's volume `since` a client connected (`FAKESOUND_VOLUME`,
/// `FAKESOUND_VOLUME_THEN`), 1.0 full.
fn speaker_level(since: Instant) -> f64 {
    // (Set by a client: that, from then on.)
    if let Some(set) = *SET.lock().unwrap() {
        return set;
    }
    let percent = |v: &str| v.trim().parse::<f64>().ok().map(|p| p / 100.0);
    if let Some((to, after)) = std::env::var("FAKESOUND_VOLUME_THEN").ok().as_deref().and_then(|t| t.split_once('@'))
        && let (Some(to), Ok(after)) = (percent(to), after.trim().parse::<u64>())
        && since.elapsed() >= Duration::from_millis(after)
    {
        return to;
    }
    std::env::var("FAKESOUND_VOLUME").ok().as_deref().and_then(percent).unwrap_or(1.0)
}

fn set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0")
}

/// The speaker, as a server describes it.
fn speaker(since: Instant) -> protocol::SinkInfo {
    let raw = (speaker_level(since) * f64::from(protocol::Volume::NORM.as_u32())).round() as u32;
    let mut cvolume = protocol::ChannelVolume::empty();
    for _ in 0..2 {
        cvolume.push(protocol::Volume::from_u32_clamped(raw));
    }
    let flags = if set("FAKESOUND_HARDWARE") { protocol::SinkFlags::HW_VOLUME_CTRL } else { protocol::SinkFlags::empty() };
    protocol::SinkInfo { index: 0, name: c"fake".into(), description: Some(c"Fake Speakers".into()), cvolume, muted: set("FAKESOUND_MUTED"), flags, ..Default::default() }
}

struct Client {
    writer: UnixStream,
    version: u16,
    streams: HashMap<u32, Stream>,
    /// When it connected, whether it asked to be told of changes, and
    /// the speaker's volume as it last was.
    since: Instant,
    subscribed: bool,
    speaker: f64,
    /// The default microphone as it was last told.
    mic: String,
}

fn main() {
    olo_crash::install();
    let path = std::env::args().nth(1).expect("usage: olo-fakesound SOCKET");
    let listener = UnixListener::bind(&path).expect("bind");
    eprintln!("fakesound: listening on {path}");
    if !std::io::stdin().is_terminal() {
        std::thread::spawn(|| {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                order(line.trim());
            }
            if set("FAKESOUND_EXIT_AT_EOF") {
                std::process::exit(0);
            }
        });
    }
    let next_channel = Arc::new(Mutex::new(0u32));
    for (n, conn) in listener.incoming().enumerate() {
        let Ok(sock) = conn else { continue };
        let next_channel = next_channel.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(n as u32, sock, &next_channel) {
                eprintln!("fakesound: client {n}: {e}");
            }
            eprintln!("fakesound: client {n} gone");
        });
    }
}

fn serve(id: u32, sock: UnixStream, next_channel: &Mutex<u32>) -> Result<(), String> {
    let client = Arc::new(Mutex::new(Client {
        writer: sock.try_clone().map_err(|e| e.to_string())?,
        version: 13,
        streams: HashMap::new(),
        since: Instant::now(),
        subscribed: false,
        speaker: speaker_level(Instant::now()),
        mic: default_mic(),
    }));
    {
        let mut clients = CLIENTS.lock().unwrap();
        clients.retain(|c| c.strong_count() > 0);
        clients.push(Arc::downgrade(&client));
    }
    {
        let client = Arc::downgrade(&client);
        std::thread::spawn(move || {
            while let Some(c) = client.upgrade() {
                tick(&mut c.lock().unwrap());
                drop(c);
                std::thread::sleep(TICK);
            }
        });
    }
    let mut reader = sock;
    let mut payload = Vec::new();
    loop {
        let desc = protocol::read_descriptor(&mut reader).map_err(|e| e.to_string())?;
        payload.resize(desc.length as usize, 0);
        reader.read_exact(&mut payload).map_err(|e| e.to_string())?;
        let mut c = client.lock().unwrap();
        if desc.channel != u32::MAX {
            if let Some(s) = c.streams.get_mut(&desc.channel) {
                s.buffer.extend_from_slice(&payload);
                s.written += payload.len() as i64;
                s.requested = s.requested.saturating_sub(payload.len());
            }
            continue;
        }
        let version = c.version;
        let (seq, cmd) = Command::read_tag_prefixed(&mut Cursor::new(&payload[..]), version).map_err(|e| e.to_string())?;
        command(id, &mut c, seq, cmd, next_channel).map_err(|e| e.to_string())?;
    }
}

fn command(id: u32, c: &mut Client, seq: u32, cmd: Command, next_channel: &Mutex<u32>) -> Result<(), protocol::ProtocolError> {
    let v = c.version;
    match cmd {
        Command::Auth(p) => {
            c.version = p.version.min(protocol::MAX_VERSION);
            protocol::write_reply_message(&mut c.writer, seq, &protocol::AuthReply { version: c.version, ..Default::default() }, c.version)
        }
        Command::SetClientName(_) => protocol::write_reply_message(&mut c.writer, seq, &protocol::SetClientNameReply { client_id: id }, v),
        Command::CreatePlaybackStream(mut p) => {
            let a = &mut p.buffer_attr;
            if a.max_length == u32::MAX {
                a.max_length = 4 << 20;
            }
            if a.target_length == u32::MAX {
                a.target_length = 128 << 10;
            }
            if a.pre_buffering == u32::MAX {
                a.pre_buffering = a.target_length;
            }
            if a.minimum_request_length == u32::MAX {
                a.minimum_request_length = a.target_length / 8;
            }
            let channel = {
                let mut n = next_channel.lock().unwrap();
                *n += 1;
                *n
            };
            let corked = p.flags.start_corked;
            let level = p.cvolume.as_ref().map_or(1.0, level_of);
            eprintln!(
                "fakesound: stream {channel}: {:?} {} Hz × {}, corked {corked}, at {:.1}% of the speaker's {:.1}%",
                p.sample_spec.format,
                p.sample_spec.sample_rate,
                p.sample_spec.channels,
                level * 100.0,
                speaker_level(c.since) * 100.0
            );
            c.streams.insert(
                channel,
                Stream {
                    spec: p.sample_spec,
                    attr: p.buffer_attr,
                    corked,
                    buffer: Vec::new(),
                    requested: p.buffer_attr.target_length as usize,
                    written: 0,
                    read: 0,
                    drain: None,
                    heard: (0, 0.0, 0),
                    reported: Instant::now(),
                    record: None,
                    source: String::new(),
                    no_move: false,
                    hz: 0.0,
                    level,
                    peak: 0.0,
                },
            );
            let reply = protocol::CreatePlaybackStreamReply {
                channel,
                stream_index: channel,
                sample_spec: p.sample_spec,
                channel_map: p.channel_map,
                buffer_attr: p.buffer_attr,
                requested_bytes: p.buffer_attr.target_length,
                sink_name: Some(c"fake".into()),
                ..Default::default()
            };
            protocol::write_reply_message(&mut c.writer, seq, &reply, v)
        }
        Command::CorkPlaybackStream(p) => {
            if let Some(s) = c.streams.get_mut(&p.channel) {
                s.corked = p.cork;
                eprintln!("fakesound: stream {}: corked {}", p.channel, p.cork);
            }
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::FlushPlaybackStream(ch) => {
            if let Some(s) = c.streams.get_mut(&ch) {
                s.buffer.clear();
                s.read = s.written;
                s.drain = None;
                // (What was asked for and never sent, a drain's, isn't
                // waited for: asked for again, as a server does.)
                s.requested = 0;
                eprintln!("fakesound: stream {ch}: flushed");
            }
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::DrainPlaybackStream(ch) => {
            if let Some(s) = c.streams.get_mut(&ch) {
                s.drain = Some(seq);
            }
            Ok(())
        }
        Command::GetPlaybackLatency(p) => {
            let (playing, write_offset, read_offset) = c.streams.get(&p.channel).map_or((false, 0, 0), |s| (!s.corked, s.written, s.read));
            let now = SystemTime::now();
            let reply = protocol::PlaybackLatency { sink_usec: 0, source_usec: 0, playing, local_time: p.now, remote_time: now, write_offset, read_offset, underrun_for: 0, playing_for: 0 };
            protocol::write_reply_message(&mut c.writer, seq, &reply, v)
        }
        Command::CreateRecordStream(p) => {
            let channel = {
                let mut n = next_channel.lock().unwrap();
                *n += 1;
                *n
            };
            let mut source = p.source_name.as_ref().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if source.is_empty() || source == "@DEFAULT_SOURCE@" {
                source = default_mic();
            } else if source == "@DEFAULT_MONITOR@" {
                source = format!("{}.monitor", default_sink());
            }
            let Some((index, hz)) = self::source(&source) else {
                eprintln!("fakesound: refused a record stream from {source}: there is no such source");
                return protocol::write_error(&mut c.writer, seq, &protocol::PulseError::NoEntity);
            };
            eprintln!("fakesound: record {channel} from {source}: {:?} {} Hz × {}", p.sample_spec.format, p.sample_spec.sample_rate, p.sample_spec.channels);
            c.streams.insert(
                channel,
                Stream {
                    spec: p.sample_spec,
                    attr: p.buffer_attr,
                    corked: p.flags.start_corked,
                    buffer: Vec::new(),
                    requested: 0,
                    written: 0,
                    read: 0,
                    drain: None,
                    heard: (0, 0.0, 0),
                    reported: Instant::now(),
                    record: Some(0),
                    source: source.clone(),
                    no_move: p.flags.no_move,
                    hz,
                    level: 1.0,
                    peak: 0.0,
                },
            );
            let reply = protocol::CreateRecordStreamReply {
                channel,
                stream_index: channel,
                sample_spec: p.sample_spec,
                channel_map: p.channel_map,
                buffer_attr: p.buffer_attr,
                sink_index: index,
                sink_name: if set("FAKESOUND_WRONG_SOURCE") { Some(c"other".into()) } else { CString::new(source.as_str()).ok() },
                ..Default::default()
            };
            let replied = protocol::write_reply_message(&mut c.writer, seq, &reply, v);
            // (Armed by a line on stdin: ended or moved straight after its
            // reply, before the client's next request is read.)
            let armed = {
                let mut next = NEXT.lock().unwrap();
                next.iter().position(|(of, _)| *of == source).map(|i| next.remove(i).1)
            };
            match armed {
                Some(Next::End) => {
                    c.streams.remove(&channel);
                    eprintln!("fakesound: record stream {channel} ended straight after its reply");
                    let _ = protocol::write_command_message(&mut c.writer, u32::MAX, &Command::RecordStreamKilled(channel), v);
                }
                Some(Next::Move(to)) => {
                    if let Some((index, hz)) = mic(&to)
                        && let Some(s) = c.streams.get_mut(&channel)
                    {
                        move_to(&mut c.writer, v, channel, s, &to, index, hz);
                    }
                }
                None => {}
            }
            replied
        }
        Command::GetRecordLatency(p) => {
            // (A stream the server ended is one it doesn't have.)
            let Some(s) = c.streams.get(&p.channel) else {
                return protocol::write_error(&mut c.writer, seq, &protocol::PulseError::NoEntity);
            };
            if set("FAKESOUND_HOLD_LATENCY") {
                eprintln!("fakesound: holding latency for client {id}");
                return Ok(());
            }
            if set("FAKESOUND_REFUSE_LATENCY") {
                return protocol::write_error(&mut c.writer, seq, &protocol::PulseError::NoEntity);
            }
            let reply = protocol::RecordLatency { sink_usec: 0, source_usec: 0, playing: !s.corked, local_time: p.now, remote_time: SystemTime::now(), write_offset: 0, read_offset: 0 };
            protocol::write_reply_message(&mut c.writer, seq, &reply, v)
        }
        Command::CorkRecordStream(p) => {
            if let Some(s) = c.streams.get_mut(&p.channel) {
                s.corked = p.cork;
            }
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::Subscribe(_) => {
            c.subscribed = true;
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::GetSinkInfo(_) => protocol::write_reply_message(&mut c.writer, seq, &speaker(c.since), v),
        Command::SetSinkVolume(p) => {
            let to = level_of(&p.volume);
            eprintln!("fakesound: the speaker's volume set to {:.1}% (it was {:.1}%)", to * 100.0, speaker_level(c.since) * 100.0);
            *SET.lock().unwrap() = Some(to);
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::SetSinkInputVolume(p) => {
            if let Some(s) = c.streams.get_mut(&p.index) {
                s.level = level_of(&p.volume);
                eprintln!("fakesound: stream {}: now at {:.1}% of the speaker's {:.1}%", p.index, s.level * 100.0, speaker_level(c.since) * 100.0);
            }
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::GetCardInfoList => {
            let cards: Vec<protocol::CardInfo> = airpods()
                .map(|(addr, name, _)| {
                    let mut props = protocol::Props::new();
                    props.set_bytes(c"api.bluez5.address", format!("{addr}\0"));
                    let profile = |n: &str, d: &str| protocol::CardProfileInfo {
                        name: std::ffi::CString::new(n).unwrap(),
                        description: Some(std::ffi::CString::new(d).unwrap()),
                        priority: 0,
                        available: 1,
                        num_sinks: 1,
                        num_sources: u32::from(n.starts_with("headset")),
                    };
                    protocol::CardInfo {
                        index: 1,
                        name: std::ffi::CString::new(name.replace("output", "card").trim_end_matches(".1")).unwrap(),
                        props,
                        profiles: vec![profile("a2dp-sink", "High Fidelity Playback (A2DP Sink, codec AAC)"), profile("headset-head-unit", "Headset Head Unit (HSP/HFP, codec mSBC)")],
                        active_profile: Some(c"a2dp-sink".into()),
                        owner_module_index: None,
                        driver: None,
                        ports: Vec::new(),
                    }
                })
                .into_iter()
                .collect();
            protocol::write_reply_message(&mut c.writer, seq, &cards, v)
        }
        Command::GetServerInfo => {
            let default = CString::new(default_sink()).unwrap_or_default();
            let mic = std::ffi::CString::new(default_mic()).unwrap_or_default();
            let reply = protocol::ServerInfo { server_name: Some(c"fakesound".into()), default_sink_name: Some(default), default_source_name: Some(mic), ..Default::default() };
            protocol::write_reply_message(&mut c.writer, seq, &reply, v)
        }
        Command::GetSinkInfoList => {
            let mut sinks = vec![speaker(c.since)];
            if let Some((addr, name, desc)) = airpods() {
                let mut props = protocol::Props::new();
                props.set_bytes(c"api.bluez5.address", format!("{addr}\0"));
                props.set_bytes(c"api.bluez5.codec", "aac\0");
                props.set_bytes(c"api.bluez5.profile", "a2dp-sink\0");
                sinks.push(protocol::SinkInfo {
                    index: 1,
                    name: std::ffi::CString::new(name).unwrap(),
                    description: Some(std::ffi::CString::new(desc).unwrap()),
                    props,
                    cvolume: protocol::ChannelVolume::norm(2),
                    ..Default::default()
                });
            }
            protocol::write_reply_message(&mut c.writer, seq, &sinks, v)
        }
        Command::GetSourceInfoList => {
            let sources: Vec<protocol::SourceInfo> = mics()
                .into_iter()
                .map(|(index, name, description, _)| protocol::SourceInfo {
                    index,
                    name: std::ffi::CString::new(name).unwrap(),
                    description: Some(std::ffi::CString::new(description).unwrap()),
                    cvolume: protocol::ChannelVolume::norm(1),
                    ..Default::default()
                })
                .collect();
            protocol::write_reply_message(&mut c.writer, seq, &sources, v)
        }
        Command::SetDefaultSource(name) => {
            let name = name.to_string_lossy().into_owned();
            if mic(&name).is_none() {
                return protocol::write_error(&mut c.writer, seq, &protocol::PulseError::NoEntity);
            }
            eprintln!("fakesound: the default microphone set to {name}");
            *DEFAULT_MIC.lock().unwrap() = Some(name);
            protocol::write_ack_message(&mut c.writer, seq)
        }
        Command::DeleteRecordStream(ch) | Command::DeletePlaybackStream(ch) => {
            if c.streams.remove(&ch).is_some_and(|s| s.record.is_some()) && set("FAKESOUND_HOLD_DELETE") {
                eprintln!("fakesound: holding delete for client {id}");
                return Ok(());
            }
            protocol::write_ack_message(&mut c.writer, seq)
        }
        other => {
            eprintln!("fakesound: not implemented: {:?}", other.tag());
            protocol::write_error(&mut c.writer, seq, &protocol::PulseError::NotImplemented)
        }
    }
}

/// A line on stdin: `move`, `force-move` or `unplug` a microphone, done
/// to every client's record streams, or `kill-next` or `move-next`,
/// armed for the next record stream of one.
fn order(line: &str) {
    let (word, name) = line.split_once(' ').map_or((line, ""), |(w, n)| (w, n.trim()));
    match word {
        "default" if mic(name).is_some() => {
            *DEFAULT_MIC.lock().unwrap() = Some(name.to_owned());
            eprintln!("fakesound: the default microphone set to {name}");
        }
        "move" | "force-move" => {
            let Some((index, hz)) = mic(name) else {
                eprintln!("fakesound: can't move to {name}: there is no such microphone");
                return;
            };
            for client in clients() {
                let mut c = client.lock().unwrap();
                let Client { writer, streams, version, .. } = &mut *c;
                for (&ch, s) in streams.iter_mut() {
                    // (A monitor's stream isn't a microphone's.)
                    if s.record.is_none() || s.source.ends_with(".monitor") || s.source == name {
                        continue;
                    }
                    if s.no_move && word == "move" {
                        eprintln!("fakesound: record stream {ch} stays on {}: it asked not to be moved", s.source);
                    } else {
                        move_to(writer, *version, ch, s, name, index, hz);
                    }
                }
            }
        }
        "kill-next" | "move-next" => {
            let (of, to) = name.split_once(' ').map_or((name, ""), |(of, to)| (of, to.trim()));
            if mic(of).is_none() || (word == "move-next" && mic(to).is_none()) {
                eprintln!("fakesound: can't arm {line}: there is no such microphone");
                return;
            }
            let next = if word == "kill-next" { Next::End } else { Next::Move(to.to_owned()) };
            let message = match &next {
                Next::End => format!("fakesound: the next record stream of {of} will be ended straight after its reply"),
                Next::Move(to) => format!("fakesound: the next record stream of {of} will be moved to {to} straight after its reply"),
            };
            NEXT.lock().unwrap().push((of.to_owned(), next));
            eprintln!("{message}");
        }
        "unplug" => {
            if mic(name).is_none() {
                eprintln!("fakesound: can't unplug {name}: there is no such microphone");
                return;
            }
            UNPLUGGED.lock().unwrap().push(name.to_owned());
            eprintln!("fakesound: {name} unplugged");
            // (The default unplugged: `fake-mic`, unless that is the one
            // gone, then the first left.)
            if default_mic() == name {
                let next = mics().first().map(|m| m.1.to_owned());
                eprintln!("fakesound: the default microphone is now {}", next.as_deref().unwrap_or("none"));
                *DEFAULT_MIC.lock().unwrap() = next;
            }
            let to = default_mic();
            let to = mic(&to).map(|(index, hz)| (to, index, hz));
            for client in clients() {
                let mut c = client.lock().unwrap();
                let Client { writer, streams, version, .. } = &mut *c;
                let mut ended = Vec::new();
                for (&ch, s) in streams.iter_mut() {
                    if s.record.is_none() || s.source != name {
                        continue;
                    }
                    match &to {
                        Some((to, index, hz)) if !s.no_move => move_to(writer, *version, ch, s, to, *index, *hz),
                        _ => ended.push(ch),
                    }
                }
                for ch in ended {
                    streams.remove(&ch);
                    eprintln!("fakesound: record stream {ch} ended: {name} was unplugged");
                    let _ = protocol::write_command_message(writer, u32::MAX, &Command::RecordStreamKilled(ch), *version);
                }
            }
        }
        "" => {}
        _ => eprintln!("fakesound: no such command: {line}"),
    }
}

/// The clients connected now.
fn clients() -> Vec<Arc<Mutex<Client>>> {
    CLIENTS.lock().unwrap().iter().filter_map(Weak::upgrade).collect()
}

/// Record stream `ch` moved to microphone `to`, and its client told, as
/// a server tells it: everything sent after that is `to`'s sound. A
/// block of it goes at once, before the line that says so, so a test
/// that reads the line knows the new source's sound was sent.
fn move_to(writer: &mut UnixStream, version: u16, ch: u32, s: &mut Stream, to: &str, index: u32, hz: f64) {
    let from = std::mem::replace(&mut s.source, to.to_owned());
    s.hz = hz;
    let moved = protocol::RecordStreamMovedParams {
        stream_index: ch,
        device_index: index,
        device_name: CString::new(to).unwrap_or_default(),
        device_suspended: false,
        buffer_attr: s.attr,
        configured_source_latency: 0,
    };
    let _ = protocol::write_command_message(writer, u32::MAX, &Command::RecordStreamMoved(moved), version);
    if let Some(block) = record_block(s) {
        let _ = protocol::write_memblock(writer, ch, &block, 0);
    }
    eprintln!("fakesound: record stream {ch} moved from {from} to {to}");
}

/// `FAKESOUND_AIRPODS`'s pair: address, the output's name and description.
fn airpods() -> Option<(String, String, String)> {
    let addr = std::env::var("FAKESOUND_AIRPODS").ok().filter(|a| !a.is_empty())?;
    let name = format!("bluez_output.{}.1", addr.replace(':', "_"));
    Some((addr, name, "AirPods Pro".to_owned()))
}

/// `FAKESOUND_MIC`'s sound, read once (-1..1, 48 kHz).
fn mic_sound() -> Option<&'static [f32]> {
    static SOUND: std::sync::OnceLock<Option<Vec<f32>>> = std::sync::OnceLock::new();
    SOUND
        .get_or_init(|| {
            let file = std::env::var_os("FAKESOUND_MIC")?;
            let bytes = std::fs::read(&file).map_err(|e| eprintln!("fakesound: FAKESOUND_MIC: {e}")).ok()?;
            Some(bytes.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0).collect())
        })
        .as_deref()
}

/// Consume a tick's worth of each playing stream, ask for more, report.
fn tick(c: &mut Client) {
    let v = c.version;
    let mut out = Vec::new();
    // The speaker's volume changed: said, to one who asked to be told.
    let speaker = speaker_level(c.since);
    let hardware = set("FAKESOUND_HARDWARE");
    if speaker != c.speaker {
        c.speaker = speaker;
        eprintln!("fakesound: the speaker's volume is now {:.1}%", speaker * 100.0);
        if c.subscribed {
            out.push(Out::Changed);
        }
    }
    // The default microphone changed: said to one who asked, as a server
    // tells of a change of its own.
    let mic = default_mic();
    if mic != c.mic {
        c.mic = mic;
        if c.subscribed {
            out.push(Out::ServerChanged);
        }
    }
    for (&ch, s) in c.streams.iter_mut() {
        let frame = s.spec.format.bytes_per_sample() * s.spec.channels as usize;
        let per_tick = (s.spec.sample_rate as usize * frame) as u128 * TICK.as_millis() / 1000;
        if s.record.is_some() {
            if let Some(block) = record_block(s) {
                out.push(Out::Block(ch, block));
            }
            continue;
        }
        if !s.corked {
            let n = (per_tick as usize).min(s.buffer.len()) / frame.max(1) * frame;
            if s.spec.format == protocol::SampleFormat::S16Le {
                for p in s.buffer[..n].as_chunks::<2>().0 {
                    let x = i16::from_le_bytes(*p) as f64;
                    s.heard.1 += x * x;
                    s.heard.2 += 1;
                    s.peak = s.peak.max(x.abs());
                }
            }
            s.buffer.drain(..n);
            s.read += n as i64;
            s.heard.0 += n;
            if s.buffer.is_empty()
                && let Some(seq) = s.drain.take()
            {
                eprintln!("fakesound: stream {ch}: drained");
                out.push(Out::Ack(seq));
            }
            let want = (s.attr.target_length as usize).saturating_sub(s.buffer.len() + s.requested);
            if s.drain.is_none() && want >= (s.attr.minimum_request_length as usize).max(1) {
                s.requested += want;
                out.push(Out::Request(ch, want as u32));
            }
        }
        if s.reported.elapsed() >= Duration::from_secs(1) {
            let rms = if s.heard.2 > 0 { (s.heard.1 / s.heard.2 as f64).sqrt() } else { 0.0 };
            // What comes out of the speaker (muted: nothing), and whether
            // the stream's own loudness clipped on the way to a card
            // that turns it down itself.
            let muted = set("FAKESOUND_MUTED");
            let came = if muted { 0.0 } else { rms * (s.level * speaker).powi(3) };
            let clipped = hardware && s.peak * s.level.powi(3) > 32767.5;
            eprintln!("fakesound: stream {ch}: {} bytes, rms {rms:.0}, out {came:.1}{}{}", s.heard.0, if clipped { ", clipped" } else { "" }, if s.corked { ", corked" } else { "" });
            s.heard = (0, 0.0, 0);
            s.peak = 0.0;
            s.reported = Instant::now();
        }
    }
    for o in out {
        let _ = match o {
            Out::Ack(seq) => protocol::write_ack_message(&mut c.writer, seq),
            Out::Changed => {
                let event = protocol::SubscriptionEvent { event_facility: protocol::SubscriptionEventFacility::Sink, event_type: protocol::SubscriptionEventType::Changed, index: Some(0) };
                protocol::write_command_message(&mut c.writer, u32::MAX, &Command::SubscribeEvent(event), v)
            }
            Out::ServerChanged => {
                let event = protocol::SubscriptionEvent { event_facility: protocol::SubscriptionEventFacility::Server, event_type: protocol::SubscriptionEventType::Changed, index: None };
                protocol::write_command_message(&mut c.writer, u32::MAX, &Command::SubscribeEvent(event), v)
            }
            Out::Block(channel, block) => protocol::write_memblock(&mut c.writer, channel, &block, 0),
            Out::Request(channel, length) => protocol::write_command_message(&mut c.writer, u32::MAX, &Command::Request(protocol::Request { channel, length }), v),
        };
    }
}

/// A tick's worth of record stream `s`'s sound (none while it's corked).
fn record_block(s: &mut Stream) -> Option<Vec<u8>> {
    let t = s.record.as_mut()?;
    let float = s.spec.format == protocol::SampleFormat::Float32Le;
    if s.corked || !(float || s.spec.format == protocol::SampleFormat::S16Le) {
        return None;
    }
    let frame = s.spec.format.bytes_per_sample() * s.spec.channels as usize;
    let per_tick = (s.spec.sample_rate as usize * frame) as u128 * TICK.as_millis() / 1000;
    let frames = per_tick as usize / frame.max(1);
    let mut block = Vec::with_capacity(frames * frame);
    // The microphone's own sound, if it has one (at the stream's rate,
    // picked from 48 kHz).
    let voice = if s.hz == 440.0 { mic_sound() } else { None };
    for _ in 0..frames {
        let x = match voice {
            Some(v) => f64::from(v.get((*t * 48_000 / u64::from(s.spec.sample_rate)) as usize).copied().unwrap_or(0.0)) * 32767.0,
            None => (*t as f64 * s.hz * std::f64::consts::TAU / s.spec.sample_rate as f64).sin() * 8000.0,
        };
        for _ in 0..s.spec.channels {
            if float {
                block.extend_from_slice(&((x / 32768.0) as f32).to_le_bytes());
            } else {
                block.extend_from_slice(&(x as i16).to_le_bytes());
            }
        }
        *t += 1;
    }
    Some(block)
}

enum Out {
    Ack(u32),
    Changed,
    ServerChanged,
    Request(u32, u32),
    Block(u32, Vec<u8>),
}
