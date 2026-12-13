//! Coding agents told about their tab's group (Preferences ▸ Terminal ▸
//! "Tell coding agents about the repositories in their tab group", off
//! by default): a Claude Code or Codex in a tab of a group whose tabs
//! are in more than one repository (a group per feature, the feature
//! spanning repositories) is told the group's name and those
//! repositories and worktrees, its own marked, and nothing assumed about
//! what they are for.
//!
//! Through the agents' own hooks, both of which take a command's output
//! as context: on, Terminal puts `olo-terminal --agent-context` in Claude
//! Code's `settings.json` and Codex's `hooks.json` (`SessionStart`, and
//! `UserPromptSubmit` to keep it current: printed again only when the
//! group changed); off, it takes them out again, leaving the rest of
//! each file as it was. Codex asks the person once to trust the hook
//! (`/hooks`). While on, Terminal keeps its tabs' groups in a file of its
//! own (`$XDG_RUNTIME_DIR/olo-terminal-groups-<display>.json`, every two seconds
//! when they change: each tab's shell's pid, group, folder and agent),
//! which the hook reads: Claude Code runs it under the tab's shell (its
//! pid is an ancestor), Codex in its daemon, so there the tab is found
//! by the session's folder (one running Codex first).
//!
//! The same hook tells them to keep their tab's title current when that
//! setting is on (agent_title.rs: at the start, then a line with each
//! prompt), and to use Olo's Agent Screens for anything graphical, and
//! how (Preferences ▸ Terminal ▸ "Tell coding agents to use Olo's Agent
//! Screens": at the start, [`SCREENS`], kept beside the screens' skill;
//! said to any agent in an Olo session, in a tab or not). The file is
//! kept while any is on, and says which.

use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What marks the hook as Olo's in an agent's settings.
pub const FLAG: &str = "--agent-context";

/// The events it is a hook of.
const EVENTS: [&str; 2] = ["SessionStart", "UserPromptSubmit"];

/// What agents are told about Agent Screens at the start (with the
/// screens' skill, apps/screen/SKILL.md, which says the rest).
pub const SCREENS: &str = include_str!("../../screen/agent-context.md");

/// What agents are told about temporary files at the start, where /tmp is
/// held in memory (Ben, 2026-11-05: "inject instructions to those coding
/// harnesses that if they need to write/use files to a temp location they
/// should use /var/tmp and not /tmp and explain why").
pub const SCRATCH: &str = "Temporary files: on this computer /tmp is held in RAM (a tmpfs), so whatever is written there takes the person's memory until it's removed. Put scratch files, build directories (a CARGO_TARGET_DIR), downloads, screenshots and copies of builds in a directory of your own under /var/tmp, which is on disk, and remove it when you're done. Don't write to /tmp.";

/// A tab, as the hook needs it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TabInfo {
    /// Its shell's pid.
    pub shell: Option<i32>,
    /// Its group's name.
    pub group: Option<String>,
    pub cwd: Option<PathBuf>,
    /// The coding agent running in it ("Claude Code", "Codex").
    pub agent: Option<String>,
    /// Its Terminal's display (`wayland-1`), to reach it there.
    #[serde(default)]
    pub display: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub tabs: Vec<TabInfo>,
    /// Agents are told about their groups (from before the titles: on).
    pub groups: bool,
    /// Agents keep their tabs' titles current (agent_title.rs).
    pub titles: bool,
    /// Agents are told to use Agent Screens ([`SCREENS`]).
    pub screens: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Snapshot { tabs: Vec::new(), groups: true, titles: false, screens: false }
    }
}

/// (A coding agent's MCP server may have no `XDG_RUNTIME_DIR`: Codex
/// starts its servers with a bare environment.)
fn runtime_dir() -> PathBuf {
    olo_xdg::runtime_dir()
}

/// This Terminal's (one for each Olo session, by its display: Agent
/// Screens run Terminals of their own).
fn snapshot_path() -> PathBuf {
    let display: String = olo_xdg::display_name().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    runtime_dir().join(format!("{SNAPSHOT}-{display}.json"))
}

const SNAPSHOT: &str = "olo-terminal-groups";

/// Every Terminal's tabs (each session's), and what agents are told (any
/// Terminal's settings: they're the person's, one for all).
pub fn read_all() -> Option<Snapshot> {
    let mut tabs = Vec::new();
    let (mut any, mut groups, mut titles, mut screens) = (false, false, false, false);
    for e in std::fs::read_dir(runtime_dir()).ok()?.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with(SNAPSHOT) && name.ends_with(".json")) {
            continue;
        }
        if let Some(s) = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<Snapshot>(&b).ok()) {
            any = true;
            groups |= s.groups;
            titles |= s.titles;
            screens |= s.screens;
            // (Not a Terminal's that has gone: its shells have.)
            tabs.extend(s.tabs.into_iter().filter(|t| t.shell.is_none_or(|p| Path::new(&format!("/proc/{p}")).exists())));
        }
    }
    any.then_some(Snapshot { tabs, groups, titles, screens })
}

/// Keep `s` for the hook (a new file put in place of the old, for this
/// user only).
pub fn write(s: &Snapshot) -> std::io::Result<()> {
    olo_kit::store::write(&snapshot_path(), &serde_json::to_vec(s).map_err(std::io::Error::other)?)
}

/// Off: no file for the hook to find.
pub fn clear() {
    let _ = std::fs::remove_file(snapshot_path());
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Claude Code's settings file (`CLAUDE_CONFIG_DIR` or ~/.claude), and
/// Codex's hooks (`CODEX_HOME` or ~/.codex): each only if that agent is
/// set up here (its folder there).
fn hook_files() -> Vec<PathBuf> {
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".claude"));
    let codex = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"));
    [(claude, "settings.json"), (codex, "hooks.json")].into_iter().filter(|(dir, _)| dir.is_dir()).map(|(dir, file)| dir.join(file)).collect()
}

/// Why one of an agent's settings files was left as it is: where its
/// fault is, never anything it holds (a key, a token, an address).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfit {
    /// It couldn't be read: a permission, a folder in its place, the disk.
    Unreadable(std::io::ErrorKind),
    NotText { line: usize, column: usize },
    CutOff { line: usize, column: usize },
    NotJson { line: usize, column: usize },
    NotToml { line: usize, column: usize },
    NotAnObject,
    /// A part Olo puts its own in (`hooks`, `mcpServers`, `mcp_servers`…)
    /// holds something of another kind.
    Part(&'static str),
}

/// A file of an agent's that Terminal left as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    pub path: PathBuf,
    pub unfit: Unfit,
}

impl Left {
    /// What is wrong with it, in the person's words (the file named as
    /// they know it: `~/.claude/settings.json`).
    pub fn said(&self) -> String {
        let path = olo_xdg::display_path(&self.path);
        match self.unfit {
            Unfit::Unreadable(std::io::ErrorKind::PermissionDenied) => olo_kit::tr!("{} can’t be read: permission denied.", path),
            Unfit::Unreadable(std::io::ErrorKind::IsADirectory) => olo_kit::tr!("{} is a folder.", path),
            Unfit::Unreadable(_) => olo_kit::tr!("{} can’t be read.", path),
            Unfit::NotText { line, column } => olo_kit::tr!("{} isn’t text (line {}, column {}).", path, line, column),
            Unfit::CutOff { line, column } => olo_kit::tr!("{} is cut off (line {}, column {}).", path, line, column),
            Unfit::NotJson { line, column } => olo_kit::tr!("{} isn’t JSON (line {}, column {}).", path, line, column),
            Unfit::NotToml { line, column } => olo_kit::tr!("{} isn’t TOML (line {}, column {}).", path, line, column),
            Unfit::NotAnObject => olo_kit::tr!("{} doesn’t hold a JSON object.", path),
            Unfit::Part(part) => olo_kit::tr!("In {}, “{}” isn’t the kind of value it should be.", path, part),
        }
    }
}

/// What kept Terminal from putting its part in an agent's settings, or
/// taking it out: a file it left as it is, or one it couldn't write.
#[derive(Debug)]
pub enum NotDone {
    Left(Left),
    Unwritten(String),
}

impl std::fmt::Display for NotDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotDone::Left(left) => f.write_str(&left.said()),
            NotDone::Unwritten(why) => f.write_str(why),
        }
    }
}

/// The line and column (from 1; the column in characters) of byte `at` of
/// `bytes`, which are text up to there.
pub(crate) fn line_and_column(bytes: &[u8], at: usize) -> (usize, usize) {
    let before = &bytes[..at.min(bytes.len())];
    let start = before.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let column = std::str::from_utf8(&before[start..]).map_or(before.len() - start, |s| s.chars().count());
    (before.iter().filter(|&&b| b == b'\n').count() + 1, column + 1)
}

/// An agent's JSON settings at `path` as they are, to change (`on`: to put
/// Olo's part in). None there is `{}` when putting in and nothing to do
/// when taking out; nothing but blanks is `{}`. One that can't be read,
/// isn't text, is cut off, isn't JSON or isn't an object is left as it
/// is: until 2026-12-09 one that couldn't be read while putting in, or
/// one that wasn't an object, was written over (found-8).
pub(crate) fn json_as_it_is(path: &Path, on: bool) -> Result<Option<Value>, Left> {
    let left = |unfit| Left { path: path.to_owned(), unfit };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(on.then(|| json!({}))),
        Err(e) => return Err(left(Unfit::Unreadable(e.kind()))),
    };
    if let Err(e) = std::str::from_utf8(&bytes) {
        let (line, column) = line_and_column(&bytes, e.valid_up_to());
        return Err(left(Unfit::NotText { line, column }));
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Some(json!({})));
    }
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| {
        let (line, column) = (e.line(), e.column());
        left(if e.is_eof() { Unfit::CutOff { line, column } } else { Unfit::NotJson { line, column } })
    })?;
    if !v.is_object() {
        return Err(left(Unfit::NotAnObject));
    }
    Ok(Some(v))
}

/// The hook's events, as the parts of `hooks` they are.
const EVENT_PARTS: [&str; 2] = ["hooks.SessionStart", "hooks.UserPromptSubmit"];

/// `v` (an agent's settings) with Olo's hook (`command`) on each event,
/// or none of it; anything else as it was. Whether it changed; a `hooks`
/// that isn't an object, or an event's that isn't a list, is never
/// replaced.
fn set_hook(v: &mut Value, command: &str, on: bool) -> Result<bool, Unfit> {
    let before = v.clone();
    let ours = |entry: &Value| entry["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| h["command"].as_str().is_some_and(|c| c.contains(FLAG))));
    let root = v.as_object_mut().ok_or(Unfit::NotAnObject)?;
    match root.get("hooks") {
        Some(hooks) if !hooks.is_object() => return Err(Unfit::Part("hooks")),
        Some(hooks) => {
            if let Some(at) = EVENTS.iter().position(|e| hooks.get(*e).is_some_and(|list| !list.is_array())) {
                return Err(Unfit::Part(EVENT_PARTS[at]));
            }
        }
        None => {
            root.insert("hooks".into(), json!({}));
        }
    }
    let hooks = root["hooks"].as_object_mut().expect("an object");
    for event in EVENTS {
        let mut list: Vec<Value> = hooks.get(event).and_then(Value::as_array).cloned().unwrap_or_default();
        list.retain(|e| !ours(e));
        if on {
            list.push(json!({"hooks": [{"type": "command", "command": command}]}));
        }
        if list.is_empty() {
            hooks.shift_remove(event);
        } else {
            hooks.insert(event.into(), Value::Array(list));
        }
    }
    if hooks.is_empty() {
        root.shift_remove("hooks");
    }
    Ok(*v != before)
}

/// Put Olo's hook (this program, `exe`) in the agents' settings, or take
/// it out: each file that reads, whatever another's is; what wasn't done
/// and why, file by file.
pub fn set_hooks(on: bool, exe: &Path) -> Result<(), Vec<NotDone>> {
    set_hooks_in(&hook_files(), on, exe)
}

fn set_hooks_in(files: &[PathBuf], on: bool, exe: &Path) -> Result<(), Vec<NotDone>> {
    let command = format!("{} {FLAG}", exe.display());
    let mut failed = Vec::new();
    for path in files {
        let set = (|| {
            let Some(mut v) = json_as_it_is(path, on).map_err(NotDone::Left)? else { return Ok(()) };
            if !set_hook(&mut v, &command, on).map_err(|unfit| NotDone::Left(Left { path: path.clone(), unfit }))? {
                return Ok(());
            }
            let mut bytes = serde_json::to_vec_pretty(&v).map_err(|e| NotDone::Unwritten(e.to_string()))?;
            bytes.push(b'\n');
            olo_kit::store::write(path, &bytes).map_err(|e| NotDone::Unwritten(format!("{}: {e}", path.display())))?;
            tracing::info!(file = %path.display(), on, "coding agents' hook for tab groups");
            Ok(())
        })();
        if let Err(e) = set {
            failed.push(e);
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed) }
}

/// Who asks about a tab (the title tool's caller, a hook): what says
/// which tab is theirs.
///
/// A process under a tab's shell is in that tab (Claude Code, and
/// whatever it starts). One that reaches us through a server all an
/// agent's sessions share is not, for that, in the tab its family leads
/// to: Codex's app server is a child of whichever Codex window was
/// opened first, and every Codex session's tool calls and hooks come
/// from it, so by its family they were all in that first window's tab,
/// and one session's title was set on another's tab, in another
/// window (Ben, 2026-11-21: "terminal app is mixing up tab names").
/// For such an asker only the folder it gives says where it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Asker {
    /// Its family as far as it says which tab: it and its ancestors, it
    /// first, and nothing from a shared server on.
    pub lineage: Vec<i32>,
    /// The agent it runs under (its nearest ancestor that is one), as a
    /// tab names it.
    pub agent: Option<&'static str>,
    /// The folder it is in: its own only (not a shared server's, which
    /// is some other session's).
    pub own: Option<PathBuf>,
    /// Whether it asks through a server all its agent's sessions share.
    pub shared: bool,
}

/// Who process `pid` is, as an asker.
pub fn asker(pid: i32) -> Asker {
    let family = lineage(pid);
    let agent = own_agent(&family);
    let lineage = before_shared(&family, &crate::agent::serves_every_session);
    let shared = lineage.len() < family.len();
    let own = (!shared).then(|| std::fs::read_link(format!("/proc/{pid}/cwd")).ok()).flatten();
    Asker { lineage, agent, own, shared }
}

/// `family` up to, and without, the first of it that is a shared server.
fn before_shared(family: &[i32], shared: &dyn Fn(i32) -> bool) -> Vec<i32> {
    let end = family.iter().position(|&p| shared(p)).unwrap_or(family.len());
    family[..end].to_vec()
}

/// `pid` and its ancestors, it first (a process that asked the tab title
/// service: the agent itself).
pub fn lineage(pid: i32) -> Vec<i32> {
    let mut all = vec![pid];
    let mut pid = pid;
    while let Some(p) = parent(pid).filter(|&p| p > 1 && all.len() < 64) {
        all.push(p);
        pid = p;
    }
    all
}

/// Process `pid`'s parent.
fn parent(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// The tab the agent is in: the one whose shell is an ancestor of this
/// process (`ancestors`), else one in the session's folder (`cwd`): one
/// running this agent (`agent`, "Codex", as the tab says it) first, then
/// one running any agent, then any; then likewise one in a folder above
/// or below it.
pub fn tab_of<'a>(s: &'a Snapshot, ancestors: &[i32], cwd: Option<&Path>, agent: Option<&str>) -> Option<&'a TabInfo> {
    if let Some(t) = s.tabs.iter().find(|t| t.shell.is_some_and(|p| ancestors.contains(&p))) {
        return Some(t);
    }
    let cwd = cwd?;
    let here = |t: &&TabInfo| t.cwd.as_deref() == Some(cwd);
    let near = |t: &&TabInfo| t.cwd.as_deref().is_some_and(|c| cwd.starts_with(c) || c.starts_with(cwd));
    let pick = |place: &dyn Fn(&&TabInfo) -> bool| {
        let mut at = s.tabs.iter().filter(|t| place(t));
        at.clone().find(|t| agent.is_some() && t.agent.as_deref() == agent).or_else(|| at.clone().find(|t| t.agent.is_some())).or_else(|| at.next())
    };
    pick(&here).or_else(|| pick(&near))
}

/// The coding agent this process runs under (its nearest ancestor that is
/// one), as a tab names it: for one run outside its tab (Codex's daemon).
pub fn own_agent(ancestors: &[i32]) -> Option<&'static str> {
    ancestors.iter().find_map(|&p| crate::agent::which(p)).map(crate::agent::Agent::name)
}

/// Where a tab is: its repository's worktree (its path, the repository's
/// main one if it's a linked worktree, its branch), else its folder.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    path: PathBuf,
    describe: String,
}

fn place_of(dir: &Path) -> Place {
    match crate::git::look(dir) {
        Some(r) => {
            let branch = r.branch.as_deref().map(|b| format!(", branch {b}")).unwrap_or_default();
            let what = if r.linked { format!("a worktree of {} ({})", r.name, r.main.display()) } else { format!("repository {}", r.name) };
            Place { describe: format!("{} ({what}{branch})", r.here.display()), path: r.here }
        }
        None => Place { describe: format!("{} (a folder, not in a git repository)", dir.display()), path: dir.to_path_buf() },
    }
}

/// The block for `tab`'s group in `s`: None if it's in none, or all its
/// tabs are in the one place.
fn block(s: &Snapshot, tab: &TabInfo, place: &dyn Fn(&Path) -> Place) -> Option<String> {
    let group = tab.group.as_deref()?;
    let own = tab.cwd.as_deref().map(place);
    let mut places: Vec<Place> = Vec::new();
    for t in s.tabs.iter().filter(|t| t.group.as_deref() == Some(group)) {
        if let Some(p) = t.cwd.as_deref().map(place)
            && !places.iter().any(|q| q.path == p.path)
        {
            places.push(p);
        }
    }
    if places.len() < 2 {
        return None;
    }
    let lines: Vec<String> = places.iter().map(|p| if own.as_ref().is_some_and(|o| o.path == p.path) { format!("- {} ← this session's", p.describe) } else { format!("- {}", p.describe) }).collect();
    Some(format!("You are running in a tab of an Olo Terminal tab group named \"{group}\". The tabs in that group are in these places (yours included):\n{}", lines.join("\n")))
}

/// What was last told to session `id` (to tell it again only when the
/// group changed).
fn told_path(id: &str) -> PathBuf {
    let id: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(80).collect();
    runtime_dir().join("olo-agent-context").join(id)
}

/// `olo-terminal --agent-context`: the hook. Claude Code or Codex gives
/// the session on stdin (its id, folder and event); what it prints is
/// added to the agent's context. Nothing printed: nothing to tell.
pub fn run() -> std::process::ExitCode {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    let cwd = v["cwd"].as_str().map(PathBuf::from);
    let event = v["hook_event_name"].as_str().unwrap_or("SessionStart");
    let session = v["session_id"].as_str().unwrap_or("");
    // (This hook is the asker: under its tab's shell, or started by a
    // server all its agent's sessions share, where only the session's
    // folder says which tab.)
    let Asker { lineage: ancestors, agent, .. } = asker(std::process::id() as i32);
    let read = read_all;
    // A tab just opened may not be in it yet (it's kept every two
    // seconds): a moment's grace, at the start only, where the tab is
    // wanted (Agent Screens' words aren't the tab's).
    let mut snapshot = read();
    let deadline = std::time::Instant::now() + Duration::from_millis(2500);
    while event == "SessionStart" && snapshot.as_ref().is_some_and(|s| (s.groups || s.titles) && tab_of(s, &ancestors, cwd.as_deref(), agent).is_none()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        snapshot = read();
    }
    let Some(s) = snapshot else { return std::process::ExitCode::SUCCESS };
    let mut said = Vec::new();
    // Agent Screens: at the start, to any agent in an Olo session.
    if s.screens && event == "SessionStart" && std::env::var_os("OLO_SESSION").is_some() {
        said.push(SCREENS.trim().to_owned());
    }
    // Scratch on disk: at the start, with the group context, where /tmp is
    // in memory.
    if s.groups && event == "SessionStart" && olo_system::env::in_memory(Path::new("/tmp")) {
        said.push(SCRATCH.to_owned());
    }
    let Some(tab) = tab_of(&s, &ancestors, cwd.as_deref(), agent) else {
        if !said.is_empty() {
            println!("{}", said.join("\n\n"));
        }
        return std::process::ExitCode::SUCCESS;
    };
    // Its title: how at the start, a reminder with each prompt.
    if s.titles {
        said.push(if event == "UserPromptSubmit" { crate::agent_title::REMINDER } else { crate::agent_title::INSTRUCTIONS }.to_owned());
    }
    // Its group: again only when it changed.
    let text = if s.groups { block(&s, tab, &place_of).unwrap_or_default() } else { String::new() };
    let told = (!session.is_empty()).then(|| told_path(session));
    let same = event == "UserPromptSubmit" && told.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default() == text;
    if !same {
        if let Some(p) = told {
            let _ = p.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(p, &text);
        }
        if !text.is_empty() {
            said.push(text);
        }
    }
    if !said.is_empty() {
        println!("{}", said.join("\n\n"));
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(shell: i32, group: Option<&str>, cwd: &str, agent: Option<&str>) -> TabInfo {
        TabInfo { shell: Some(shell), group: group.map(String::from), cwd: Some(cwd.into()), agent: agent.map(String::from), display: None }
    }

    fn place(p: &Path) -> Place {
        Place { path: p.to_path_buf(), describe: format!("{} (repository {})", p.display(), p.file_name().unwrap().to_string_lossy()) }
    }

    #[test]
    fn agent_screens_words_name_olo_chrome() {
        // What agents are told: Olo's Chrome on the screen, never another.
        assert!(SCREENS.contains("olo-screen run NAME olo-chrome URL"));
        assert!(SCREENS.contains("Never start `google-chrome`"));
        assert!(SCREENS.contains("olo-screen start"));
        assert!(SCRATCH.contains("/var/tmp") && SCRATCH.contains("held in RAM") && SCRATCH.contains("Don't write to /tmp"));
        let s: Snapshot = serde_json::from_str(r#"{"tabs":[],"screens":true}"#).unwrap();
        assert!(s.screens && s.groups && !s.titles);
        // From a Terminal before the setting: off.
        let old: Snapshot = serde_json::from_str(r#"{"tabs":[],"groups":true,"titles":true}"#).unwrap();
        assert!(!old.screens);
    }

    #[test]
    fn tells_the_group_and_its_places() {
        let s = Snapshot {
            tabs: vec![
                tab(10, Some("payments"), "/src/api", Some("Claude Code")),
                tab(11, Some("payments"), "/src/web", None),
                tab(12, Some("payments"), "/src/api", None),
                tab(13, None, "/src/other", Some("Codex")),
                tab(14, Some("docs"), "/src/docs", None),
            ],
            ..Default::default()
        };
        // Under shell 11's tab: its group, each place once, its own marked.
        let t = tab_of(&s, &[999, 11, 1], None, None).unwrap();
        let text = block(&s, t, &place).unwrap();
        assert!(text.contains("tab group named \"payments\""), "{text}");
        assert_eq!(text.lines().filter(|l| l.starts_with("- ")).count(), 2, "{text}");
        assert!(text.contains("- /src/web (repository web) ← this session's") && text.contains("- /src/api (repository api)\n"), "{text}");
        // Codex in its daemon: by folder, the tab running an agent first.
        let t = tab_of(&s, &[], Some(Path::new("/src/api")), None).unwrap();
        assert_eq!(t.shell, Some(10));
        // In no group, or a group in one place: nothing.
        assert_eq!(block(&s, tab_of(&s, &[13], None, None).unwrap(), &place), None);
        assert_eq!(block(&s, tab_of(&s, &[14], None, None).unwrap(), &place), None);
        assert!(tab_of(&s, &[], Some(Path::new("/elsewhere")), None).is_none());
    }

    #[test]
    fn an_agent_outside_its_tab_finds_its_own_agents_tab() {
        // Claude Code and Codex in tabs in one folder: Codex's server (in
        // its daemon, by folder) takes Codex's, whichever is first.
        let s = Snapshot {
            tabs: vec![tab(20, None, "/src/olo", None), tab(21, None, "/src/olo", Some("Claude Code")), tab(22, None, "/src/olo", Some("Codex")), tab(23, None, "/src", Some("Codex"))],
            ..Default::default()
        };
        let at = |agent| tab_of(&s, &[], Some(Path::new("/src/olo")), agent).and_then(|t| t.shell);
        assert_eq!(at(Some("Codex")), Some(22));
        assert_eq!(at(Some("Claude Code")), Some(21));
        assert_eq!(at(None), Some(21));
        // Under a folder of the tab's: the nearby Codex tab.
        assert_eq!(tab_of(&s, &[], Some(Path::new("/src/olo/crates")), Some("Codex")).and_then(|t| t.shell), Some(22));
    }

    /// What asks through a server all an agent's sessions share isn't,
    /// for that, in the tab its family leads to: Codex's app server is a
    /// child of the first Codex window, and a second session's title
    /// was set on the first's tab.
    #[test]
    fn a_shared_servers_family_says_nothing_of_the_tab() {
        // A hook (40) started by the server (30), itself a child of the
        // first window's Codex (21), under that tab's shell (20).
        let family = [40, 30, 21, 20, 2];
        assert_eq!(before_shared(&family, &|p| p == 30), vec![40]);
        // The server itself asking (the title tool's request).
        assert_eq!(before_shared(&family[1..], &|p| p == 30), Vec::<i32>::new());
        // No such server in the family: all of it (Claude Code, under its tab's shell).
        assert_eq!(before_shared(&family, &|_| false), family.to_vec());
        // So two Codex tabs in two folders, the server born in the first:
        // by what is left of the family nothing; by the folder given, its own.
        let s = Snapshot { tabs: vec![tab(20, Some("api"), "/src/api", Some("Codex")), tab(50, Some("jato"), "/src/jato", Some("Codex"))], ..Default::default() };
        let lineage = before_shared(&family[1..], &|p| p == 30);
        assert_eq!(tab_of(&s, &family[1..], Some(Path::new("/src/jato")), Some("Codex")).and_then(|t| t.shell), Some(20), "as it was: the first window's tab, whatever the folder");
        assert_eq!(tab_of(&s, &lineage, Some(Path::new("/src/jato")), Some("Codex")).and_then(|t| t.shell), Some(50));
        assert!(tab_of(&s, &lineage, None, Some("Codex")).is_none(), "and with no folder given, none: asked for, not guessed");
    }

    #[test]
    fn knows_its_parent() {
        // SAFETY: getppid can't fail.
        assert_eq!(parent(std::process::id() as i32), Some(unsafe { libc::getppid() }));
    }

    /// An agent's settings file that can't be read, or whose `hooks` is of
    /// another kind, is left as it is, on and off, and said by where its
    /// fault is, never by what it holds; the other agent's file is still
    /// given its hook. Until 2026-12-09 one that couldn't be read was
    /// written over while putting the hook in, and a `hooks` or root of
    /// another kind replaced (found-8).
    #[test]
    fn leaves_settings_it_cant_read_as_they_are() {
        let scratch = crate::test_dir::new("hooks-unread-");
        let exe = Path::new("/x/olo-terminal");
        let secret = "sk-dana-made-up-0000";
        let cases: [(&str, Vec<u8>, &str); 7] = [
            ("not-text", [format!("{{\"env\": {{\"KEY\": \"{secret}").as_bytes(), b"\xff\"}}"].concat(), "isn’t text (line 1, column 38)."),
            ("cut", format!("{{\"env\": {{\"KEY\": \"{secret}\"").into_bytes(), "is cut off (line 1, column 38)."),
            ("not-json", format!("{{\"model\": \"opus\",\n  {secret} }}").into_bytes(), "isn’t JSON (line 2, column 3)."),
            ("not-an-object", format!("[\"{secret}\"]").into_bytes(), "doesn’t hold a JSON object."),
            ("hooks", format!("{{\"hooks\": \"{secret}\"}}").into_bytes(), "“hooks” isn’t the kind of value it should be."),
            ("event", format!("{{\"hooks\": {{\"UserPromptSubmit\": \"{secret}\"}}}}").into_bytes(), "“hooks.UserPromptSubmit” isn’t the kind of value it should be."),
            ("folder", Vec::new(), "is a folder."),
        ];
        let fine = scratch.path().join("codex-hooks.json");
        for (name, bytes, why) in &cases {
            let file = scratch.path().join(name).join("settings.json");
            if *name == "folder" {
                std::fs::create_dir_all(&file).unwrap();
            } else {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, bytes).unwrap();
            }
            for on in [true, false] {
                let Err(failed) = set_hooks_in(&[file.clone(), fine.clone()], on, exe) else { panic!("{name}: taken as fine") };
                let [NotDone::Left(left)] = &failed[..] else { panic!("{name}: {failed:?}") };
                assert_eq!(left.path, file, "{name}");
                let said = left.said();
                assert!(said.ends_with(why) && said.contains(name), "{name}: {said}");
                assert!(!said.contains("sk-dana"), "{name}: what the file holds is never said: {said}");
                if *name == "folder" {
                    assert!(file.is_dir());
                } else {
                    assert_eq!(&std::fs::read(&file).unwrap(), bytes, "{name}, on {on}: left as it is");
                }
                // (The other agent's file: given the hook, and it taken out again.)
                assert_eq!(std::fs::read_to_string(&fine).is_ok_and(|t| t.contains(FLAG)), on, "{name}");
            }
        }
        // One the account may not read (a mode of 000): the same.
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let denied = scratch.path().join("denied.json");
            std::fs::write(&denied, b"{\"model\": \"opus\"}").unwrap();
            std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
            let failed = set_hooks_in(std::slice::from_ref(&denied), true, exe).unwrap_err();
            std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(failed[0].to_string().ends_with("denied.json can’t be read: permission denied."), "{}", failed[0]);
            assert_eq!(std::fs::read(&denied).unwrap(), b"{\"model\": \"opus\"}");
        }
        // None there: given one when putting in, none made when taking out.
        let none = scratch.path().join("none/settings.json");
        std::fs::create_dir_all(none.parent().unwrap()).unwrap();
        set_hooks_in(std::slice::from_ref(&none), false, exe).unwrap();
        assert!(!none.exists());
        set_hooks_in(std::slice::from_ref(&none), true, exe).unwrap();
        assert!(std::fs::read_to_string(&none).unwrap().contains("/x/olo-terminal --agent-context"));
    }

    #[test]
    fn puts_its_hook_in_and_takes_it_out() {
        let mut v: Value = serde_json::from_str(r#"{"model":"opus","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"their-hook"}]}]},"env":{"A":"1"}}"#).unwrap();
        let original = v.clone();
        assert!(set_hook(&mut v, "/x/olo-terminal --agent-context", true).unwrap());
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "/x/olo-terminal --agent-context");
        // Again: no change (one of ours each, not two).
        assert!(!set_hook(&mut v, "/x/olo-terminal --agent-context", true).unwrap());
        // Moved: the new path in place of the old.
        assert!(set_hook(&mut v, "/y/olo-terminal --agent-context", true).unwrap());
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        // Off: as it was, keys in their order.
        assert!(set_hook(&mut v, "/y/olo-terminal --agent-context", false).unwrap());
        assert_eq!(serde_json::to_string(&v).unwrap(), serde_json::to_string(&original).unwrap());
        // A file of only ours: empty again.
        let mut w = json!({});
        set_hook(&mut w, "/x/olo-terminal --agent-context", true).unwrap();
        set_hook(&mut w, "/x/olo-terminal --agent-context", false).unwrap();
        assert_eq!(w, json!({}));
    }
}
