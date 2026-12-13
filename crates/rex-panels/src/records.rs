//! The records the Host and Server pages are drawn from: how a far host
//! stands and what it has of Olo's, which host is shown and what is being
//! done to it, and a host's Rex server as root last found it.
//!
//! They are Olo Rex Client's own (its hub makes them, `HubState::
//! host_stands`; its `host` and `server` keep which host and what stage)
//! and were its modules' until the pages moved to Preferences: here so
//! that both programs have them, and sent from the one to the other as
//! they are (serde), over the app's manage socket. What only the app can
//! do with one (read it from what a host said, act on it) stays the
//! app's.

use olo_kit::widgets::month::Day;
use olo_rex_client::{
    AgentKey, ServerMode, SshTarget,
    manage::{Action, LogRange, Person, Server, Service},
    provision::RootBy,
};

/// What this Olo Rex Client carries to put on a host: a build made
/// where zig isn't carries neither, and offers neither (the app's
/// `link::carried` and `pool::carried`; the pane is told, it has no
/// builds of its own).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Carries {
    /// Olo's typing helper (`olo-rex-link`).
    pub helper: bool,
    /// The Token Pool's program for hosts.
    pub pool: bool,
    /// DiskBackup's program for hosts (`olo-diskbackup-host`).
    #[serde(default)]
    pub backup: bool,
}

/// A moment of this program's clock as another program can take it: the
/// time of day it was, in milliseconds since 1970. (An `Instant` means
/// nothing outside its program. Reckoned from one pair of the two
/// clocks read together, once: the same moment is always said the same
/// way, so a page that stands as it did reads as it did.)
mod moment {
    use std::{
        sync::OnceLock,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use serde::{Deserialize as _, Deserializer, Serializer};

    fn pair() -> (Instant, u64) {
        static PAIR: OnceLock<(Instant, u64)> = OnceLock::new();
        *PAIR.get_or_init(|| (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)))
    }

    pub fn serialize<S: Serializer>(at: &Option<Instant>, to: S) -> Result<S::Ok, S::Error> {
        let (then, wall) = pair();
        match at {
            Some(at) if *at >= then => to.serialize_some(&(wall + at.duration_since(then).as_millis() as u64)),
            Some(at) => to.serialize_some(&wall.saturating_sub(then.duration_since(*at).as_millis() as u64)),
            None => to.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Instant>, D::Error> {
        let (then, wall) = pair();
        Ok(Option::<u64>::deserialize(from)?.and_then(|at| if at >= wall { then.checked_add(Duration::from_millis(at - wall)) } else { then.checked_sub(Duration::from_millis(wall - at)) }))
    }
}

/// Connection lifecycle state for one Rex host.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostConnState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting { attempt: u32, last_error: String },
    Error(String),
}

/// Olo's helper on a host (`olo-rex-link`), as the host's connection
/// found it or left it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostHelper {
    /// Not looked for: the host isn't reached over SSH, the setting is
    /// off, or it isn't connected.
    #[default]
    None,
    /// The control connection goes through it: what is typed is sent
    /// as it is typed.
    Used,
    /// It is being put there now.
    Installing,
    /// It is there, for the next connection.
    Ready,
    /// The host goes without, and why (said to the person).
    Without(String),
}

/// One of the things of Olo's that is put on a far host from here (the
/// Host window; `RexHub::change_host`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostThing {
    /// Olo's typing helper: one file in the account's home.
    Helper,
    /// Olo's bridge: its shims.
    Bridge,
    /// The skill that tells agents there of the bridge and of Rex.
    Skill,
    /// The desktop commands there (`xdg-open`, `notify-send`, the
    /// clipboard's…): `bridge::COMMANDS`.
    Commands,
    /// A Token Pool of its own there, with this computer's accounts
    /// (put there and kept in step by this computer's Token Pool:
    /// `pool`).
    Pool,
    /// Olo itself there, with Chrome, for Agent Screens of the host's
    /// own (put there by the host's helper from Olo's release:
    /// `host_screens`).
    Screens,
}

/// What action is being done to a [`HostThing`] on a far host.
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOp {
    Install,
    Update,
    Remove,
}

/// A host's folder kept in step here (`RexKept`), as it stands now.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Kept {
    pub host_key: String,
    /// The folder there, whole.
    pub there: String,
    pub mirror: bool,
    pub direction: olo_protocol::RexSyncDirection,
    pub shallow: bool,
    pub exclude: Vec<String>,
    /// Conflict copies currently present in the folder (two-way sync).
    pub conflicts: Vec<String>,
    pub state: KeptState,
    /// Its last sync: when, how many files it had, how much went.
    pub last: Option<(std::time::SystemTime, u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptState {
    /// Its host isn't connected (or its helper not there yet).
    Waiting,
    Syncing,
    InStep,
    /// Gone there: the folder was taken away or moved.
    Gone,
    Failed(String),
}

impl KeptState {
    /// As `olo sync ls` says it.
    pub fn said(&self) -> String {
        match self {
            KeptState::Waiting => "waiting for its host".into(),
            KeptState::Syncing => "syncing".into(),
            KeptState::InStep => "in step".into(),
            KeptState::Gone => "gone there".into(),
            KeptState::Failed(why) => format!("failed: {why}"),
        }
    }
}

/// A coding agent the skill is put for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];

    /// Its name, as a person knows it.
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Antigravity => "Antigravity",
        }
    }

    /// What the host calls it ([`AGENTS_THERE`]; the helper's `context`).
    pub fn key(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Antigravity => "agy",
        }
    }

    /// Where it reads the skill, as a person would write it.
    pub fn reads(self) -> &'static str {
        match self {
            Agent::Claude => "~/.claude/skills/olo-rex-bridge",
            Agent::Codex | Agent::Antigravity => "~/.agents/skills/olo-rex-bridge",
        }
    }
}

/// How the skill stands for one agent on a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillFor {
    /// The agent isn't on the host: nothing is put for it.
    NotThere,
    /// Its skill and its note are this Olo's.
    Current,
    /// Something of it is missing, or another Olo's: Update puts it.
    Behind,
    /// The host's helper puts its copy and its note, and none that can
    /// is there (Olo's typing helper is off, or older than the command).
    NeedsHelper,
    /// A skill of this name that isn't Olo's is where it would go: left.
    Theirs,
    /// The host's person turned the agents' notes off there
    /// (`~/.config/olo/agent-context.off`).
    Off,
}

/// How a host's pool stands, as it was last asked ([`probe`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PoolStands {
    /// Its program is there.
    pub installed: bool,
    /// Its service answers.
    pub running: bool,
    /// The program there is the one this Olo carries.
    pub current: bool,
    /// It speaks what this Olo does (`host::VERSION`): one from before
    /// can't be shown or managed until it's updated.
    pub speaks: bool,
    /// How many accounts it said it has.
    pub accounts: Option<usize>,
    /// Turned off there: its clients pass through.
    pub off: bool,
}

impl PoolStands {
    /// A newer program came with this Olo than the one there
    /// (`carried`: this Olo carries the pool's program for hosts at all,
    /// [`Carries::pool`]).
    pub fn behind(&self, carried: bool) -> bool {
        self.installed && carried && !(self.current && self.speaks)
    }
}

/// How a host's direct-to-cloud backup service stands, as last probed over SSH.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BackupStands {
    /// `olo-diskbackup-host` is installed in `~/.local/share/olo/backup/`.
    pub installed: bool,
    /// `olo-backup.service` answers on its socket.
    pub running: bool,
    /// Installed binary hash matches the build this Olo carries.
    pub current: bool,
    /// Installed binary speaks `olo_diskbackup::host::VERSION`.
    pub speaks: bool,
    /// Compact probe summary (target, enabled, doing, last_ok, error, progress).
    pub status: Option<olo_diskbackup::host::ProbeStatus>,
}

impl BackupStands {
    pub fn behind(&self, carried: bool) -> bool {
        self.installed && carried && !(self.current && self.speaks)
    }

    /// Active for the bottom-right Backup indicator: service running, target set,
    /// and backups enabled (not paused).
    pub fn active(&self) -> bool {
        self.running && self.status.as_ref().is_some_and(|s| s.enabled && s.target != olo_protocol::diskbackup::Target::None)
    }
}

/// Live data shown on a far host's Backups tab in Preferences ▸ Olo Rex Client.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HostBackupPage {
    /// Full live snapshot from `olo-diskbackup-host watch` (when running & speaking).
    pub view: Option<olo_diskbackup::host::View>,
    /// Last destination reachability & storage quota check (`Ask::LookAt`).
    pub where_: Option<Result<olo_diskbackup_ui::Where, String>>,
    /// Connected Google accounts on this desktop allowed for Google Drive backups.
    pub drive_choices: olo_diskbackup_ui::DriveChoices,
    /// True while installing, connecting Drive, updating, disconnecting, or removing.
    pub busy: bool,
    /// Latest status or error note (`(message, is_error)`).
    pub note: Option<(String, bool)>,
}

/// Pending confirmation when chosen files to restore already exist on the Rex host.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RestoreConfirm {
    pub snapshot_id: String,
    pub snapshot_time: i64,
    pub existing: Vec<String>,
    pub replace_pairs: Vec<(String, String)>,
    pub keep_both_pairs: Vec<(String, String)>,
}

/// Live state of a far host's Restore window (served via `olo_rex_manage::Page::BackupRestore`).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HostBackupRestorePage {
    pub host_key: String,
    pub host_name: String,
    pub home: String,
    pub snapshots: Vec<olo_protocol::diskbackup::SnapshotInfo>,
    pub selected_snapshot: Option<String>,
    pub dir: String,
    pub entries: Vec<olo_diskbackup_ui::RestoreEntry>,
    pub loading: bool,
    pub status: (String, bool),
    pub restoring: bool,
    pub confirm_replace: Option<RestoreConfirm>,
}

/// Actions sent from Preferences' Host Restore window to Olo Rex Client.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum BackupRestoreDo {
    SelectSnapshot { id: String },
    ListDir { path: String },
    Up,
    RestoreHere { names: Vec<String> },
    RestoreTo { names: Vec<String>, dest_dir: String },
    ConfirmRestore { keep_both: bool },
    CancelConfirm,
    Stop,
}

/// One of a host's screens, as its `olo-screen list` has it.
#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct ScreenRow {
    pub name: String,
    /// The name it was given to show by, if any.
    pub title: Option<String>,
    pub running: bool,
    /// Put out of the way there (`archive`): listed last, dimmer.
    pub archived: bool,
    /// Its size in points, and when it was started (seconds since the
    /// epoch; a running one's).
    pub size: (u32, u32),
    pub started: Option<u64>,
}

impl ScreenRow {
    /// How it stands, in a word: "Running", "Stopped", "Archived".
    pub fn said(&self) -> &'static str {
        match (self.running, self.archived) {
            (true, _) => "Running",
            (false, false) => "Stopped",
            (false, true) => "Archived",
        }
    }

    /// Show when a running screen started in the viewer's local time.
    pub fn started_said(&self) -> String {
        self.started_on(day(olo_kit::clock::now()))
    }

    pub(crate) fn started_on(&self, today: Day) -> String {
        match self.started.filter(|_| self.running) {
            Some(at) => started_at(olo_kit::clock::local(at as i64), today),
            None => String::new(),
        }
    }
}

pub(crate) fn day(time: olo_kit::clock::Local) -> Day {
    Day::new(time.year, (time.month + 1) as u8, time.day as u8)
}

/// Compare calendar dates. A day can be shorter or longer than 24 hours.
pub fn started_at(then: olo_kit::clock::Local, today: Day) -> String {
    let started = day(then);
    if started == today {
        then.clock()
    } else if started == today.plus(-1) {
        olo_kit::words::tr("Yesterday").to_string()
    } else {
        started.written(true, false)
    }
}

/// A host's screens in the list's order: those that run first, the one
/// started last at their head (a screen just started is the first row,
/// never one out of sight in a list that scrolls); then the stopped,
/// then the archived, each by name.
pub fn in_order(rows: &mut [ScreenRow]) {
    rows.sort_by(|a, b| {
        (!a.running, a.archived, std::cmp::Reverse(a.started.filter(|_| a.running)), &a.name).cmp(&(!b.running, b.archived, std::cmp::Reverse(b.started.filter(|_| b.running)), &b.name))
    });
}

/// What a host has for screens of its own, as last heard.
#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct ScreensThere {
    /// Its helper has `screen` (one from before update 16, or none,
    /// hasn't: nothing can be put there until the helper is this Olo's).
    pub helper: bool,
    /// Its helper answered `screen --protocol` with `proto >= 1` and
    /// `"follow"` in `commands` (distinguishing live-follow helpers from
    /// older pre-Step-5 helpers that only implement `status`/`list`).
    pub helper_follow: bool,
    /// Olo's version there; none: not there.
    pub installed: Option<String>,
    /// When the release it was put from was made (its commit's time):
    /// by this, whether this Olo is newer.
    pub committed: Option<u64>,
    pub chrome: Option<String>,
    /// Libraries its programs ask for that the host hasn't, and ones it
    /// has too old for them.
    pub missing: Vec<String>,
    pub older: Vec<String>,
    /// Mesa's EGL and software renderer are there (a host with no GPU
    /// draws with them).
    pub software: bool,
    /// `olo screen` there means the host's own when it isn't said.
    pub on_host: bool,
    /// What Olo holds on disk there.
    pub bytes: u64,
    /// The screens that run there now, by name.
    pub running: Vec<String>,
    /// Every screen there (running first, then stopped, then archived,
    /// each by name), where the host was asked for them.
    pub rows: Vec<ScreenRow>,
}

/// How a host stands, for the Host window: what it has of Olo's, as
/// last heard.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HostStands {
    /// Its folders kept in step here (`olo sync`).
    pub kept: Vec<Kept>,
    pub name: String,
    /// Where it is, as a person writes it: `you@host` for one reached
    /// over SSH.
    pub address: String,
    pub conn: HostConnState,
    /// Reached over SSH: what is put there and taken off goes that way.
    pub ssh: bool,
    pub helper: HostHelper,
    /// Whether the helper installed on the host is this Olo's build
    /// (the app's `link::ID`): `Some(true)` up to date, `Some(false)` an
    /// older build is there or auto-update failed, `None` not installed
    /// or not yet checked.
    pub helper_current: Option<bool>,
    /// What failed when auto-updating the helper while an older build
    /// was already in use.
    pub helper_sync_err: Option<String>,
    /// The helper was taken off this host here, and isn't put back by
    /// itself (`Settings::helper_hosts`: "off").
    pub helper_kept_off: bool,
    /// Olo's typing helper on hosts (Preferences ▸ Rex ▸ General).
    pub helper_setting: bool,
    /// What this Olo Rex Client carries to put on a host.
    pub carries: Carries,
    /// Whether the bridge's shims are there; none: not asked, or not
    /// answered.
    pub bridge: Option<bool>,
    /// What of the bridge's is granted to the host here (Preferences ▸
    /// Rex), each in a word or two; none: nothing.
    pub granted: Vec<String>,
    /// Where the SSH keys are granted: what the host was last offered
    /// of them, by their items' names ([`HostRuntime::agent_keys`]).
    pub agent_keys: Option<Result<Vec<String>, String>>,
    pub skill: Option<bool>,
    /// Whether the installed bridge skill matches this Olo's stamp.
    pub skill_current: Option<bool>,
    /// Last auto-sync failure for the bridge skill, if any.
    pub skill_sync_err: Option<String>,
    /// How the skill stands for each coding agent there, in
    /// `bridge::Agent::ALL`'s order: none until the host said.
    pub skill_for: Option<[SkillFor; 3]>,
    /// The desktop commands there (`bridge::COMMANDS`): none until asked.
    pub commands: Option<bool>,
    /// Whether the installed desktop commands match this Olo's stamp.
    pub commands_current: Option<bool>,
    /// Last auto-sync failure for desktop commands, if any.
    pub commands_sync_err: Option<String>,
    /// What it has for Agent Screens of its own; none: not asked yet.
    pub screens: Option<ScreensThere>,
    /// How far putting Olo there is, while it is being put: in words,
    /// and of the whole (0 to 1).
    pub screens_doing: Option<(String, f32)>,
    /// This Olo's own release, if it is one: when it was made (a
    /// host's Olo from an earlier one can be updated) and its version.
    pub this_olo: Option<(u64, String)>,
    /// How its Token Pool stands, as the host itself said when it was
    /// last asked (`pool::probe`), or why it couldn't be asked; none: not
    /// asked yet.
    pub pool: Option<Result<PoolStands, String>>,
    /// How its direct-to-cloud backup service stands (`backup::probe`), or why
    /// it couldn't be asked; none: not asked yet.
    #[serde(default)]
    pub backup: Option<Result<BackupStands, String>>,
    /// Its Rex server's version, as it said when it connected.
    pub version: Option<String>,
    /// Newer Rex server package known for this host (from the Server
    /// window's package-repository check).
    pub server_newer: Option<String>,
    /// How the account there stands; none: not asked yet. (This and the
    /// five after it are said since protocol 3: an app from before says
    /// none of them.)
    #[serde(default)]
    pub account: Option<olo_rex_client::ready::Account>,
    /// The person's agent settings there: summary of files to copy,
    /// conflicts, new items, and remembered choices.
    #[serde(default)]
    pub carried: Option<olo_rex_client::carry::Summary>,
    /// The agents' sessions there, of those used in the window chosen
    /// (`olo_rex_client::sessions`); none: not asked yet.
    #[serde(default)]
    pub sessions: Option<olo_rex_client::sessions::Summary>,
    #[serde(default)]
    pub sessions_window: olo_rex_client::sessions::Window,
    /// The person's repositories, and how each stands there (none:
    /// not asked yet, or the list changed since).
    #[serde(default)]
    pub repos: Vec<olo_rex_client::repos::Repo>,
    #[serde(default)]
    pub repos_there: Option<Vec<olo_rex_client::repos::There>>,
}

/// What the window is of, and at.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Shown {
    /// The host's key in the hub.
    pub key: String,
    /// The host's instance ID when the window opened (so clicks queued for an
    /// older/replaced host never run on its replacement).
    pub host_instance_id: u64,
    /// The name it goes by, as the window opened (its title's: kept
    /// here so the title is made without asking the app for its hub,
    /// which whoever opens the window may be holding).
    pub name: String,
    /// What is being installed, updated, or removed now.
    pub doing: Vec<(HostThing, HostOp)>,
    /// What couldn't be done last, of each thing, and what the host
    /// said.
    pub failed: Vec<(HostThing, HostOp, String)>,
    /// The host is being asked again what it has (Check Again).
    pub checking: bool,
    /// Remove All… was pressed, and waits to be told yes or no.
    pub asking_all: bool,
    /// The tab shown: Rex, Olo Integration, Files, Screens, Tweaks.
    pub tab: usize,
    /// Where an agent's screen opens there is being changed (to the
    /// host's own, `true`): shown as chosen until the host has answered.
    pub screens_default: Option<bool>,
    /// What is being done to which of the host's screens now.
    pub screen_doing: Vec<(String, ScreenDo)>,
    /// What couldn't be done to one of them last: its name, what wasn't
    /// done ("Couldn’t stop review") and why, the two halves of one
    /// sentence (the first in the ink of the window's other failures).
    pub screen_failed: Option<(String, String, String)>,
}

/// What is done to one of a host's screens from the Host window.
#[derive(Copy, Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenDo {
    /// Stopped there (what runs on it ends; the screen is kept).
    Stop,
}

impl Shown {
    /// What is being done to the host's screen `name` now, if anything.
    pub fn screen_doing(&self, name: &str) -> Option<ScreenDo> {
        self.screen_doing.iter().find(|(n, _)| n == name).map(|(_, what)| *what)
    }

    /// What is being done to `thing` right now, if anything.
    pub fn doing(&self, thing: HostThing) -> Option<HostOp> {
        self.doing.iter().find(|(t, _)| *t == thing).map(|(_, op)| *op)
    }

    /// What the host said when `thing` couldn't be installed, updated,
    /// or removed, the last time.
    pub fn failed(&self, thing: HostThing) -> Option<(HostOp, &str)> {
        self.failed.iter().find(|(t, ..)| *t == thing).map(|(_, op, said)| (*op, said.as_str()))
    }
}

/// Remove All… was pressed (`true`), or its question answered no.
/// The Tweaks tab's place among the window's tabs: the machine's own
/// settings, changed as root (`server::for_tweaks`).
pub const TWEAKS: usize = 4;
/// The Backups tab's place among the window's tabs: direct-to-cloud backups
/// running on the host (`olo-diskbackup-host`).
pub const BACKUPS: usize = 5;

/// Where the window stands.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Signing in as root and asking how the server stands.
    Looking,
    /// Root there took none of the keys offered: which to offer.
    RootKey { keys: Vec<AgentKey>, chosen: usize },
    /// How it stands is shown.
    Shown,
    /// `action` put to the person: what it runs, what it costs.
    /// (`choose`: somebody is to be chosen for it first, of
    /// [`Managed::could_join`]: an account to allow, a person to add.)
    Confirm { action: Action, choose: bool },
    /// It is being done; `said`, the last line it wrote.
    Working { action: Action, said: String },
    /// It didn't go: `what`, in a few words (the heading); `why`, what
    /// Rex has to say of it; `said`, what the host said, in its own
    /// words (or nothing). `icon`: the alert's. `log`: the service
    /// whose log may say more (Show Log).
    Failed { what: String, why: String, said: String, icon: String, log: Option<Service> },
}

/// Which page of the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    Server,
    /// Who may use it: the login server's accounts, or the `rex`
    /// group's members where the server is the shared one.
    People,
    Log,
}

impl Page {
    pub const ALL: [Page; 3] = [Page::Server, Page::People, Page::Log];
}

/// A host whose server is being looked after.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Managed {
    /// The name the host goes by in Rex.
    pub name: String,
    /// The account's own connection; root's is the same host's.
    pub target: SshTarget,
    /// The key root is offered (its fingerprint); none: the agent's, in turn.
    pub root_key: Option<String>,
    /// How root's work reaches root: with sudo where the account may use
    /// it without a password, else a root login; none until the host's
    /// first look asks (`provision::can_sudo`).
    pub root_by: Option<RootBy>,
    pub stage: Stage,
    /// The server as the host last said it stands, and when it said so
    /// (how long a service has run is counted on from then).
    pub server: Option<Server>,
    #[serde(with = "moment")]
    pub read: Option<std::time::Instant>,
    pub page: Page,
    /// The log shown: of which service, over which range, whether it
    /// is being read, and when it last was.
    pub log: Option<Vec<String>>,
    #[serde(with = "moment")]
    pub log_read: Option<std::time::Instant>,
    pub log_of: Service,
    pub log_range: LogRange,
    pub log_reading: bool,
    /// Identifies each confirmation opened so its scroll view starts at the
    /// top when opened and keeps its position across redraws of the same one.
    pub confirm_id: u64,
}

impl Managed {
    /// Who runs root's work, as it is said to the person, once, over what
    /// is run ("Olo Rex Client runs this as {}:"): `root@HOST`, or root through the
    /// account's sudo ("root, with sudo as alice": "as alice with sudo"
    /// read as broken, both looks).
    pub fn root(&self) -> String {
        match self.root_by {
            Some(RootBy::Sudo) => olo_kit::tr!("root, with sudo as {}", self.target.user.as_deref().unwrap_or_default()).into(),
            _ => format!("root@{}", self.target.host),
        }
    }

    /// Whether the host's server is the shared one: its people are the
    /// `rex` group's members, not a file's accounts.
    pub fn shared(&self) -> bool {
        self.server.as_ref().is_some_and(|s| s.mode() == Some(ServerMode::Shared))
    }

    /// The people who could be let in on the People page: those the
    /// login server doesn't list, or those not in the `rex` group.
    pub fn could_join(&self) -> Vec<Person> {
        let Some(server) = &self.server else { return Vec::new() };
        if self.shared() { server.not_members().into_iter().cloned().collect() } else { server.not_listed().into_iter().cloned().collect() }
    }

    /// Letting `person` in, as this host's server lets people in.
    pub fn letting_in(&self, person: &Person) -> Action {
        if self.shared() { Action::Join(person.name.clone()) } else { Action::Allow(person.clone()) }
    }
}

impl ScreensThere {
    /// Why a screen wouldn't start there though Olo is, and what
    /// cures it, in a sentence or two; none: nothing is lacking. (What
    /// is missing, then what to do about it and how to have it looked
    /// at again: a reviewer's, of a line that named the problem alone.)
    pub fn lacking(&self) -> Option<String> {
        use olo_kit::tr;
        if !self.older.is_empty() {
            Some(tr!("The host’s system is older than Olo’s programs need ({}). Only a newer system there cures it.", self.older.join(", ")).to_string())
        } else if !self.missing.is_empty() {
            Some(tr!("Missing on the host: {}. Install them there (needs root), then Check Again.", self.missing.join(", ")).to_string())
        } else if !self.software {
            Some(olo_kit::words::tr("The host has no software renderer (Mesa’s EGL and its drivers). Install them there (needs root), then Check Again.").to_string())
        } else {
            None
        }
    }

    /// The screens that run there now, in a sentence; none: none do.
    pub fn running_said(&self) -> Option<String> {
        match self.running.as_slice() {
            [] => None,
            [one] => Some(olo_kit::tr!("1 screen running: {}.", one).to_string()),
            many => Some(olo_kit::tr!("{} screens running: {}.", many.len(), many.join(", ")).to_string()),
        }
    }

    /// The version there and this Olo's, where this one is the later
    /// ("2026.11.24 → 2026.11.26": what is there, and what updating
    /// brings; the one there alone read as the one on offer, a
    /// reviewer's). Two of the same day are told apart by their builds.
    pub fn update_said(&self, mine: &str) -> Option<String> {
        let theirs = self.installed.as_deref()?;
        let day = |v: &str| v.split('-').next().unwrap_or(v).to_owned();
        Some(if day(theirs) == day(mine) { format!("{theirs} → {mine}") } else { format!("{} → {}", day(theirs), day(mine)) })
    }

    /// What is there, after its state on the line: "Olo 2026.11.26,
    /// Chrome 158, 2.2 GB" (by commas, as the bridge's line has what is
    /// granted: the line's own dot before them is the only one).
    pub fn summary(&self) -> Option<String> {
        let olo = self.installed.as_deref()?;
        let mut parts = vec![format!("Olo {}", olo.split('-').next().unwrap_or(olo))];
        if let Some(chrome) = &self.chrome {
            parts.push(format!("Chrome {}", chrome.split('.').next().unwrap_or(chrome)));
        }
        if self.bytes > 0 {
            parts.push(olo_kit::files::format_size(self.bytes));
        }
        Some(parts.join(", "))
    }
}

/// The Host page as the app says it to its pane in Preferences (the
/// manage socket's `host` page): which host and what is being done to
/// it, how the host stands, and what else the page is drawn from.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HostPage {
    pub shown: Shown,
    pub stands: HostStands,
    /// Its Rex server and the machine's own settings can be looked
    /// after from here as root: a host reached over SSH as an account.
    pub managed: bool,
    /// Its screens can be looked at live from here.
    pub live: bool,
    /// The machine's own settings (the Tweaks tab), as root last found
    /// them, where they have been asked for.
    pub tweaks: Option<Managed>,
    /// Live state for the Backups tab (settings, progress, snapshots, Drive
    /// quota, and connected Google accounts).
    #[serde(default)]
    pub backup_page: Option<HostBackupPage>,
}

/// The Host window's tab called `name` (`rex`, `olo`, `files`,
/// `screens`, `tweaks`, `backups`, or its words, any case): `host.manage:KEY:TAB`.
pub fn tab_named(name: &str) -> Option<usize> {
    match name.trim().to_ascii_lowercase().as_str() {
        "rex" => Some(0),
        "olo" | "olo integration" | "integration" => Some(1),
        "files" => Some(2),
        "screens" | "agent screens" => Some(3),
        "tweaks" => Some(TWEAKS),
        "backups" | "backup" => Some(BACKUPS),
        _ => None,
    }
}

#[cfg(test)]
mod date_tests {
    use super::ScreenRow;
    use olo_kit::{clock, words};

    #[test]
    fn local_panels_started_uses_yesterday_after_the_spring_clock_change() {
        crate::test_language::in_zone("de", "America/New_York", || {
            // March 9 at 00:30, only 23½ hours after March 8 began.
            let now = 1_773_030_600;
            let started = |at| ScreenRow { running: true, started: Some(at), ..Default::default() }.started_on(olo_kit::when::local_day(now));
            assert_eq!(started(1_772_946_000), "Gestern");
            assert_eq!(started(1_772_945_999), "7. März");
            clock::set_twenty_four_hour(true);
            assert_eq!(started(1_773_030_600), "00:30");
            words::set("ja");
            clock::set_twenty_four_hour(false);
            assert_eq!(started(1_773_030_600), "午前12:30");
        });
    }
}
