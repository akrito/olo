//! Security shares the screen lock settings with Power and Screen Saver.
//! The Passwords app has a separate page for sync, clipboard and op.

use std::sync::{Arc, OnceLock};

use olo_kit::SharedString;
use olo_protocol::Settings;
use olo_sync::Mutex;
use serde::Deserialize;

use olo_kit::{
    Cx, ParentElement as _, Styled as _, div, metrics as m, px,
    widgets::{StringView, TabView},
};

/// How wide Sign In's opening note is at most: about eighty letters a
/// line.
const INTRO_WIDTH: f32 = 520.0;

use crate::{
    PanelView,
    form::{Ui, divider_for},
    panel,
    power::minutes_menu,
    security_keys, touchid,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    SignIn,
    ScreenLock,
    Manager,
    Codes,
}

const TABS: [(Tab, &str); 4] = [(Tab::SignIn, "Sign In"), (Tab::ScreenLock, "Screen Lock"), (Tab::Manager, "Password Manager"), (Tab::Codes, "Codes & Secrets")];

impl Tab {
    pub fn name(self) -> &'static str {
        TABS[self as usize].1
    }

    pub fn reset(self, s: &mut Settings, from: &Settings) {
        match self {
            Self::SignIn => s.security.keys = from.security.keys.clone(),
            Self::ScreenLock => {
                s.screen_saver.lock = from.screen_saver.lock;
                s.screen_saver.lock_minutes = from.screen_saver.lock_minutes;
                s.power.lock_on_display_off = from.power.lock_on_display_off;
                s.power.lock_when_away_seconds = from.power.lock_when_away_seconds;
            }
            Self::Manager => {
                let p = &mut s.security.passwords;
                let saved = &from.security.passwords;
                p.lock_minutes = saved.lock_minutes;
                p.lock_with_screen = saved.lock_with_screen;
                p.ssh_agent = saved.ssh_agent;
            }
            // Phone saves its code settings separately in phone.json.
            Self::Codes => {}
        }
    }
}

pub struct State {
    pub tab: Tab,
    pub keys: security_keys::State,
    pub touchid: touchid::State,
    sensor: Arc<OnceLock<Option<bool>>>,
}

impl State {
    pub fn new(cx: &mut Cx<PanelView>) -> State {
        let sensor = Arc::new(OnceLock::new());
        if crate::power::demo() {
            let _ = sensor.set(Some(true));
        } else {
            let (sensor, proxy) = (sensor.clone(), olo_kit::proxy());
            std::thread::spawn(move || {
                let _ = sensor.set(crate::power::presence_sensor());
                proxy.send(crate::Msg::Redraw);
            });
        }
        State { tab: Tab::SignIn, keys: security_keys::State::new(cx), touchid: touchid::State::new(cx), sensor }
    }
}

pub fn show_tab(st: &mut State, tab: &str) {
    if tab.eq_ignore_ascii_case("Passwords") {
        st.tab = Tab::Manager;
    } else if let Some(&(choice, _)) = TABS.iter().find(|(_, name)| name.eq_ignore_ascii_case(tab)) {
        st.tab = choice;
    }
}

pub fn open_lock_settings(ui: &mut Ui) {
    ui.button("Screen Lock…", |_, _| crate::prefs().handle_args(&["security".into(), "--tab".into(), "Screen Lock".into()]));
}

pub fn ui(ui: &mut Ui, st: &mut State) {
    let items = ui.collect(|ui| match st.tab {
        Tab::SignIn => sign_in(ui, st),
        Tab::ScreenLock => screen_lock(ui, st.sensor.get().copied()),
        Tab::Manager => password_manager(ui),
        Tab::Codes => ui.columns(crate::phone::codes, |ui| ui.bbox("Programs’ Secrets", secrets_note)),
    });
    let pick = ui.on_view(|v, i: &usize, cx| {
        if let panel::State::Security(st) = &mut v.state {
            st.tab = TABS[*i].0;
        }
        cx.notify();
    });
    let at = st.tab as usize;
    let tabs: Vec<SharedString> = TABS.into_iter().map(|(_, name)| SharedString::from(name)).collect();
    ui.add(div().flex_1().flex().flex_col().child(TabView::new("security-tabs", tabs, at).grows().on_select(pick).child(div().flex_1().flex().flex_col().gap(px(m::SPACING)).children(items))));
}

pub const PASSWORDS: (u32, u32) = (848, 164);

pub fn passwords_ui(ui: &mut Ui) {
    let p = ui.s.security.passwords.clone();
    ui.columns(
        |ui| {
            ui.bbox("Passwords: Syncing with 1Password", |ui| {
                ui.radio("Automatically", p.auto_sync, |s| s.security.passwords.auto_sync = true);
                ui.radio("Only when I choose Sync Now", !p.auto_sync, |s| s.security.passwords.auto_sync = false);
            });
            ui.bbox("Passwords: Command line", |ui| {
                ui.check_wrapped("Answer 1Password’s op command", p.op_cli, |s, v| s.security.passwords.op_cli = v);
            });
        },
        |ui| clipboard(ui, &p),
    );
}

/// Every way in besides the password, side by side.
fn sign_in(ui: &mut Ui, st: &mut State) {
    // (About eighty letters a line, not the pane's whole width: Opus's look,
    // which had it 1190 pixels long at 1.5×; and in two sentences, its
    // first had lost a verb.)
    ui.add(div().max_w(px(INTRO_WIDTH)).child(StringView::new("Once set up, each of these can stand for your password wherever it’s asked: in Passwords, sudo in Terminal and administrator requests, and with a face or a finger, at the lock and login screens too. Whichever you use first counts.").dim(true).wrap(true)));
    let left = ui.collect(|ui| {
        touchid::ui(ui, &mut st.touchid);
        crate::face_unlock::ui(ui, &mut st.keys.face);
    });
    let right = ui.collect(|ui| security_keys::ui(ui, &mut st.keys));
    ui.add_columns(left, right);
}

fn screen_lock(ui: &mut Ui, sensor: Option<Option<bool>>) {
    let saver = ui.s.screen_saver.clone();
    let power = ui.s.power.clone();
    ui.columns(
        |ui| {
            ui.bbox("Screen Saver", |ui| {
                let runs = saver.enabled && saver.run_minutes > 0;
                ui.enabled_if(runs, |ui| {
                    ui.check("Password lock", saver.lock, |s, on| s.screen_saver.lock = on);
                    ui.enabled_if(saver.lock, |ui| crate::screensaver::minutes_slider(ui, "lock-minutes", "Lock after", saver.lock_minutes, |s, v| s.screen_saver.lock_minutes = v));
                });
                if runs {
                    ui.note(olo_kit::tr!(
                        "The screen saver starts after {} of inactivity. It can only lock the screen while it’s running. Both timers start together.",
                        crate::power::minutes_text(saver.run_minutes)
                    ));
                } else {
                    ui.note("Turn on the screen saver to use its password lock.");
                }
                ui.button("Screen Saver…", |_, _| crate::prefs().open("screensaver"));
            });
            ui.bbox("Sleep and Manual Lock", |ui| {
                ui.add(StringView::new("Sleep locks the screen. Choose Lock Screen in Deskbar to lock it now.").wrap(true));
            });
        },
        |ui| {
            ui.bbox("Displays", |ui| {
                ui.check_wrapped("Lock when the displays turn off", power.lock_on_display_off, |s, on| s.power.lock_on_display_off = on);
                let off = |battery| crate::power::minutes_text(power.idle_minutes(battery).0);
                ui.note(olo_kit::tr!("Display timeout on battery: {}. Plugged in: {}.", off(true), off(false)));
                ui.button("Power…", |_, _| crate::prefs().handle_args(&["power".into(), "--tab".into(), "Battery & Idle".into()]));
            });
            ui.bbox("Presence", |ui| match sensor {
                None => ui.note("Checking for a presence sensor…"),
                Some(None) => ui.note("Olo found no presence sensor."),
                Some(Some(readable)) => {
                    crate::power::away_menu(ui);
                    ui.note(if readable { "Change wake and dim settings in Power." } else { "Olo can't read the sensor yet: Olo Doctor installs what it needs." });
                }
            });
        },
    );
}

fn password_manager(ui: &mut Ui) {
    let p = ui.s.security.passwords.clone();
    ui.columns(
        |ui| {
            ui.bbox("Olo Passwords", |ui| {
                ui.check_wrapped("Be the SSH agent (ssh, git)", p.ssh_agent, |s, v| s.security.passwords.ssh_agent = v);
                if p.ssh_agent {
                    ssh_config_note(ui);
                }
                ui.button("Olo Passwords Settings…", |_, _| crate::prefs().open("passwords"));
            });
        },
        |ui| {
            ui.bbox("Passwords: Locking", |ui| {
                idle_lock(ui);
                ui.check_wrapped("Lock when the screen locks", p.lock_with_screen, |s, v| s.security.passwords.lock_with_screen = v);
            })
        },
    );
}

fn idle_lock(ui: &mut Ui) {
    let label = "Lock after idle for:";
    minutes_menu(ui, "pw-lock", label, divider_for(&[label]), &[1, 5, 10, 30, 60, 0], ui.s.security.passwords.lock_minutes, |s, m| s.security.passwords.lock_minutes = m);
}

fn clipboard(ui: &mut Ui, p: &olo_protocol::PasswordsSecurity) {
    ui.bbox("Passwords: Clipboard", |ui| {
        const CHOICES: [u32; 5] = [30, 60, 90, 180, 300];
        let mut names: Vec<SharedString> = CHOICES.iter().map(|&s| seconds_text(s).into()).collect();
        let i = match CHOICES.iter().position(|&c| c == p.clear_seconds) {
            Some(i) => i,
            None => {
                names.push(seconds_text(p.clear_seconds).into());
                names.len() - 1
            }
        };
        ui.menu(
            "pw-clear",
            names,
            i,
            |f| f.label("Clear copied secrets after:").divider(divider_for(&["Clear copied secrets after:"])),
            |s, i| {
                if let Some(&c) = CHOICES.get(i) {
                    s.security.passwords.clear_seconds = c;
                }
            },
        );
    });
}

/// Where `~/.ssh/config` sends ssh to another agent (1Password's app's),
/// said, and changed to Passwords' when the person asks: only once this
/// session's programs have Passwords' agent in `SSH_AUTH_SOCK` (olo-session
/// sets it as a login starts), so ssh is never left with none.
fn ssh_config_note(ui: &mut Ui) {
    let (path, other, ours) = ssh_setup();
    let Some(other) = other else {
        ui.note("ssh, git and other programs sign in with the SSH keys in Passwords, each one allowed the first time it asks.");
        return;
    };
    ui.note(olo_kit::tr!("Your ssh configuration (~/.ssh/config) sends ssh to another agent, {}, so it doesn’t use the keys in Passwords.", other));
    if !ours {
        ui.note("From your next login, Passwords can be ssh’s agent here too.");
        return;
    }
    let done = ui.on_click_view(move |_, cx| {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let new = olo_keychain::ssh_config::use_session_agent(&text);
            let tmp = path.with_extension("olo-new");
            if std::fs::write(&tmp, new).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        cx.notify();
    });
    ui.button("Use Passwords for ssh", done);
}

/// `~/.ssh/config`, the other agent it sends ssh to (if any), and whether
/// this session's programs have Passwords' agent.
#[cfg(not(test))]
fn ssh_setup() -> (std::path::PathBuf, Option<String>, bool) {
    let path = olo_keychain::ssh_config::path();
    let other = std::fs::read_to_string(&path).ok().and_then(|t| olo_keychain::ssh_config::other_agent(&t));
    let ours = std::env::var_os("SSH_AUTH_SOCK").is_some_and(|s| std::path::Path::new(&s) == olo_xdg::ssh_agent_socket());
    (path, other, ours)
}

/// (The lint's, whoever runs it: never the person's own ssh setup. The
/// panel's tallest, with its button, as on a machine that used
/// 1Password's agent; a config nowhere, should the button be pressed.)
#[cfg(test)]
fn ssh_setup() -> (std::path::PathBuf, Option<String>, bool) {
    ("/nonexistent/.ssh/config".into(), Some("~/.1password/agent.sock".into()), true)
}

/// What olo-secrets says it's doing (`$XDG_RUNTIME_DIR/olo-secrets.json`).
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(default)]
struct SecretsStatus {
    /// Its file is there: olo-secrets runs.
    #[serde(skip)]
    running: bool,
    serving: bool,
    collections: Vec<SecretsCollection>,
    programs: Vec<String>,
    skipped: Vec<String>,
    error: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(default)]
struct SecretsCollection {
    items: usize,
}

/// olo-secrets' state, followed from its file (one watch for the app).
fn secrets_status(proxy: olo_kit::Proxy) -> SecretsStatus {
    static SHARED: OnceLock<Arc<Mutex<SecretsStatus>>> = OnceLock::new();
    let shared = SHARED.get_or_init(|| {
        let shared: Arc<Mutex<SecretsStatus>> = Arc::default();
        // Tests (the layout lint): Olo keeping a long list's worth.
        if cfg!(test) {
            *shared.lock().unwrap() = SecretsStatus {
                running: true,
                serving: true,
                collections: vec![SecretsCollection { items: 137 }],
                programs: ["chrome", "Slack", "org.gnome.NetworkManager", "olo", "evolution-data-server", "discord"].map(String::from).to_vec(),
                skipped: vec!["Work Keyring".into()],
                error: None,
            };
            return shared;
        }
        let path = olo_xdg::runtime_dir().join("olo-secrets.json");
        let read = {
            let (shared, path) = (shared.clone(), path.clone());
            move |_: &[std::path::PathBuf]| {
                let now: SecretsStatus = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).map(|s| SecretsStatus { running: true, ..s }).unwrap_or_default();
                let mut s = shared.lock().unwrap();
                if *s != now {
                    *s = now;
                    drop(s);
                    proxy.send(crate::Msg::Redraw);
                }
            }
        };
        read(&[]);
        if let Some(w) = olo_kit::watch::watch([path], read) {
            // The app's, for as long as it runs.
            std::mem::forget(w);
        }
        shared
    });
    shared.lock().unwrap().clone()
}

/// How Olo's keyring is going: what it keeps, or that it's locked, with
/// Unlock (olo-secrets asks for the login password).
fn secrets_note(ui: &mut Ui) {
    let st = secrets_status(olo_kit::proxy());
    if !st.running {
        ui.note("Olo’s keyring isn’t running here; it starts with your session.");
        return;
    }
    if let Some(e) = &st.error {
        ui.note(olo_kit::tr!("Programs’ secrets are locked: {}.", e));
        // (Asked on a thread: it waits for the person's password.)
        ui.button("Unlock…", |_, _| {
            std::thread::spawn(|| {
                if let Err(e) = olo_system::secrets::unlock() {
                    tracing::warn!("couldn't ask for the keyring to be unlocked: {e}");
                }
            });
        });
        return;
    }
    if !st.serving {
        ui.note("Opening programs’ secrets…");
        return;
    }
    let n: usize = st.collections.iter().map(|c| c.items).sum();
    let secrets = olo_kit::words::count(n as u64, "1 secret", "{n} secrets");
    let programs = match st.programs.len() {
        0 => String::new(),
        k if k <= 3 => format!(", {}", olo_kit::tr!("of {}", st.programs.join(", "))),
        k => format!(", {}", olo_kit::tr!("of {} and {} more", st.programs[..3].join(", "), k - 3)),
    };
    ui.note(olo_kit::tr!("Olo keeps {}{}: their sign-ins, keys and Wi-Fi passwords, opened by your login password.", secrets, programs));
    if !st.skipped.is_empty() {
        ui.note(olo_kit::tr!("Not brought over from GNOME Keyring (another password): {}.", st.skipped.join(", ")));
    }
}

fn seconds_text(s: u32) -> String {
    // (In the language chosen, its forms for the number.)
    if s % 60 == 0 { olo_kit::words::count(u64::from(s / 60), "1 minute", "{n} minutes") } else { olo_kit::words::count(u64::from(s), "1 second", "{n} seconds") }
}
