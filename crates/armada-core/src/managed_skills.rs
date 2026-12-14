//! Imported folders belong to this registry only while their contents
//! still match the last install. The built-in installer keeps its own rules.
use super::{ArmadaEngine, CallerContext, CliKind, Path, Reply, ResponseData, Result, db, error, new_id, project, valid_name};
use olo_armada_proto::integrations::{AgentSkill, CopyAt, Installed, Origin, Reload, Scope, Skill, Skills};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io, os::unix::fs::PermissionsExt, path::PathBuf};

const BOTH: [CliKind; 2] = [CliKind::Claude, CliKind::Codex];
const SHARED: [CliKind; 3] = [CliKind::Codex, CliKind::Antigravity, CliKind::Pi];
const LIMIT: usize = 4 * 1024 * 1024;
type Files = BTreeMap<String, (Vec<u8>, bool)>;

fn unreadable() -> super::Error {
    error("Choose a readable skill folder with SKILL.md and ordinary files, without links.")
}
fn conflict() -> super::Error {
    error("A local copy differs. Review it before changing this skill.")
}

fn read(root: &Path) -> Result<Files> {
    fn walk(root: &Path, sub: &Path, files: &mut Files, left: &mut usize) -> Result<()> {
        let here = root.join(sub);
        if sub.components().count() > 12 || !fs::symlink_metadata(&here).is_ok_and(|m| m.is_dir()) {
            return Err(unreadable());
        }
        for item in fs::read_dir(here).map_err(|_| unreadable())? {
            let item = item.map_err(|_| unreadable())?;
            let path = sub.join(item.file_name());
            if item.file_name() == ".git" || files.len() >= 256 {
                return Err(unreadable());
            }
            let ty = item.file_type().map_err(|_| unreadable())?;
            if ty.is_dir() {
                walk(root, &path, files, left)?;
            } else if ty.is_file() {
                let bytes = crate::agy_auth::read_regular_bounded(&item.path(), *left as u64).ok_or_else(unreadable)?;
                *left = left.checked_sub(bytes.len()).ok_or_else(unreadable)?;
                let executable = item.metadata().map_err(|_| unreadable())?.permissions().mode() & 0o111 != 0;
                files.insert(path.to_str().ok_or_else(unreadable)?.to_owned(), (bytes, executable));
            } else {
                return Err(unreadable());
            }
        }
        Ok(())
    }
    let mut files = Files::new();
    let mut left = LIMIT;
    walk(root, Path::new(""), &mut files, &mut left)?;
    let text = contents(&files)?;
    if text.trim().is_empty() {
        return Err(unreadable());
    }
    Ok(files)
}

fn contents(files: &Files) -> Result<&str> {
    std::str::from_utf8(&files.get("SKILL.md").ok_or_else(unreadable)?.0).map_err(|_| unreadable())
}

fn digest(files: &Files) -> String {
    let mut h = Sha256::new();
    for (path, (bytes, executable)) in files {
        h.update((path.len() as u64).to_be_bytes());
        h.update(path.as_bytes());
        h.update([*executable as u8]);
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    }
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in h.finalize() {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

fn folder(root: &Path, cli: CliKind) -> PathBuf {
    crate::skills::folder(cli, root, None).expect("a skill reader")
}

fn destinations(roots: &[PathBuf], harnesses: &[CliKind]) -> Result<Vec<CopyAt>> {
    if harnesses.is_empty() || harnesses.contains(&CliKind::Command) {
        return Err(error("Choose programs that read skills."));
    }
    let mut copies = Vec::new();
    for root in roots {
        for cli in BOTH {
            let readers = if cli == CliKind::Claude { vec![cli] } else { SHARED.to_vec() };
            if readers.iter().any(|c| harnesses.contains(c)) {
                let path = folder(root, cli);
                copies.push(CopyAt { folder: path.to_str().ok_or_else(unreadable)?.into(), harnesses: readers, conflict: false });
            }
        }
    }
    Ok(copies)
}

fn check_folder(path: &Path) -> Result<()> {
    for parent in path.ancestors().take(2) {
        match fs::symlink_metadata(parent) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Ok(m) if m.is_dir() => {}
            _ => return Err(conflict()),
        }
    }
    Ok(())
}

fn check_copy(copy: &CopyAt, name: &str, expected: Option<&str>) -> Result<()> {
    let folder = Path::new(&copy.folder);
    check_folder(folder)?;
    let dest = folder.join(name);
    match fs::symlink_metadata(&dest) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && expected.is_none() => Ok(()),
        Ok(m) if m.is_dir() && expected.is_some_and(|rev| read(&dest).is_ok_and(|files| digest(&files) == rev)) => Ok(()),
        _ => Err(conflict()),
    }
}

// The checkout can disappear between import and update. A missing
// skill inside an existing checkout still counts as a local edit.
fn checkout_remains(copy: &CopyAt) -> bool {
    let checkout = Path::new(&copy.folder).ancestors().nth(2);
    !checkout.is_some_and(|p| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound))
}

// Stage every file first. Keep the old directories until the database
// succeeds, so a full disk on a second checkout leaves the first intact.
struct Swap {
    dest: PathBuf,
    scratch: PathBuf,
    old: bool,
    placed: bool,
    saved: bool,
}

impl Drop for Swap {
    fn drop(&mut self) {
        if !self.saved {
            if self.placed && fs::rename(&self.dest, self.scratch.join("new")).is_err() {
                return;
            }
            if self.old && fs::rename(self.scratch.join("old"), &self.dest).is_err() {
                return;
            }
        }
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

fn stage(dest: PathBuf, files: Option<&Files>) -> io::Result<Swap> {
    let parent = dest.parent().unwrap();
    fs::create_dir_all(parent)?;
    let scratch = parent.join(format!(".armada-{}", new_id()));
    fs::create_dir(&scratch)?;
    let swap = Swap { dest, scratch, old: false, placed: false, saved: false };
    if let Some(files) = files {
        for (name, (bytes, exec)) in files {
            let path = swap.scratch.join("new").join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, bytes)?;
            if *exec {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
        }
    }
    Ok(swap)
}

impl ArmadaEngine {
    fn skill_roots(&self, tree: &str, scope: Scope) -> Result<Vec<PathBuf>> {
        if scope == Scope::Host {
            return Ok(vec![self.home_dir.clone()]);
        }
        let t = self.db.get_tree(tree).map_err(db)?;
        let mut roots = Vec::new();
        let declared = fs::canonicalize(&t.root_cwd).ok();
        let mut others = self.db.list_trees().map_err(db)?.into_iter().filter(|t| t.tree_id != tree).filter_map(|t| fs::canonicalize(t.root_cwd).ok()).collect::<Vec<_>>();
        // Two projects can declare the very same parent. Exclude that
        // folder itself and still compare the agents' actual checkouts.
        let shared = declared.filter(|root| others.contains(root));
        others.retain(|p| Some(p) != shared.as_ref());
        for a in self.db.list_stored_agents(None).map_err(db)? {
            if a.manifest.tree_id != tree
                && let Ok(dir) = fs::canonicalize(a.manifest.cwd)
            {
                others.push(dir);
            }
        }
        // A project can name a parent of several checkouts. Stopped agents
        // can still name worktrees that no longer exist.
        for path in std::iter::once(t.root_cwd).chain(t.agents.into_iter().filter(|a| a.cli != CliKind::Command).map(|a| a.cwd)) {
            let root = match fs::canonicalize(path) {
                Ok(root) => root,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(unreadable()),
            };
            if !root.is_dir()
                || root.parent().is_none()
                || root == self.home_dir
                || root.starts_with(&self.state_dir)
                || shared.as_ref().is_some_and(|p| p.starts_with(&root))
                || others.iter().any(|o| root.starts_with(o) || o.starts_with(&root))
            {
                continue;
            }
            if !roots.contains(&root) {
                roots.push(root)
            }
        }
        if roots.is_empty() {
            return Err(error("Choose a checkout used only by this project."));
        }
        Ok(roots)
    }

    fn installed(&self, tree: &str, scope: Scope, roots: &[PathBuf]) -> Result<Vec<Installed>> {
        let mut rows: Vec<Installed> = self.db.integrations(project(tree, scope), "skill").map_err(db)?;
        for row in &mut rows {
            row.copies.retain(checkout_remains);
            for c in &mut row.copies {
                c.conflict = !roots.iter().any(|r| BOTH.iter().any(|&cli| folder(r, cli) == Path::new(&c.folder))) || check_copy(c, &row.name, Some(&row.revision)).is_err();
            }
        }
        for copy in destinations(roots, &BOTH)? {
            let base = Path::new(&copy.folder);
            if check_folder(base).is_err() {
                continue;
            }
            let Ok(items) = fs::read_dir(base) else { continue };
            for item in items.flatten() {
                let Some(name) = item.file_name().to_str().map(str::to_owned) else { continue };
                if !valid_name(&name) || rows.iter().any(|r| r.name == name && r.copies.iter().any(|c| c.folder == copy.folder)) {
                    continue;
                }
                let Ok(files) = read(&item.path()) else { continue };
                let revision = digest(&files);
                if let Some(row) = rows.iter_mut().find(|r| r.name == name && r.revision == revision && !matches!(r.origin, Origin::Imported { .. })) {
                    row.copies.push(copy.clone());
                    continue;
                }
                let builtin = crate::skills::carried(true).iter().any(|s| s.name == name && contents(&files).ok() == Some(s.text));
                rows.push(Installed {
                    id: format!("local-{name}-{revision}"),
                    name,
                    scope,
                    revision,
                    origin: if builtin { Origin::BuiltIn } else { Origin::Local },
                    files: files.into_keys().collect(),
                    copies: vec![copy.clone()],
                });
            }
        }
        Ok(rows)
    }

    pub(in crate::engine) fn skill(&self, caller: &CallerContext, tree: &str, scope: Scope, change: Skill) -> Reply {
        if scope == Scope::Project && tree.trim().is_empty() {
            return Err(error("Give the project name."));
        }
        let _guard = self.integrations.files.lock().unwrap();
        let roots = self.skill_roots(tree, scope)?;
        let owner = project(tree, scope);
        let view = |skills, agents, preview| Ok(ResponseData::ManagedSkills(Skills { skills, agents, preview }));
        let name = match &change {
            Skill::List => return view(self.installed(tree, scope, &roots)?, vec![], None),
            Skill::Show { name } | Skill::Reload { name } | Skill::Update { name, .. } | Skill::Import { name, .. } | Skill::Remove { name } => name.clone(),
        };
        if !valid_name(&name) {
            return Err(error("Choose a short skill name without path separators."));
        }
        if matches!(change, Skill::Show { .. } | Skill::Reload { .. }) {
            let rows: Vec<_> = self.installed(tree, scope, &roots)?.into_iter().filter(|s| s.name == name).collect();
            let row = rows.first().ok_or_else(unreadable)?;
            let preview = if matches!(change, Skill::Show { .. }) {
                row.copies
                    .iter()
                    .find(|c| !c.conflict)
                    .map(|c| {
                        let files = read(&Path::new(&c.folder).join(&name))?;
                        contents(&files).map(str::to_owned)
                    })
                    .transpose()?
            } else {
                None
            };
            let mut agents = Vec::new();
            for a in self.db.list_stored_agents((scope == Scope::Project).then_some(tree)).map_err(db)? {
                let m = a.manifest;
                if m.cli == CliKind::Command {
                    continue;
                }
                let base = if scope == Scope::Project { Path::new(&m.cwd) } else { &self.home_dir };
                let found = rows.iter().find_map(|r| r.copies.iter().find(|c| crate::same_place(Path::new(&c.folder), &folder(base, m.cli))).map(|c| (r, c)));
                let (revision, applies) = match found {
                    Some((r, c)) => (r.revision.clone(), if c.conflict { Reload::Conflict } else { Reload::NextStart }),
                    None => (String::new(), Reload::Missing),
                };
                agents.push(AgentSkill { tree_id: m.tree_id, handle: m.handle, harness: m.cli, revision, applies });
            }
            return view(rows, agents, preview);
        }
        let previous = self.db.integrations::<Installed>(owner, "skill").map_err(db)?.into_iter().find(|s| s.name == name);
        let (mut row, preview, remove) = match change {
            Skill::Import { source, harnesses, preview, .. } if previous.is_none() => {
                if crate::skills::carried(true).iter().any(|s| s.name == name) {
                    return Err(conflict());
                }
                let base = if scope == Scope::Project { PathBuf::from(self.db.get_tree(tree).map_err(db)?.root_cwd) } else { self.home_dir.clone() };
                let source = base.join(source).canonicalize().map_err(|_| unreadable())?;
                if self.resolve_caller_agent(caller)?.is_some() && !roots.iter().any(|r| source.starts_with(r)) {
                    return Err(error("Choose a source inside this project."));
                }
                let copies = destinations(&roots, &harnesses)?;
                (
                    Installed {
                        id: new_id(),
                        name: name.clone(),
                        scope,
                        origin: Origin::Imported { source: source.to_str().ok_or_else(unreadable)?.into() },
                        revision: String::new(),
                        copies,
                        files: vec![],
                    },
                    preview,
                    false,
                )
            }
            Skill::Import { .. } => return Err(conflict()),
            Skill::Remove { .. } | Skill::Update { .. } => {
                let old = previous.clone().ok_or_else(|| error("Only imported skills can be changed here."))?;
                (old, matches!(change, Skill::Update { preview: true, .. }), matches!(change, Skill::Remove { .. }))
            }
            _ => unreachable!(),
        };
        let Origin::Imported { source } = &row.origin else { return Err(conflict()) };
        let files = if remove {
            None
        } else {
            let from = Path::new(source);
            if from.canonicalize().as_deref().ok() != Some(from) || (self.resolve_caller_agent(caller)?.is_some() && !roots.iter().any(|r| from.starts_with(r))) {
                return Err(unreadable());
            }
            let files = read(from)?;
            row.revision = digest(&files);
            row.files = files.keys().cloned().collect();
            Some(files)
        };
        let expected = previous.as_ref().map(|r| r.revision.as_str());
        if previous.is_some() {
            row.copies.retain(checkout_remains);
            if row.copies.is_empty() {
                return Err(conflict());
            }
        }
        for c in &mut row.copies {
            c.conflict = !roots.iter().any(|r| BOTH.iter().any(|&cli| folder(r, cli) == Path::new(&c.folder))) || check_copy(c, &name, expected).is_err();
        }
        if preview {
            return view(vec![row], vec![], files.as_ref().map(contents).transpose()?.map(str::to_owned));
        }
        if row.copies.iter().any(|c| c.conflict) {
            return Err(conflict());
        }
        let mut swaps = row.copies.iter().map(|c| stage(Path::new(&c.folder).join(&name), files.as_ref())).collect::<io::Result<Vec<_>>>().map_err(|_| conflict())?;
        for swap in &mut swaps {
            if let Some(rev) = expected {
                let old = swap.scratch.join("old");
                fs::rename(&swap.dest, &old).map_err(|_| conflict())?;
                swap.old = true;
                if digest(&read(&old)?) != rev {
                    return Err(conflict());
                }
            }
            if !remove {
                fs::rename(swap.scratch.join("new"), &swap.dest).map_err(|_| conflict())?;
                swap.placed = true;
            }
        }
        self.db.save_integration(owner, "skill", &name, (!remove).then_some(&row)).map_err(db)?;
        for swap in &mut swaps {
            swap.saved = true;
        }
        let _ = self.db.record_audit(caller.user.as_ref(), "skill", &row.id, serde_json::json!({"tree":tree,"removed":remove}));
        if remove { Ok(ResponseData::Ok) } else { view(vec![row], vec![], None) }
    }
}
