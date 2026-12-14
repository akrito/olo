//! A microphone recorded as a fixed source (`olo_system::recording::
//! Capture::start_fixed`, how Camera records the microphone a person
//! agreed to) against the stand-in sound server (`olo-fakesound`, with its
//! second microphone). The stream stays on that microphone when the
//! server is asked to move it. When the server moves it all the same, the
//! microphone is unplugged or the server stops, its owner hears why once
//! and gets no sound after that. Asking for a microphone the server
//! doesn't have fails, and so does a stream the server ends or moves as
//! it opens, with why. Only a child with a private socket receives a server address.

#[path = "../../../tools/dev/test_child.rs"]
mod test_child;
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use olo_system::recording::{Capture, RATE};

/// One guard for the case, including startup and both children.
const HANG_GUARD: Duration = Duration::from_secs(75);

/// A quarter of a second of sound, enough to tell 880 Hz from 440 Hz.
const WINDOW: usize = RATE as usize / 4;

// The parent owns both children. The client talks to the server over a
// socket pair on stdin, so neither needs a public control endpoint.
struct Server(BufReader<UnixStream>);

impl Server {
    fn until(&mut self, wanted: impl Fn(&str) -> bool) -> String {
        for line in (&mut self.0).lines() {
            let line = line.unwrap();
            if wanted(&line) {
                return line;
            }
        }
        panic!("the sound server stopped before answering");
    }

    fn tell(&mut self, command: &str) {
        writeln!(self.0.get_mut(), "{command}").unwrap();
    }

    fn stop(&self) {
        self.0.get_ref().shutdown(std::net::Shutdown::Write).unwrap();
    }
}

struct Peer(Child, Instant);
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        test_child::wait(&mut self.0, self.1);
    }
}

/// What a capture hands its owner, in the order it comes.
enum Heard {
    Samples(Vec<f32>),
    Lost(String),
}

/// A fixed capture of `mic`, mono, and what it hands over.
fn record(mic: &str) -> (Result<Capture, String>, Receiver<Heard>) {
    let (heard, from) = mpsc::channel();
    let lost = heard.clone();
    let capture = Capture::start_fixed(
        &Default::default(),
        mic,
        1,
        "Fixed source test",
        move |s| {
            let _ = heard.send(Heard::Samples(s.to_vec()));
        },
        move |why| {
            let _ = lost.send(Heard::Lost(why));
        },
    );
    (capture, from)
}

/// The next `WINDOW` samples or more, the microphone not lost on the way.
fn window(from: &Receiver<Heard>) -> Vec<f32> {
    let mut got = Vec::new();
    while got.len() < WINDOW {
        match from.recv().expect("no sound came") {
            Heard::Samples(s) => got.extend(s),
            Heard::Lost(why) => panic!("the microphone was lost: {why}"),
        }
    }
    got
}

/// What a capture hands over from now until its sink is gone (its
/// stream deleted or refused, or its connection ended): how many samples
/// came before the microphone was lost, why it was lost, each time that
/// was said, and how many samples came after.
fn rest(from: &Receiver<Heard>) -> (usize, Vec<String>, usize) {
    let (mut before, mut lost, mut after) = (0, Vec::new(), 0);
    loop {
        match from.recv() {
            Ok(Heard::Lost(why)) => lost.push(why),
            Ok(Heard::Samples(s)) if lost.is_empty() => before += s.len(),
            Ok(Heard::Samples(s)) => after += s.len(),
            Err(_) => return (before, lost, after),
        }
    }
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

/// `x` is fake-mic-2's 880 Hz, with nothing of fake-mic's 440 Hz.
fn second_mic(x: &[f32], when: &str) {
    let (ours, other) = (at(x, 880.0), at(x, 440.0));
    assert!(ours > 0.05 && ours > 10.0 * other, "{when}: 880 Hz {ours:.4}, 440 Hz {other:.4}");
}

#[test]
fn a_fixed_microphone_stays_or_is_lost_and_never_swapped() {
    if std::env::var_os("FIXED_SOURCE_CLIENT").is_some() {
        let pipe = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
        let mut server = Server(BufReader::new(UnixStream::from(pipe)));
        server.until(|l| l.starts_with("fakesound: listening"));
        if let Ok(fault) = std::env::var("RECORD_FAULT") {
            let (answer, heard) = record("fake-mic");
            let reason = answer.err().expect("an unconfirmed microphone started");
            match fault.as_str() {
                "FAKESOUND_WRONG_SOURCE" => assert!(reason.contains("other"), "{reason}"),
                "FAKESOUND_HOLD_LATENCY" => assert!(reason.contains("did not answer"), "{reason}"),
                _ => assert!(!reason.is_empty()),
            }
            assert_eq!(rest(&heard), (0, vec![], 0));
        } else {
            exercise(server);
        }
        return;
    }

    let deadline = Instant::now() + HANG_GUARD;
    for fault in [None, Some("FAKESOUND_REFUSE_LATENCY"), Some("FAKESOUND_HOLD_LATENCY"), Some("FAKESOUND_WRONG_SOURCE")] {
        run_case(deadline, fault);
    }
}

fn run_case(deadline: Instant, fault: Option<&str>) {
    let dir = test_dir::new("mic");
    let socket = dir.path().join("sound.sock");
    let (control, remote) = UnixStream::pair().unwrap();
    let fake = Command::new(env!("CARGO_BIN_EXE_olo-fakesound"))
        .arg(&socket)
        .env_clear()
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path())
        .envs(fault.map(|flag| (flag, "1")))
        .env("FAKESOUND_MICS", "2")
        .env("FAKESOUND_EXIT_AT_EOF", "1")
        .stdin(OwnedFd::from(control.try_clone().unwrap()))
        .stderr(OwnedFd::from(control))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut server = Peer(fake, deadline);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_fixed_microphone_stays_or_is_lost_and_never_swapped", "--nocapture"])
        .env_clear()
        .envs(fault.map(|flag| ("RECORD_FAULT", flag)))
        .env("FIXED_SOURCE_CLIENT", "1")
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path())
        .env("PULSE_SERVER", format!("unix:{}", socket.display()))
        .env("PULSE_RUNTIME_PATH", dir.path())
        .stdin(OwnedFd::from(remote))
        .spawn()
        .unwrap();
    assert!(test_child::wait(&mut child, deadline).success());
    assert!(test_child::wait(&mut server.0, deadline).success());
}

fn exercise(mut server: Server) {
    // A microphone the server doesn't have fails, and nothing else is
    // recorded in its place.
    let (missing, _) = record("no-such-mic");
    assert!(missing.is_err(), "a microphone the server doesn't have was recorded");
    server.until(|l| l.contains("refused a record stream from no-such-mic"));

    // Ended or moved by the server straight after it opened, before
    // `start_fixed` returned: it fails with why, `lost` doesn't hear of
    // it, and no sound was handed over.
    server.tell("kill-next fake-mic-2");
    server.until(|l| l.contains("the next record stream of fake-mic-2 will be ended"));
    let (early, from) = record("fake-mic-2");
    server.until(|l| l.contains("ended straight after its reply"));
    assert_eq!(early.err().as_deref(), Some("the microphone was disconnected"));
    assert_eq!(rest(&from), (0, Vec::new(), 0), "what an ended start handed over");
    server.tell("move-next fake-mic-2 fake-mic");
    server.until(|l| l.contains("the next record stream of fake-mic-2 will be moved"));
    let (early, from) = record("fake-mic-2");
    server.until(|l| l.contains("moved from fake-mic-2 to fake-mic"));
    assert_eq!(early.err().as_deref(), Some("the sound server moved the recording to another microphone"));
    assert_eq!(rest(&from), (0, Vec::new(), 0), "what a moved start handed over");

    let (fixed, from) = record("fake-mic-2");
    let fixed = fixed.expect("recording fake-mic-2");
    second_mic(&window(&from), "at first");

    // Asked to move every microphone's recording to fake-mic, the server
    // leaves this one where it is.
    server.tell("move fake-mic");
    let said = server.until(|l| l.contains("record stream") && l.contains("fake-mic-2"));
    assert!(said.contains("stays on fake-mic-2"), "{said}");
    second_mic(&window(&from), "after the move was refused");

    // Moved all the same, as a server that disregards the request would,
    // and a block of fake-mic's sound sent after the move: the owner
    // hears why once, and none of fake-mic's sound reaches it. (Dropping
    // the capture deletes its stream, a round trip on the same socket, so
    // whatever the server sent before has been handed over by then, and
    // its sink is let go.)
    server.tell("force-move fake-mic");
    server.until(|l| l.contains("moved from fake-mic-2 to fake-mic"));
    drop(fixed);
    let (_, lost, after) = rest(&from);
    assert_eq!(lost, ["the sound server moved the recording to another microphone"]);
    assert_eq!(after, 0, "samples after the move");

    // Unplugged while recorded: the same, in its own words.
    let (fixed, from) = record("fake-mic-2");
    let fixed = fixed.expect("recording fake-mic-2 again");
    second_mic(&window(&from), "recorded again");
    server.tell("unplug fake-mic-2");
    let said = server.until(|l| l.contains("record stream") && l.contains("fake-mic-2"));
    assert!(said.contains("ended: fake-mic-2 was unplugged"), "{said}");
    drop(fixed);
    let (_, lost, after) = rest(&from);
    assert_eq!(lost, ["the microphone was disconnected"]);
    assert_eq!(after, 0, "samples after the microphone was unplugged");

    // And a microphone unplugged is one the server doesn't have.
    assert!(record("fake-mic-2").0.is_err(), "an unplugged microphone was recorded");

    // The server gone while a fixed capture records, with no word of the
    // stream ending: its owner hears so once, and nothing comes after.
    let (fixed, from) = record("fake-mic");
    let fixed = fixed.expect("recording fake-mic");
    window(&from);
    server.stop();
    let (_, lost, after) = rest(&from);
    assert_eq!(lost, ["the sound server stopped"]);
    assert_eq!(after, 0, "samples after the server stopped");
    drop(fixed);
}
