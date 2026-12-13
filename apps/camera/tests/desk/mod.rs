//! A stand-in for app_server in the test's process, at the socket
//! `OLO_SOCKET` names: Camera reads the settings and the screen's power
//! state from it, and asks it whether a person sees its window
//! (`Request::WatchSight`). Each test says what it answers.

#![allow(dead_code)]

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::Instant,
};

use olo_protocol::{Event, Hidden, PowerStatus, Reply, Request, Settings, Sight};

/// What the stand-in answers.
#[derive(Default)]
struct Script {
    no_settings: bool,
    no_power: bool,
    locked: bool,
    no_sight: bool,
    /// What a watch is told as it begins, in order (seen, when empty).
    first: Vec<Sight>,
    /// The connections watching.
    watchers: Vec<UnixStream>,
}

pub struct Desk {
    path: PathBuf,
    script: Arc<Mutex<Script>>,
    watched: Receiver<()>,
}

impl Desk {
    /// Listening at `path`, answering as app_server would on a screen
    /// that is on, with every window seen.
    pub fn new(path: PathBuf) -> Desk {
        let listener = UnixListener::bind(&path).unwrap();
        let script = Arc::new(Mutex::new(Script::default()));
        let (tell, watched) = mpsc::channel();
        let shared = script.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let (script, tell) = (shared.clone(), tell.clone());
                std::thread::spawn(move || serve(stream, &script, &tell));
            }
        });
        Desk { path, script, watched }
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

    /// Whether the window is seen can't be asked (an app_server from
    /// before the request).
    pub fn refuse_sight(&self) {
        self.script().no_sight = true;
    }

    /// What a watch is told as it begins, one after another.
    pub fn first_told(&self, sights: Vec<Sight>) {
        self.script().first = sights;
    }

    /// Waits for Camera to begin watching, until `deadline`.
    pub fn until_watched(&self, deadline: Instant) {
        self.watched.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("the hang guard ended the wait for Camera to watch its window");
    }
}

/// Seen on a virtual screen, as an agent's or a test's: a stand-in camera
/// counts down there, the computer's doesn't.
pub fn seen() -> Sight {
    Sight { seen: true, hidden: None, output: Some("HEADLESS-1".into()), local: false }
}

pub fn hidden(why: Hidden) -> Sight {
    Sight { seen: false, hidden: Some(why), output: Some("HEADLESS-1".into()), local: false }
}

fn send(stream: &mut UnixStream, reply: &Reply) {
    let mut line = serde_json::to_vec(reply).unwrap();
    line.push(b'\n');
    let _ = stream.write_all(&line);
}

/// One connection's requests, answered in turn until it closes.
fn serve(mut stream: UnixStream, script: &Mutex<Script>, watched: &Sender<()>) {
    let lines = BufReader::new(stream.try_clone().unwrap()).lines();
    for line in lines.map_while(Result::ok) {
        let mut s = script.lock().unwrap_or_else(|e| e.into_inner());
        let refused = || Reply::Error { message: "refused by the test".into() };
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(Request::GetSettings) if s.no_settings => refused(),
            Ok(Request::GetSettings) => Reply::Settings { settings: Settings::default() },
            Ok(Request::PowerStatus) if s.no_power => refused(),
            Ok(Request::PowerStatus) => Reply::Power { status: PowerStatus { locked: s.locked, ..PowerStatus::default() } },
            // (Kept open, telling nothing: the settings and power don't change.)
            Ok(Request::Subscribe | Request::SubscribeTo { .. }) => Reply::Ok,
            Ok(Request::WatchSight { .. }) if s.no_sight => Reply::Error { message: "bad request: unknown variant `watch_sight`".into() },
            Ok(Request::WatchSight { .. }) => {
                send(&mut stream, &Reply::Ok);
                let first = if s.first.is_empty() { vec![seen()] } else { s.first.clone() };
                for sight in first {
                    send(&mut stream, &Reply::Event { event: Event::SightChanged { sight } });
                }
                s.watchers.push(stream.try_clone().unwrap());
                let _ = watched.send(());
                continue;
            }
            _ => Reply::Error { message: "not in this test".into() },
        };
        send(&mut stream, &reply);
    }
}
