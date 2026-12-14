//! An agent pruned: its record and all the host keeps of it removed, for good, and what goes
//! said first (`oa prune`, D4). What another program keeps of it (its working folder, its
//! harness's records in the account's home) is never touched, nor the project's events of
//! it, which the project's retention takes.

use std::path::{Component, Path};
use std::time::{Duration, Instant};

use olo_armada_proto::{CliKind, JobRecord, JobStatus, PruneList, PrunePart, ResponseData, ServerPush};

use super::{ArmadaEngine, CallerContext, RunWork, files, runs};
use crate::temp;

/// How long the list's sizes are walked, all of them together: past it, each is said as at
/// least what was counted.
const SIZED_FOR: Duration = Duration::from_secs(2);

/// The folder of the daemon's an agent's things are kept in: `STATE/agents/ID`.
const AGENTS: &str = "agents";
/// Where a build before ARMADA-HOST-8 A kept every job's log, in the daemon's state.
const OLD_JOB_LOGS: &str = "jobs";

fn not_ended(job: &JobRecord) -> bool {
    matches!(job.status, JobStatus::Queued | JobStatus::Running)
}

/// What a name in an agent's folder of the daemon's is, in a person's words.
fn part_said(name: &str, ssh_keys: usize) -> String {
    match name {
        files::AGENT_FILES => "the files put for it to read (files)".into(),
        files::AGENT_PINS => "the pictures of pins drawn for it (pins)".into(),
        runs::RULES => "its rules, as its harness is given them (rules)".into(),
        runs::OLD_SSH => match ssh_keys {
            0 => "the ~/.ssh of its own an older build gave it (ssh)".into(),
            1 => "the ~/.ssh of its own an older build gave it, with 1 private key (ssh)".into(),
            n => format!("the ~/.ssh of its own an older build gave it, with {n} private keys (ssh)"),
        },
        "xdg-state" => "its screens\u{2019} state: their browsers\u{2019} profiles, sign-ins among them (xdg-state)".into(),
        "jobs" => "its jobs\u{2019} logs (jobs)".into(),
        other => format!("`{other}`"),
    }
}

/// Why a prune of an agent is refused for the jobs of `jobs` (its) that run or wait their
/// turn, each named; none where every one has ended. (Said of the agent named in the ask,
/// as `oa prune` prints it after its list and the app under "b-1 isn’t removed.".)
fn jobs_not_ended(jobs: &[JobRecord]) -> Option<(&'static str, String)> {
    let open: Vec<&JobRecord> = jobs.iter().filter(|j| not_ended(j)).collect();
    let named = open
        .iter()
        .map(|j| format!("{} ({}, {})", j.name, j.job_id, if j.status == JobStatus::Running { "running" } else { "waiting its turn" }))
        .collect::<Vec<_>>()
        .join(", ");
    let why = match open.as_slice() {
        [] => return None,
        [one] => format!(/* words */ "one of its jobs hasn\u{2019}t ended: {named}: cancel it (oa job cancel {}) or wait for its end", one.job_id),
        many => format!(/* words */ "{} of its jobs haven\u{2019}t ended: {named}: cancel them (oa job cancel ID) or wait for their end", many.len()),
    };
    Some(("jobs_not_ended", why))
}

impl ArmadaEngine {
    /// Why a prune of `handle` now is refused, with its error's code: it runs, or a start of
    /// it waits (for Codex's shared server: a Stop withdraws it), or a job it asked for (of
    /// `jobs`, its) runs or waits its turn, each named.
    fn prune_refused(&self, tree_id: &str, handle: &str, jobs: &[JobRecord]) -> Option<(&'static str, String)> {
        if self.ptys.get(tree_id, handle).is_some_and(|s| s.is_alive()) {
            return Some(("still_running", format!(/* words */ "`{handle}` is running: stop it first (oa stop {tree_id} {handle})")));
        }
        if self.start_waits.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&(tree_id.to_owned(), handle.to_owned())) {
            return Some(("still_running", format!(/* words */ "`{handle}` is starting: stop it first (oa stop {tree_id} {handle})")));
        }
        jobs_not_ended(jobs)
    }

    /// What a prune of `handle` would remove and leave, each part with its folder and size
    /// ([`olo_armada_proto::Request::AgentPruneWhat`]); who may ask is who may prune it.
    pub(super) fn prune_what(&self, caller: &CallerContext, tree_id: &str, handle: &str) -> Result<ResponseData, (String, String)> {
        self.require_lead_or_operator(Some(tree_id), caller, "agent_prune")?;
        let agent = self.db.get_agent(tree_id, handle).map_err(|_| ("no_agent".to_owned(), format!("there is no agent `{handle}` in `{tree_id}`")))?;
        let until = Instant::now() + SIZED_FOR;
        let mut goes = vec![PrunePart { what: "its record: its settings, the messages waiting for it, and what was shared with it".into(), ..Default::default() }];
        let jobs = self.db.jobs_of(tree_id, handle).map_err(|e| e.refusal())?;
        match jobs.iter().filter(|j| !not_ended(j)).count() {
            0 => {}
            1 => goes.push(PrunePart { what: "1 ended job it asked for: its record and its log".into(), ..Default::default() }),
            n => goes.push(PrunePart { what: format!("{n} ended jobs it asked for: their records and their logs"), ..Default::default() }),
        }
        let agents = self.state_dir.join(AGENTS);
        if let Some((whole, parts)) = temp::usage_by_part(&agents, &agent.agent_id, until) {
            let folder = agents.join(&agent.agent_id);
            goes.push(PrunePart {
                what: "its folder of the daemon\u{2019}s".into(),
                path: Some(folder.to_string_lossy().into_owned()),
                bytes: Some(whole.bytes),
                at_least: whole.at_least,
                within: false,
            });
            let ssh_keys = || self.old_ssh_folders().into_iter().find(|f| Path::new(&f.folder) == folder.join(runs::OLD_SSH)).map_or(0, |f| f.private_keys.len());
            for (name, usage) in parts {
                goes.push(PrunePart {
                    what: part_said(&name, if name == runs::OLD_SSH { ssh_keys() } else { 0 }),
                    path: Some(folder.join(&name).to_string_lossy().into_owned()),
                    bytes: Some(usage.bytes),
                    at_least: usage.at_least,
                    within: true,
                });
            }
        }
        if let Some((folder, usage)) = self.temp.agent_usage(&agent.agent_id, until) {
            goes.push(PrunePart {
                what: "its temporary folder".into(),
                path: Some(folder.to_string_lossy().into_owned()),
                bytes: Some(usage.bytes),
                at_least: usage.at_least,
                within: false,
            });
        }
        goes.extend(self.sources_in_prune(tree_id, handle));
        goes.extend(files::pin_files::in_prune(self, tree_id, handle));
        let mut stays = vec![
            format!("its working folder, {}, and all in it", self.said_path(Path::new(&agent.manifest.cwd))),
            "the project\u{2019}s events of it (its history in Activity), for the project\u{2019}s retention to take".into(),
        ];
        // (A command has no harness: nothing of its own in the account's home.)
        if agent.manifest.cli != CliKind::Command {
            stays.push(format!("what {} keeps of its own in the account\u{2019}s home (its conversations among it)", agent.manifest.cli.display_name()));
        }
        let refused = self.prune_refused(tree_id, handle, &jobs).map(|(_, why)| why);
        Ok(ResponseData::PruneWhat(PruneList { goes, stays, refused, agent_id: Some(agent.agent_id) }))
    }

    /// An agent's record pruned, its ended jobs' records and logs, and all the host keeps of
    /// it on disk ([`Self::forget_kept`]): what [`Self::prune_what`] lists. Refused, changing
    /// nothing, while it runs, a start of it waits or a job of its runs or waits
    /// ([`Self::prune_refused`]), for a name that is no agent (`no_agent`), and where
    /// `agent_id`, the one listed, is no longer the agent of that name (`another_agent`).
    /// Once its record is gone every app is told ([`ServerPush::AgentRemoved`]). (Never in
    /// `dispatch`'s frame, which is at the stack's limit: its agent is a large value.)
    #[inline(never)]
    pub(super) fn prune_agent(&self, caller: &CallerContext, tree_id: &str, handle: &str, listed: Option<&str>) -> Result<ResponseData, (String, String)> {
        let dbe = |e: crate::db::DbError| e.refusal();
        self.require_lead_or_operator(Some(tree_id), caller, "agent_prune")?;
        // (Its run held from the look to the removal, as a start, a stop or a restart holds
        // it: one asked meanwhile waits, then finds no agent. Unheld, a start between the
        // look and the removal ran on with no record. Held as queued, never withdrawing a
        // start that waits, which refuses the prune instead: a refused prune changes nothing.)
        let _run = self.hold_run_queued(tree_id, handle, RunWork::Remove);
        // (Looked at under the hold, as `prune_what` says it: two people's prunes at once,
        // the second finds none, and records nothing.)
        let agent = self.db.get_agent(tree_id, handle).map_err(|e| match e {
            crate::db::DbError::NotFound(_) => ("no_agent".to_owned(), format!("there is no agent `{handle}` in `{tree_id}`")),
            e => e.refusal(),
        })?;
        // (The one its list named, made again since under its name: another, whose list
        // nobody read. Asked with none, by an older app or `oa`, the name is enough.)
        if listed.is_some_and(|listed| listed != agent.agent_id) {
            return Err(("another_agent".to_owned(), format!("`{handle}` is another agent now, made again since it was listed: nothing was removed")));
        }
        let jobs = self.db.jobs_of(tree_id, handle).map_err(dbe)?;
        if let Some((code, why)) = self.prune_refused(tree_id, handle, &jobs) {
            return Err((code.to_owned(), why));
        }
        // (Its pins' sources start no run from here; a prune refused below lets them go on.)
        let _sources = self.sources_hold_owner(tree_id, handle);
        // (Who removed it, for Activity's People: a terminal's removal is no one's news.
        // Known before anything goes, so a failure to know it removes nothing.)
        let by = self.acting(caller)?;
        let is_terminal = agent.manifest.role.as_deref() == Some(olo_armada_proto::TERMINAL_ROLE);
        let agent_id = Some(agent.agent_id);
        // (Its record and its ended jobs' in one transaction, which reads its jobs again under
        // its lock: one saved for it since the look refuses the prune, nothing removed. From
        // here on, whatever the database says, its files go and the audit says so.)
        let jobs = match self.db.prune_agent_and_ended_jobs(tree_id, handle).map_err(dbe)? {
            Ok(ended) => ended,
            Err(open) => {
                let (code, why) = jobs_not_ended(&open).unwrap_or(("jobs_not_ended", "one of its jobs hasn\u{2019}t ended".to_owned()));
                return Err((code.to_owned(), why));
            }
        };
        self.endpoints.retire(tree_id, handle);
        self.clear_codex_filter_episode(tree_id, handle);
        // (Its pins' runs under way ended, and their sources taken off its pins, which stay.)
        let sources = self.sources_end_owner(tree_id, handle);
        // (The files on its pins gone, put there for the person by it: the pins stay.)
        let pin_files = files::pin_files::owner_pruned(self, tree_id, handle);
        // (Its record gone and its sources ended: every app showing it is told, where its
        // `AgentUpdated` goes; told after its sources, so a window told it is gone never
        // sees one of them run after.)
        if let Some(agent_id) = &agent_id {
            self.broadcast(ServerPush::AgentRemoved { tree_id: tree_id.to_owned(), agent_id: agent_id.clone(), handle: handle.to_owned() });
        }
        let mut left = Vec::new();
        // (Their logs: those in its folder go with it; one an older build kept in the
        // daemon's own jobs folder goes where it is a file directly in it. A record naming
        // anything else (a folder, a path out by `..`, a damaged row's) has it left, and said
        // where something is there: a log is a file, never a tree.)
        let own = agent_id.as_ref().map(|id| self.state_dir.join(AGENTS).join(id));
        let old_logs = self.state_dir.join(OLD_JOB_LOGS);
        for log in jobs.iter().filter_map(|j| j.output_path.as_deref().map(Path::new)) {
            let named = log.is_absolute() && log.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
            if named && own.as_ref().is_some_and(|own| log.starts_with(own)) {
                continue;
            }
            match (log.parent(), log.file_name().and_then(|n| n.to_str())) {
                (Some(folder), Some(name)) if named && folder == old_logs => left.extend(temp::remove_file_from(folder, name)),
                _ if std::fs::symlink_metadata(log).is_ok() => {
                    left.push(format!("{} is left: a job\u{2019}s log named outside the daemon\u{2019}s folders of logs", log.display()));
                }
                _ => {}
            }
        }
        if let Some(agent_id) = agent_id {
            left.extend(self.forget_kept(&agent_id));
        }
        let said = serde_json::json!({ "jobs": jobs.len(), "pin_sources": sources, "pin_files": pin_files, "left": left });
        let _ = self.db.record_audit(caller.user.as_ref(), "agent_prune", &format!("{tree_id}/{handle}"), said);
        if !is_terminal {
            self.person_acted(tree_id, handle, &by, None, &format!("removed {handle}"), serde_json::json!({ "did": "removed" }));
        }
        if tree_id == olo_armada_proto::project::OLD_TERMINALS {
            self.settle_old_terminals(false);
        }
        if !left.is_empty() {
            // (A part left undone is said as an error, which every build of `oa` and the
            // app reads, words and all, and `oa prune` exits non-zero: an answer of a
            // new kind would be a failure of an older client's own making.)
            return Err(("pruned_leaving".into(), format!("its record is gone; left: {}", left.join("; "))));
        }
        Ok(ResponseData::Ok)
    }

    /// All the host keeps of agent `agent_id` on disk, gone: its folder of the daemon's
    /// (`STATE/agents/ID`, whole: the files put for it, its rules, the `~/.ssh` an older build
    /// gave it, its screens' state, its jobs' logs, and anything else there) and its temporary
    /// folder. Each is opened from the folder above it and walked with no link followed (a
    /// link in it is removed as a link) nor into what is mounted there, which is left and
    /// said. Nothing of another program's: its working folder, its harness's records. (A
    /// project's removal does it for each of its agents.)
    pub(crate) fn forget_kept(&self, agent_id: &str) -> Vec<String> {
        if agent_id.is_empty() || agent_id.contains(['/', '.']) {
            return Vec::new();
        }
        let mut left = temp::remove_from(&self.state_dir.join(AGENTS), agent_id);
        left.extend(self.temp.forget_agent(agent_id));
        left
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{agent_caller, ask, project, test_engine};
    use super::*;
    use olo_armada_proto::{AgentManifest, AgentState, Request};
    use std::sync::Arc;

    /// Project `website`: its lead and `w` under it, neither started; `w`'s id.
    fn two(eng: &Arc<ArmadaEngine>, cwd: &Path) -> String {
        project(eng, "website");
        let cwd = cwd.to_str().unwrap();
        let mut lead = AgentManifest::minimal("website", "lead", CliKind::Claude, cwd);
        lead.role = Some("lead".into());
        let mut w = AgentManifest::minimal("website", "w", CliKind::Claude, cwd);
        w.parent_handle = Some("lead".into());
        for manifest in [lead, w] {
            assert!(ask(eng, &CallerContext::operator(), Request::AgentUpsert { manifest, start_now: false }).ok);
        }
        eng.db.get_agent("website", "w").unwrap().agent_id
    }

    /// A job of project `website` asked for by `by`, as `status` (snake case), its log at
    /// `log`, written.
    fn job(eng: &ArmadaEngine, id: &str, by: &str, status: &str, log: &Path) {
        record(eng, id, by, status, log);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(log, "built\n").unwrap();
    }

    /// As [`job`], its record alone: whatever is at `log` is the test's.
    fn record(eng: &ArmadaEngine, id: &str, by: &str, status: &str, log: &Path) {
        let record = serde_json::json!({
            "job_id": id, "tree_id": "website", "requested_by": by, "name": format!("{id}-name"), "command": ["make"], "cwd": "/var/tmp",
            "status": status, "output_path": log, "created_at": 1, "finished_at": 2,
        });
        eng.db.save_job(&serde_json::from_value::<JobRecord>(record).unwrap()).unwrap();
    }

    fn list(eng: &Arc<ArmadaEngine>, caller: &CallerContext) -> Result<PruneList, String> {
        let reply = ask(eng, caller, Request::AgentPruneWhat { tree_id: "website".into(), handle: "w".into() });
        match reply.data {
            Some(ResponseData::PruneWhat(list)) if reply.ok => Ok(list),
            _ => Err(reply.error.unwrap_or_default()),
        }
    }

    /// A pruned agent leaves nothing the host kept of it: its folder of the daemon's whole (its
    /// files, rules, old `~/.ssh`, screens' state, jobs' logs, and what else was put there),
    /// its temporary folder, its ended jobs' records and their logs, one an older build kept
    /// in the daemon's jobs folder too. A link in its folder goes as a link: the folder it
    /// named, outside, is untouched, as are its working folder and another agent's job. And
    /// each part was said first, with what stays, to who may prune it and to nobody else.
    #[test]
    fn a_pruned_agent_leaves_nothing_the_host_kept_of_it_said_first() {
        let (eng, dir) = test_engine();
        let work = eng.home_dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("main.rs"), "fn main() {}\n").unwrap();
        let id = two(&eng, &work);
        let folder = eng.state_dir.join(AGENTS).join(&id);
        for (part, file, text) in [
            (files::AGENT_FILES, "notes.txt", "read me\n"),
            (runs::RULES, "AGENTS.md", "rules\n"),
            (runs::OLD_SSH, "id_ed25519", "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaA==\n-----END OPENSSH PRIVATE KEY-----\n"),
            ("xdg-state/olo/screens/site/Default", "Cookies", "signed in\n"),
            ("odd", "kept.bin", "?\n"),
        ] {
            std::fs::create_dir_all(folder.join(part)).unwrap();
            std::fs::write(folder.join(part).join(file), text).unwrap();
        }
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("theirs.txt"), "not the agent's\n").unwrap();
        std::fs::write(outside.join("big.bin"), vec![7u8; 1 << 20]).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("a-link")).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("xdg-state/olo/screens/linked")).unwrap();
        let temp = eng.temp.agent_folder(&id).unwrap();
        std::fs::write(temp.join("scratch"), "x\n").unwrap();
        job(&eng, "j-own", "w", "succeeded", &folder.join("jobs/j-own.log"));
        job(&eng, "j-old", "w", "failed", &eng.state_dir.join("jobs/j-old.log"));
        job(&eng, "j-lead", "lead", "succeeded", &eng.state_dir.join("jobs/j-lead.log"));

        assert_eq!(list(&eng, &agent_caller(&eng, "website", "w")).map(|_| ()), Err("only the project’s lead may prune an agent".into()), "an agent below the lead was told");
        let said = list(&eng, &agent_caller(&eng, "website", "lead")).expect("its lead may prune it, and is told");
        assert_eq!(said, list(&eng, &CallerContext::operator()).unwrap());
        assert_eq!(said.refused, None);
        let whats: Vec<(&str, bool)> = said.goes.iter().map(|p| (p.what.as_str(), p.within)).collect();
        assert_eq!(
            whats,
            [
                ("its record: its settings, the messages waiting for it, and what was shared with it", false),
                ("2 ended jobs it asked for: their records and their logs", false),
                ("its folder of the daemon’s", false),
                ("`a-link`", true),
                ("the files put for it to read (files)", true),
                ("its jobs’ logs (jobs)", true),
                ("`odd`", true),
                ("its rules, as its harness is given them (rules)", true),
                ("the ~/.ssh of its own an older build gave it, with 1 private key (ssh)", true),
                ("its screens’ state: their browsers’ profiles, sign-ins among them (xdg-state)", true),
                ("its temporary folder", false),
            ]
        );
        let at = |what: &str| said.goes.iter().find(|p| p.what.starts_with(what)).unwrap();
        assert_eq!(at("its folder").path.as_deref(), folder.to_str());
        assert_eq!(at("its temporary").path.as_deref(), temp.to_str());
        assert!(at("its folder").bytes.is_some_and(|b| b > 0) && at("its temporary").bytes.is_some_and(|b| b > 0));
        assert!(at("`a-link`").bytes.is_some_and(|b| b < 64 << 10), "the folder a link names was counted as the agent's: {:?}", at("`a-link`").bytes);
        assert_eq!(said.stays[0], "its working folder, ~/work, and all in it");
        // (What its harness keeps stays, said; a command has none, and nothing is said of one.)
        let harness = "what Claude Code keeps of its own in the account’s home (its conversations among it)";
        assert_eq!(said.stays.last().map(String::as_str), Some(harness), "{:?}", said.stays);
        let mut command = AgentManifest::minimal("website", "c", CliKind::Command, outside.to_str().unwrap());
        command.parent_handle = Some("lead".into());
        assert!(ask(&eng, &CallerContext::operator(), Request::AgentUpsert { manifest: command, start_now: false }).ok);
        let commands = ask(&eng, &CallerContext::operator(), Request::AgentPruneWhat { tree_id: "website".into(), handle: "c".into() });
        let Some(ResponseData::PruneWhat(commands)) = commands.data else { panic!("no list for a command: {:?}", commands.error) };
        assert!(commands.stays[0].contains(outside.to_str().unwrap()), "{:?}", commands.stays);
        assert!(commands.stays.len() == 2 && !commands.stays.iter().any(|s| s.contains("keeps of its own")), "a command's harness is said to keep something: {:?}", commands.stays);

        // (The list names the agent it is of; a prune of another one, made since in its name,
        // is refused, nothing removed nor recorded: the agent of the name whole.)
        assert_eq!(said.agent_id.as_deref(), Some(id.as_str()));
        let another = ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: Some("id-of-one-gone".into()) });
        assert_eq!((another.ok, another.error_code.as_deref()), (false, Some("another_agent")), "{:?}", another.error);
        assert!(eng.db.get_agent("website", "w").is_ok_and(|w| w.agent_id == id) && folder.join("a-link").exists() && temp.join("scratch").exists() && eng.db.jobs_of("website", "w").unwrap().len() == 2, "a prune of another removed something of this one");
        assert!(eng.db.audit_details("agent_prune").is_empty(), "a refused prune was recorded");

        // (Pruned as listed: every app is told, as of its `AgentUpdated`.)
        let pushes = eng.subscribe_push();
        assert!(ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: said.agent_id.clone() }).ok);
        let told: Vec<(String, String, String)> = pushes.try_iter().filter_map(|p| match p {
            ServerPush::AgentRemoved { tree_id, agent_id, handle } => Some((tree_id, agent_id, handle)),
            _ => None,
        }).collect();
        assert_eq!(told, [("website".to_owned(), id.clone(), "w".to_owned())], "its removal wasn't told once");
        assert!(std::fs::symlink_metadata(&folder).is_err(), "its folder of the daemon's was kept");
        assert!(std::fs::symlink_metadata(&temp).is_err(), "its temporary folder was kept");
        assert!(eng.db.jobs_of("website", "w").unwrap().is_empty(), "its ended jobs' records were kept");
        assert!(!eng.state_dir.join("jobs/j-old.log").exists(), "a log of its an older build kept was left");
        assert_eq!(std::fs::read_to_string(outside.join("theirs.txt")).unwrap(), "not the agent's\n", "what a link in its folder named was removed");
        assert_eq!(std::fs::read_to_string(work.join("main.rs")).unwrap(), "fn main() {}\n", "its working folder was touched");
        assert_eq!(eng.db.jobs_of("website", "lead").unwrap().len(), 1, "another agent's job went with it");
        assert!(eng.state_dir.join("jobs/j-lead.log").exists());
        assert!(eng.db.get_agent("website", "w").is_err());
        // (Pruned again, as a second person's Remove Agent… pressed at once would: none, said as
        // the list says it, and nothing recorded.)
        let again = ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: None });
        assert_eq!((again.error_code.as_deref(), again.error.as_deref()), (Some("no_agent"), Some("there is no agent `w` in `website`")));
        assert_eq!(eng.db.audit_details("agent_prune").len(), 1, "a prune of no agent was recorded");
    }

    /// A prune is refused, in words naming each, while a job the agent asked for runs or waits
    /// its turn, and nothing is removed; the list says so first. Once they've ended, it goes.
    /// An ended job's log goes as a file, and only where it is one directly in the daemon's
    /// own jobs folder (or in the agent's folder, with it). A record naming a folder beneath
    /// the daemon's state, a path out of it by `..`, or a link in that jobs folder has what it
    /// names left, each said (`pruned_leaving`), the record gone. (Before: whatever a record
    /// named beneath the state was removed as a tree.)
    #[test]
    fn a_jobs_log_goes_only_as_a_file_of_its_own() {
        let (eng, dir) = test_engine();
        two(&eng, &dir);
        let old = eng.state_dir.join(OLD_JOB_LOGS);
        job(&eng, "j-old", "w", "succeeded", &old.join("j-old.log"));
        let kept = eng.state_dir.join("kept");
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("precious"), "keep\n").unwrap();
        record(&eng, "j-folder", "w", "succeeded", &kept);
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, "theirs\n").unwrap();
        let out = old.join("..").join("..").join("outside.txt");
        record(&eng, "j-out", "w", "failed", &out);
        let linked = dir.join("linked.txt");
        std::fs::write(&linked, "linked\n").unwrap();
        std::os::unix::fs::symlink(&linked, old.join("j-link.log")).unwrap();
        record(&eng, "j-link", "w", "cancelled", &old.join("j-link.log"));

        let pruned = ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: None });
        assert_eq!(pruned.error_code.as_deref(), Some("pruned_leaving"), "{:?}", pruned.error);
        let why = pruned.error.unwrap();
        for said in [kept.display().to_string(), out.display().to_string(), old.join("j-link.log").display().to_string()] {
            assert!(why.contains(&said), "{said} not said: {why}");
        }
        assert!(!old.join("j-old.log").exists(), "the old build's log is still there");
        assert_eq!(std::fs::read_to_string(kept.join("precious")).unwrap(), "keep\n");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "theirs\n");
        assert!(old.join("j-link.log").symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&linked).unwrap(), "linked\n");
        assert!(eng.db.jobs_of("website", "w").unwrap().is_empty(), "their records are gone");
        assert!(eng.db.get_agent("website", "w").is_err(), "its record is gone");
    }

    #[test]
    fn a_prune_waits_for_the_agents_jobs_to_end() {
        let (eng, dir) = test_engine();
        let id = two(&eng, &dir);
        let folder = eng.agent_dir(&id, files::AGENT_FILES).unwrap();
        std::fs::write(folder.join("notes.txt"), "read me\n").unwrap();
        let logs = eng.state_dir.join(AGENTS).join(&id).join("jobs");
        job(&eng, "j-run", "w", "running", &logs.join("j-run.log"));
        job(&eng, "j-wait", "w", "queued", &logs.join("j-wait.log"));
        let prune = || ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: None });
        let refused = prune();
        assert_eq!(refused.error_code.as_deref(), Some("jobs_not_ended"));
        let why = refused.error.unwrap();
        assert!(why.starts_with("2 of its jobs haven’t ended: ") && why.contains("j-run-name (j-run, running)") && why.contains("j-wait-name (j-wait, waiting its turn)"), "{why}");
        assert_eq!(list(&eng, &CallerContext::operator()).unwrap().refused, Some(why));
        assert!(folder.join("notes.txt").exists() && eng.db.get_agent("website", "w").is_ok(), "a refused prune removed something");
        job(&eng, "j-run", "w", "cancelled", &logs.join("j-run.log"));
        let one = prune().error.unwrap();
        assert_eq!(one, "one of its jobs hasn’t ended: j-wait-name (j-wait, waiting its turn): cancel it (oa job cancel j-wait) or wait for its end");
        job(&eng, "j-wait", "w", "succeeded", &logs.join("j-wait.log"));
        assert!(prune().ok);
        assert!(!folder.exists() && eng.db.jobs_of("website", "w").unwrap().is_empty());
    }

    /// A prune of an agent a start of which waits (for Codex's shared server) is refused,
    /// in words saying how, and changes nothing: the start goes on waiting, the agent
    /// "Starting", its record there. A Stop withdraws the start, and then the prune goes.
    /// (Before: the prune withdrew it, and was then refused for a job, the start gone with no
    /// word, or removed the agent from under a start just asked for.)
    #[test]
    fn an_agent_whose_start_waits_is_not_pruned() {
        let (eng, dir) = test_engine();
        two(&eng, &dir);
        // (What a start waiting out the shared server's hold leaves: its wait, and "Starting".)
        let key = ("website".to_owned(), "w".to_owned());
        let wait = olo_armada_proto::StartWait { at_ms: olo_armada_proto::now_ms() + 60_000, why: "Codex’s shared background server holds its conversation from its last run".into() };
        eng.start_waits.lock().unwrap().insert(key.clone(), super::super::StartWaiting { ticket: 1, wait: wait.clone(), was: AgentState::Stopped });
        eng.db.update_agent("website", "w", |a| a.state = AgentState::Starting).unwrap();
        let prune = || ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: None });

        let refused = prune();
        assert_eq!((refused.error_code.as_deref(), refused.error.as_deref()), (Some("still_running"), Some("`w` is starting: stop it first (oa stop website w)")));
        assert_eq!(list(&eng, &CallerContext::operator()).unwrap().refused.as_deref(), Some("`w` is starting: stop it first (oa stop website w)"));
        let w = eng.db.get_agent("website", "w").expect("its record went");
        assert_eq!((w.state.clone(), eng.view_of(&w).start_waits), (AgentState::Starting, Some(wait)), "the waiting start was touched");

        let stopped = ask(&eng, &CallerContext::operator(), Request::AgentStop { tree_id: "website".into(), handle: "w".into(), tree_subtree: false });
        assert!(stopped.ok, "{:?}", stopped.error);
        assert!(!eng.start_waits.lock().unwrap().contains_key(&key), "a Stop left the start waiting");
        let pruned = prune();
        assert!(pruned.ok, "{:?}", pruned.error);
        assert!(eng.db.get_agent("website", "w").is_err());
    }

    /// A prune holds its agent's run from its look to the removal, as a start, a stop and a
    /// restart do: asked while a stop of it holds the run, it waits, then removes it. (Before:
    /// it held nothing, and a start between its look and the removal ran on with no record.)
    #[test]
    fn a_prune_holds_its_agents_run_while_it_removes_it() {
        let (eng, dir) = test_engine();
        two(&eng, &dir);
        let stopping = eng.hold_run("website", "w", RunWork::Stop);
        let pruning = {
            let eng = eng.clone();
            std::thread::spawn(move || ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: None }))
        };
        const PRUNE_HANG_GUARD: Duration = Duration::from_secs(75);
        let key = ("website".to_owned(), "w".to_owned());
        super::super::tests::until("prune reaches the run queue or returns", PRUNE_HANG_GUARD.as_secs(), &|| {
            pruning.is_finished() || eng.runs_held.lock().unwrap().get(&key).is_some_and(|run| !run.waiting.is_empty())
        });
        assert!(!pruning.is_finished(), "prune returned while a stop of its agent held its run");
        assert!(eng.db.get_agent("website", "w").is_ok(), "pruned while a stop of it held its run");
        drop(stopping);
        let pruned = pruning.join().unwrap();
        assert!(pruned.ok, "{:?}", pruned.error);
        assert!(eng.db.get_agent("website", "w").is_err(), "its record is still there");
        super::super::tests::ended(eng);
    }

    /// A prune and a job asked for its agent at once are put in an order by the database: a
    /// job saved before the removal is read again under its lock and refuses it, nothing
    /// removed; one asked after finds no agent, and is neither saved nor run. (Before: the
    /// record went in one transaction and its ended jobs in a second, whose failure left its
    /// folders with nothing to prune them by; and a job asked as it went ran for an agent
    /// gone, its log in a folder made again.)
    #[test]
    fn a_prune_and_a_job_of_its_agent_are_put_in_an_order() {
        let (eng, dir) = test_engine();
        let id = two(&eng, &dir);
        let logs = eng.state_dir.join(AGENTS).join(&id).join("jobs");
        job(&eng, "j-old", "w", "succeeded", &logs.join("j-old.log"));
        // (Saved after the prune looked: what its transaction reads again.)
        record(&eng, "j-late", "w", "queued", &logs.join("j-late.log"));
        let Ok(Err(open)) = eng.db.prune_agent_and_ended_jobs("website", "w") else { panic!("pruned with a job of its waiting") };
        assert_eq!(open.iter().map(|j| j.job_id.as_str()).collect::<Vec<_>>(), ["j-late"]);
        assert!(eng.db.get_agent("website", "w").is_ok() && eng.db.jobs_of("website", "w").unwrap().len() == 2, "a refused prune removed something");

        record(&eng, "j-late", "w", "cancelled", &logs.join("j-late.log"));
        let pruned = ask(&eng, &CallerContext::operator(), Request::AgentPrune { tree_id: "website".into(), handle: "w".into(), agent_id: None });
        assert!(pruned.ok, "{:?}", pruned.error);
        assert!(eng.db.get_agent("website", "w").is_err() && eng.db.jobs_of("website", "w").unwrap().is_empty());
        // (Asked by a process of its run as it was pruned: its log's folder made first, as the
        // engine makes it.)
        let late = eng.jobs.submit(
            "website".into(),
            Some("w".into()),
            "late".into(),
            vec!["/usr/bin/true".into()],
            dir.to_string_lossy().into_owned(),
            None,
            None,
            None,
            false,
            Some(crate::jobs::AgentsJob { init: None, env: Default::default() }),
            Some(eng.agent_dir(&id, "jobs").unwrap()),
            true,
            None,
        );
        assert!(late.as_ref().is_err_and(|e| e.contains("`w` is gone")), "{late:?}");
        assert!(eng.db.jobs_of("website", "w").unwrap().is_empty(), "a job was saved for an agent gone");
    }
}
