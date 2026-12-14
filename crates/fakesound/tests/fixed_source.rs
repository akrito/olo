//! A microphone recorded as a fixed source (`olo_system::recording::
//! Capture::start_fixed`, how Camera records the microphone a person
//! agreed to) against the stand-in sound server (`olo-fakesound`, with its
//! second microphone). The stream stays on that microphone when the
//! server is asked to move it. When the server moves it all the same, or
//! the microphone is unplugged, its owner hears why once and gets no
//! sound after that. Asking for a microphone the server doesn't have
//! fails. One test: the server's address is the process's environment.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use olo_system::recording::{Capture, RATE};

/// The longest any one wait may take before the test is called hung.
const HANG_GUARD: Duration = Duration::from_secs(75);

/// A quarter of a second of sound, enough to tell 880 Hz from 440 Hz.
const WINDOW: usize = RATE as usize / 4;

/// The stand-in server, the lines it says, and its stdin for commands.
struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

impl Server {
    fn start(socket: &Path) -> Server {
        let mut child =
            Command::new(env!("CARGO_BIN_EXE_olo-fakesound")).arg(socket).env("FAKESOUND_MICS", "2").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().expect("olo-fakesound");
        let (said, lines) = mpsc::channel();
        let err = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = said.send(line);
            }
        });
        let stdin = child.stdin.take().unwrap();
        let server = Server { child, stdin, lines };
        server.until(|l| l.starts_with("fakesound: listening"));
        server
    }

    /// The next line `wanted` takes.
    fn until(&self, wanted: impl Fn(&str) -> bool) -> String {
        loop {
            let line = self.lines.recv_timeout(HANG_GUARD).expect("olo-fakesound didn't say it");
            if wanted(&line) {
                return line;
            }
        }
    }

    fn tell(&mut self, command: &str) {
        writeln!(self.stdin, "{command}").unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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
        match from.recv_timeout(HANG_GUARD).expect("no sound came") {
            Heard::Samples(s) => got.extend(s),
            Heard::Lost(why) => panic!("the microphone was lost: {why}"),
        }
    }
    got
}

/// What is left once the capture has been dropped: why the microphone
/// was lost, each time it was said, and how many samples came after.
fn rest(from: &Receiver<Heard>) -> (Vec<String>, usize) {
    let (mut lost, mut after) = (Vec::new(), 0);
    for heard in from.try_iter() {
        match heard {
            Heard::Lost(why) => lost.push(why),
            Heard::Samples(s) if !lost.is_empty() => after += s.len(),
            Heard::Samples(_) => {}
        }
    }
    (lost, after)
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
    let dir = test_dir::new("fixed-source");
    let socket = dir.path().join("sound.sock");
    // SAFETY: the only test in this process; set before any thread of
    // ours reads the environment.
    unsafe {
        std::env::set_var("PULSE_SERVER", format!("unix:{}", socket.display()));
        std::env::set_var("PULSE_RUNTIME_PATH", dir.path());
    }
    let mut server = Server::start(&socket);

    // A microphone the server doesn't have fails, and nothing else is
    // recorded in its place.
    let (missing, _) = record("no-such-mic");
    assert!(missing.is_err(), "a microphone the server doesn't have was recorded");
    server.until(|l| l.contains("refused a record stream from no-such-mic"));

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
    // whatever the server sent before has been handed over by then.)
    server.tell("force-move fake-mic");
    server.until(|l| l.contains("moved from fake-mic-2 to fake-mic"));
    drop(fixed);
    let (lost, after) = rest(&from);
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
    let (lost, after) = rest(&from);
    assert_eq!(lost, ["the microphone was disconnected"]);
    assert_eq!(after, 0, "samples after the microphone was unplugged");

    // And a microphone unplugged is one the server doesn't have.
    assert!(record("fake-mic-2").0.is_err(), "an unplugged microphone was recorded");
}
