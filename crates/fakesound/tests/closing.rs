//! A sound client let go of while idle closes its connection at once,
//! and without an error. Olo's programs open a client for a sound, a
//! recording or a look at the sound settings, and drop it after, often
//! when it has had nothing to do for a while. With `pulseaudio` 0.3.2 as
//! published, nothing woke the client's sleeping thread when it was let
//! go, so against a quiet server the thread and the socket stayed open
//! for good. And had the thread been awake, it would have logged the
//! close as an error ("Reactor error: Client disconnected";
//! vendor/README.md).

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader},
    os::unix::net::UnixStream,
    process::{Command, Stdio},
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

/// The longest a wait here takes before the test is called broken.
const HANG: Duration = Duration::from_secs(75);

/// The errors logged through the `log` crate, which `pulseaudio` logs to.
struct Errors(Mutex<Vec<String>>);

impl log::Log for Errors {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() == log::Level::Error
    }

    fn log(&self, record: &log::Record) {
        if record.level() == log::Level::Error {
            self.0.lock().unwrap().push(format!("{}: {}", record.target(), record.args()));
        }
    }

    fn flush(&self) {}
}

static ERRORS: Errors = Errors(Mutex::new(Vec::new()));

/// This process's threads, by their ids.
fn threads() -> BTreeSet<String> {
    std::fs::read_dir("/proc/self/task").unwrap().map(|t| t.unwrap().file_name().into_string().unwrap()).collect()
}

/// Waits until thread `id` of this process is blocked in `epoll`, the
/// only place the client's thread sleeps: its wait channel, which Linux
/// shows only while a thread sleeps, is then the kernel's `ep_poll`.
fn wait_until_asleep_in_epoll(id: &str) {
    let start = Instant::now();
    loop {
        let wchan = std::fs::read_to_string(format!("/proc/self/task/{id}/wchan")).unwrap();
        if wchan.contains("ep_poll") {
            return;
        }
        assert!(start.elapsed() < HANG, "the client's thread never slept in epoll (its wait channel: {wchan:?})");
        std::thread::yield_now();
    }
}

/// The published crate fails here in either of two ways. Without the
/// wake, the sleeping thread never sees the client go, and the wait for
/// the server to see the connection end runs out. Woken but without the
/// clean exit, the thread logs the close as an error.
#[test]
fn a_client_let_go_closes_its_connection() {
    log::set_logger(&ERRORS).unwrap();
    log::set_max_level(log::LevelFilter::Error);
    let dir = std::env::temp_dir().join(format!("olo-fakesound-closing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("native");
    let mut server = Command::new(env!("CARGO_BIN_EXE_olo-fakesound")).arg(&socket).stderr(Stdio::piped()).spawn().expect("olo-fakesound");
    let (said, lines) = mpsc::channel();
    let err = server.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(err).lines().map_while(Result::ok) {
            let _ = said.send(line);
        }
    });
    let wait_for = |words: &str| {
        loop {
            match lines.recv_timeout(HANG) {
                Ok(line) if line.contains(words) => return,
                Ok(_) => {}
                Err(e) => panic!("waiting for “{words}” from the server: {e}"),
            }
        }
    };
    wait_for("listening");

    let before = threads();
    let client = pulseaudio::Client::new_unix(c"closing", UnixStream::connect(&socket).unwrap(), None::<Vec<u8>>).unwrap();
    let started: Vec<String> = threads().difference(&before).cloned().collect();
    let [reactor] = started.as_slice() else { panic!("a client starts one thread, and this one started {started:?}") };
    futures_lite::future::block_on(client.server_info()).expect("the server answers");
    wait_until_asleep_in_epoll(reactor);
    drop(client);
    wait_for("client 0 gone");
    assert_eq!(*ERRORS.0.lock().unwrap(), Vec::<String>::new(), "closing a connection is no error");

    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
