//! The link to app_server: a watcher thread that keeps our copy of the
//! settings and outputs current, and a writer thread that sends changes
//! (only the newest settings matter, so a slider drag sends a handful of
//! requests, not one per frame).

use std::{
    io::ErrorKind,
    sync::{
        Arc,
        mpsc::{Sender, channel},
    },
    time::Duration,
};

use olo_kit::{Messenger, Proxy};
use olo_protocol::{Client, ClientError, Event, EventKind, OutputConfig, Reply, Request, Settings};

use crate::{Msg, PanelMsg};

enum Out {
    Settings(Box<Settings>),
    Output(String, OutputConfig, Option<Arc<()>>),
    Caffeinated(bool),
    Mode(olo_protocol::power_mode::Mode),
    Brightness(String, f32),
    KeyboardBacklight(f32),
    StartScreenSaver,
    Identify,
    RecordShortcut(bool),
}

type Change = (Out, Option<Messenger<PanelMsg>>);

/// Clones send through the same writer.
#[derive(Clone)]
pub struct Server {
    tx: Sender<Change>,
    pane: Option<Messenger<PanelMsg>>,
    /// The keys app_server recorded for a shortcut (see `record_shortcut`).
    recorded: Recorded,
}

type Recorded = Arc<olo_sync::Mutex<Option<Option<String>>>>;

impl Server {
    pub fn start(proxy: Proxy) -> Server {
        let recorded = Recorded::default();
        watch(proxy.clone(), recorded.clone());
        Self::writer(proxy, recorded)
    }

    fn writer(proxy: Proxy, recorded: Recorded) -> Self {
        let (tx, rx) = channel::<Change>();
        std::thread::Builder::new()
            .name("prefs-writer".into())
            .spawn(move || {
                let mut client = None;
                let mut write = |(out, pane): Change| {
                    if let Some(refusal) = send(&mut client, out) {
                        let warning = Warning { refusal: Some(refusal), proxy: proxy.clone() };
                        if let Some(pane) = pane {
                            pane.send(PanelMsg::Refused(warning));
                        }
                    }
                };
                while let Ok(mut out) = rx.recv() {
                    // Collapse queued settings into the newest.
                    while let Ok(next) = rx.try_recv() {
                        if !supersedes(&next.0, &out.0) {
                            write(out);
                        }
                        out = next;
                    }
                    write(out);
                }
            })
            .expect("thread");
        Server { tx, recorded, pane: None }
    }

    pub fn for_pane(&self, pane: Messenger<PanelMsg>) -> Self {
        Self { pane: Some(pane), ..self.clone() }
    }

    fn queue(&self, out: Out) {
        let _ = self.tx.send((out, self.pane.clone()));
    }

    /// A link to nowhere: what it's asked to send is dropped (for the
    /// layout lint).
    #[cfg(test)]
    pub fn detached() -> Server {
        Server { tx: channel().0, pane: None, recorded: Recorded::default() }
    }

    pub fn set_settings(&self, settings: Settings) {
        self.queue(Out::Settings(Box::new(settings)));
    }

    pub fn configure_output(&self, name: &str, config: OutputConfig) {
        self.queue(Out::Output(name.to_owned(), config, None));
    }

    pub fn preview_output(&self, name: &str, config: OutputConfig, preview: Arc<()>) {
        self.queue(Out::Output(name.to_owned(), config, Some(preview)));
    }

    pub fn set_mode(&self, mode: olo_protocol::power_mode::Mode) {
        self.queue(Out::Mode(mode));
    }

    pub fn set_caffeinated(&self, on: bool) {
        self.queue(Out::Caffeinated(on));
    }

    /// Have app_server take the next keys typed as a shortcut; they come
    /// back through `take_recorded`.
    pub fn record_shortcut(&self, on: bool) {
        self.queue(Out::RecordShortcut(on));
    }

    /// The keys recorded since asked ("" for none), or None if it was
    /// cancelled; nothing yet: None.
    pub fn take_recorded(&self) -> Option<Option<String>> {
        self.recorded.lock().ok()?.take()
    }

    /// A display's brightness, by connector.
    pub fn set_output_brightness(&self, name: &str, level: f32) {
        self.queue(Out::Brightness(name.to_owned(), level));
    }

    pub fn set_keyboard_backlight(&self, level: f32) {
        self.queue(Out::KeyboardBacklight(level));
    }

    pub fn identify_outputs(&self) {
        self.queue(Out::Identify);
    }

    /// After any settings already queued, so it runs what is chosen.
    pub fn start_screen_saver(&self) {
        self.queue(Out::StartScreenSaver);
    }
}

/// Whether `next` makes `out` pointless to send.
fn supersedes(next: &Out, out: &Out) -> bool {
    match (out, next) {
        (Out::Settings(_), Out::Settings(_)) | (Out::KeyboardBacklight(_), Out::KeyboardBacklight(_)) => true,
        (Out::Brightness(a, _), Out::Brightness(b, _)) => a == b,
        _ => false,
    }
}

/// app_server's reason stays in its own words until the window shows it.
pub struct Refusal {
    pub reason: String,
    pub output: Option<String>,
    pub preview: Option<Arc<()>>,
}

impl Refusal {
    pub fn text(&self) -> String {
        let reason = self.reason.as_str();
        match reason {
            "This power mode is unavailable" => return olo_kit::words::tr("This power mode is unavailable.").into(),
            "The power service has stopped" => return olo_kit::words::tr("The power service has stopped.").into(),
            _ => {}
        }
        if let Some(name) = self.output.as_deref() {
            match reason {
                "not a DRM output" => return olo_kit::tr!("Olo can’t control display {} directly.", name),
                "no such screen" | "its CRTC is gone" | "its GPU is gone" => return olo_kit::tr!("Display {} is no longer available.", name),
                "this display can't vary its refresh rate" => return olo_kit::tr!("{} doesn’t support variable refresh rates.", name),
                "This display's resolution can't be changed." => return olo_kit::tr!("You can’t change the resolution of {}.", name),
                "the display doesn't offer that mode" | "the screen doesn't offer that mode" => return olo_kit::tr!("{} doesn’t support that display mode.", name),
                "this display's connector takes no HDR metadata" | "this display's connector has no BT.2020" => return olo_kit::tr!("This connection to {} doesn’t support HDR.", name),
                "no HDR metadata blob" => return olo_kit::tr!("Olo couldn’t set HDR on {}.", name),
                _ => {}
            }
            if reason.strip_suffix(" can't vary its refresh rate") == Some(name) {
                return olo_kit::tr!("{} doesn’t support variable refresh rates.", name);
            }
            if reason.strip_suffix(" is the only display on, so it can't be switched off") == Some(name) {
                return olo_kit::tr!("Turn on another display before switching off {}.", name);
            }
            if reason.strip_suffix(" couldn't be switched off, so it stays on") == Some(name) {
                return olo_kit::tr!("Olo couldn’t switch off {}. It’s still on.", name);
            }
            if reason.starts_with("could not restore display settings: ") {
                return olo_kit::tr!("Olo couldn’t restore the previous settings for {}. Check the display settings.", name);
            }
            if reason.strip_prefix("no output named ") == Some(name) {
                return olo_kit::tr!("Display {} is no longer available.", name);
            }
            if reason.strip_suffix("'s brightness can't be set from here") == Some(name) {
                return olo_kit::tr!("You can’t change the brightness of {} here.", name);
            }
            if let Some(size) = reason.strip_prefix(name).and_then(|s| s.strip_prefix(" doesn't offer ")) {
                return olo_kit::tr!("{} doesn’t support the resolution {}.", name, size);
            }
            if let Some(detail) = reason.strip_prefix("HDR metadata blob: ").or_else(|| reason.strip_prefix("the display refused its HDR signal: ")) {
                return format!("{} {detail}", olo_kit::tr!("Olo couldn’t set HDR on {}.", name));
            }
        }
        olo_kit::tr!("Olo couldn’t apply the change. {}", reason)
    }
}

/// A pane may close even after its looper took the message. If it never
/// opens the warning, the application takes over.
pub struct Warning {
    pub refusal: Option<Refusal>,
    proxy: Proxy,
}

impl Drop for Warning {
    fn drop(&mut self) {
        if let Some(refusal) = self.refusal.take() {
            self.proxy.send(Msg::Refused(refusal));
        }
    }
}

fn send(client: &mut Option<Client>, out: Out) -> Option<Refusal> {
    let mut preview = None;
    let req = match out {
        Out::Settings(settings) => Request::SetSettings { settings: *settings },
        Out::Output(name, config, token) => {
            preview = token;
            Request::ConfigureOutput { name, config }
        }
        Out::Mode(mode) => Request::SetPowerMode { mode },
        Out::Caffeinated(on) => Request::SetCaffeinated { on, minutes: None, lid: false },
        Out::Brightness(name, level) => Request::SetOutputBrightness { name, level },
        Out::KeyboardBacklight(level) => Request::SetKeyboardBacklight { level },
        Out::StartScreenSaver => Request::StartScreenSaver,
        Out::Identify => Request::IdentifyOutputs,
        Out::RecordShortcut(on) => Request::RecordShortcut { on },
    };
    for attempt in 0..2 {
        if client.is_none() {
            *client = Some(Client::connect().inspect_err(|e| tracing::warn!("Connecting to app_server: {e}")).ok()?);
        }
        match client.as_mut()?.request(&req) {
            Ok(_) => return None,
            Err(ClientError::Server(reason)) => {
                let output = match req {
                    Request::ConfigureOutput { name, .. } | Request::SetOutputBrightness { name, .. } => Some(name),
                    _ => None,
                };
                return Some(Refusal { reason, output, preview });
            }
            Err(e) => {
                *client = None;
                // app_server may have reloaded. Only replay a change on a lost connection.
                let closed = match &e {
                    ClientError::Closed => true,
                    ClientError::Io(e) => matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::NotConnected),
                    _ => false,
                };
                if !closed || attempt != 0 {
                    tracing::warn!("Sending a change to app_server: {e}");
                    break;
                }
            }
        }
    }
    None
}

fn watch(proxy: Proxy, recorded: Recorded) {
    std::thread::Builder::new()
        .name("prefs-watch".into())
        .spawn(move || {
            loop {
                if let Ok(mut c) = Client::connect() {
                    if let Ok(Reply::Settings { settings }) = c.request(&Request::GetSettings) {
                        proxy.send(Msg::Settings(Box::new(settings)));
                    }
                    if let Ok(Reply::Outputs { outputs }) = c.request(&Request::Outputs) {
                        proxy.send(Msg::Outputs(outputs));
                    }
                    if let Ok(Reply::Power { status }) = c.request(&Request::PowerStatus) {
                        proxy.send(Msg::Power(status));
                    }
                    if let Ok(events) = c.into_events_of(&[EventKind::Settings, EventKind::Outputs, EventKind::Power, EventKind::ShortcutRecorded]) {
                        for e in events.flatten() {
                            match e {
                                Event::SettingsChanged { settings } => proxy.send(Msg::Settings(Box::new(settings))),
                                Event::OutputsChanged { outputs } => proxy.send(Msg::Outputs(outputs)),
                                Event::PowerChanged { status } => proxy.send(Msg::Power(status)),
                                Event::ShortcutRecorded { keys } => {
                                    if let Ok(mut r) = recorded.lock() {
                                        *r = Some(keys);
                                    }
                                    proxy.send(Msg::Redraw);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("thread");
}

#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

#[cfg(test)]
#[test]
fn only_a_closed_connection_repeats_a_change() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        thread,
    };
    let thread = thread::current();
    let name = thread.name().unwrap();
    if std::env::var_os("OLO_TEST_PREFS_WRITER").is_none() {
        let home = test_dir::new("writer-");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env_clear()
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("XDG_RUNTIME_DIR", home.path())
            .env("OLO_SOCKET", home.path().join("server"))
            .env("OLO_TEST_PREFS_WRITER", "1")
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && report.contains("test result: ok. 1 passed;"), "{report}{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(75));
        eprintln!("Preferences did not finish sending changes");
        std::process::exit(2);
    });
    olo_kit::words::set("de");
    let path = olo_protocol::socket_path().unwrap();
    assert_eq!(path, std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("server"));
    let listener = UnixListener::bind(path).unwrap();
    let server = thread::spawn(move || {
        let mut seen = Vec::new();
        for (connection, stream) in listener.incoming().enumerate() {
            let stream = stream.unwrap();
            for line in BufReader::new(&stream).lines() {
                let req: Request = serde_json::from_str(&line.unwrap()).unwrap();
                let (what, reply) = match req {
                    Request::ConfigureOutput { config, .. } if config.enabled == Some(false) => ("off", Reply::Error { message: "DP-1 couldn't be switched off, so it stays on".into() }),
                    Request::ConfigureOutput { .. } => ("display", Reply::Error { message: "no output named DP-1".into() }),
                    Request::SetPowerMode { .. } => ("power", Reply::Error { message: "This power mode is unavailable".into() }),
                    Request::IdentifyOutputs if !seen.iter().any(|(_, s)| *s == "identify") => {
                        seen.push((connection, "identify"));
                        break;
                    }
                    Request::IdentifyOutputs => ("identify", Reply::Ok),
                    Request::StartScreenSaver => {
                        seen.push((connection, "saver"));
                        writeln!(&stream, "bad reply").unwrap();
                        break;
                    }
                    Request::SetCaffeinated { .. } => ("done", Reply::Ok),
                    _ => panic!("unexpected request"),
                };
                seen.push((connection, what));
                writeln!(&stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
                if what == "done" {
                    return seen;
                }
            }
        }
        unreachable!()
    });
    let (tx, warnings) = channel();
    let proxy = Proxy::new(move |message| {
        let Msg::Refused(refusal) = *message.downcast::<Msg>().unwrap() else { panic!("expected a warning") };
        tx.send((refusal.text(), refusal.reason)).unwrap();
    });
    // With no pane left, the application must receive each warning once.
    let writer = Server::writer(proxy, Recorded::default());
    writer.configure_output("DP-1", OutputConfig::default());
    writer.configure_output("DP-1", OutputConfig { enabled: Some(false), ..Default::default() });
    writer.set_mode(olo_protocol::power_mode::Mode::Performance);
    writer.identify_outputs();
    writer.start_screen_saver();
    writer.set_caffeinated(true);
    drop(writer);
    assert_eq!(server.join().unwrap(), [(0, "display"), (0, "off"), (0, "power"), (0, "identify"), (1, "identify"), (1, "saver"), (2, "done")]);
    assert_eq!(
        warnings.iter().collect::<Vec<_>>(),
        [
            ("Bildschirm DP-1 ist nicht mehr verfügbar.".into(), "no output named DP-1".into()),
            ("Olo konnte DP-1 nicht ausschalten. Der Bildschirm ist noch an.".into(), "DP-1 couldn't be switched off, so it stays on".into()),
            ("Dieser Energiemodus ist nicht verfügbar.".into(), "This power mode is unavailable".into()),
        ]
    );
}
