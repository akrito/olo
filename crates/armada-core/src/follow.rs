//! The conversation an agent is in, followed as its harness changes it under the agent
//! (ARMADA-HOST-20). Ben's request 71, after 2026-12-08's outage: the lead had `/clear`ed,
//! Claude Code began a new conversation under a new id, its hook said so, and the daemon,
//! which took a hook's word only of the conversation already recorded, kept the old one;
//! the fleet restarted and the lead came back in the conversation it had left, "verified".
//!
//! The record follows its harness where that is proven, and only there:
//!
//! - **Whose report.** A hook's report is the agent's own harness's where the process that
//!   sent it reaches the run's harness (its own `claude`, below the run's init) through
//!   nothing but shells: Claude Code runs a hook by `sh -c`, which runs a simple command in
//!   its own place (seen, 2.1.339: the hook's parent is `claude` itself). A nested `claude`
//!   the agent ran, a subagent's (its report carries `agent_id`), anything else: never the
//!   agent's conversation, and nothing is said of it.
//! - **What moves it.** Only a `SessionStart` of its own harness: `clear` (Claude Code's
//!   `/clear`: a new id, its record `derived-from` the one before `via: clear`), a
//!   `resume` of a conversation of its folder's that no other agent is in now, or a `fork`
//!   that is Claude Code's `/branch` by both halves of its harness's word ([`Branch`]). A
//!   turn's hook naming another conversation moves it only on that conversation's own
//!   record: `derived-from` back to the recorded one through `/clear`s alone (a
//!   `SessionStart` missed, or an agent taken up from a build before this with `/clear`s
//!   behind it).
//! - **`/branch`.** Claude Code 2.1.339's (`armada-live`'s run 1208-190541) says
//!   `SessionEnd` of the one it was in, then `SessionStart` `source: fork` under the
//!   branch's id, both from its one `claude`, 37 ms apart, and the branch's record carries
//!   `forkedFrom` the one before on each line; the agent is in the branch. Followed
//!   (`via: fork`, nothing asked) where all three hold: the fork's `SessionStart` is its own
//!   harness's; the branch's record says it is a copy of the conversation recorded; and the
//!   same harness said `SessionEnd` of that one just before or just after, nothing else of
//!   it heard between, within [`BRANCH_WITHIN`]. The half heard first is held for the
//!   other ([`crate::engine`]'s `RunMarks::branch`), and what is held settles at any other
//!   report of its harness's, at the run's end, or at [`BRANCH_WITHIN`] by a one-shot timer
//!   armed only while a fork is held: a fork's start alone is asked of a person.
//! - **Unsure.** Where its harness says it is in another conversation that can't be proven
//!   its (a `fork` without both halves: an agent started before the daemon gave Claude Code
//!   the `SessionEnd` hook, Claude Code's `/fork` (which keeps the agent where it was, and
//!   which 2.1.339 refused to a session started with launch flags) or `--fork-session`; a
//!   fork's `SessionStart` from another program just after its harness's `SessionEnd`, as
//!   Claude Code's `/background` would make in its own background service), the record
//!   stays, is marked unsure, and its next start asks a person which (`oa session use`):
//!   never resumed by a guess.
//! - **History.** The one left is kept in the record (`SessionLineage::left`) and in its
//!   events (`conversation_changed`), and replies to it still find the agent.
//!
//! What it doesn't stop: the agent's own shell, sending a made-up report through
//! `oa hook claude`, is a process of its run reaching its harness through a shell. It can
//! move its own record to a conversation of its own folder's project, never to another
//! agent's present one nor out of its folder, and the move is told as any is
//! (HACKING, "The conversation it is in").

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use olo_armada_proto::{
    AgentManifest, AgentState, Asker, CallerContext, CliKind, ConversationChange, ConversationInfo, ConversationUnsure, EventKind, LeftConversation, ResponseData, ServerPush, now_ms,
};
use serde_json::{Value, json};

use super::{ArmadaEngine, RunWork, process_below};
use crate::conversations::{Owner, Store, claude_derived_from, claude_forked_from, head_objects};
use crate::db::StoredAgent;
use crate::harness::claude_project_key;

/// The programs a hook may be run by between it and its harness, by their names.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "ash", "busybox", "brush", "fish"];

/// The most shells between a hook and its harness: `sh -c` running a command of several
/// (the daemon's own after a tool, `deliver::post_tool_use_command`), and one more.
const SHELLS_BETWEEN: usize = 2;

/// The most steps followed back through Claude Code's records (`derived-from`).
pub(super) const STEPS_FOLLOWED: usize = 16;

/// The most of a folder's conversations looked at for one begun from another (a start's
/// check, `oa session list`): the newest.
const LOOKED_AT: usize = 500;

/// How long before a time a file may say it was made and still be taken as made since then:
/// a file's times are the kernel's coarse clock, a tick behind the one the daemon reads (a
/// record made just after its agent's record took the conversation it was begun from said it
/// was made 1 ms before, 2026-12-08). At worst a start asks once more than it had to.
const MADE_SLACK_MS: i64 = 2000;

/// How far apart the two halves of a `/branch` may be heard: Claude Code 2.1.339 said them
/// 37 ms apart (run 1208-190541), each from a hook process of its own, and 2 s is what a
/// loaded host may take to start one such process after the other. Past it, the half heard
/// alone is asked of a person: never a wrong follow, at worst a person's choice.
pub(super) const BRANCH_WITHIN: Duration = Duration::from_secs(2);

/// Why a fork that isn't proven its `/branch` is asked of a person.
const FORK_UNSAID: &str = "its harness forked or branched the conversation, and which of the two it is in isn't said";

/// Half a `/branch` heard, waiting for the other (`RunMarks::branch`; see the module).
#[derive(Clone, Debug)]
pub(super) enum Branch {
    /// Its harness, `claude` process `harness`, said `SessionEnd` of `left`, the conversation
    /// recorded.
    Ended { left: String, harness: i32, at: Instant },
    /// Its harness said `SessionStart` `source: fork` under `to`, whose record says it is a
    /// copy of `from`, the conversation recorded.
    Forked { from: String, to: String, harness: i32, at: Instant },
}

/// Whose a hook's report is ([`ArmadaEngine::report_is_own`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Own {
    /// The agent's harness's own.
    Its,
    /// Another program's in its run: a nested harness, a tool's.
    Not,
    /// It couldn't be told, and why.
    Unknown(String),
}

/// A conversation id as the daemon takes one into a path: letters, digits and `-`.
pub(super) fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The process a pidfd is of, by the kernel's word for it (`/proc/self/fdinfo`): None where
/// it has ended.
pub(super) fn asker_pid(asker: &Asker) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", asker.0.as_raw_fd())).ok()?;
    info.lines().find_map(|l| l.strip_prefix("Pid:")).and_then(|p| p.trim().parse::<i32>().ok()).filter(|p| *p > 0)
}

/// The process a hook's report came from: its pidfd's, or, only where the kernel gave none
/// (before Linux 6.5: `SO_PEERPIDFD`), its pid as the listener read it (`SO_PEERCRED`),
/// never a number a client sent. A pidfd whose process has ended is none.
pub(super) fn sender_of(caller: &CallerContext) -> Option<i32> {
    match &caller.asker {
        Some(asker) => asker_pid(asker),
        None => caller.peer_pid.filter(|_| caller.verified_from_socket).and_then(|p| i32::try_from(p).ok()),
    }
}

/// The name of the program process `pid` runs (its `exe`'s), None where it can't be read.
fn program_of(pid: i32) -> Option<String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(exe.file_name()?.to_string_lossy().trim_end_matches(" (deleted)").to_owned())
}

/// The program a harness runs as, by its first argument's name: what [`process_below`] finds.
fn harness_program(cli: CliKind) -> Option<&'static str> {
    match cli {
        CliKind::Claude => Some("claude"),
        CliKind::Codex => Some("codex"),
        CliKind::Antigravity | CliKind::Pi | CliKind::Command => None,
    }
}

fn key_of(stored: &StoredAgent) -> (String, String) {
    (stored.manifest.tree_id.clone(), stored.manifest.handle.clone())
}

fn session_of(report: &Value) -> Option<&str> {
    report.get("session_id").and_then(Value::as_str).filter(|id| plain_id(id))
}

/// The chain of conversations from one recorded (`from`) to `to` by their records' own
/// `derived-from`, each in `project`, at most [`STEPS_FOLLOWED`] steps, each by `via`
/// (`None`: any): the ids after `from`, oldest first, `to` last. None where it doesn't
/// lead back to `from` so.
fn chain_back(project: &Path, from: Option<&str>, to: &str, via: Option<&str>) -> Option<Vec<String>> {
    let from = from?;
    let mut chain = vec![to.to_owned()];
    let mut at = to.to_owned();
    for _ in 0..STEPS_FOLLOWED {
        let (before, how) = claude_derived_from(&project.join(format!("{at}.jsonl")))?;
        if via.is_some_and(|v| v != how) || !plain_id(&before) {
            return None;
        }
        if before == from {
            chain.reverse();
            return Some(chain);
        }
        if chain.contains(&before) || !project.join(format!("{before}.jsonl")).is_file() {
            return None;
        }
        chain.push(before.clone());
        at = before;
    }
    None
}

/// The conversations of Claude Code's folder project `project` whose records say they were
/// begun from one of `from`, made at `since` or after (where the file system says when a
/// file was made; else written since): (its id, the one it was begun from, how). The newest
/// [`LOOKED_AT`] alone are read, each at its head.
fn begun_from(project: &Path, from: &[String], since_ms: Option<i64>) -> Vec<(String, String, String)> {
    let Ok(entries) = std::fs::read_dir(project) else { return Vec::new() };
    let ms = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
    let mut files: Vec<(i64, i64, PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let written = ms(meta.modified()).unwrap_or(0);
            Some((crate::temp::made_at(&e.path()).and_then(|t| ms(Ok(t))).unwrap_or(written), written, e.path()))
        })
        .filter(|(made, _, _)| since_ms.is_none_or(|since| *made + MADE_SLACK_MS >= since))
        .collect();
    files.sort_by_key(|(_, written, _)| std::cmp::Reverse(*written));
    files
        .into_iter()
        .take(LOOKED_AT)
        .filter_map(|(_, _, path)| {
            let id = path.file_stem()?.to_str()?.to_owned();
            let (before, how) = claude_derived_from(&path)?;
            (from.contains(&before) && !from.contains(&id) && plain_id(&id)).then_some((id, before, how))
        })
        .collect()
}

/// Of `written` (when each record was last written, and its conversation's id), the one
/// written last, where none other was written at the same moment.
fn written_last<'a>(written: impl Iterator<Item = (i64, &'a String)>) -> Option<String> {
    let mut all: Vec<(i64, &String)> = written.collect();
    all.sort();
    match all.as_slice() {
        [.., (before, _), (last, id)] if last > before => Some((*id).clone()),
        _ => None,
    }
}

/// The first words a person gave in a conversation, by its harness's record, one line, cut
/// short: read at its head alone.
fn first_words(cli: CliKind, record: &Path) -> Option<String> {
    let skipped = |t: &str| {
        let t = t.trim_start();
        t.is_empty() || t.starts_with('<') || t.starts_with("Caveat:") || t.starts_with("# AGENTS.md")
    };
    let text = head_objects(record, 64, 256 << 10).into_iter().find_map(|v| {
        let text = match cli {
            CliKind::Claude => {
                if v.get("type").and_then(Value::as_str) != Some("user") || v.get("isMeta").and_then(Value::as_bool) == Some(true) {
                    return None;
                }
                match v.pointer("/message/content")? {
                    Value::String(s) => s.clone(),
                    Value::Array(parts) => {
                        parts.iter().filter(|p| p.get("type").and_then(Value::as_str) == Some("text")).filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(" ")
                    }
                    _ => return None,
                }
            }
            CliKind::Codex => {
                if v.get("type").and_then(Value::as_str) != Some("response_item") || v.pointer("/payload/role").and_then(Value::as_str) != Some("user") {
                    return None;
                }
                v.pointer("/payload/content")?.as_array()?.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(" ")
            }
            _ => return None,
        };
        (!skipped(&text)).then_some(text)
    })?;
    Some(super::hooks::one_line(&text, 120))
}

impl ArmadaEngine {
    /// The process of `me`'s run that is its harness (its `claude`), where it runs here.
    fn harness_now(&self, me: &StoredAgent) -> Option<i32> {
        let sess = self.ptys.get(&me.manifest.tree_id, &me.manifest.handle).filter(|s| s.is_alive())?;
        process_below(sess.pid, harness_program(me.manifest.cli)?).and_then(|p| i32::try_from(p).ok())
    }

    /// Whether a hook's report came from `me`'s harness itself ([`Own`]): `sender`, the
    /// process that sent it ([`sender_of`]), reaches the run's harness through nothing but
    /// shells.
    pub(super) fn report_is_own(&self, me: &StoredAgent, sender: Option<i32>) -> Own {
        let Some(sess) = self.ptys.get(&me.manifest.tree_id, &me.manifest.handle).filter(|s| s.is_alive()) else {
            return Own::Unknown("its run isn't running here".into());
        };
        let Some(program) = harness_program(me.manifest.cli) else {
            return Own::Unknown(format!("{} reports nothing of its conversation", me.manifest.cli.as_str()));
        };
        let Some(harness) = process_below(sess.pid, program).and_then(|p| i32::try_from(p).ok()) else {
            return Own::Unknown(format!("its harness's own process ({program}) wasn't found in its run"));
        };
        let Some(pid) = sender else {
            return Own::Unknown("the process that reported couldn't be known".into());
        };
        if pid == harness {
            return Own::Its;
        }
        let mut at = pid;
        for _ in 0..=SHELLS_BETWEEN {
            let Some(up) = olo_armada_pty::tree::parent_of(at) else {
                return Own::Unknown("the process that reported ended as it was read".into());
            };
            if up == harness {
                return Own::Its;
            }
            match program_of(up) {
                Some(name) if SHELLS.contains(&name.as_str()) => at = up,
                Some(_) => return Own::Not,
                None => return Own::Unknown("a process between the report and its harness couldn't be read".into()),
            }
        }
        Own::Not
    }

    /// What a hook of `me`'s run (Claude Code's `SessionStart`, `Stop`, `UserPromptSubmit`)
    /// says of the conversation it is in, `sender` the process that sent it: see the module.
    /// A `SessionStart` that comes before its start has saved the record is kept, with whose
    /// it is, and taken as the start saves ([`Self::start_saved`]).
    pub(super) fn conversation_reported(&self, me: &StoredAgent, report: &Value, sender: Option<i32>) {
        let Some(said) = session_of(report) else { return };
        // (No run of it here: no harness of its to have said it.)
        if self.ptys.get(&me.manifest.tree_id, &me.manifest.handle).is_none_or(|s| !s.is_alive()) {
            return;
        }
        // (A subagent's or a teammate's, inside its harness: never the agent's conversation.)
        if report.get("agent_id").is_some_and(|v| !v.is_null()) {
            return;
        }
        let key = key_of(me);
        let began = report.get("hook_event_name").and_then(Value::as_str) == Some("SessionStart");
        if began {
            let own = self.report_is_own(me, sender);
            let kept = self.with_run(&key, |m| {
                if m.saved {
                    return false;
                }
                m.early.push((report.clone(), own.clone()));
                true
            });
            if !kept {
                self.follow_report(me, report, own);
            }
            return;
        }
        // (A turn's: in the conversation recorded, nothing to follow, but the proof a resume
        // under a new id waits for; in another, followed on its record's own word.)
        if me.lineage.conversation_id.as_deref() == Some(said) {
            let due = self.with_run(&key, |m| m.proof_due.take());
            if let Some(asked) = due {
                self.prove_resume(me, &asked, said);
            }
            return;
        }
        if !self.with_run(&key, |m| m.saved) {
            return;
        }
        let own = self.report_is_own(me, sender);
        self.follow_report(me, report, own);
    }

    /// Its start has saved its record: what its hooks said before is taken now, in order, and
    /// the watch looks at its run again. (A run that ended before its record was saved, a
    /// harness that ends as it starts, was looked at with the record not yet of it and left,
    /// and with nothing else running the watch slept until another terminal joined: its end
    /// was never told, and the agent stood "Starting", 1 suite in 36 at a load of 90.)
    pub(super) fn start_saved(&self, tree_id: &str, handle: &str) {
        self.ptys.wake_watchers();
        let key = (tree_id.to_owned(), handle.to_owned());
        let early = self.with_run(&key, |m| {
            m.saved = true;
            std::mem::take(&mut m.early)
        });
        for (report, own) in early {
            let Ok(me) = self.db.get_agent(tree_id, handle) else { return };
            self.follow_report(&me, &report, own);
        }
    }

    /// A report of `me`'s harness's (`own`) taken: see the module.
    fn follow_report(&self, me: &StoredAgent, report: &Value, own: Own) {
        let Some(said) = session_of(report) else { return };
        let key = key_of(me);
        let began = report.get("hook_event_name").and_then(Value::as_str) == Some("SessionStart");
        let source = report.get("source").and_then(Value::as_str).unwrap_or_default();
        let first = began && self.with_run(&key, |m| !std::mem::replace(&mut m.began_seen, true));
        let asked = self.with_run(&key, |m| m.asked.clone());
        let recorded = me.lineage.conversation_id.clone();
        if recorded.as_deref() == Some(said) {
            // (Its harness's word, as its run began, that it resumed the one asked for.)
            if first && own == Own::Its && source == "resume" && asked.as_deref() == Some(said) {
                self.resume_proven(me, said);
            }
            return;
        }
        if began && source == "fork" {
            self.forked(me, recorded.as_deref(), said, own);
            return;
        }
        match own {
            Own::Not => return,
            Own::Unknown(why) => {
                self.unsure(me, Some(said), &why);
                return;
            }
            Own::Its => {}
        }
        if let Some(other) = self.in_it_now(me, said) {
            self.unsure(me, Some(said), &format!("it is {other}'s conversation now"));
            return;
        }
        let project = self.store_of(&me.manifest).claude_projects().join(claude_project_key(&me.manifest.cwd));
        let transcript = project.join(format!("{said}.jsonl"));
        match (began, source) {
            // (Claude Code's `/clear`: its new record is written at its first turn.)
            (true, "clear") => self.follow_to(me, recorded.as_deref(), &[said.to_owned()], ConversationChange::Clear, Some(transcript), false),
            // (Its start's resume, gone on with under a new id: the one asked for where its
            // record says it was begun from it, proven at once or at its turn's end.)
            (true, "resume") if first && asked.is_some() && asked == recorded => {
                let proven = transcript.is_file().then(|| chain_back(&project, recorded.as_deref(), said, None).is_some());
                self.follow_to(me, recorded.as_deref(), &[said.to_owned()], ConversationChange::Resume, Some(transcript), proven == Some(true));
                match proven {
                    Some(true) => {}
                    Some(false) => self.resume_mismatch(me, recorded.as_deref().unwrap_or_default(), said),
                    None => self.with_run(&key, |m| m.proof_due = recorded.clone()),
                }
            }
            // (A `/resume` within the run: of its folder's, its record there.)
            (true, "resume") if transcript.is_file() => self.follow_to(me, recorded.as_deref(), &[said.to_owned()], ConversationChange::Resume, Some(transcript), false),
            (true, "resume") => self.unsure(me, Some(said), "it resumed a conversation whose record isn't in its folder's project"),
            (true, other) => self.unsure(me, Some(said), &format!("its harness began another conversation ({})", if other.is_empty() { "no reason given" } else { other })),
            // (A turn's, its `SessionStart` not heard: its record's word alone, written by now
            // or at its turn's end.)
            (false, _) if !transcript.is_file() => {}
            (false, _) => match chain_back(&project, recorded.as_deref(), said, Some("clear")) {
                Some(chain) => self.follow_to(me, recorded.as_deref(), &chain, ConversationChange::Clear, Some(transcript), false),
                None => self.unsure(me, Some(said), "its record doesn't lead back to the one recorded through /clear alone"),
            },
        }
    }

    /// Its harness's `SessionStart` `source: fork` under `to` (`own`: whose), the record
    /// naming `from`: Claude Code's `/branch`, followed where its harness said `SessionEnd`
    /// of `from` just before (or says it just after: held till then) and `to`'s record says
    /// it is a copy of `from`; anything else asked of a person (see the module).
    fn forked(&self, me: &StoredAgent, from: Option<&str>, to: &str, own: Own) {
        let key = key_of(me);
        match own {
            Own::Its => {}
            Own::Unknown(why) => return self.unsure(me, Some(to), &why),
            // (Another program's: a nested `claude`'s fork is never the agent's, and nothing is
            // said of it. Just after its own harness said it left the conversation recorded,
            // though, it is that conversation's fork going on elsewhere, as Claude Code's
            // `/background` makes one in its own background service: asked, never followed.)
            Own::Not => {
                let ended = self.with_run(&key, |m| match m.branch.take() {
                    Some(Branch::Ended { left, at, .. }) if Some(left.as_str()) == from && at.elapsed() <= BRANCH_WITHIN => true,
                    other => {
                        m.branch = other;
                        false
                    }
                });
                if ended {
                    self.unsure(me, Some(to), "its harness left the conversation, and a fork of it began in another program (as Claude Code's /background makes one)");
                }
                return;
            }
        }
        // (What was held is this fork's other half or nothing now: another fork held, its
        // other half never heard, is asked, as its timer would.)
        let now = Instant::now();
        let ended = match self.with_run(&key, |m| m.branch.take()) {
            Some(Branch::Ended { left, harness, at }) => Some((left, harness, at)),
            Some(Branch::Forked { to: before, .. }) => {
                self.unsure(me, Some(&before), FORK_UNSAID);
                None
            }
            None => None,
        };
        if let Some(other) = self.in_it_now(me, to) {
            return self.unsure(me, Some(to), &format!("it is {other}'s conversation now"));
        }
        let (Some(from), Some(harness)) = (from, self.harness_now(me)) else { return self.unsure(me, Some(to), FORK_UNSAID) };
        // (Its record's word: a copy of the one recorded.)
        let project = self.store_of(&me.manifest).claude_projects().join(claude_project_key(&me.manifest.cwd));
        let transcript = project.join(format!("{to}.jsonl"));
        match claude_forked_from(&transcript) {
            Some(copied) if copied == from => {}
            Some(copied) => return self.unsure(me, Some(to), &format!("its harness branched {copied}, not the conversation recorded")),
            None => return self.unsure(me, Some(to), FORK_UNSAID),
        }
        if let Some((left, h, at)) = ended
            && left == from
            && h == harness
            && now.duration_since(at) <= BRANCH_WITHIN
        {
            return self.follow_to(me, Some(from), &[to.to_owned()], ConversationChange::Fork, Some(transcript), false);
        }
        self.with_run(&key, |m| m.branch = Some(Branch::Forked { from: from.to_owned(), to: to.to_owned(), harness, at: now }));
        let engine = self.self_weak.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _ = std::thread::Builder::new().name("armada-branch".into()).spawn(move || {
            std::thread::sleep(BRANCH_WITHIN);
            if let Some(eng) = engine.upgrade() {
                eng.branch_settled(&key, Some(now));
            }
        });
    }

    /// Claude Code's `SessionEnd` of `me`'s run (`/clear`, `/resume`, `/branch`, its exit), from
    /// `sender`: nothing by itself, and nothing at all where its run has ended (a stop ends the
    /// run before its harness). Of the conversation recorded and its harness's own: half a
    /// `/branch`, followed now where the fork's `SessionStart` was heard first, else held.
    pub(super) fn conversation_ended(&self, me: &StoredAgent, report: &Value, sender: Option<i32>) {
        let Some(left) = session_of(report) else { return };
        if report.get("agent_id").is_some_and(|v| !v.is_null()) {
            return;
        }
        let Some(harness) = self.harness_now(me) else { return };
        let key = key_of(me);
        let recorded = me.lineage.conversation_id.as_deref() == Some(left);
        if !recorded && self.with_run(&key, |m| m.branch.is_none()) {
            return;
        }
        if self.report_is_own(me, sender) != Own::Its {
            return;
        }
        let now = Instant::now();
        let held = self.with_run(&key, |m| m.branch.take());
        if let Some(Branch::Forked { from, to, harness: h, at }) = &held
            && recorded
            && from == left
            && *h == harness
            && now.duration_since(*at) <= BRANCH_WITHIN
        {
            let transcript = self.store_of(&me.manifest).claude_projects().join(claude_project_key(&me.manifest.cwd)).join(format!("{to}.jsonl"));
            return self.follow_to(me, Some(from.as_str()), std::slice::from_ref(to), ConversationChange::Fork, Some(transcript), false);
        }
        if let Some(Branch::Forked { to, .. }) = held {
            self.unsure(me, Some(&to), FORK_UNSAID);
        }
        if recorded {
            self.with_run(&key, |m| m.branch = Some(Branch::Ended { left: left.to_owned(), harness, at: now }));
        }
    }

    /// A report of `me`'s run that is no half of a `/branch` (from `sender`): where one is
    /// held and the report is its harness's own, what is held is settled. Nothing is read
    /// where nothing is held.
    pub(super) fn branch_between(&self, me: &StoredAgent, sender: Option<i32>) {
        let key = key_of(me);
        if self.with_run(&key, |m| m.branch.is_none()) || self.report_is_own(me, sender) != Own::Its {
            return;
        }
        self.branch_settled(&key, None);
    }

    /// Half a `/branch` held for run `key`, its other half not heard: a fork (the one held
    /// at `at`, where it is given: its timer's) asked of a person; a `SessionEnd` let go.
    pub(super) fn branch_settled(&self, key: &(String, String), at: Option<Instant>) {
        let held = {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(marks) = runs.get_mut(key) else { return };
            // (A timer settles only the fork it was armed for.)
            let settles = match (&marks.branch, at) {
                (Some(Branch::Forked { at: held_at, .. }), Some(at)) => *held_at == at,
                (Some(Branch::Ended { .. }), Some(_)) | (None, _) => false,
                (Some(_), None) => true,
            };
            if settles { marks.branch.take() } else { None }
        };
        if let Some(Branch::Forked { to, .. }) = held
            && let Ok(me) = self.db.get_agent(&key.0, &key.1)
        {
            self.unsure(&me, Some(&to), FORK_UNSAID);
        }
    }

    /// The agent other than `me` whose conversation `id` is now, by its handle.
    fn in_it_now(&self, me: &StoredAgent, id: &str) -> Option<String> {
        self.db
            .list_stored_agents(None)
            .ok()?
            .into_iter()
            .find(|a| a.agent_id != me.agent_id && a.manifest.cli == me.manifest.cli && a.lineage.conversation_id.as_deref() == Some(id))
            .map(|a| format!("{}/{}", a.manifest.tree_id, a.manifest.handle))
    }

    /// `me`'s record moved from `from` through `chain` (oldest first) to its last, by
    /// `via`, that one's record at `transcript` where it is there yet; `verified` where its
    /// harness's own word proves it is the conversation its start asked for. Nothing where
    /// the record moved meanwhile. Told as an event (`conversation_changed`) and to the
    /// desktops.
    pub(super) fn follow_to(&self, me: &StoredAgent, from: Option<&str>, chain: &[String], via: ConversationChange, transcript: Option<PathBuf>, verified: bool) {
        let Some(to) = chain.last() else { return };
        let at = now_ms();
        let there = transcript.as_ref().is_some_and(|t| t.is_file());
        let mut moved = false;
        let Ok(now) = self.db.update_agent(&me.manifest.tree_id, &me.manifest.handle, |now| {
            if now.manifest.cli != me.manifest.cli || now.lineage.conversation_id.as_deref() != from {
                return;
            }
            for between in &chain[..chain.len() - 1] {
                now.lineage.moved_to(between, None, via, at, me.manifest.cli);
            }
            moved = now.lineage.moved_to(to, transcript.filter(|_| there).map(|t| t.to_string_lossy().into_owned()), via, at, me.manifest.cli);
            // (Begun by its harness and not written yet: a stop before its first turn has
            // nothing to resume, and starts afresh, as `/clear` meant.)
            now.lineage.fresh_unconfirmed = !there && via == ConversationChange::Clear;
            now.lineage.unsure = None;
            now.lineage.conversation_since_ms = Some(at);
            // (Its rules' mark is the conversation's that was begun with them.)
            now.lineage.begun_with_rules = None;
            if verified {
                now.lineage.resume_verified = true;
                now.lineage.last_verified_at = Some(at);
            }
        }) else {
            return;
        };
        if !moved {
            return;
        }
        let handle = &me.manifest.handle;
        let between = chain.len() - 1;
        let before = from.map(|f| format!(" The one before, {f}, is kept in its history{}.", if between > 0 { format!(" with the {between} between") } else { String::new() })).unwrap_or_default();
        let how = match via {
            ConversationChange::Clear if between > 0 => format!("its harness began {} new conversations with /clear, unheard until now", between + 1),
            ConversationChange::Clear => "its harness began a new conversation with /clear".to_owned(),
            ConversationChange::Resume if verified => "its harness went on with the conversation asked for under a new id, its record begun from it".to_owned(),
            ConversationChange::Resume => "its harness resumed another of its folder's conversations".to_owned(),
            ConversationChange::New => "its harness began a new conversation".to_owned(),
            ConversationChange::Fork => "its harness went on in a branch of it (/branch), its record a copy of the one before".to_owned(),
            other => other.said().to_owned(),
        };
        let _ = self.emit(
            &me.manifest.tree_id,
            Some(&me.agent_id),
            Some(handle),
            EventKind::DaemonNotice,
            format!("{handle}'s conversation is {to} now: {how}. Its next start resumes it.{before}"),
            json!({ "conversation_changed": true, "from": from, "to": to, "via": via, "between": &chain[..between], "verified": verified }),
            None,
        );
        self.broadcast(ServerPush::AgentUpdated(self.view_of(&now)));
    }

    /// Its harness's word that its start resumed `id`, the conversation recorded.
    fn resume_proven(&self, me: &StoredAgent, id: &str) {
        let Ok(now) = self.db.update_agent(&me.manifest.tree_id, &me.manifest.handle, |now| {
            if now.lineage.conversation_id.as_deref() == Some(id) {
                now.lineage.resume_verified = true;
                now.lineage.last_verified_at = Some(now_ms());
            }
        }) else {
            return;
        };
        self.broadcast(ServerPush::AgentUpdated(self.view_of(&now)));
    }

    /// A resume under a new id (`said`), its record written now: proven the one asked for
    /// where it was begun from it, else a mismatch.
    fn prove_resume(&self, me: &StoredAgent, asked: &str, said: &str) {
        let project = self.store_of(&me.manifest).claude_projects().join(claude_project_key(&me.manifest.cwd));
        if chain_back(&project, Some(asked), said, None).is_some() {
            self.resume_proven(me, said);
        } else {
            self.resume_mismatch(me, asked, said);
        }
    }

    /// Its start asked for `expected` and its harness went on in `actual`, not begun from
    /// it: said as a mismatch, as the screen's was. Its record has followed `actual`; the
    /// one asked for is in its history, for a person to choose again.
    fn resume_mismatch(&self, me: &StoredAgent, expected: &str, actual: &str) {
        let state = AgentState::ResumeMismatch { expected: expected.to_owned(), actual: actual.to_owned() };
        let _ = self.db.update_agent(&me.manifest.tree_id, &me.manifest.handle, |now| now.state = state.clone());
        let _ = self.emit(
            &me.manifest.tree_id,
            Some(&me.agent_id),
            Some(&me.manifest.handle),
            EventKind::ResumeMismatch,
            format!("{}'s start asked for {expected}; its harness went on in {actual}, not begun from it. Its record follows {actual}; `oa session use` chooses {expected} again", me.manifest.handle),
            json!({ "expected": expected, "actual": actual }),
            None,
        );
    }

    /// Its harness said it is in `reported` (where it named one), which couldn't be proven
    /// its own (`why`): the record stays, marked unsure, and its next start asks. Told once
    /// for each conversation reported, to its events and its tree's people.
    pub(super) fn unsure(&self, me: &StoredAgent, reported: Option<&str>, why: &str) {
        let mut marked = false;
        let at_ms = now_ms();
        let Ok(now) = self.db.update_agent(&me.manifest.tree_id, &me.manifest.handle, |now| {
            if now.lineage.unsure.as_ref().is_some_and(|u| u.reported.as_deref() == reported) || (reported.is_some() && now.lineage.conversation_id.as_deref() == reported) {
                return;
            }
            now.lineage.unsure = Some(ConversationUnsure { reported: reported.map(str::to_owned), at_ms, why: why.to_owned(), passed_over: false });
            marked = true;
        }) else {
            return;
        };
        if !marked {
            return;
        }
        let (tree, handle) = (&me.manifest.tree_id, &me.manifest.handle);
        let recorded = now.lineage.conversation_id.as_deref().unwrap_or("none");
        let named = reported.map(|r| format!(", {r},")).unwrap_or_default();
        let summary = format!(
            "{handle}'s harness says it is in another conversation{named} that couldn't be proven its own: {why}. Its record still names {recorded}; its next start asks which to resume (`oa session use {tree} {handle} ID`, or `--fresh`)."
        );
        let _ = self.emit(
            tree,
            Some(&me.agent_id),
            Some(handle),
            EventKind::DaemonNotice,
            summary.clone(),
            // (`at_ms`, its marking's: Activity's item stands while that marking does.)
            json!({ "conversation_to_choose": true, "conversation_id": recorded, "reported": reported, "why": why, "at_ms": at_ms }),
            None,
        );
        self.notify_users(tree, Some(handle), &format!("{handle}'s conversation may have changed"), &summary, false);
        self.broadcast(ServerPush::AgentUpdated(self.view_of(&now)));
    }

    /// Why `stored` may not start as it is, where its conversation is unsure: marked so by
    /// its hooks, or found so now (Claude Code's record of a conversation begun by `/clear`
    /// from the one recorded since it was recorded, the agent's or anyone's: a record an
    /// earlier build didn't follow). The refusal names both and the person's verb.
    pub(super) fn start_asks(&self, stored: &mut StoredAgent) -> Option<(String, String)> {
        if stored.lineage.unsure.is_none()
            && stored.manifest.cli == CliKind::Claude
            && let Some(recorded) = stored.lineage.conversation_id.clone()
        {
            let project = self.store_of(&stored.manifest).claude_projects().join(claude_project_key(&stored.manifest.cwd));
            let since = stored.lineage.conversation_since_ms.or_else(|| {
                crate::temp::made_at(&project.join(format!("{recorded}.jsonl"))).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64)
            });
            if let Some((id, _, _)) = begun_from(&project, std::slice::from_ref(&recorded), since).into_iter().find(|(_, _, how)| how == "clear") {
                self.unsure(stored, Some(&id), &format!("its harness's record says {id} was begun from it by /clear, unheard by the daemon"));
                stored.lineage.unsure = self.db.get_agent(&stored.manifest.tree_id, &stored.manifest.handle).ok().and_then(|a| a.lineage.unsure);
            }
        }
        let unsure = stored.lineage.unsure.as_ref()?;
        let (tree, handle) = (&stored.manifest.tree_id, &stored.manifest.handle);
        let recorded = stored.lineage.conversation_id.as_deref().unwrap_or("none");
        let reported = unsure.reported.as_deref().map(|r| format!(" or `oa session use {tree} {handle} {r}` (the one its harness named)")).unwrap_or_default();
        Some((
            "conversation_to_choose".into(),
            format!(
                "the conversation of `{handle}` is unsure ({}), and it isn’t resumed by a guess: choose, then start it: `oa session use {tree} {handle} {recorded}` (its record’s){reported}, or `oa session use {tree} {handle} --fresh`. `oa session list {tree} {handle}` shows them",
                unsure.why
            ),
        ))
    }

    /// A tree's start or a restart passing over `stored`, unsure (`what` it wasn't): said once
    /// for its being unsure, not at each.
    pub(super) fn passed_over(&self, stored: &StoredAgent, why: &str, what: &str) {
        let mut first = false;
        let _ = self.db.update_agent(&stored.manifest.tree_id, &stored.manifest.handle, |now| {
            if let Some(u) = now.lineage.unsure.as_mut()
                && !u.passed_over
            {
                u.passed_over = true;
                first = true;
            }
        });
        if first {
            let handle = &stored.manifest.handle;
            let _ = self.emit(
                &stored.manifest.tree_id,
                Some(&stored.agent_id),
                Some(handle),
                EventKind::DaemonNotice,
                format!("{handle} wasn't {what}: {why}"),
                json!({ "conversation_to_choose": true, "passed_over": true }),
                None,
            );
        }
    }

    /// `oa session use`: a person's word that `handle` resumes `chosen` (None: begins
    /// afresh) at its next start. See `Request::SessionUse`.
    pub(super) fn session_use(&self, caller: &CallerContext, tree_id: &str, handle: &str, chosen: Option<String>, chosen_cli: Option<CliKind>) -> Result<ResponseData, (String, String)> {
        let dbe = |e: crate::db::DbError| e.refusal();
        let mut held = self.hold_run_queued(tree_id, handle, RunWork::Choose);
        let stored = self.db.get_agent(tree_id, handle).map_err(dbe)?;
        let cli = stored.manifest.cli;
        if let Some(id) = chosen.as_deref() {
            let foreign = stored.lineage.left.iter().find(|left| left.id == id && left.cli.is_some_and(|owner| owner != cli)).and_then(|left| left.cli);
            if let Some(owner) = chosen_cli.filter(|owner| *owner != cli).or(foreign.filter(|_| chosen_cli.is_none())) {
                return Err(("foreign_conversation".into(), format!("Conversation {id} belongs to {}. {handle} uses {}, which can open only its own conversations. The old transcript stays in Conversation.", owner.display_name(), cli.display_name())));
            }
        }
        if let Some(sess) = self.ptys.get(tree_id, handle).filter(|s| s.is_alive()) {
            return Err(("running".into(), format!("`{handle}` is running (pid {}): stop it first to choose its conversation", sess.pid)));
        }
        if self.db.handover_pending(tree_id, handle).map_err(dbe)? {
            return Err(("handover_waiting".into(), "Start the agent and let it receive its handover before choosing a conversation.".into()));
        }
        let store = self.store_of(&stored.manifest);
        let transcript = match &chosen {
            None => None,
            Some(id) => Some(self.its_conversation(&stored, &store, id)?),
        };
        // (A person's alone, as `access` says: who, and how the host knew them.)
        let by = self.acting(caller)?;
        self.withdraw_start(&mut held);
        let from = stored.lineage.conversation_id.clone();
        let at = now_ms();
        let now = self
            .db
            .update_agent(tree_id, handle, |now| {
                match &chosen {
                    Some(id) => {
                        now.lineage.moved_to(id, transcript.clone().map(|t| t.to_string_lossy().into_owned()), ConversationChange::Person, at, cli);
                        now.manifest.conversation_id = Some(id.clone());
                    }
                    None => {
                        now.lineage.begin_afresh(ConversationChange::Person, at, cli);
                        now.manifest.conversation_id = None;
                    }
                }
                if from != chosen {
                    now.lineage.begun_with_rules = None;
                }
                now.lineage.unsure = None;
                now.lineage.fresh_unconfirmed = false;
                now.lineage.conversation_since_ms = Some(at);
            })
            .map_err(dbe)?;
        let _ = self.db.record_audit(caller.user.as_ref(), "session_use", &format!("{tree_id}/{handle}"), json!({ "from": from, "to": chosen }));
        self.clear_codex_filter_episode(tree_id, handle);
        let said = match &chosen {
            Some(id) if from.as_deref() == Some(id) => format!("{handle} resumes {id} at its next start, as recorded: a person chose it"),
            Some(id) => format!(
                "{handle}'s conversation is {id} now: a person chose it. Its next start resumes it.{}",
                from.as_deref().map(|f| format!(" The one before, {f}, is kept in its history.")).unwrap_or_default()
            ),
            None => format!(
                "{handle} begins a new conversation at its next start: a person chose it.{}",
                from.as_deref().map(|f| format!(" The one before, {f}, is kept in its history.")).unwrap_or_default()
            ),
        };
        let _ = self.emit(
            tree_id,
            Some(&now.agent_id),
            Some(handle),
            EventKind::DaemonNotice,
            said,
            by.said_in(json!({ "conversation_changed": true, "from": from, "to": chosen, "via": ConversationChange::Person })),
            None,
        );
        let view = self.view_of(&now);
        self.broadcast(ServerPush::AgentUpdated(view.clone()));
        Ok(ResponseData::Agent(view))
    }

    /// Conversation `id` as one `stored` may be in, checked by its harness's record: its
    /// record where the agent's harness finds it; refused where it isn't of its folder's,
    /// or is another agent's now.
    pub(super) fn its_conversation(&self, stored: &StoredAgent, store: &Store, id: &str) -> Result<PathBuf, (String, String)> {
        let refused = |why: String| Err(("not_its_conversation".to_owned(), why));
        if !plain_id(id) {
            return refused(format!("`{id}` isn't a conversation's id"));
        }
        let cwd = &stored.manifest.cwd;
        match stored.manifest.cli {
            CliKind::Claude => {
                let record = store.claude_transcript(cwd, id);
                if !record.is_file() {
                    return refused(format!("Claude Code has no conversation {id} of {cwd}: its record would be {}", record.display()));
                }
            }
            CliKind::Codex | CliKind::Antigravity | CliKind::Pi => match crate::conversations::owner(stored.manifest.cli, store, cwd, id) {
                Owner::Its => {}
                Owner::Another { folders, .. } => {
                    return refused(format!("{id} is of {} by its record, not of {cwd}", folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(" and ")));
                }
                Owner::Unknown { why, .. } => return refused(format!("{id} couldn't be checked as {cwd}'s: {why}")),
            },
            CliKind::Command => return refused("a terminal has no conversation".into()),
        }
        if let Some(other) = self.in_it_now(stored, id) {
            return refused(format!("{id} is {other}'s conversation now: two harnesses in one conversation write over each other"));
        }
        let probe = crate::harness::probe_conversation(stored.manifest.cli, store, cwd, id);
        probe.transcript_path.ok_or_else(|| ("not_its_conversation".to_owned(), format!("{id}'s record wasn't found")))
    }

    /// `oa session list`: `handle`'s conversations, the one it resumes first, then the one its
    /// harness said it is in where its conversation is unsure, then those it left (the newest
    /// first), then those its harness's record says were begun from either.
    pub(super) fn session_list(&self, tree_id: &str, handle: &str) -> Result<ResponseData, (String, String)> {
        let stored = self.db.get_agent(tree_id, handle).map_err(|e| e.refusal())?;
        let store = self.store_of(&stored.manifest);
        let cli = stored.manifest.cli;
        let cwd = &stored.manifest.cwd;
        let info = |id: &str, current: bool, left: Option<&LeftConversation>| {
            let owner = left.and_then(|left| left.cli).unwrap_or(cli);
            let path = left.and_then(|left| left.transcript_path.as_deref()).map(PathBuf::from).or_else(|| {
                (owner == cli).then(|| crate::harness::probe_conversation(owner, &store, cwd, id).transcript_path).flatten()
            });
            let meta = path.as_deref().and_then(|p| std::fs::symlink_metadata(p).ok()).filter(|m| m.is_file());
            let derived = path.as_deref().filter(|_| owner == cli && cli == CliKind::Claude && meta.is_some()).and_then(claude_derived_from);
            ConversationInfo {
                id: id.to_owned(),
                cli: Some(owner),
                transcript_path: path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                plain_copy: left.and_then(|l| l.plain_copy.clone()),
                current,
                left_by: left.map(|l| l.via),
                left_at_ms: left.map(|l| l.at_ms),
                derived_from: derived.as_ref().map(|d| d.0.clone()),
                derived_via: derived.map(|d| d.1),
                first_words: path.as_deref().filter(|_| meta.is_some()).and_then(|p| first_words(owner, p)),
                last_written_ms: meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64),
                bytes: meta.as_ref().map_or(0, std::fs::Metadata::len),
                there: meta.is_some(),
                reported: false,
            }
        };
        let mut out = Vec::new();
        if let Some(id) = &stored.lineage.conversation_id {
            out.push(info(id, true, None));
        }
        if let Some(reported) = stored.lineage.unsure.as_ref().and_then(|u| u.reported.as_deref())
            && !out.iter().any(|i| i.id == reported)
        {
            out.push(ConversationInfo { reported: true, ..info(reported, false, stored.lineage.left.iter().find(|l| l.id == reported)) });
        }
        for left in stored.lineage.left.iter().rev() {
            if !out.iter().any(|i| i.id == left.id && i.cli == Some(left.cli.unwrap_or(cli))) {
                out.push(info(&left.id, false, Some(left)));
            }
        }
        if cli == CliKind::Claude {
            let known: Vec<String> = out.iter().filter(|i| i.cli == Some(cli)).map(|i| i.id.clone()).collect();
            let project = store.home.join(".claude/projects").join(claude_project_key(cwd));
            for (id, _, _) in begun_from(&project, &known, None) {
                if !out.iter().any(|i| i.id == id && i.cli == Some(cli)) {
                    out.push(info(&id, false, None));
                }
            }
        }
        Ok(ResponseData::Conversations(out))
    }

    /// `oa session import`: see `Request::SessionImport` and [`crate::harness::import_session`].
    /// Refused while the agent runs; its record's conversation is the one imported, the one
    /// before kept in its history, the rest of its record as it was.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn session_import(
        &self,
        caller: &CallerContext,
        tree_id: &str,
        handle: &str,
        cli: CliKind,
        source_home: &str,
        conversation_id: &str,
        source_cwd: &str,
        target_cwd: Option<String>,
    ) -> Result<ResponseData, (String, String)> {
        let dbe = |e: crate::db::DbError| e.refusal();
        if !plain_id(conversation_id) {
            return Err(("import_failed".into(), format!("`{conversation_id}` isn't a conversation's id")));
        }
        let target_cwd = target_cwd.unwrap_or_else(|| source_cwd.to_owned());
        let _held = self.hold_run(tree_id, handle, RunWork::Choose);
        if let Some(sess) = self.ptys.get(tree_id, handle).filter(|s| s.is_alive()) {
            return Err(("running".into(), format!("`{handle}` is running (pid {}): stop it first to import its conversation", sess.pid)));
        }
        let existing = self.db.get_agent(tree_id, handle).ok();
        if let Some(ag) = &existing
            && ag.manifest.cli != cli
        {
            return Err(("import_failed".into(), format!("`{handle}` is a {} agent: a {} conversation isn't its", ag.manifest.cli.as_str(), cli.as_str())));
        }
        let env = existing.as_ref().map(|a| a.manifest.env.clone()).unwrap_or_default();
        let mut target = Store::of(&self.home_dir, &target_cwd, &env, &self.reads_dir());
        self.scope_store(&mut target, cli);
        let imported = crate::harness::import_session(cli, Path::new(source_home), &target, conversation_id, source_cwd, &target_cwd).map_err(|e| ("import_failed".into(), e))?;
        if existing.is_none() {
            self.db.upsert_agent(&AgentManifest::minimal(tree_id, handle, cli, &target_cwd)).map_err(dbe)?;
        }
        let at = now_ms();
        let from = existing.as_ref().and_then(|a| a.lineage.conversation_id.clone());
        let now = self
            .db
            .update_agent(tree_id, handle, |ag| {
                ag.manifest.conversation_id = Some(conversation_id.to_owned());
                ag.manifest.cwd = target_cwd.clone();
                let transcript = Some(imported.transcript_path.to_string_lossy().into_owned());
                if !ag.lineage.moved_to(conversation_id, transcript.clone(), ConversationChange::Import, at, cli) {
                    ag.lineage.transcript_path = transcript;
                }
                // (Begun elsewhere, its rules unmarked: none of this agent's starts gave it them.)
                ag.lineage.begun_with_rules = None;
                ag.lineage.unsure = None;
                ag.lineage.fresh_unconfirmed = false;
                ag.lineage.conversation_since_ms = Some(at);
            })
            .map_err(dbe)?;
        let _ = self.db.record_audit(
            caller.user.as_ref(),
            "session_import",
            &format!("{tree_id}/{handle}"),
            json!({ "conversation_id": conversation_id, "same_file": imported.same_file, "record": imported.transcript_path }),
        );
        self.clear_codex_filter_episode(tree_id, handle);
        let how = if imported.same_file { "imported where it already was: its record is pointed at it, the file left as it is" } else { "imported" };
        let before = from.as_deref().filter(|f| *f != conversation_id).map(|f| format!(" The one before, {f}, is kept in its history.")).unwrap_or_default();
        let _ = self.emit(
            tree_id,
            Some(&now.agent_id),
            Some(handle),
            EventKind::DaemonNotice,
            format!("{handle}'s conversation is {conversation_id} now: {how}. Its next start resumes it.{before}"),
            json!({ "conversation_changed": true, "from": from, "to": conversation_id, "via": ConversationChange::Import, "same_file": imported.same_file }),
            None,
        );
        let view = self.view_of(&now);
        self.broadcast(ServerPush::AgentUpdated(view.clone()));
        Ok(ResponseData::Agent(view))
    }

    /// At a turn's end of a Codex or Antigravity agent whose conversation is recorded: the
    /// one its run's processes hold open now (`held`, [`crate::conversations::held_now`]).
    /// Codex keeps the one it left open beside the one its `/new` began (on its mock,
    /// `new-follows`, 2026-12-08): of several, the turn just ended went into the one written
    /// last, where none other was written at that moment. Its harness began another where
    /// the one held isn't the recorded: followed (by `/new` where it was made after the
    /// recorded, as another change where before), where no other agent is in it. A resume
    /// (`asked`, its start's) is proven where the one asked for is the one held, and a
    /// mismatch where another is. None held changes nothing; several told apart by nothing,
    /// unsure. What it found, for the watch's own copy.
    pub(super) fn held_at_turn_end(&self, stored: &StoredAgent, held: &[String], asked: Option<&str>) -> Option<crate::db::StoredAgent> {
        let recorded = stored.lineage.conversation_id.as_deref()?;
        let store = self.store_of(&stored.manifest);
        let probe = |id: &str| crate::harness::probe_conversation(stored.manifest.cli, &store, &stored.manifest.cwd, id);
        let last = (held.len() > 1 && stored.manifest.cli == CliKind::Codex).then(|| written_last(held.iter().map(|id| (probe(id).mtime_ms, id)))).flatten();
        let held: &[String] = match &last {
            Some(id) => std::slice::from_ref(id),
            None => held,
        };
        match held {
            [] => {
                if let Some(asked) = asked {
                    let _ = self.emit(
                        &stored.manifest.tree_id,
                        Some(&stored.agent_id),
                        Some(&stored.manifest.handle),
                        EventKind::DaemonNotice,
                        format!("{}'s resume of {asked} couldn't be proven: none of its folder's conversations is held open by its run at its first turn's end", stored.manifest.handle),
                        json!({ "resume_unproven": true, "conversation_id": asked }),
                        None,
                    );
                }
                None
            }
            [only] if only == recorded => {
                if asked == Some(recorded) {
                    self.resume_proven(stored, recorded);
                }
                self.db.get_agent(&stored.manifest.tree_id, &stored.manifest.handle).ok()
            }
            [only] => {
                if let Some(other) = self.in_it_now(stored, only) {
                    self.unsure(stored, Some(only), &format!("it is {other}'s conversation now"));
                } else {
                    let record = probe(only).transcript_path;
                    let born = |path: Option<&Path>| path.and_then(crate::temp::made_at);
                    let via = if asked.is_some() {
                        ConversationChange::Resume
                    } else if matches!((born(record.as_deref()), born(probe(recorded).transcript_path.as_deref())), (Some(it), Some(left)) if it > left) {
                        ConversationChange::New
                    } else {
                        ConversationChange::Other
                    };
                    self.follow_to(stored, Some(recorded), std::slice::from_ref(only), via, record, false);
                    if let Some(asked) = asked {
                        self.resume_mismatch(stored, asked, only);
                    }
                }
                self.db.get_agent(&stored.manifest.tree_id, &stored.manifest.handle).ok()
            }
            several => {
                self.unsure(stored, None, &format!("its run holds {} of its folder's conversations open ({})", several.len(), several.join(", ")));
                self.db.get_agent(&stored.manifest.tree_id, &stored.manifest.handle).ok()
            }
        }
    }
}
