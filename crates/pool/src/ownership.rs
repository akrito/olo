//! A pool process serves one local store. The host, desktop app and
//! separate sign-in launcher read its ownership before starting work.
//! In-memory pools have no local store.
use crate::{clients, model::Provider, store};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
};

#[path = "native.rs"]
pub(crate) mod native;
#[path = "managed.rs"]
pub(crate) mod managed;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    TokenPool,
    AccountPool,
    Direct,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    id: String,
    phase: Phase,
    target: Mode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Draining,
    Detached,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Program {
    mode: Mode,
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<managed::Publication>,
    parked: Vec<String>,
}

impl Program {
    fn switching(&self) -> bool {
        self.selection.as_ref().is_some_and(|state| !state.ready())
    }

    fn initial(p: Provider) -> Self {
        Self { mode: if p.is_served() { Mode::TokenPool } else { Mode::Direct }, generation: 0, pending: None, selection: None, parked: Vec::new() }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    programs: BTreeMap<Provider, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    Missing,
    Unreadable,
    Unfinished,
    Managed,
    #[serde(other)]
    Unknown,
}

impl Hold {
    pub fn message(self, programs: &str) -> String {
        match self {
            Self::Missing => format!(/* words */ "{programs} cannot start because pool.accounts is missing. Restore the file from backup."),
            Self::Unreadable => format!(/* words */ "{programs} cannot start because the pool cannot read the ownership record. Restore the record and its key from backup."),
            Self::Unknown => format!(/* words */ "{programs} cannot start because this pool does not recognize the ownership record. Install the matching Olo version."),
            Self::Unfinished => format!(/* words */ "{programs} cannot start because an account change is unfinished. Resume the change in Providers."),
            Self::Managed => format!(/* words */ "Account Pool manages {programs}. Use Providers to manage sign-ins."),
        }
    }
}

struct Entry {
    program: Result<Program, Hold>,
    active: usize,
}

struct Local {
    entries: Mutex<BTreeMap<Provider, Entry>>,
    idle: tokio::sync::Notify,
}

static LOCAL: OnceLock<Local> = OnceLock::new();

fn load() -> Result<Document, Hold> {
    let required = clients::accounts_required().map_err(|_| Hold::Unreadable)?;
    let Some(bytes) = store::ownership()? else {
        return if required { Err(Hold::Missing) } else { Ok(Document::default()) };
    };
    let document: Document = serde_json::from_slice(&bytes).map_err(|_| Hold::Unknown)?;
    if document.programs.is_empty() && required {
        return Err(Hold::Missing);
    }
    Ok(document)
}

impl Drop for Document {
    fn drop(&mut self) {
        for value in self.programs.values_mut() {
            native::wipe(value);
        }
    }
}

impl Document {
    fn program(&self, p: Provider) -> Result<Program, Hold> {
        self.program_accounts(p).map(|(row, _)| row)
    }

    fn program_accounts(&self, p: Provider) -> Result<(Program, Option<native::Accounts>), Hold> {
        let Some(value) = self.programs.get(&p) else { return Ok((Program::initial(p), None)) };
        // Never keep native sign-ins in LOCAL. Older builds reject the
        // extra field and hold only this program.
        let mut fields = value.clone();
        let native = fields.as_object_mut().and_then(|m| m.remove("native"));
        let accounts = native.map(|records| native::Accounts::decode(p, records)).transpose().map_err(|_| Hold::Unknown)?;
        let row: Program = serde_json::from_value(fields).map_err(|_| Hold::Unknown)?;
        let supported = |mode| mode == Mode::AccountPool || mode == Program::initial(p).mode;
        if row.generation == 0 || !supported(row.mode) || row.pending.as_ref().is_some_and(|c| c.id.is_empty() || c.target == row.mode || !supported(c.target)) {
            return Err(Hold::Unknown);
        }
        if let Some(selection) = &row.selection
            && (row.pending.is_some() || row.mode != Mode::AccountPool || !selection.valid(p, row.generation, accounts.as_ref().ok_or(Hold::Unknown)?))
        {
            return Err(Hold::Unknown);
        }
        Ok((row, accounts))
    }
}

/// Called before the process opens a listener or launches a client.
/// Reading the store can wait for the login keyring.
pub fn start() {
    LOCAL.get_or_init(|| {
        let doc = load();
        let entries = Provider::ALL
            .into_iter()
            .map(|p| {
                let program = doc.as_ref().map_err(|e| *e).and_then(|d| d.program(p));
                (p, Entry { program, active: 0 })
            })
            .collect();
        Local { entries: Mutex::new(entries), idle: tokio::sync::Notify::new() }
    });
}

fn decision(entry: &Entry) -> Result<(), Hold> {
    let row = entry.program.as_ref().map_err(|e| *e)?;
    if row.pending.is_some() {
        return Err(Hold::Unfinished);
    }
    if row.mode == Mode::AccountPool {
        return Err(Hold::Managed);
    }
    Ok(())
}

/// Only the affected programs and the reason travel over the socket.
/// Neither account IDs nor the IDs of parked rows belong here.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub revision: u32,
    pub held: BTreeMap<Provider, Hold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub const REVISION: u32 = 1;

impl Status {
    pub fn check(&self, p: Provider) -> Result<(), String> {
        if self.revision != REVISION {
            return Err(Hold::Unknown.message(p.client()));
        }
        match self.held.get(&p) {
            Some(why) => Err(why.message(p.client())),
            None => Ok(()),
        }
    }
}

fn holds() -> Vec<(Provider, Hold)> {
    let Some(local) = LOCAL.get() else { return vec![] };
    let entries = local.entries.lock().unwrap();
    entries.iter().filter_map(|(&p, e)| decision(e).err().map(|why| (p, why))).collect()
}

pub fn status() -> Option<Status> {
    let holds = holds();
    if holds.is_empty() {
        return None;
    }
    let messages: Vec<_> = [Hold::Missing, Hold::Unreadable, Hold::Unknown, Hold::Unfinished]
        .into_iter()
        .filter_map(|why| {
            let programs: Vec<_> = holds.iter().filter(|(_, h)| *h == why).map(|(p, _)| p.client()).collect();
            (!programs.is_empty()).then(|| why.message(&programs.join(", ")))
        })
        .collect();
    let problem = (!messages.is_empty()).then(|| messages.join(" "));
    Some(Status { revision: REVISION, held: holds.into_iter().collect(), problem })
}

/// Keep a request admitted until its stream ends or its renewal is saved.
#[must_use]
#[derive(Debug)]
pub struct Work(Option<Provider>);

pub fn admit(p: Provider) -> Result<Work, String> {
    let Some(local) = LOCAL.get() else { return Ok(Work(None)) };
    let mut entries = local.entries.lock().unwrap();
    let entry = entries.get_mut(&p).unwrap();
    decision(entry).map_err(|e| e.message(p.client()))?;
    entry.active += 1;
    Ok(Work(Some(p)))
}

impl Drop for Work {
    fn drop(&mut self) {
        let Some(p) = self.0 else { return };
        let local = LOCAL.get().unwrap();
        let mut entries = local.entries.lock().unwrap();
        let entry = entries.get_mut(&p).unwrap();
        entry.active -= 1;
        if entry.active == 0 && entry.program.as_ref().is_ok_and(|r| r.pending.is_some()) {
            local.idle.notify_waiters();
        }
    }
}

/// A CONNECT can name sign-in and quota hosts besides the two whose
/// TLS the proxy opens. Other destinations still use ordinary tunnels.
pub(crate) fn destination(host: &str) -> Option<Provider> {
    let host = host.trim_end_matches('.');
    let domain = |name: &str| host == name || host.strip_suffix(name).is_some_and(|prefix| prefix.ends_with('.'));
    if domain("anthropic.com") || domain("claude.com") || domain("claude.ai") {
        Some(Provider::Claude)
    } else if domain("openai.com") || domain("chatgpt.com") {
        Some(Provider::Codex)
    } else if matches!(host, "oauth2.googleapis.com" | "accounts.google.com" | "cloudcode-pa.googleapis.com" | "daily-cloudcode-pa.googleapis.com") {
        Some(Provider::Antigravity)
    } else {
        None
    }
}

/// A change already agreed by the host. No socket command creates one.
/// A retry must match the same program, generation, change ID and target.
pub struct Change {
    pub provider: Provider,
    pub generation: u64,
    pub id: String,
    pub target: Mode,
}

pub(super) const BUSY: &str = "The pool store is busy.";

impl Change {
    // Armada and the pool hold this folder shared while starting an
    // agent, installing credentials or handing over to another build.
    // The folder exists even before the first ownership record.
    fn lock_change() -> Result<std::fs::File, String> {
        let folder = std::fs::File::open(olo_xdg::config_dir()).map_err(|e| e.to_string())?;
        folder.try_lock().map_err(|_| BUSY)?;
        Ok(folder)
    }

    fn current(&self, store: &store::Store) -> Result<(Document, Program), String> {
        let p = self.provider;
        let stale = "The pool’s ownership record has changed.";
        let doc: Document = match store.read_ownership().map_err(|h| h.message(p.client()))? {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| Hold::Unknown.message(p.client()))?,
            None if clients::accounts_required().map_err(|e| e.to_string())? => return Err(Hold::Missing.message(p.client())),
            None => Document::default(),
        };
        let row = doc.program(p).map_err(|e| e.message(p.client()))?;
        let local = LOCAL.get().ok_or(stale)?;
        if local.entries.lock().unwrap()[&p].program.as_ref() != Ok(&row) {
            return Err(stale.into());
        }
        let matches = match &row.pending {
            Some(c) => self.generation.checked_add(1) == Some(row.generation) && c.id == self.id && c.target == self.target,
            None => self.generation == row.generation && self.target != row.mode,
        };
        if row.switching() || !matches || self.id.is_empty() || !(self.target == Mode::AccountPool || self.target == Program::initial(p).mode) {
            return Err(stale.into());
        }
        Ok((doc, row))
    }

    fn save(&self, store: &store::Store, doc: &mut Document, row: &Program) -> Result<(), String> {
        let mut value = serde_json::to_value(row).map_err(|e| e.to_string())?;
        if let Some(records) = doc.programs.get_mut(&self.provider).and_then(|v| v.get_mut("native")) {
            value["native"] = records.take();
        }
        doc.programs.insert(self.provider, value);
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(doc).map_err(|e| e.to_string())?);
        let saved = store.write_ownership(&bytes);
        // The rename can succeed before a directory sync fails. Never
        // reopen admission on the assumption that the old file survived.
        LOCAL.get().unwrap().entries.lock().unwrap().get_mut(&self.provider).unwrap().program = saved.as_ref().map(|_| row.clone()).map_err(|_| Hold::Unreadable);
        saved
    }

    /// Record intent first. A restart during the drain must keep this
    /// program held even if there was no ownership file before the change.
    pub fn begin(&self, pool: &crate::gateway::Shared) -> Result<(), String> {
        let _folder = Self::lock_change()?;
        let _idle = managed::idle(self.provider).map_err(|_| BUSY)?;
        let result = pool.ownership_step(
            false,
            |store| self.current(store),
            |store, (mut doc, mut row)| {
                if row.pending.is_none() {
                    row.generation = row.generation.checked_add(1).ok_or("The pool’s ownership generation is exhausted.")?;
                    row.selection = None;
                    row.pending = Some(Pending { id: self.id.clone(), target: self.target, phase: Phase::Draining });
                    self.save(store, &mut doc, &row)?;
                }
                clients::require_accounts(true)
            },
        );
        pool.nudge();
        result
    }

    /// Wait without holding the store or client lock. Subscribe before
    /// checking the count so the last completion cannot be missed.
    pub async fn drained(&self) {
        let Some(local) = LOCAL.get() else { return };
        loop {
            let idle = local.idle.notified();
            if local.entries.lock().unwrap()[&self.provider].active == 0 {
                return;
            }
            idle.await;
        }
    }

    /// Run on a worker once the handoff and the drain are complete.
    /// A return to Token Pool needs independent sign-ins.
    pub fn finish(&self, pool: &crate::gateway::Shared) -> Result<(), String> {
        let _folder = Self::lock_change()?;
        let _idle = managed::idle(self.provider).map_err(|_| BUSY)?;
        let p = self.provider;
        let local = LOCAL.get().ok_or("The pool’s accounts aren’t open.")?;
        {
            let entries = local.entries.lock().unwrap();
            let entry = &entries[&p];
            if entry.active != 0 || !entry.program.as_ref().is_ok_and(|r| r.pending.is_some()) {
                return Err("The pool has not finished its requests.".into());
            }
        }
        let result = pool.ownership_step(
            true,
            |store| self.current(store),
            |store, (mut doc, mut row)| {
                let pending = row.pending.as_mut().ok_or("The pool’s ownership record has changed.")?;
                clients::require_accounts(true)?;
                let saved = store.read()?;
                if self.target == Mode::AccountPool {
                    row.parked = saved.accounts.iter().filter(|a| a.provider == p).map(|a| a.id.clone()).collect();
                    if pending.phase == Phase::Draining {
                        clients::detach(p)?;
                        pending.phase = Phase::Detached;
                        self.save(store, &mut doc, &row)?;
                    }
                } else {
                    if row.parked.iter().any(|id| saved.credentials.contains_key(id)) {
                        return Err("Sign in separately for Token Pool before returning.".into());
                    }
                    row.parked.clear();
                }
                row.mode = self.target;
                row.pending = None;
                self.save(store, &mut doc, &row)?;
                if Provider::ALL.into_iter().all(|program| doc.program(program).is_ok_and(|r| r.pending.is_none() && r.mode != Mode::AccountPool)) {
                    clients::require_accounts(false)?;
                }
                Ok(())
            },
        );
        pool.nudge();
        result
    }
}
