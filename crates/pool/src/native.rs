//! The pool keeps a native sign-in in its original form. Only the program
//! that wrote it can renew it. Never derive Debug for a record or include
//! the input or a parser error in a reply.
use super::{Document, LOCAL, Mode};
use crate::{gateway::Shared, model::Provider, store::Store, upstream::jwt_claims};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    Repair(&'static str),
    Invalid,
    Stale,
    Duplicate,
    SharedRefresh,
    Busy,
    Temporary,
    Store,
}

use Failure::{Duplicate, Invalid, SharedRefresh, Stale};

type Result<T> = std::result::Result<T, Failure>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Accounts {
    active: String,
    records: BTreeMap<String, Record>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub revision: u64,
    operation: String,
    pub auth: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

// A watcher waits with only an operation ID and a revision. Clear the
// sign-in strings as soon as each read or save finishes.
pub(super) fn wipe(v: &mut Value) {
    match v {
        Value::String(s) => s.zeroize(),
        Value::Object(fields) => fields.values_mut().for_each(wipe),
        Value::Array(items) => items.iter_mut().for_each(wipe),
        _ => {}
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        wipe(&mut self.auth);
        if let Some(profile) = &mut self.metadata {
            wipe(profile);
        }
    }
}

// Derive identity from the saved files so a second copy cannot disagree.
#[derive(PartialEq)]
enum Identity<'a> {
    Codex { workspace: &'a str, owner: &'a str, user: String },
    Claude { account: &'a str, org: &'a str },
    Agy { method: &'a str, email: &'a str },
}

fn text(v: &Value) -> Result<&str> {
    v.as_str().filter(|s| !s.is_empty() && s.trim() == *s).ok_or(Invalid)
}

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Invalid) }
}

fn timestamp(v: &Value) -> Result<()> {
    require(chrono::DateTime::parse_from_rfc3339(text(v)?).is_ok())
}

// Both files live under CLAUDE_CONFIG_DIR. Only the signed-in account
// and its organization travel with the credentials. The rest of the
// profile belongs to the folder where the person signed in.
fn claude_profile(oauth: &Value, profile: &Value) -> Result<Value> {
    let account = text(&oauth["accountUuid"])?;
    let org = text(&oauth["organizationUuid"])?;
    let user = &profile["oauthAccount"];
    require(text(&user["accountUuid"])? == account && text(&user["organizationUuid"])? == org)?;
    let known = &profile["knownAccounts"][account];
    require(text(&known["emailAddress"])? == text(&user["emailAddress"])?)?;
    let organization = &known["organizations"][org];
    require(organization.is_object() && organization.get("organizationUuid").is_none_or(|id| id == org))?;
    Ok(json!({
        "oauthAccount": user,
        "knownAccounts": {(account): {"emailAddress": known["emailAddress"], "organizations": {(org): organization}}}
    }))
}

impl Record {
    pub(super) fn files(p: Provider, auth: Value, metadata: Option<Value>) -> Result<Self> {
        let mut record = Record { revision: 0, operation: String::new(), auth, metadata };
        if p == Provider::Claude {
            let profile = record.metadata.as_mut().ok_or(Invalid)?;
            let filtered = claude_profile(&record.auth["claudeAiOauth"], profile)?;
            wipe(profile);
            *profile = filtered;
            let fields = record.auth.as_object_mut().ok_or(Invalid)?;
            let oauth = fields.remove("claudeAiOauth").ok_or(Invalid)?;
            wipe(&mut record.auth);
            record.auth = Value::Object(serde_json::Map::from_iter([("claudeAiOauth".into(), oauth)]));
        }
        Ok(record)
    }

    pub(super) fn saved_by(&self, operation: &str) -> bool {
        self.operation == operation
    }

    fn identity(&self, p: Provider) -> Result<Identity<'_>> {
        let a = &self.auth;
        match p {
            Provider::Codex => {
                require(self.metadata.is_none() && a["auth_mode"] == "chatgpt" && a.get("OPENAI_API_KEY") == Some(&Value::Null))?;
                require(a.as_object().ok_or(Invalid)?.keys().all(|k| matches!(k.as_str(), "auth_mode" | "OPENAI_API_KEY" | "last_refresh" | "tokens")))?;
                timestamp(&a["last_refresh"])?;
                let tokens = &a["tokens"];
                let workspace = text(&tokens["account_id"])?;
                let owner = text(&tokens["login_owner_id"])?;
                let provenance = &tokens["oauth_provenance"];
                let issuer = text(&provenance["issuer"])?;
                let client = text(&provenance["client_id"])?;
                let claims = jwt_claims(text(&tokens["id_token"])?).ok_or(Invalid)?;
                let key = "https://api.openai.com/auth";
                let user = text(&claims[key]["chatgpt_user_id"])?;
                let email = text(&claims["email"])?;
                require(text(&claims[key]["chatgpt_account_id"])? == workspace)?;
                // Local claims can reveal a mixed pair. They are not proof
                // that the provider accepts either token.
                let access = jwt_claims(text(&tokens["access_token"])?);
                for c in std::iter::once(&claims).chain(access.as_ref()) {
                    for (v, expected) in [
                        (c.get("iss"), issuer),
                        (c.get("client_id"), client),
                        (c.get("email"), email),
                        (c[key].get("chatgpt_user_id"), user),
                        (c[key].get("chatgpt_account_id"), workspace),
                        (c[key].get("login_owner_id"), owner),
                    ] {
                        require(v.is_none_or(|v| v == expected))?;
                    }
                }
                Ok(Identity::Codex { workspace, owner, user: user.to_owned() })
            }
            Provider::Claude => {
                let o = &a["claudeAiOauth"];
                let profile = self.metadata.as_ref().ok_or(Invalid)?;
                require(a.as_object().is_some_and(|m| m.len() == 1) && claude_profile(o, profile)? == *profile)?;
                text(&o["accessToken"])?;
                require(o["expiresAt"].is_u64() && o["scopes"].is_array())?;
                Ok(Identity::Claude { account: text(&o["accountUuid"])?, org: text(&o["organizationUuid"])? })
            }
            Provider::Antigravity => {
                let method = text(&a["auth_method"])?;
                let email = text(&a["id_token_email"])?;
                let token = &a["token"];
                require(self.metadata.is_none() && method == "consumer" && token["token_type"] == "Bearer")?;
                text(&token["access_token"])?;
                timestamp(&token["expiry"])?;
                for id in [a.get("id_token"), token.get("id_token")].into_iter().flatten() {
                    require(jwt_claims(text(id)?).is_some_and(|c| c["email"] == email))?;
                }
                Ok(Identity::Agy { method, email })
            }
        }
    }

    fn refresh(&self, p: Provider) -> Result<&str> {
        text(match p {
            Provider::Codex => &self.auth["tokens"]["refresh_token"],
            Provider::Claude => &self.auth["claudeAiOauth"]["refreshToken"],
            Provider::Antigravity => &self.auth["token"]["refresh_token"],
        })
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Accounts {
    pub(super) fn decode(p: Provider, value: Value) -> Result<Self> {
        let saved: Self = serde_json::from_value(value).map_err(|_| Invalid)?;
        require(saved.records.contains_key(&saved.active))?;
        for (id, r) in &saved.records {
            require(valid_id(id) && r.revision > 0 && !r.operation.is_empty())?;
            r.identity(p)?;
            r.refresh(p)?;
        }
        Ok(saved)
    }
}

/// Only pool code working on an owned folder gets the previous record.
/// The daemon names an account by ID and generation.
#[derive(Clone, Copy)]
pub(crate) struct Account<'a> {
    pub provider: Provider,
    pub generation: u64,
    pub id: &'a str,
}

fn store_error(message: String) -> Failure {
    if message == super::BUSY { Failure::Busy } else { Failure::Store }
}

impl Account<'_> {
    fn with_store<T>(&self, pool: &Shared, f: impl FnOnce(&Store, Document) -> Result<T>) -> Result<T> {
        pool.ownership_step(false, |_| Ok(()), |store, ()| Ok(self.open(store).and_then(|doc| f(store, doc)))).map_err(store_error)?
    }

    fn open(&self, store: &Store) -> Result<Document> {
        let bytes = store.read_ownership().map_err(|_| Failure::Store)?.ok_or(Stale)?;
        let doc: Document = serde_json::from_slice(&bytes).map_err(|_| Invalid)?;
        let row = doc.program(self.provider).map_err(|_| Invalid)?;
        let local = LOCAL.get().ok_or(Stale)?;
        if row.mode != Mode::AccountPool || row.pending.is_some() || row.generation != self.generation
            || local.entries.lock().unwrap()[&self.provider].program.as_ref() != Ok(&row)
        {
            return Err(Stale);
        }
        Ok(doc)
    }

    pub fn active(&self, pool: &Shared) -> Result<Record> {
        self.load(pool, true)
    }

    pub(crate) fn read(&self, pool: &Shared) -> Result<Record> {
        self.load(pool, false)
    }

    fn load(&self, pool: &Shared, active_only: bool) -> Result<Record> {
        self.with_store(pool, |_, doc| {
            let native = &doc.programs[&self.provider]["native"];
            if active_only && native["active"] != self.id {
                return Err(Stale);
            }
            let value = &native["records"][self.id];
            serde_json::from_value(value.clone()).map_err(|_| Stale)
        })
    }

    #[cfg(test)]
    pub fn save(&self, pool: &Shared, operation: &str, previous: Option<&Record>, auth: Value, metadata: Option<Value>) -> Result<u64> {
        self.commit(pool, operation, previous, Record::files(self.provider, auth, metadata)?)
    }

    pub(super) fn commit(&self, pool: &Shared, operation: &str, previous: Option<&Record>, mut new: Record) -> Result<u64> {
        require(valid_id(self.id) && !operation.is_empty())?;
        let revision = previous.map_or(0, |r| r.revision).checked_add(1).ok_or(Stale)?;
        new.revision = revision;
        new.operation = operation.into();
        let _folder = super::Change::lock_change().map_err(store_error)?;
        self.with_store(pool, |store, mut doc| {
            let identity = new.identity(self.provider)?;
            let refresh = new.refresh(self.provider)?;
            if let Some(prior) = previous {
                require(prior.identity(self.provider)? == identity)?;
            }
            let mut accounts = Accounts { active: self.id.to_owned(), records: BTreeMap::new() };
            for (&provider, value) in &doc.programs {
                let Some(native) = value.get("native") else { continue };
                let saved = Accounts::decode(provider, native.clone())?;
                for (id, other) in &saved.records {
                    if provider == self.provider && id == self.id {
                        continue;
                    }
                    if other.operation == operation || other.identity(provider)? == identity {
                        return Err(Duplicate);
                    }
                    if other.refresh(provider)? == refresh {
                        return Err(SharedRefresh);
                    }
                }
                if provider == self.provider {
                    accounts = saved;
                }
            }
            let current = accounts.records.get(self.id);
            if current == Some(&new) {
                // A rename can have succeeded before syncing the directory
                // failed. Confirm durability before acknowledging a retry.
                std::fs::File::open(olo_xdg::config_dir()).and_then(|dir| dir.sync_all()).map_err(|_| Failure::Store)?;
                return Ok(revision);
            }
            if current != previous || current.is_some_and(|r| r.operation == operation) {
                return Err(Stale);
            }
            let proxy = store.read().map_err(|_| Failure::Store)?;
            if pool.uses_refresh(refresh) || proxy.credentials.values().any(|c| c.refresh.as_deref() == Some(refresh)) {
                return Err(SharedRefresh);
            }
            accounts.records.insert(self.id.to_owned(), new);
            let native = &mut doc.programs.get_mut(&self.provider).ok_or(Stale)?["native"];
            wipe(native);
            *native = serde_json::to_value(accounts).map_err(|_| Invalid)?;
            let bytes = Zeroizing::new(serde_json::to_vec(&doc).map_err(|_| Invalid)?);
            store.write_ownership_io(&bytes).map_err(|e| match e.kind() {
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => Failure::Temporary,
                _ => Failure::Store,
            })?;
            Ok(revision)
        })
    }
}

/// A confirmation names one record at the revision the person was shown.
/// The program's own files carry the identity. The daemon supplies no name.
pub(super) enum Match {
    New,
    Active,
    Standby(String, Record),
    Saved,
}

impl Account<'_> {
    pub(super) fn login_generation(provider: Provider) -> Result<u64> {
        let local = LOCAL.get().ok_or(Stale)?;
        let entries = local.entries.lock().unwrap();
        let row = entries[&provider].program.as_ref().map_err(|_| Stale)?;
        if row.mode != Mode::AccountPool || row.pending.is_some() { return Err(Invalid) }
        Ok(row.generation)
    }

    pub(super) fn matches(&self, pool: &Shared, candidate: &Record) -> Result<Match> {
        self.with_store(pool, |_, doc| {
            let Some(value) = doc.programs[&self.provider].get("native") else { return Ok(Match::New) };
            let saved = Accounts::decode(self.provider, value.clone())?;
            let identity = candidate.identity(self.provider)?;
            for (id, record) in saved.records {
                if record.saved_by(self.id) {
                    if candidate.auth != record.auth || candidate.metadata != record.metadata { return Err(Stale) }
                    std::fs::File::open(olo_xdg::config_dir()).and_then(|dir| dir.sync_all()).map_err(|_| Failure::Store)?;
                    return Ok(Match::Saved);
                }
                if record.identity(self.provider)? == identity {
                    return Ok(if id == saved.active { Match::Active } else { Match::Standby(id, record) });
                }
            }
            Ok(Match::New)
        })
    }
}
