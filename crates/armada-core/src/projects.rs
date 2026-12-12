//! Projects, as a person makes them (ARMADA-HOST-12; Ben, 2026-12-08: "require a project
//! being created/selected before i can start lead or open terminal so everything should be
//! in a project"). A project is a tree, by its person's name: made from a name and a folder
//! ([`Request::ProjectCreate`]), renamed or given another folder ([`Request::ProjectEdit`]),
//! and the one thing an agent or a terminal is started in: a person's agent or terminal for
//! a project that isn't there is refused ([`no_project`]), never made with it. One lead a
//! project ([`ArmadaEngine::refuse_second_lead`]): a second lead made in one with a lead is
//! refused, never one already there.
//!
//! The tree the app made for terminals opened with no project ([`OLD_TERMINALS`]) is settled
//! as the daemon starts and as its last terminal closes ([`ArmadaEngine::settle_old_terminals`]).

use olo_armada_proto::project::{OLD_TERMINALS, checked_name};
use olo_armada_proto::{AgentManifest, CallerContext, CliKind, ResponseData, ServerPush, TreeSummary};

use crate::db::{DbError, OldTerminals};
use crate::engine::ArmadaEngine;

type Refusal = (String, String);

fn dbe(e: DbError) -> Refusal {
    e.refusal()
}

/// The refusal of an agent or a terminal for project `tree_id`, which isn't there. (Said to
/// whoever asks: `oa`'s person, and an app from before projects, which opened terminals with
/// no project in a tree it made, and says "The terminal didn’t open: " before it.)
pub(crate) fn no_project(tree_id: &str) -> Refusal {
    no_project_for(tree_id, "every agent and terminal is in a project")
}

/// The refusal of what is a project's (`rule` says what: an agent, a job, a slot of its own)
/// for project `tree_id`, which isn't there, saying how to make one.
pub(crate) fn no_project_for(tree_id: &str, rule: &str) -> Refusal {
    (
        "no_project".into(),
        format!(
            "There’s no project `{tree_id}` on this host, and {rule}. Make one with Project ▸ New Project… in Olo Agent Armada (a computer with an older Olo makes projects once Olo is updated there), or with `oa project create NAME --folder DIR`; `oa project list` lists those there are."
        ),
    )
}

/// The refusal of a project's name that another project of the host has.
pub(crate) fn name_taken(other: &str) -> Refusal {
    ("name_taken".into(), format!("There’s already a project named “{other}” on this host. Choose another name."))
}

impl ArmadaEngine {
    /// [`Request::ProjectCreate`].
    pub(crate) fn project_create(&self, caller: &CallerContext, name: &str, root_cwd: &str, make_folder: bool) -> Result<ResponseData, Refusal> {
        self.only_a_person(caller)?;
        let by = self.acting(caller)?;
        let name = checked_name(name).map_err(|why| ("invalid_name".to_owned(), why))?;
        // (Its name refused before a folder is made for it.)
        if let Some(other) = self.db.tree_name_taken(&name, "").map_err(dbe)? {
            return Err(name_taken(&other));
        }
        let (folder, made) = self.project_folder(root_cwd, make_folder)?;
        let tree_id = self.db.create_project(&name, &folder).map_err(|e| match e {
            DbError::Exists(other) => name_taken(&other),
            e => dbe(e),
        })?;
        let _ = self.db.record_audit(caller.user.as_ref(), "project_create", &tree_id, serde_json::json!({ "name": name, "folder": folder, "folder_made": made }));
        let shown_folder = self.said_path(std::path::Path::new(&folder));
        self.person_acted_on_project(&tree_id, &by, &format!("made the project “{name}”, in {shown_folder}"), serde_json::json!({ "did": "made", "name": name, "folder": folder, "shown_folder": shown_folder, "folder_made": made }));
        Ok(ResponseData::Project { tree_id, trees: self.projects_changed() })
    }

    /// [`Request::ProjectEdit`].
    pub(crate) fn project_edit(&self, caller: &CallerContext, tree_id: &str, name: Option<&str>, root_cwd: Option<&str>, make_folder: bool) -> Result<ResponseData, Refusal> {
        if let Some(me) = self.resolve_caller_agent(caller)? {
            self.require_project_owner(&me, tree_id)?;
        }
        let by = self.acting(caller)?;
        if matches!(self.db.get_tree(tree_id), Err(DbError::NotFound(_))) {
            return Err(no_project(tree_id));
        }
        let name = name.map(checked_name).transpose().map_err(|why| ("invalid_name".to_owned(), why))?;
        if let Some(name) = name.as_deref()
            && let Some(other) = self.db.tree_name_taken(name, tree_id).map_err(dbe)?
        {
            return Err(name_taken(&other));
        }
        let folder = root_cwd.map(|f| self.project_folder(f, make_folder)).transpose()?;
        let folder_made = folder.as_ref().is_some_and(|(_, made)| *made);
        let (new_name, new_folder) = (name.clone(), folder.as_ref().map(|(f, _)| f.clone()));
        // (What it was, read under the lock it is changed under: what the person changed.)
        let mut was = None;
        let now = self
            .db
            .update_tree(tree_id, |tree| {
                was = Some((tree.name.clone(), tree.root_cwd.clone()));
                if let Some(name) = new_name {
                    tree.name = name;
                }
                if let Some(folder) = new_folder {
                    tree.root_cwd = folder;
                }
            })
            .map_err(|e| match e {
                DbError::Exists(other) => name_taken(&other),
                e => dbe(e),
            })?;
        let _ = self.db.record_audit(
            caller.user.as_ref(),
            "project_edit",
            tree_id,
            serde_json::json!({ "name": name, "folder": folder.as_ref().map(|(f, _)| f), "folder_made": folder_made }),
        );
        // (Each change it made an item of People: a name or a folder given again as it was is
        // none.)
        let (old_name, old_folder) = was.unwrap_or_default();
        if now.name != old_name {
            self.person_acted_on_project(tree_id, &by, &format!("renamed the project “{old_name}” to “{}”", now.name), serde_json::json!({ "did": "renamed", "from": old_name, "to": now.name }));
        }
        if now.root_cwd != old_folder {
            let shown_folder = self.said_path(std::path::Path::new(&now.root_cwd));
            let line = format!("changed the folder of the project “{}” to {shown_folder}", now.name);
            self.person_acted_on_project(tree_id, &by, &line, serde_json::json!({ "did": "folder", "name": now.name, "shown_folder": shown_folder, "from": old_folder, "to": now.root_cwd, "folder_made": folder_made }));
        }
        Ok(ResponseData::Project { tree_id: tree_id.to_owned(), trees: self.projects_changed() })
    }

    /// The host's projects as they are now, told every app of the people's: one was made,
    /// renamed, given another folder or a lead, or taken away.
    pub(crate) fn projects_changed(&self) -> Vec<TreeSummary> {
        let trees = self.db.list_trees().unwrap_or_default();
        self.broadcast(ServerPush::TreesUpdated(trees.clone()));
        trees
    }

    /// Asked by a person, never an agent (as `access` already holds: said again where a
    /// folder may be made).
    fn only_a_person(&self, caller: &CallerContext) -> Result<(), Refusal> {
        match self.resolve_caller_agent(caller)? {
            Some(agent) => Err(("forbidden".into(), format!("`{}` is an agent, and only a person can create a project. Ask a person", agent.manifest.handle))),
            None => Ok(()),
        }
    }

    /// A project's folder, `asked` (from `/`, or `~` for the account's home), as it is kept:
    /// whole, its links followed. Made with the folders above it where `make` and it isn't
    /// there; else one that isn't there is refused (`folder_missing`), saying where, so the
    /// app can ask the person whether to make it. Whether it was made.
    pub(crate) fn project_folder(&self, asked: &str, make: bool) -> Result<(String, bool), Refusal> {
        let asked = asked.trim();
        let path = match asked {
            "" => return Err(("invalid_folder".into(), "A project needs a folder on the host.".into())),
            "~" => self.home_dir.clone(),
            _ if asked.starts_with("~/") => self.home_dir.join(&asked[2..]),
            _ if asked.starts_with('/') => std::path::PathBuf::from(asked),
            _ => return Err(("invalid_folder".into(), format!("Give the folder from / (or ~ for the home folder): “{asked}” is neither."))),
        };
        let said = self.said_path(&path);
        let made = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => false,
            Ok(_) => return Err(("not_a_folder".into(), format!("{said} is a file, not a folder."))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !make {
                    return Err(("folder_missing".into(), format!("There’s no folder {said} on this host.")));
                }
                std::fs::create_dir_all(&path).map_err(|e| ("folder_unmade".to_owned(), format!("{said} couldn’t be made: {e}")))?;
                true
            }
            Err(e) => return Err(("folder_unreadable".into(), format!("{said} can’t be read: {e}"))),
        };
        let whole = std::fs::canonicalize(&path).map_err(|e| ("folder_unreadable".to_owned(), format!("{said} can’t be read: {e}")))?;
        Ok((whole.to_string_lossy().into_owned(), made))
    }

    /// `path` as a person reads it: `~/…` within the account's home.
    pub(crate) fn said_path(&self, path: &std::path::Path) -> String {
        match path.strip_prefix(&self.home_dir) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }

    /// The lead of project `tree_id` other than `handle`, where it has one: the agent the
    /// project names, where it can lead, as `tree_owner` says who leads (a fork made the lead
    /// too: it has a parent); else an agent there with no parent, of a harness, not a fork,
    /// a lead by its role. (A command is no lead: `tree_owner` takes none for one.)
    fn lead_of(&self, tree_id: &str, handle: &str) -> Option<crate::db::StoredAgent> {
        let tree = self.db.get_tree(tree_id).ok()?;
        let agents = self.db.list_stored_agents(Some(tree_id)).ok()?;
        if let Some(named) = crate::engine::access::named_lead(&tree, &agents).filter(|a| a.manifest.handle != handle) {
            return Some(named.clone());
        }
        agents.into_iter().find(|a| {
            a.manifest.handle != handle
                && a.manifest.parent_handle.is_none()
                && a.manifest.cli != CliKind::Command
                && !a.lineage.is_fork
                && a.manifest.role.as_deref() == Some("lead")
        })
    }

    /// One lead a project: `manifest`, a lead (no parent, its role `lead`) not yet in its
    /// project, is refused where the project has one. One already there never is (a host
    /// with two leads in a project from before keeps both: each starts, and its settings
    /// change, as before).
    pub(crate) fn refuse_second_lead(&self, manifest: &AgentManifest) -> Result<(), Refusal> {
        if manifest.parent_handle.is_some() || manifest.role.as_deref() != Some("lead") || self.db.get_agent(&manifest.tree_id, &manifest.handle).is_ok() {
            return Ok(());
        }
        let Some(lead) = self.lead_of(&manifest.tree_id, &manifest.handle) else { return Ok(()) };
        let project = self.db.get_tree(&manifest.tree_id).map(|t| t.name).unwrap_or_else(|_| manifest.tree_id.clone());
        let (tree, handle) = (&manifest.tree_id, &lead.manifest.handle);
        let stopped = if lead.state.is_live() { "" } else { " (not running: start it to go on)" };
        Err((
            "one_lead".into(),
            format!(
                "“{project}” already has a lead, `{handle}`{stopped}: a project has one. For a second lead, make another project. To put a new lead in its place, stop `{handle}` and remove it first (`oa stop {tree} {handle}`, then `oa prune {tree} {handle}`)."
            ),
        ))
    }

    /// The project's owner named where it names none that is there: `manifest`, a lead just
    /// made (no parent, its role `lead`). (Made empty by a person, a project named no lead;
    /// found by being the one parentless agent, the lead lost its rights as a second came.)
    pub(crate) fn name_first_lead(&self, manifest: &AgentManifest) {
        if manifest.parent_handle.is_some() || manifest.role.as_deref() != Some("lead") {
            return;
        }
        let Ok(tree) = self.db.get_tree(&manifest.tree_id) else { return };
        let Ok(agents) = self.db.list_stored_agents(Some(&manifest.tree_id)) else { return };
        if crate::engine::access::named_lead(&tree, &agents).is_some() {
            return;
        }
        let handle = manifest.handle.clone();
        if self.db.update_tree(&manifest.tree_id, |t| t.owner_role_handle = Some(handle)).is_ok() {
            self.projects_changed();
        }
    }

    /// The tree the app made for terminals opened with no project, settled
    /// ([`crate::db::Db::settle_old_terminals`]): gone where it holds nothing, "Terminals"
    /// where it holds terminals. As the daemon starts (`at_start`), and as its last terminal
    /// closes.
    pub(crate) fn settle_old_terminals(&self, at_start: bool) {
        use crate::vault_backend::Backend;
        use crate::vault_wire::{Call, Reply};
        let backend = self.vault.backend.read().unwrap();
        let has_service_vault = match &*backend {
            Backend::Legacy(_) => false,
            _ => !matches!(backend.call(Call::List { tree: OLD_TERMINALS.into(), agent: false }), Ok(Reply::List(items)) if items.is_empty()),
        };
        match self.db.settle_old_terminals(has_service_vault) {
            Ok(OldTerminals::None) => {}
            Ok(OldTerminals::Named) => {
                tracing::info!("the tree of terminals opened with no project holds terminals: it is the project “Terminals” now");
                let _ = self.db.record_audit(None, "project_named", OLD_TERMINALS, serde_json::json!({ "name": olo_armada_proto::project::OLD_TERMINALS_NAME, "why": "the app's tree of terminals opened with no project, holding terminals" }));
                if !at_start {
                    self.projects_changed();
                }
            }
            Ok(OldTerminals::Gone { cursors, events_left, notices_left }) => {
                tracing::info!(cursors, events_left, notices_left, "the empty tree of terminals opened with no project is gone (its events stay for retention)");
                let _ = self.db.record_audit(
                    None,
                    "project_swept",
                    OLD_TERMINALS,
                    serde_json::json!({
                        "why": "the app's tree of terminals opened with no project, holding nothing",
                        "went": { "tree_record": 1, "cursors": cursors },
                        "left_for_retention": { "events": events_left, "notifications": notices_left },
                    }),
                );
                if !at_start {
                    self.projects_changed();
                }
            }
            Err(e) => tracing::warn!(error = %e, "the tree of terminals opened with no project couldn’t be settled"),
        }
    }
}
