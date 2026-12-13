//! A far computer's Token Pool, shown and managed from this one: what Olo Rex Client does
//! for a Rex host's pool and Olo Agent Armada for a armada host's, the same. Each
//! computer's pool is its own (`olo_token_pool::gateway::hosted`): a host's has its own
//! accounts, serves the agents there with this computer off, and has no window there. It
//! is shown in the Token Pool app's own window ([`PoolWindow`]: Accounts, Activity,
//! Service), of that host:
//!
//! - what the window shows is what the host's pool says, kept on a watch
//!   (`olo-pool-host watch`: a line each time something of it changes, nothing while
//!   nothing does) and put into a pool of the window's own that holds nothing else
//!   (`Shared::show`);
//! - what the window does ([`Act`]) is asked of the host's pool over its control socket
//!   (`olo-pool-host ctl`, [`Ask`]): a line of JSON in, a line out, the account's own
//!   files the only key;
//! - a sign-in made for the host's pool alone (Sign In Again on a row, Sign In
//!   Separately…) is made here, in the person's browser ([`browser`]: the page comes back
//!   to this computer), and given to the host's pool ([`Ask::Take`], the row it is for
//!   named);
//! - **Sync from Desktop…** lists this computer's pool's accounts ([`sync`]), and moves
//!   those the person ticks: this computer's pool gives them (over its own socket,
//!   [`Ask::Give`]) and the host's takes them ([`Ask::Take`]). A sign-in sent is never
//!   written to a command line or a file on the way: it goes down the connection's own
//!   stream to the host's program.
//!
//! The pool's program is put on a host, updated and taken away from here too
//! ([`install`], [`remove`]): carried in this app's build ([`host_builds`]), put in the
//! account's own folder, and run as the account's own service. An update hands over to
//! the new program with nothing under way cut ([`Ask::Upgrade`]).
//!
//! How the host is reached is the caller's ([`Reach`]: commands run as the account
//! there; Rex's over its SSH connections, Agent Armada's over its own, or run here for
//! this computer's own account).

use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc, time::Duration};

use olo_kit::WindowHandle;
use olo_token_pool::{
    gateway::{Shared, Synced, Taken, Took, same_account},
    host::{self, Ask, View},
    import::Found,
    model::{Provider, next_login},
    signin,
    websignin::Ended,
};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::{
    PROVIDERS,
    aggregate::Tab,
    browser, client_index, host_builds,
    sync::{self, SheetMsg, SyncSheet},
    ui::{Act, Note, Of, PoolWindow, Service, Stands as ServiceStands, Told, Waited, WinMsg, window_options},
};

/// Where the pool's program lives on a host, under the account's home.
const DIR: &str = ".local/share/olo/pool";
/// The account's own unit that runs it.
const UNIT: &str = "olo-pool.service";

/// How a host's account is reached: commands run there as that account.
pub trait Reach: Clone + Send + Sync + 'static {
    /// `command` run by the account's shell there, with `input` on its standard input:
    /// whether it ended well, and what it wrote (both of its outputs, in order).
    fn command(&self, command: &str, input: Option<&[u8]>) -> impl Future<Output = Result<(bool, String), String>> + Send;
    /// `command` run there and what it writes to its standard output handed to `chunk`
    /// as it comes, until it ends, the connection does, or `chunk` answers false.
    fn follow(&self, command: &str, chunk: &mut (dyn FnMut(&[u8]) -> bool + Send)) -> impl Future<Output = Followed> + Send;
}

/// How a command followed ([`Reach::follow`]) came to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Followed {
    /// It couldn't be started.
    NotBegun,
    /// It ended, or whoever followed it had enough.
    Ended,
    /// The connection failed under it.
    Broke,
}

/// How a host's pool stands, as it was last asked ([`probe`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PoolStands {
    /// Its program is there.
    pub installed: bool,
    /// Its service answers.
    pub running: bool,
    /// The program there is the one this Olo carries.
    pub current: bool,
    /// It speaks what this Olo does (`host::VERSION`): one from before can't be shown
    /// or managed until it's updated.
    pub speaks: bool,
    /// How many accounts it said it has.
    pub accounts: Option<usize>,
    /// Turned off there: its clients pass through.
    pub off: bool,
    /// Human-readable Olo release name reported by the host's pool (`v2026.12.10.3`), if known.
    pub release: Option<String>,
    /// Target of the `olo-pool-host` symlink (`olo-pool-host-<ID>`), if known.
    pub link: Option<String>,
}

/// Human-readable Olo release name stamped into this build (`v2026.12.10.3`), or `None` in dev builds.
pub fn app_release() -> Option<String> {
    olo_armada_proto::release::format_release_name(option_env!("OLO_RELEASE_TAG"), option_env!("OLO_RELEASE_VERSION"))
}

impl PoolStands {
    /// A newer program came with this Olo than the one there (`carried`: this Olo
    /// carries the pool's program for hosts at all, [`carried`]). Never reports a host
    /// running a newer release than `app_release` as behind; falls back to the build-ID
    /// rule when either side has no release name (dev builds).
    pub fn behind_for(&self, carried: bool, app_release: Option<&str>) -> bool {
        if !self.installed || !carried {
            return false;
        }
        let host_rel = self.release.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let app_rel = app_release.map(str::trim).filter(|s| !s.is_empty());
        if let (Some(h), Some(a)) = (host_rel, app_rel) {
            return match olo_armada_proto::release::compare_release_tags(h, a) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Greater => false,
                std::cmp::Ordering::Equal => !self.speaks,
            };
        }
        !(self.current && self.speaks)
    }

    /// [`Self::behind_for`] using this build's stamped release identity.
    pub fn behind(&self, carried: bool) -> bool {
        self.behind_for(carried, app_release().as_deref())
    }
}

/// Told how the host's pool stands each time it is asked, or what the watch shows of it
/// changes it (its accounts, off): for whatever else of the caller's shows it.
pub type OnStood = Arc<dyn Fn(Result<PoolStands, String>) + Send + Sync>;

/// A word as a shell takes it whole.
fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./@:+".contains(&b)) { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Whether this Olo carries the pool's program for hosts at all (built
/// without zig, it doesn't: `apps/pool/build.rs`).
pub fn carried() -> bool {
    host_builds::builds().iter().any(|b| !b.bytes.is_empty())
}

/// The carried program's name on a host: its build's own.
pub fn program() -> String {
    format!("olo-pool-host-{}", host_builds::ID.chars().filter(char::is_ascii_alphanumeric).collect::<String>())
}

/// A script run on the host by the account's shell, with `input` on its
/// standard input: whether it ended well, and what it wrote.
async fn run<R: Reach>(reach: &R, script: &str, input: Option<&[u8]>) -> Result<(bool, String), String> {
    reach.command(&format!("sh -c {}", shell_word(script)), input).await
}

fn last(said: &str) -> String {
    let line = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("the host said nothing").trim().trim_start_matches("olo-pool-host: ");
    if line == olo_token_pool::replacement::INCOMPATIBLE { olo_kit::words::tr(olo_token_pool::replacement::INCOMPATIBLE).to_owned() } else { line.to_owned() }
}

/// What [`PROBE`] wrote, read.
pub fn read_probe(said: &str) -> PoolStands {
    let mut stands = PoolStands::default();
    let mut disk_release: Option<String> = None;
    let mut live_release: Option<String> = None;
    for line in said.lines().map(str::trim) {
        if let Some(link) = line.strip_prefix("link ") {
            stands.installed = true;
            let trimmed = link.trim();
            if !trimmed.is_empty() {
                stands.link = Some(trimmed.to_owned());
            }
            stands.current = trimmed == program();
        } else if let Some(version) = line.strip_prefix("version ") {
            stands.installed = true;
            stands.speaks = version.trim().strip_prefix("olo-pool-host ").and_then(|v| v.parse::<u32>().ok()) == Some(host::VERSION);
        } else if let Some(release) = line.strip_prefix("release ") {
            let trimmed = release.trim();
            if !trimmed.is_empty() {
                disk_release = Some(trimmed.to_owned());
            }
        } else if let Some(status) = line.strip_prefix("status ") {
            stands.running = true;
            if let Ok(v) = serde_json::from_str::<Value>(status) {
                // (A pool from before may still list Antigravity's: not the
                // pool's to count.)
                stands.accounts = v["accounts"].as_array().map(|a| a.iter().filter(|a| a["provider"].as_str().and_then(Provider::parse).is_none_or(|p| p.is_served())).count());
                stands.off = v["off"] == true;
                live_release = v["release"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            }
        }
    }
    stands.release = live_release.or(disk_release);
    stands
}

/// Asks the host what it has of the pool: the program its folder links,
/// what that program speaks, its stamped release (where present), and
/// whether its service answers (with how many accounts). One command, of
/// what every version of the program tolerates.
const PROBE: &str = r#"d="$HOME"/.local/share/olo/pool; if [ ! -x "$d/olo-pool-host" ]; then echo none; exit 0; fi; echo "link $(readlink "$d/olo-pool-host" 2> /dev/null)"; echo "version $("$d/olo-pool-host" --version 2> /dev/null)"; if rel=$("$d/olo-pool-host" --release 2> /dev/null) && [ -n "$rel" ]; then echo "release $rel"; fi; if out=$(echo '{"do":"status"}' | "$d/olo-pool-host" ctl 2> /dev/null); then echo "status $out"; else echo stopped; fi"#;

pub async fn probe<R: Reach>(reach: &R) -> Result<PoolStands, String> {
    let (_, said) = run(reach, PROBE, None).await?;
    Ok(read_probe(&said))
}

/// Why an asking of a pool came to nothing: it said so itself (nothing
/// was done, for certain), or its answer never came (done or not isn't
/// known: a connection lost, a service that ended as it was asked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    Refused(String),
    Unsure(String),
}

impl Failed {
    pub fn said(self) -> String {
        match self {
            Failed::Refused(why) | Failed::Unsure(why) => why,
        }
    }
}

/// What a pool answered, read: its answer, or its refusal in its words
/// (`there`: a host's, not this computer's).
fn answered(line: &str, there: bool) -> Result<Value, Failed> {
    let other = if there { olo_kit::words::tr("The Token Pool there answered something else.") } else { olo_kit::words::tr("Token Pool answered something else.") };
    let answer: Value = serde_json::from_str(line).map_err(|_| Failed::Unsure(other.to_string()))?;
    match answer["error"].as_str() {
        Some(why) => Err(Failed::Refused(why.to_owned())),
        None => Ok(answer),
    }
}

/// One thing asked of the host's pool, and its answer; or how it failed.
async fn ask_surely<R: Reach>(reach: &R, ask: &Ask) -> Result<Value, Failed> {
    let unsure = |why: String| Failed::Unsure(why);
    let line = serde_json::to_string(ask).map_err(|e| unsure(e.to_string()))?;
    let (ok, output) = reach.command(&format!("\"$HOME\"/{DIR}/olo-pool-host ctl"), Some(line.as_bytes())).await.map_err(unsure)?;
    if output.len() > 2 * host::MOST_SAID {
        return Err(unsure(olo_kit::words::tr("The Token Pool there answered more than an answer is.").to_string()));
    }
    if !ok {
        // ctl returns nonzero for a refusal too. Only a complete refusal
        // proves that a Take left the sign-in with the giver.
        if let Ok(reply) = serde_json::from_str::<Value>(&output)
            && let Some(why) = reply["error"].as_str()
        {
            return Err(Failed::Refused(why.to_owned()));
        }
        return Err(unsure(if output.trim().is_empty() { olo_kit::words::tr("The Token Pool there didn’t answer.").to_string() } else { last(&output) }));
    }
    // (Its answer is the last line it wrote, of both its outputs as one.)
    answered(output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default(), true)
}

/// One thing asked of the host's pool, and its answer.
pub async fn ask<R: Reach>(reach: &R, ask: &Ask) -> Result<Value, String> {
    ask_surely(reach, ask).await.map_err(Failed::said)
}

/// Run as the account that owns the pool. Older pools omit the marker
/// entirely. An unreadable file or a link also needs a capable successor.
/// The running owner checks its own open file again at handover.
pub fn check_account_program(candidate: &str, role: &[u8]) -> String {
    let word = shell_word(std::str::from_utf8(role).unwrap().trim_end());
    let why = shell_word(olo_token_pool::replacement::INCOMPATIBLE);
    format!(
        r#"cfg="${{XDG_CONFIG_HOME:-$HOME/.config}}/olo"
clients="$cfg/pool-clients.json"
if [ -e "$cfg/pool.accounts" ] || [ -L "$cfg/pool.accounts" ] || [ -L "$clients" ] ||
   {{ [ -d "$cfg" ] && [ ! -x "$cfg" ]; }} ||
   {{ [ -e "$clients" ] && {{ [ ! -f "$clients" ] || [ ! -r "$clients" ] || grep -q '"accounts_required"' "$clients" || [ "$?" -ne 1 ]; }}; }}; then
  if ! word=$(timeout 10 {candidate} --account-pool-revision) || [ "$word" != {word} ]; then
    echo {why}
    exit 8
  fi
fi"#
    )
}

/// The script that puts the program `name` in its place and its service to
/// work: the account's own unit where it has systemd (kept running while
/// it is signed out, where the host lets it), else started now. When a
/// pool is already running (`own=1`), it is asked to hand over in place
/// (`{"do":"upgrade"}`): nothing under way is cut, and the service isn't
/// restarted. If handover is deferred or fails for any reason while the
/// pool is running, the previous symlink is restored and the running pool
/// is left untouched — never stopped or restarted.
///
/// Its ports are the pool's own (`gateway::PORT`, `intercept::PORT`) unless
/// another account's pool on the same machine has them (a host shared by
/// two people, or by a person and an Agent Armada account): then the next
/// pair free, noted beside the program (`ports`) and given to the service
/// from then on. (Without it the second account's pool said "Can’t listen"
/// and never started.)
pub fn service_script(name: &str) -> String {
    let (gateway, proxy) = (olo_token_pool::gateway::PORT, olo_token_pool::intercept::PORT);
    let quoted_name = shell_word(name);
    let check = check_account_program(&format!(r#""$d"/{quoted_name}"#), olo_token_pool::replacement::ACCOUNT_HOST);
    format!(
        "set -e; d=\"$HOME\"/{DIR}; \
             {check}; \
             prev=$(readlink \"$d/olo-pool-host\" 2> /dev/null || true); \
             own=0; if [ -x \"$d/olo-pool-host\" ] && echo '{{\"do\":\"status\"}}' | \"$d/olo-pool-host\" ctl > /dev/null 2>&1; then own=1; fi; \
             ln -sfn {quoted_name} \"$d/olo-pool-host\"; \
             taken() {{ awk -v p=\"$1\" 'BEGIN {{ h = sprintf(\"%04X\", p) }} $4 == \"0A\" && toupper(substr($2, length($2) - 3)) == h {{ f = 1 }} END {{ exit !f }}' /proc/net/tcp /proc/net/tcp6 2> /dev/null; }}; \
             gp=; pp=; \
             if [ -f \"$d/ports\" ]; then read -r gp pp < \"$d/ports\" || true; \
             elif [ $own = 0 ] && {{ taken {gateway} || taken {proxy}; }}; then \
               gp=$(({proxy} + 1)); while taken $gp || taken $((gp + 1)); do gp=$((gp + 2)); done; pp=$((gp + 1)); echo \"$gp $pp\" > \"$d/ports\"; \
             fi; \
             ports=; if [ -n \"$gp\" ] && [ -n \"$pp\" ]; then export OLO_POOL_PORT=$gp OLO_POOL_PROXY_PORT=$pp; ports=\"Environment=OLO_POOL_PORT=$gp\\nEnvironment=OLO_POOL_PROXY_PORT=$pp\\n\"; fi; \
             up=0; \
             if [ $own = 1 ]; then \
               out=$(echo '{{\"do\":\"upgrade\"}}' | \"$d/olo-pool-host\" ctl 2>&1 || true); \
               if echo \"$out\" | grep -q '\"upgrading\"'; then up=1; \
               else \
                 if [ -n \"$prev\" ]; then ln -sfn \"$prev\" \"$d/olo-pool-host\"; fi; \
                 if echo \"$out\" | grep -q '\"deferred\"'; then echo 'A reset credit is being claimed there: try again in a minute.'; exit 6; fi; \
                 why=$(printf '%s\\n' \"$out\" | tail -n 1); \
                 echo \"The running Token Pool could not hand over (left running): ${{why:-no answer}}\"; exit 7; \
               fi; \
             fi; \
             export XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}\"; \
             if command -v systemctl > /dev/null 2>&1 && systemctl --user show-environment > /dev/null 2>&1; then \
               u=\"${{XDG_CONFIG_HOME:-$HOME/.config}}/systemd/user\"; mkdir -p \"$u\"; \
               printf \"[Unit]\\nDescription=Olo Token Pool\\n\\n[Service]\\n${{ports}}ExecStart=%s/olo-pool-host serve\\nRestart=on-failure\\nRestartSec=5\\n\\n[Install]\\nWantedBy=default.target\\n\" \"$d\" > \"$u/{UNIT}\"; \
               systemctl --user daemon-reload; systemctl --user enable {UNIT} > /dev/null 2>&1 || true; [ $up = 1 ] || systemctl --user restart {UNIT}; \
               loginctl enable-linger \"$(id -un)\" > /dev/null 2>&1 || true; \
             elif [ $up = 0 ]; then (setsid nohup \"$d/olo-pool-host\" serve > /dev/null 2>&1 &); fi; \
             i=0; while [ $i -lt 40 ]; do if echo '{{\"do\":\"status\"}}' | \"$d/olo-pool-host\" ctl > /dev/null 2>&1; then echo running; exit 0; fi; i=$((i + 1)); sleep 0.25; done; \
             echo 'it did not start'; exit 5"
    )
}

/// The pool's program this Olo carries put on the host and its service
/// started with it (or handed over to it, where one runs): an install,
/// and an update. Its accounts are the host's own: none is sent.
pub async fn install<R: Reach>(reach: &R) -> Result<(), String> {
    let name = program();
    let (_, said) = run(reach, &format!("uname -sm; [ -x \"$HOME\"/{DIR}/{name} ] && \"$HOME\"/{DIR}/{name} --version"), None).await?;
    let mut lines = said.lines();
    let uname = lines.next().unwrap_or_default().trim().to_owned();
    let there = lines.any(|l| l.trim() == format!("olo-pool-host {}", host::VERSION));
    if !there {
        let mut kind = uname.split_whitespace();
        let (system, machine) = (kind.next().unwrap_or_default(), kind.next().unwrap_or_default());
        let Some(bytes) = (system == "Linux").then(|| host_builds::for_machine(machine)).flatten() else {
            return Err(if uname.is_empty() { olo_kit::words::tr("Olo has no Token Pool for that host.").to_string() } else { olo_kit::tr!("Olo has no Token Pool for {}.", uname).to_string() });
        };
        // (Whole, able to run there, and in its place in one move.)
        let check = check_account_program(r#""$t""#, olo_token_pool::replacement::ACCOUNT_HOST);
        let takes = format!(
            "set -e; d=\"$HOME\"/{DIR}; mkdir -p \"$d\"; chmod 700 \"$d\"; t=\"$d/.new.$$\"; trap 'rm -f \"$t\"' EXIT; cat > \"$t\"; \
             if [ \"$(wc -c < \"$t\" | tr -d ' ')\" != {len} ]; then echo 'it came short'; exit 3; fi; chmod 755 \"$t\"; \
             if ! \"$t\" --version > /dev/null 2>&1; then echo 'it does not run here'; exit 4; fi; {check}; mv -f \"$t\" \"$d/{name}\"",
            len = bytes.len()
        );
        let (ok, said) = run(reach, &takes, Some(bytes)).await?;
        if !ok {
            return Err(olo_kit::tr!("The Token Pool couldn’t be put there: {}", last(&said)).to_string());
        }
    }
    let (ok, said) = run(reach, &service_script(&name), None).await?;
    if !ok {
        return Err(olo_kit::tr!("The Token Pool’s service couldn’t be started there: {}", last(&said)).to_string());
    }
    // (The programs from before, once the one in their place runs: never
    // the one a copy still finishing was started from before it has ended;
    // it is found again at the next update otherwise.)
    let _ = run(reach, &format!("d=\"$HOME\"/{DIR}; find \"$d\" -type f -name 'olo-pool-host-*' ! -name {name} -mmin +10 -exec rm -f {{}} + 2> /dev/null || true"), None).await;
    Ok(())
}

/// The host's pool taken away: its service, the clients there put back on
/// their own sign-ins, its accounts' sign-ins, its files and its program.
/// The accounts themselves (the subscriptions) aren't touched.
pub async fn remove<R: Reach>(reach: &R) -> Result<(), String> {
    let gone = format!(
        "d=\"$HOME\"/{DIR}; export XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}\"; \
         if command -v systemctl > /dev/null 2>&1; then systemctl --user disable --now {UNIT} > /dev/null 2>&1 || true; rm -f \"${{XDG_CONFIG_HOME:-$HOME/.config}}/systemd/user/{UNIT}\"; systemctl --user daemon-reload > /dev/null 2>&1 || true; fi
         echo '{{\"do\":\"stop\"}}' | \"$d/olo-pool-host\" ctl > /dev/null 2>&1 || true; \
         \"$d/olo-pool-host\" put-back 2>&1 || true; \"$d/olo-pool-host\" forget 2>&1 || true; rm -rf \"$d\"; echo removed"
    );
    let (ok, said) = run(reach, &gone, None).await?;
    if ok { Ok(()) } else { Err(olo_kit::tr!("It couldn’t be removed: {}", last(&said)).to_string()) }
}

/// One thing asked of this computer's own pool, over its socket
/// (`host::desktop_socket`). Blocks: never on a thread that draws.
fn ask_desktop(ask: &Ask) -> Result<Value, Failed> {
    use std::io::Write as _;
    let not_running = || Failed::Unsure(olo_kit::words::tr("Token Pool isn’t running on this computer. Open it, then try again.").to_string());
    let mut stream = std::os::unix::net::UnixStream::connect(host::desktop_socket()).map_err(|_| not_running())?;
    let line = serde_json::to_string(ask).map_err(|e| Failed::Unsure(e.to_string()))?;
    stream.write_all(format!("{line}\n").as_bytes()).map_err(|e| Failed::Unsure(e.to_string()))?;
    let said = host::read_said(&stream, Duration::from_secs(60)).map_err(Failed::Unsure)?;
    if said.trim().is_empty() {
        return Err(not_running());
    }
    answered(&said, false)
}

/// The pool that gives in a sync: this computer's, or a host's.
enum Giver<'a, R> {
    Desktop,
    Host(&'a R),
}

impl<R: Reach> Giver<'_, R> {
    async fn ask(&self, ask: Ask) -> Result<Value, Failed> {
        match self {
            Giver::Desktop => tokio::task::spawn_blocking(move || ask_desktop(&ask)).await.unwrap_or_else(|e| Err(Failed::Unsure(e.to_string()))),
            Giver::Host(reach) => ask_surely(*reach, &ask).await,
        }
    }
}

/// The giver's accounts `ids` moved to the pool of the host at `to`
/// (`to_key`: that host, as the giver marks what it gave; `to_name`, and
/// the giver's `from_name`: for what is said). Given, then taken: what the
/// taker made of each.
///
/// A sign-in must never be two pools' at once (each would renew it, and
/// the first to do so signs the other out), nor nobody's. So: the giver
/// marks its accounts given before it hands them out. A taker that
/// refuses them, in words, has none of them: the giver takes its own
/// back, and nothing has moved. A taker whose answer never came may have
/// them: they stay marked given, and the same sync made again sends them
/// again, which a taker that has them answers "already here".
async fn hand_over<R: Reach>(giver: Giver<'_, R>, from_name: &str, ids: Vec<String>, to: &R, to_key: &str, to_name: &str) -> Result<Vec<Taken>, String> {
    let given = giver.ask(Ask::Give { ids, to: to_key.to_owned() }).await.map_err(Failed::said)?;
    let accounts: Vec<Synced> = serde_json::from_value(given["accounts"].clone()).map_err(|_| olo_kit::words::tr("Token Pool gave nothing to sync.").to_string())?;
    if accounts.is_empty() {
        return Ok(Vec::new());
    }
    match ask_surely(to, &Ask::Take { accounts: accounts.clone(), from: from_name.to_owned() }).await {
        Ok(took) => serde_json::from_value(took["taken"].clone()).map_err(|_| olo_kit::words::tr("The Token Pool there answered something else.").to_string()),
        Err(Failed::Refused(why)) => {
            let why = why.trim_end_matches('.').to_owned();
            Err(match giver.ask(Ask::Take { accounts, from: from_name.to_owned() }).await {
                Ok(_) => olo_kit::tr!("{} couldn’t take the accounts ({}). Nothing was moved.", to_name, why).to_string(),
                Err(_) => olo_kit::tr!("{} couldn’t take the accounts ({}). They’re still marked as given: sync them again.", to_name, why).to_string(),
            })
        }
        Err(Failed::Unsure(why)) => {
            Err(olo_kit::tr!("The accounts were sent, but {} didn’t confirm it has them ({}). Sync them again: nothing is lost.", to_name, why.trim_end_matches('.')).to_string())
        }
    }
}

/// This computer's name, as a host's pool notes where an account came
/// from.
fn this_computer() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_owned()).ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "desktop".into())
}

/// A host's pool moved to another host (Rex's move of a host): the
/// destination given the pool's program if it hasn't it, then the
/// accounts the source's pool can give (signed in there, its own; `only`:
/// those alone, by their ids there) given to the destination's. Their ids
/// at the destination. Made again after a failure, it sends again what
/// didn't arrive.
pub async fn move_accounts<R: Reach>(from: &R, from_name: &str, to: &R, to_key: &str, to_name: &str, only: Option<&[String]>) -> Result<Vec<String>, String> {
    let there = probe(to).await?;
    if !(there.installed && there.running && there.speaks) {
        install(to).await?;
    }
    // (A pool from before on the one they leave: updated first, its
    // accounts kept; it knows nothing of giving one otherwise, and the
    // move stopped on "unknown" from it.)
    let here = probe(from).await?;
    if here.installed && !here.speaks && carried() {
        install(from).await?;
    }
    let view: View = serde_json::from_value(ask(from, &Ask::View { running: false }).await?).map_err(|_| olo_kit::words::tr("The Token Pool there answered something else.").to_string())?;
    let ids: Vec<String> = view
        .accounts
        .iter()
        .filter(|a| only.is_none_or(|only| only.contains(&a.id)))
        .filter(|a| a.signed_out.is_none() && a.kept_on.as_deref().is_none_or(|k| k == to_key) && view.sign_ins.get(&a.id).is_some_and(|s| s.renewable))
        .map(|a| a.id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(hand_over(Giver::Host(from), from_name, ids, to, to_key, to_name).await?.into_iter().map(|t| t.id).collect())
}

// ---- The window --------------------------------------------------------

/// The pool windows open, by their host's key: one a host, brought
/// forward when asked for again.
static WINDOWS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, WindowHandle<PoolWindow>>>> = std::sync::LazyLock::new(Default::default);

/// What a window's own thread tells the task that acts for it.
enum Tell {
    Act(Act),
    /// Sync from Desktop… was chosen: its sheet, opened.
    Sheet(WindowHandle<SyncSheet>),
    /// The sheet's Sync: these accounts of this computer's.
    Sync(Vec<String>),
}

/// Host `key`'s Token Pool window opened (or brought forward).
/// `reach`: how it is reached; `name`: what the host is called; `stood`: told how its
/// pool stands; `spawn`: runs the task that acts for the window, on the caller's runtime.
pub fn open<R: Reach>(reach: R, key: &str, name: String, stood: OnStood, spawn: impl FnOnce(Pin<Box<dyn Future<Output = ()> + Send>>)) {
    {
        let mut open = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, win| win.is_open());
        if open.get(key).is_some_and(|win| olo_kit::raise(Some(win))) {
            return;
        }
    }
    // (A pool of this window's own that holds what the host's says, and
    // nothing else: no vault, no gateway, no account of this computer's.)
    let shared = Shared::new(olo_token_pool::store::Saved::default(), None, olo_token_pool::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
    let (tx, rx) = mpsc::unbounded_channel::<Tell>();
    let told = Told { service: Service { stands: ServiceStands::Checking, ..Service::default() }, ..Told::default() };
    let (host, to_task, shown, first) = (name.clone(), tx.clone(), shared.clone(), told.clone());
    let title = olo_kit::tr!("Token Pool on {}", name).to_string();
    let win = olo_kit::open_window(window_options(title, "pool"), move |cx| {
        let sheet_host = host.clone();
        let act = move |act: Act| {
            // (Its sheet is a window: opened here, on a looper, and told
            // to the task that fills it and makes the sync.)
            if act == Act::Sync {
                let go = to_task.clone();
                let sheet = SyncSheet::open(sheet_host.clone(), Arc::new(move |ids| drop(go.send(Tell::Sync(ids)))));
                let _ = to_task.send(Tell::Sheet(sheet));
            } else {
                let _ = to_task.send(Tell::Act(act));
            }
        };
        PoolWindow::new(shown, Of { host: Some(host), act: std::rc::Rc::new(act) }, first, Tab::Accounts, cx)
    });
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_owned(), win.clone());
    let task = Task { stood, key: key.to_owned(), name, reach, shared, win, told, sheet: None, running: false, probed: None, signing: None };
    spawn(Box::pin(task.run(rx)));
}

/// What became of something asked of the host, for the task's loop.
enum Came {
    /// The host's pool asked how it stands.
    Probed(Result<PoolStands, String>),
    /// A line of the watch numbered so (none: it ended). One of a watch
    /// let go since is nothing.
    Watched(u64, Option<String>),
    /// An asking answered: what to say of it.
    Answered(Act, Result<Value, String>),
    /// The program put there or taken away, or its service started (what
    /// to say if it couldn't be): then asked again.
    Changed(String, Result<(), String>),
    /// The sheet's rows read.
    Rows(Result<Vec<sync::Row>, String>),
    Synced(Result<Vec<Taken>, String>),
    /// What runs there, for the Service tab.
    Running(Result<Value, String>),
    /// The page of the sign-in waited for in the browser (its token),
    /// opened: its address.
    Page(Arc<signin::Cancel>, String),
    /// That sign-in (its token) ended: made, for the row it was begun
    /// for, or why not.
    SignedIn(Arc<signin::Cancel>, Option<String>, Result<Found, Ended>),
    /// A sign-in made given to the host's pool: the row it was made for
    /// instead, if it turned out another account's (its name and email),
    /// who it is, and what the pool made of it.
    Given(Option<(String, String)>, Option<String>, Result<Value, Failed>),
}

/// The task that acts for one window: it asks the host how its pool
/// stands, keeps the watch, carries out what the window asks, and tells
/// the window what came of it. It ends with the window.
struct Task<R: Reach> {
    stood: OnStood,
    key: String,
    name: String,
    reach: R,
    shared: Arc<Shared>,
    win: WindowHandle<PoolWindow>,
    told: Told,
    sheet: Option<WindowHandle<SyncSheet>>,
    /// The Service tab is shown: what runs there is asked for.
    running: bool,
    /// How it stood when last asked: what the Host window's row says,
    /// kept in step with what the watch shows since (its accounts, off).
    probed: Option<PoolStands>,
    /// The sign-in waited for in the browser, if one is: its wait's
    /// token (Cancel Sign-In, another begun, the window closed end it).
    signing: Option<Arc<signin::Cancel>>,
}

/// How often what runs on the host is asked for while the Service tab
/// shows it.
const RUNNING_EVERY: Duration = Duration::from_secs(5);

impl<R: Reach> Task<R> {
    fn tell(&self) {
        self.win.messenger().send(WinMsg::Told(self.told.clone()));
    }

    fn note(&mut self, text: String, error: bool) {
        self.told.note = Some(Note::from((text, error)));
    }

    /// How the service stands, from what the host said of it.
    fn stands(&mut self, probed: &Result<PoolStands, String>) {
        let service = &mut self.told.service;
        service.doing = None;
        match probed {
            Err(why) => (service.stands, service.detail) = (ServiceStands::Unreachable, Some(why.clone())),
            Ok(p) if !p.installed => (service.stands, service.detail) = (ServiceStands::NotInstalled, None),
            Ok(p) if !p.speaks => {
                (service.stands, service.detail) = (
                    ServiceStands::Outdated,
                    Some(olo_kit::tr!("{}’s Token Pool is from an older Olo. Update it to see and manage it here: its accounts stay, and nothing it’s answering is cut.", self.name).to_string()),
                );
            }
            Ok(p) if !p.running => (service.stands, service.detail) = (ServiceStands::Stopped, None),
            Ok(p) => {
                (service.stands, service.detail) = (ServiceStands::Running, None);
                service.update = p.behind(carried());
            }
        }
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Tell>) {
        let (came_tx, mut came) = mpsc::unbounded_channel::<Came>();
        let mut watching: Option<tokio::task::JoinHandle<()>> = None;
        let probe_after = |reach: &R, tx: &mpsc::UnboundedSender<Came>, wait: Duration| {
            let (reach, tx) = (reach.clone(), tx.clone());
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                drop(tx.send(Came::Probed(probe(&reach).await)));
            });
        };
        let probe_now = |reach: &R, tx: &mpsc::UnboundedSender<Came>| probe_after(reach, tx, Duration::ZERO);
        probe_now(&self.reach, &came_tx);
        // (A watch that ends as soon as it begins, again and again (a
        // service that keeps failing, a connection that keeps dropping),
        // is begun again ever later: never asked in a loop.)
        let (mut watch_began, mut quick_ends) = (tokio::time::Instant::now(), 0u32);
        let mut watch_no = 0u64;
        let mut tick = tokio::time::interval(RUNNING_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                told = rx.recv() => match told {
                    // (The window gone: its watch with it.)
                    None | Some(Tell::Act(Act::Closed)) => break,
                    Some(Tell::Sheet(sheet)) => {
                        self.sheet = Some(sheet);
                        self.read_rows(&came_tx);
                    }
                    Some(Tell::Sync(ids)) => {
                        let (reach, key, tx) = (self.reach.clone(), self.key.clone(), came_tx.clone());
                        let name = self.name.clone();
                        tokio::spawn(async move { drop(tx.send(Came::Synced(hand_over(Giver::<R>::Desktop, &this_computer(), ids, &reach, &key, &name).await))) });
                    }
                    Some(Tell::Act(act)) => self.act(act, &came_tx),
                },
                Some(came) = came.recv() => match came {
                    Came::Probed(probed) => {
                        self.stands(&probed);
                        self.probed = probed.as_ref().ok().cloned();
                        (self.stood)(probed.clone());
                        let runs = self.told.service.stands == ServiceStands::Running;
                        if runs && watching.as_ref().is_none_or(tokio::task::JoinHandle::is_finished) {
                            let (reach, tx) = (self.reach.clone(), came_tx.clone());
                            watch_began = tokio::time::Instant::now();
                            watch_no += 1;
                            watching = Some(tokio::spawn(watch(reach, tx, watch_no)));
                        }
                        if !runs {
                            // (Nothing of it to show: what the window had goes.)
                            self.shared.show(&View::default());
                            self.win.messenger().send(WinMsg::Changed);
                        }
                        self.tell();
                    }
                    Came::Watched(no, _) if no != watch_no => {}
                    Came::Watched(_, Some(line)) => {
                        if let Ok(view) = serde_json::from_str::<View>(&line) {
                            self.shown(&view);
                        }
                    }
                    // (The watch ended: the service stopped, was replaced, or
                    // the connection went. How it stands now is asked again.)
                    Came::Watched(_, None) => {
                        watching = None;
                        quick_ends = if watch_began.elapsed() < Duration::from_secs(10) { quick_ends + 1 } else { 0 };
                        let wait = if quick_ends <= 1 { Duration::from_millis(500) } else { Duration::from_secs(1 << quick_ends.min(6)) };
                        probe_after(&self.reach, &came_tx, wait);
                    }
                    Came::Answered(act, answer) => {
                        // (Handed over to a copy of itself: the one that
                        // answered is no longer the pool to watch. The
                        // new one is asked how it stands, and watched.)
                        if act == Act::Restart && answer.is_ok() {
                            if let Some(old) = watching.take() {
                                old.abort();
                                watch_no += 1;
                            }
                            probe_after(&self.reach, &came_tx, Duration::from_secs(1));
                        }
                        self.answered(act, answer);
                        self.tell();
                    }
                    Came::Changed(what, done) => {
                        if let Err(why) = done {
                            self.note(format!("{what}: {why}"), true);
                        }
                        // (Whatever was watched may be the copy before, still
                        // finishing: the one that answers now is watched.)
                        if let Some(old) = watching.take() {
                            old.abort();
                            watch_no += 1;
                        }
                        probe_now(&self.reach, &came_tx);
                        self.tell();
                    }
                    Came::Rows(rows) => {
                        if let Some(sheet) = &self.sheet {
                            sheet.messenger().send(SheetMsg::Loaded(rows));
                        }
                    }
                    Came::Synced(done) => {
                        if let Some(sheet) = self.sheet.take() {
                            sheet.messenger().send(SheetMsg::Done(done.as_ref().map(|_| ()).map_err(Clone::clone)));
                            // (It didn't go, or not all the way: the sheet
                            // stays, with its accounts as they stand now,
                            // those given and not yet there ticked again.)
                            if done.is_err() {
                                self.sheet = Some(sheet);
                                self.read_rows(&came_tx);
                            }
                        }
                        if let Ok(taken) = done {
                            self.note(sync::done_said(&taken, &self.name), false);
                            if let Some(first) = taken.first() {
                                let n = self.told.joined.as_ref().map_or(1, |(_, n)| n + 1);
                                self.told.joined = Some((first.id.clone(), n));
                            }
                            self.tell();
                        }
                    }
                    Came::Running(answer) => {
                        if let Ok(view) = answer.and_then(|v| serde_json::from_value::<View>(v).map_err(|e| e.to_string()))
                            && let Some(running) = view.running
                        {
                            self.win.messenger().send(WinMsg::FoundRunning(Box::new(running)));
                        }
                    }
                    Came::Page(token, page) => {
                        if self.waited_for(&token)
                            && let Some(w) = self.told.waiting.as_mut()
                        {
                            w.page = Some(page);
                            self.tell();
                        }
                    }
                    // (One cancelled, or replaced by another: nothing.)
                    Came::SignedIn(token, ..) if !self.waited_for(&token) => {}
                    Came::SignedIn(_, target, found) => {
                        (self.signing, self.told.waiting) = (None, None);
                        match found {
                            Ok(found) => self.give(found, target, &came_tx),
                            Err(Ended::Cancelled) => {}
                            Err(Ended::Failed(why)) => self.told.failed(why),
                        }
                        self.tell();
                    }
                    Came::Given(instead_of, email, took) => {
                        self.given(instead_of, email, took);
                        self.tell();
                    }
                },
                _ = tick.tick(), if self.running && self.told.service.stands == ServiceStands::Running => {
                    let (reach, tx) = (self.reach.clone(), came_tx.clone());
                    tokio::spawn(async move { drop(tx.send(Came::Running(ask(&reach, &Ask::View { running: true }).await))) });
                }
            }
        }
        if let Some(watching) = watching {
            watching.abort();
        }
        if let Some(sheet) = self.sheet.take() {
            sheet.messenger().send(SheetMsg::Cancel);
        }
        // (The window gone with a sign-in waited for: its wait ended, its
        // port let go.)
        if let Some(signing) = self.signing.take() {
            signing.cancel();
        }
    }

    /// Whether `token` is the wait of the sign-in waited for now.
    fn waited_for(&self, token: &Arc<signin::Cancel>) -> bool {
        self.signing.as_ref().is_some_and(|now| Arc::ptr_eq(now, token))
    }

    /// A sign-in for the host's pool begun in the browser here (`target`:
    /// for that row of the host's, its email in the page's field; none:
    /// whichever account signs in there), waited for with Cancel Sign-In
    /// and its time in the window's footer. One at a time: another begun
    /// takes its place.
    fn sign_in_separately(&mut self, p: Provider, target: Option<String>, came: &mpsc::UnboundedSender<Came>) {
        if let Err(why) = self.shared.check_sign_in(p) {
            self.told.failed(olo_kit::words::of_said(&why));
            self.tell();
            return;
        }
        if let Some(was) = self.signing.take() {
            was.cancel();
        }
        let hint = target.as_deref().and_then(|t| self.shared.snapshot().account(t).and_then(|a| a.email.clone()));
        let cancel = Arc::new(signin::Cancel::default());
        let until = std::time::Instant::now() + browser::WAIT;
        self.signing = Some(cancel.clone());
        self.told.note = None;
        self.told.waiting = Some(Waited { provider: p, target: target.clone(), until, browser: true, page: None });
        self.tell();
        let tx = came.clone();
        // (A thread of its own: it waits on the person, minutes long.)
        let _ = std::thread::Builder::new().name("pool-sign-in".into()).spawn(move || {
            let (page_to, token) = (tx.clone(), cancel.clone());
            let found = browser::sign_in(p, hint.as_deref(), &cancel, until, move |url| drop(page_to.send(Came::Page(token, url.to_owned()))));
            drop(tx.send(Came::SignedIn(cancel, target, found)));
        });
    }

    /// A sign-in made in the browser given to the host's pool, as the
    /// account it is: the row it was made for where it is that row's
    /// account (named, for a pool that has two rows of one email), else
    /// that account's own row there, or a new one. Sent again, a moment
    /// on, where the host's answer never came (it has it or it hasn't:
    /// the same one given twice is one account).
    fn give(&mut self, found: Found, target: Option<String>, came: &mpsc::UnboundedSender<Came>) {
        if let Err(why) = self.shared.check_sign_in(found.provider) {
            self.told.failed(olo_kit::words::of_said(&why));
            self.tell();
            return;
        }
        let row = target.as_deref().and_then(|t| self.shared.snapshot().account(t).cloned());
        let instead_of = row
            .as_ref()
            .and_then(|a| Some((a.name.clone(), a.email.clone()?)))
            .filter(|(_, was)| found.email.as_deref().is_some_and(|is| !same_account(found.provider, Some(was), found.provider, Some(is))));
        let email = found.email.clone();
        let synced = Synced {
            name: found.name(),
            provider: found.provider,
            email: found.email,
            plan: found.plan,
            org: found.org,
            login: next_login(0),
            for_id: target.filter(|_| instead_of.is_none()),
            credential: found.credential,
        };
        // (Said while it goes: its pole in the footer.)
        let said = olo_kit::tr!("Giving the sign-in to {}…", self.name).to_string();
        self.told.note = Some(Note { quiet_from: Some(said.len()), ..Note::from((said, false)) });
        let (reach, tx) = (self.reach.clone(), came.clone());
        tokio::spawn(async move {
            let mut tries = 0;
            let took = loop {
                match ask_surely(&reach, &Ask::Take { accounts: vec![synced.clone()], from: this_computer() }).await {
                    Err(Failed::Unsure(_)) if tries < 2 => {
                        tries += 1;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    took => break took,
                }
            };
            drop(tx.send(Came::Given(instead_of, email, took)));
        });
    }

    /// What the host's pool made of a sign-in given to it, said.
    fn given(&mut self, instead_of: Option<(String, String)>, email: Option<String>, took: Result<Value, Failed>) {
        let taken = took.and_then(|v| {
            serde_json::from_value::<Vec<Taken>>(v["taken"].clone())
                .ok()
                .and_then(|t| t.into_iter().next())
                .ok_or_else(|| Failed::Unsure(olo_kit::words::tr("The Token Pool there answered something else.").to_string()))
        });
        match taken {
            Ok(taken) => {
                let again = taken.took != Took::Added;
                self.told.signed_in(&taken.id, &taken.name, again);
                // (Not the account Sign In Again was chosen for: said
                // whole, once, with what to do.)
                if let (Some((wanted, was)), Some(is)) = (instead_of, email) {
                    let n = self.told.import_failed.as_ref().map_or(1, |(n, _)| n + 1);
                    self.told.import_failed = Some((n, browser::another_said((&wanted, &was), &is, &taken.name, again)));
                }
            }
            Err(Failed::Refused(why)) => {
                self.told.failed(olo_kit::tr!("{} couldn’t take the sign-in ({}). Nothing was changed there: sign in again.", self.name, why.trim_end_matches('.')).to_string())
            }
            Err(Failed::Unsure(why)) => {
                self.told.failed(
                    olo_kit::tr!("The sign-in was made, but {} didn’t confirm it has it ({}). If its account still reads signed out there, sign in again.", self.name, why.trim_end_matches('.'))
                        .to_string(),
                );
            }
        }
    }

    /// The sheet's rows read: this computer's pool's accounts against
    /// the host's, as both stand now.
    fn read_rows(&self, came: &mpsc::UnboundedSender<Came>) {
        let (reach, key, tx) = (self.reach.clone(), self.key.clone(), came.clone());
        tokio::spawn(async move {
            let rows = async {
                let desk = Giver::<R>::Desktop.ask(Ask::View { running: false }).await.map_err(Failed::said)?;
                let desk: View = serde_json::from_value(desk).map_err(|_| olo_kit::words::tr("Token Pool answered something else.").to_string())?;
                let there: View =
                    serde_json::from_value(ask(&reach, &Ask::View { running: false }).await?).map_err(|_| olo_kit::words::tr("The Token Pool there answered something else.").to_string())?;
                Ok(sync::rows(&desk, &there, &key))
            }
            .await;
            drop(tx.send(Came::Rows(rows)));
        });
    }

    /// What the host's pool says of itself now, shown.
    fn shown(&mut self, view: &View) {
        self.shared.show(view);
        if let Some(wait) = &self.told.waiting
            && let Err(why) = self.shared.check_sign_in(wait.provider)
            && let Some(cancel) = self.signing.take()
        {
            cancel.cancel();
            self.told.waiting = None;
            self.told.failed(olo_kit::words::of_said(&why));
            self.tell();
        }
        // (The Host window's row: "3 accounts", "Off". It said what the
        // last probe had, "0 accounts" after a sync had brought one.)
        if let Some(stands) = self.probed.as_mut().filter(|s| s.accounts != Some(view.accounts.len()) || s.off != view.off) {
            (stands.accounts, stands.off) = (Some(view.accounts.len()), view.off);
            (self.stood)(Ok(stands.clone()));
        }
        let mut clients = [false; 2];
        for (p, on) in &view.clients {
            if PROVIDERS.contains(p) {
                clients[client_index(*p)] = *on;
            }
        }
        let before = self.told.clone();
        let service = &mut self.told.service;
        (service.since, service.port) = ((view.since > 0).then_some(view.since), view.proxy_port);
        self.told.clients = Some(clients);
        self.win.messenger().send(WinMsg::Changed);
        if before != self.told {
            self.tell();
        }
    }

    /// One of the window's askings, begun: answered in `came`.
    fn act(&mut self, act: Act, came: &mpsc::UnboundedSender<Came>) {
        let asked = match &act {
            Act::Add(provider) => Ask::Add { provider: *provider },
            Act::SignIn(id) => Ask::SignIn { id: id.clone() },
            Act::Rename(id, name) => Ask::Rename { id: id.clone(), name: name.clone() },
            Act::Remove(id) => Ask::Remove { id: id.clone() },
            Act::Enable(id, on) => Ask::Enable { id: id.clone(), on: *on },
            Act::Redeem(id) => Ask::Redeem { id: id.clone(), credit: None },
            Act::Refresh(_) => Ask::Refresh,
            Act::NeverCredits(on) => Ask::NeverCredits { on: *on },
            Act::Client(provider, on) => Ask::Client { provider: *provider, on: *on },
            Act::Capture => Ask::Capture,
            Act::RestartCodex => {
                (self.told.restarting_codex, self.told.codex_note) = (true, None);
                self.tell();
                Ask::RestartCodex
            }
            Act::Power(on) => Ask::Power { on: *on },
            Act::Restart => {
                self.told.service.doing = Some(olo_kit::words::tr("Restarting…").to_string());
                self.tell();
                Ask::Restart
            }
            // (Try Again, of a host that wasn't reached: asked again.)
            Act::Start if self.told.service.stands != ServiceStands::Stopped => {
                self.told.service = Service { stands: ServiceStands::Checking, ..Service::default() };
                self.tell();
                let _ = came.send(Came::Changed(String::new(), Ok(())));
                return;
            }
            // (Its program put there, or put again: an install, an update;
            // its service started, the program put again where that
            // doesn't bring it up; or all of it taken away.)
            Act::Install | Act::Start | Act::Uninstall => {
                let (what, doing) = match (&act, self.told.service.stands) {
                    (Act::Uninstall, _) => (olo_kit::words::tr("Couldn’t remove"), olo_kit::words::tr("Removing…")),
                    (Act::Start, _) => (olo_kit::words::tr("Couldn’t start"), olo_kit::words::tr("Starting…")),
                    (_, ServiceStands::NotInstalled) => (olo_kit::words::tr("Couldn’t install"), olo_kit::words::tr("Installing…")),
                    _ => (olo_kit::words::tr("Couldn’t update"), olo_kit::words::tr("Updating…")),
                };
                self.told.service.doing = Some(doing.to_string());
                self.told.note = None;
                self.tell();
                let (reach, tx, what) = (self.reach.clone(), came.clone(), what.to_string());
                tokio::spawn(async move {
                    let done = if act == Act::Uninstall {
                        remove(&reach).await
                    } else if act == Act::Install {
                        install(&reach).await
                    } else {
                        // (Its own unit started; where that doesn't bring it
                        // up, the program put again does.)
                        match run(&reach, &format!("\"$HOME\"/{DIR}/olo-pool-host service start"), None).await {
                            Ok((true, _)) => Ok(()),
                            _ => install(&reach).await,
                        }
                    };
                    drop(tx.send(Came::Changed(what, done)));
                });
                return;
            }
            Act::Running(on) => {
                self.running = *on;
                return;
            }
            // (This computer's record alone: a host's isn't shown.)
            Act::SetRecordAside => return,
            Act::SignInSeparately(provider, target) => return self.sign_in_separately(*provider, target.clone(), came),
            Act::SignedIn(found, target) => {
                self.give((**found).clone(), target.clone(), came);
                self.tell();
                return;
            }
            // (The one waited for in the browser: a host's own sign-in is
            // read there in a moment, with nothing to cancel.)
            Act::CancelSignIn => {
                if let Some(signing) = self.signing.take() {
                    signing.cancel();
                    (self.told.waiting, self.told.note) = (None, None);
                    self.tell();
                }
                return;
            }
            // (The sheet is the window's own to open.)
            Act::Tab(_) | Act::Closed | Act::Sync => return,
        };
        // (What was said before goes as something new is asked.)
        if !matches!(act, Act::Refresh(_) | Act::Enable(..)) {
            self.told.note = None;
            if matches!(act, Act::Add(_) | Act::SignIn(_)) {
                self.told.importing = match &act {
                    Act::Add(p) => Some(*p),
                    _ => self
                        .shared
                        .snapshot()
                        .account(match &act {
                            Act::SignIn(id) => id,
                            _ => "",
                        })
                        .map(|a| a.provider),
                };
            }
            self.tell();
        }
        let (reach, tx) = (self.reach.clone(), came.clone());
        tokio::spawn(async move { drop(tx.send(Came::Answered(act, ask(&reach, &asked).await))) });
    }

    /// What the host's pool answered to `act`, said in the window.
    fn answered(&mut self, act: Act, answer: Result<Value, String>) {
        let name_of = |id: &str| self.shared.snapshot().account(id).map(|a| a.name.clone()).unwrap_or_default();
        match (act, answer) {
            (Act::Add(_) | Act::SignIn(_), answer) => {
                self.told.importing = None;
                match answer {
                    Ok(v) => self.told.signed_in(v["id"].as_str().unwrap_or_default(), v["name"].as_str().unwrap_or_default(), v["again"] == true),
                    Err(why) => self.told.failed(why),
                }
            }
            (Act::Remove(_), Ok(v)) => self.note(olo_kit::tr!("{} left the pool.", v["name"].as_str().unwrap_or_default()).to_string(), false),
            (Act::Redeem(id), Ok(_)) => self.note(olo_kit::tr!("{}’s quota was reset.", name_of(&id)).to_string(), false),
            (Act::Client(p, on), Ok(_)) => {
                let said = if on { olo_kit::tr!("{} uses the pool from its next request.", p.client()) } else { olo_kit::tr!("{} is back to its own sign-in from its next request.", p.client()) };
                self.note(said.to_string(), false);
            }
            (Act::Power(on), Ok(_)) => {
                // (Shown at once: the host's next view says it too, a
                // moment later, and Turn On pressed in between turned it
                // off again.)
                self.shared.set_off(!on);
                let said = if on { olo_kit::words::tr("Token Pool is on.") } else { olo_kit::words::tr("Token Pool is off: clients use their own sign-ins from their next request.") };
                self.note(said.to_string(), false);
            }
            (Act::RestartCodex, answer) => {
                self.told.restarting_codex = false;
                self.told.codex_note = Some(match answer {
                    Ok(v) => (olo_kit::tr!("Restarted Codex service (pid {}).", v["pid"].as_i64().unwrap_or(0)).to_string(), false),
                    Err(why) => (why, true),
                });
            }
            // (Handed over to a copy of itself: the watch ends with the
            // one that answered, and it's asked again how it stands.)
            (Act::Restart, Ok(_)) => self.note(olo_kit::words::tr("Token Pool’s service started again; what it had under way finishes first.").to_string(), false),
            (Act::Restart, Err(why)) => {
                self.told.service.doing = None;
                self.note(why, true);
            }
            (_, Err(why)) => self.note(why, true),
            (_, Ok(_)) => {}
        }
    }
}

/// The host's pool watched (`olo-pool-host watch`): each line it says
/// told, until it ends (the service stopped or replaced, the window
/// closed, the connection gone).
async fn watch<R: Reach>(reach: R, came: mpsc::UnboundedSender<Came>, no: u64) {
    let mut pending: Vec<u8> = Vec::new();
    let lines = came.clone();
    let followed = reach
        .follow(&format!("\"$HOME\"/{DIR}/olo-pool-host watch"), &mut move |chunk: &[u8]| {
            pending.extend_from_slice(chunk);
            while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                if lines.send(Came::Watched(no, Some(String::from_utf8_lossy(&line).trim().to_owned()))).is_err() {
                    return false;
                }
            }
            // (A line longer than a view is: not one of the pool's.)
            pending.len() <= host::MOST_SAID
        })
        .await;
    if followed == Followed::Broke {
        // (Asked again in a moment, never at once and for ever where it
        // can't be watched.)
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    drop(came.send(Came::Watched(no, None)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_complete_refusal_returns_the_sign_in_to_the_giver() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        #[derive(Clone)]
        struct Peer {
            refusal: Option<&'static str>,
            returned: Arc<AtomicBool>,
        }
        impl Reach for Peer {
            async fn command(&self, _: &str, input: Option<&[u8]>) -> Result<(bool, String), String> {
                let request: Ask = serde_json::from_slice(input.unwrap()).unwrap();
                match (request, self.refusal) {
                    (Ask::Give { .. }, None) => Ok((true, r#"{"ok":true,"accounts":[{"name":"Sam","provider":"claude","credential":{"access":"fake"}}]}"#.into())),
                    (Ask::Take { .. }, Some(answer)) => Ok((false, answer.into())),
                    (Ask::Take { accounts, .. }, None) => {
                        assert_eq!(accounts[0].name, "Sam");
                        self.returned.store(true, Ordering::Relaxed);
                        Ok((true, r#"{"ok":true,"taken":[]}"#.into()))
                    }
                    _ => panic!("unexpected request"),
                }
            }
            async fn follow(&self, _: &str, _: &mut (dyn FnMut(&[u8]) -> bool + Send)) -> Followed {
                unreachable!()
            }
        }
        for (answer, returned) in [(r#"{"error":"vault full"}"#, true), ("", false), (r#"{"error":"vault full""#, false)] {
            let from = Peer { refusal: None, returned: Default::default() };
            let to = Peer { refusal: Some(answer), returned: Default::default() };
            hand_over(Giver::Host(&from), "sam", vec!["a".into()], &to, "kim", "kim").await.unwrap_err();
            assert_eq!(from.returned.load(Ordering::Relaxed), returned, "{answer}");
        }
    }

    /// What a host answers the probe, read: no pool; one from before this
    /// Olo (which must be updated before it can be shown); this Olo's own,
    /// running, with its accounts counted (never an Antigravity one an
    /// older pool still lists); and one whose service doesn't answer.
    /// Read wrongly, the app would offer to manage a pool it can't speak to,
    /// or to install over one that is there.
    #[test]
    fn what_a_host_has_of_the_pool_is_read() {
        assert_eq!(read_probe("none\n"), PoolStands::default());
        let old = read_probe("link olo-pool-host-0123abcd\nversion olo-pool-host 2\nstatus {\"accounts\":[{\"provider\":\"claude\"},{\"provider\":\"agy\"}],\"version\":2,\"release\":\"v2026.12.07\"}\n");
        assert_eq!(
            old,
            PoolStands {
                installed: true,
                running: true,
                current: false,
                speaks: false,
                accounts: Some(1),
                off: false,
                release: Some("v2026.12.07".into()),
                link: Some("olo-pool-host-0123abcd".into()),
            }
        );
        let ours = read_probe(&format!(
            "link {}\nversion olo-pool-host {}\nrelease v2026.12.10.2\nstatus {{\"accounts\":[],\"off\":true,\"release\":\"v2026.12.10.3\"}}\n",
            program(),
            host::VERSION
        ));
        assert_eq!(
            ours,
            PoolStands {
                installed: true,
                running: true,
                current: true,
                speaks: true,
                accounts: Some(0),
                off: true,
                release: Some("v2026.12.10.3".into()),
                link: Some(program()),
            }
        );
        let stopped = read_probe(&format!("link {}\nversion olo-pool-host {}\nrelease v2026.12.10.3\nstopped\n", program(), host::VERSION));
        assert_eq!(
            stopped,
            PoolStands {
                installed: true,
                running: false,
                current: true,
                speaks: true,
                accounts: None,
                off: false,
                release: Some("v2026.12.10.3".into()),
                link: Some(program()),
            }
        );
    }

    /// An upgrade handover error (or deferral) while the pool runs must never
    /// stop or restart the running pool: it restores the previous symlink so
    /// the host still reports the running version as behind and leaves active
    /// agent requests untouched.
    #[test]
    fn a_running_pool_is_never_stopped_or_restarted_when_upgrade_handover_fails() {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = crate::test_dir::new("handover-");
        let root = folder.path();
        let home = root.join("home");
        let pool_dir = home.join(DIR);
        let bin_dir = root.join("bin");
        let runtime = root.join("runtime");
        std::fs::create_dir_all(&pool_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();

        let ctl_log = root.join("ctl.log");
        let sys_log = root.join("systemctl.log");
        let mode_file = root.join("upgrade-mode");

        // Stand-in systemctl and loginctl that never touch the real host's services.
        let fake_systemctl = bin_dir.join("systemctl");
        std::fs::write(
            &fake_systemctl,
            format!(
                "#!/bin/sh\necho \"$*\" >> {}\nfor a in \"$@\"; do [ \"$a\" = show-environment ] && exit 0; done\nexit 0\n",
                shell_word(&sys_log.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake_loginctl = bin_dir.join("loginctl");
        std::fs::write(&fake_loginctl, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_loginctl, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Stand-in olo-pool-host binary logging every `ctl` line and returning
        // the upgrade reply chosen by `mode_file`.
        let make_pool_bin = |name: &str| {
            let p = pool_dir.join(name);
            std::fs::write(
                &p,
                format!(
                    "#!/bin/sh\nif [ \"$1\" = ctl ]; then\n  read -r line\n  echo \"{name}:$line\" >> {}\n  case \"$line\" in\n    *'\"status\"'*) echo '{{\"ok\":true,\"accounts\":[]}}'; exit 0 ;;\n    *'\"upgrade\"'*)\n      mode=$(cat {} 2>/dev/null || echo error)\n      case \"$mode\" in\n        upgrading) echo '{{\"ok\":true,\"upgrading\":true,\"pid\":42}}'; exit 0 ;;\n        deferred) echo '{{\"error\":\"claim in progress\",\"deferred\":true}}'; exit 0 ;;\n        *) echo '{{\"error\":\"the new version could not start\"}}'; exit 0 ;;\n      esac\n      ;;\n    *'\"stop\"'*) echo '{{\"stopping\":true}}'; exit 0 ;;\n  esac\nfi\nexit 0\n",
                    shell_word(&ctl_log.to_string_lossy()),
                    shell_word(&mode_file.to_string_lossy())
                ),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        make_pool_bin("olo-pool-host-old");
        make_pool_bin("olo-pool-host-new");

        let link = pool_dir.join("olo-pool-host");
        let run_case = |mode: &str| {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink("olo-pool-host-old", &link).unwrap();
            std::fs::write(&ctl_log, "").unwrap();
            std::fs::write(&sys_log, "").unwrap();
            std::fs::write(&mode_file, mode).unwrap();
            let path = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());
            std::process::Command::new("sh")
                .args(["-c", &service_script("olo-pool-host-new")])
                .env("CLAUDE_CONFIG_DIR", home.join("claude"))
                .env("CODEX_HOME", home.join("codex"))
                .env("HOME", &home)
                .env("XDG_RUNTIME_DIR", &runtime)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("PATH", path)
                .output()
                .unwrap()
        };

        // 1. Handover error while running: exits 7, restores old symlink, never stops or restarts.
        let err_out = run_case("error");
        assert_eq!(err_out.status.code(), Some(7), "stdout={} stderr={}", String::from_utf8_lossy(&err_out.stdout), String::from_utf8_lossy(&err_out.stderr));
        assert_eq!(std::fs::read_link(&link).unwrap().to_string_lossy(), "olo-pool-host-old", "failed handover must restore the previous symlink");
        let ctl_seen = std::fs::read_to_string(&ctl_log).unwrap();
        assert!(!ctl_seen.contains("\"stop\""), "must never send stop to a running pool on upgrade error: {ctl_seen}");
        let sys_seen = std::fs::read_to_string(&sys_log).unwrap();
        assert!(!sys_seen.contains("restart"), "must never restart systemd unit on upgrade error: {sys_seen}");

        // 2. Handover deferred while running: exits 6, restores old symlink, never stops or restarts.
        let def_out = run_case("deferred");
        assert_eq!(def_out.status.code(), Some(6), "stdout={} stderr={}", String::from_utf8_lossy(&def_out.stdout), String::from_utf8_lossy(&def_out.stderr));
        assert_eq!(std::fs::read_link(&link).unwrap().to_string_lossy(), "olo-pool-host-old", "deferred handover must restore the previous symlink");
        let ctl_seen = std::fs::read_to_string(&ctl_log).unwrap();
        assert!(!ctl_seen.contains("\"stop\""), "must never send stop on deferred handover: {ctl_seen}");
        let sys_seen = std::fs::read_to_string(&sys_log).unwrap();
        assert!(!sys_seen.contains("restart"), "must never restart systemd unit on deferred handover: {sys_seen}");

        // 3. Successful handover while running: exits 0, keeps new symlink, never stops or restarts.
        let ok_out = run_case("upgrading");
        assert!(ok_out.status.success(), "stdout={} stderr={}", String::from_utf8_lossy(&ok_out.stdout), String::from_utf8_lossy(&ok_out.stderr));
        assert_eq!(std::fs::read_link(&link).unwrap().to_string_lossy(), "olo-pool-host-new");
        let ctl_seen = std::fs::read_to_string(&ctl_log).unwrap();
        assert!(!ctl_seen.contains("\"stop\""), "handover must not stop pool: {ctl_seen}");
        let sys_seen = std::fs::read_to_string(&sys_log).unwrap();
        assert!(!sys_seen.contains("restart"), "handover must not restart systemd unit: {sys_seen}");

        // An older host can answer upgrade but cannot keep a pending change.
        let config = home.join(".config/olo");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("pool-clients.json"), r#"{"accounts_required":true}"#).unwrap();
        assert!(!run_case("upgrading").status.success(), "installed a host without Account Pool support");
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::Path::new("olo-pool-host-old"));
        assert!(!std::fs::read_to_string(&ctl_log).unwrap().contains("upgrade"));
        assert!(std::fs::read_to_string(&sys_log).unwrap().is_empty());

        let new = pool_dir.join("olo-pool-host-new");
        let body = std::fs::read_to_string(&new).unwrap();
        std::fs::write(&new, body.replacen("#!/bin/sh", "#!/bin/sh\nif [ \"$1\" = --account-pool-revision ]; then echo 'olo-pool-host Account Pool 1'; exit 0; fi", 1)).unwrap();
        assert!(run_case("upgrading").status.success());
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::Path::new("olo-pool-host-new"));
    }

    #[test]
    fn pool_stands_never_marks_newer_release_behind_and_keeps_dev_rule() {
        let stands = |release: Option<&str>, current: bool, speaks: bool| PoolStands {
            installed: true,
            current,
            speaks,
            release: release.map(str::to_owned),
            ..Default::default()
        };

        // Host older than app -> behind.
        assert!(stands(Some("v2026.12.07"), false, true).behind_for(true, Some("v2026.12.10.3")));
        // Host same release as app and speaks -> not behind even when build ID differs.
        assert!(!stands(Some("v2026.12.10.3"), false, true).behind_for(true, Some("v2026.12.10.3")));
        // Host newer than app -> never behind (never offer downgrade).
        assert!(!stands(Some("v2026.12.11"), false, true).behind_for(true, Some("v2026.12.10.3")));
        assert!(!stands(Some("v2026.12.11"), false, false).behind_for(true, Some("v2026.12.10.3")));
        // Dev builds (either side has no release name) -> keep build-ID + speaks rule.
        assert!(stands(None, false, true).behind_for(true, Some("v2026.12.10.3")));
        assert!(stands(Some("v2026.12.11"), false, true).behind_for(true, None));
        assert!(!stands(None, true, true).behind_for(true, None));
        // Not carried -> never behind.
        assert!(!stands(Some("v2026.12.07"), false, true).behind_for(false, Some("v2026.12.10.3")));
    }
}
