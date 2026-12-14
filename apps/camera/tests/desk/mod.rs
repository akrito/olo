//! A stand-in for app_server's socket in the test's process, at the
//! socket `OLO_SOCKET` names: Camera reads the settings and the screen's
//! power state from it, and each test says what it answers. It has no
//! Wayland display, so nothing says Camera's window is seen there: a
//! capture that gets that far is refused (the real app_server's tests
//! are in `desktop`).

#![allow(dead_code)]

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use olo_protocol::{PowerStatus, Reply, Request, Settings};

/// What the stand-in answers.
#[derive(Default)]
struct Script {
    no_settings: bool,
    no_power: bool,
    locked: bool,
    stopping: bool,
}

pub struct Desk {
    path: PathBuf,
    worker: Option<std::thread::JoinHandle<()>>,
    script: Arc<Mutex<Script>>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.script().stopping = true;
        let _ = UnixStream::connect(&self.path);
        let _ = self.worker.take().unwrap().join();
    }
}

impl Desk {
    /// Listening at `path`, answering as app_server would on a screen
    /// that is on, with every window seen.
    pub fn new(path: PathBuf, deadline: std::time::Instant) -> Desk {
        let listener = UnixListener::bind(&path).unwrap();
        let script = Arc::new(Mutex::new(Script::default()));
        let shared = script.clone();
        let worker = std::thread::spawn(move || {
            let mut peers = Vec::new();
            for stream in listener.incoming().map_while(Result::ok) {
                if shared.lock().unwrap().stopping {
                    break;
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                stream.set_read_timeout(Some(left)).unwrap();
                stream.set_write_timeout(Some(left)).unwrap();
                let script = shared.clone();
                let socket = stream.try_clone().unwrap();
                peers.push((socket, std::thread::spawn(move || serve(stream, &script))));
            }
            for (socket, thread) in peers {
                let _ = socket.shutdown(std::net::Shutdown::Both);
                let _ = thread.join();
            }
        });
        Desk { path, worker: Some(worker), script }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The settings can't be read.
    pub fn refuse_settings(&self) {
        self.script().no_settings = true;
    }

    /// The power state can't be read.
    pub fn refuse_power(&self) {
        self.script().no_power = true;
    }

    /// The screen is locked.
    pub fn lock(&self) {
        self.script().locked = true;
    }
}

fn send(stream: &mut UnixStream, reply: &Reply) {
    let mut line = serde_json::to_vec(reply).unwrap();
    line.push(b'\n');
    let _ = stream.write_all(&line);
}

/// One connection's requests, answered in turn until it closes.
fn serve(mut stream: UnixStream, script: &Mutex<Script>) {
    let lines = BufReader::new(stream.try_clone().unwrap()).lines();
    for line in lines.map_while(Result::ok) {
        let s = script.lock().unwrap_or_else(|e| e.into_inner());
        let refused = || Reply::Error { message: "refused by the test".into() };
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(Request::GetSettings) if s.no_settings => refused(),
            Ok(Request::GetSettings) => Reply::Settings { settings: Settings::default() },
            Ok(Request::PowerStatus) if s.no_power => refused(),
            Ok(Request::PowerStatus) => Reply::Power { status: PowerStatus { locked: s.locked, ..PowerStatus::default() } },
            // (Kept open, telling nothing: the settings and power don't change.)
            Ok(Request::Subscribe | Request::SubscribeTo { .. }) => Reply::Ok,
            _ => Reply::Error { message: "not in this test".into() },
        };
        drop(s);
        send(&mut stream, &reply);
    }
}
