//! The Vault service's database. The service owns its state directory, its sealing key, and
//! its audit records. Callers receive field values or signatures through individual operations.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use olo_armada_proto::{VaultFieldPayload, VaultItemDetail, VaultItemSummary, VaultReleaseRole, VaultShare, now_ms};
use olo_ssh_sign::{looks_like_private_key, private_key, public_blob};
use olo_sync::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

#[path = "vault_signing.rs"]
pub mod signing;

use crate::db::{DbError, StoredVaultItem, write_tx};
use crate::vault::{VaultCrypto, field_named, without_private_keys};

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("The Vault item is missing.")]
    Missing,
    #[error("This Vault item is not shared with the project’s agents.")]
    Unshared,
    #[error("An agent can remove only items it added.")]
    NotCreator,
    #[error("The Vault item has no readable field with that name.")]
    Field,
    #[error("The Vault item has no such SSH key.")]
    SshKey,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Move(String),
    #[error("Vault encryption failed.")]
    Crypto,
    #[error("Vault signing failed.")]
    Sign,
    #[error("The Vault database could not complete the operation.")]
    Sql(#[from] rusqlite::Error),
    #[error("The Vault database could not complete the operation.")]
    Db(#[from] DbError),
    #[error("The Vault service could not open its private state.")]
    Io(#[from] io::Error),
    #[error("The Vault record could not be encoded.")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum FieldUse {
    Read,
    Fill,
}

impl FieldUse {
    fn audit(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Fill => "fill",
        }
    }
}

/// The service's proof that it committed this legacy snapshot. Hashes of fields stay inside
/// the service. The source may remove its rows only after it has this receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveReceipt {
    pub snapshot: [u8; 32],
    pub projects: BTreeMap<String, usize>,
}

pub struct VaultStore {
    db: Mutex<Connection>,
    crypto: VaultCrypto,
}

fn private_dir(dir: &Path) -> io::Result<()> {
    if let Err(e) = DirBuilder::new().mode(0o700).create(dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the Vault state directory must be owned by the service and have mode 0700"));
    }
    Ok(())
}

fn fingerprint(blob: &[u8]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(blob)))
}

impl VaultStore {
    pub fn open(dir: &Path) -> Result<Self, VaultError> {
        private_dir(dir)?;
        let path = dir.join("vault.db");
        let flags = OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let db = Connection::open_with_flags(&path, flags)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "secure_delete", "ON")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS items (
                tree TEXT NOT NULL, id TEXT NOT NULL, summary TEXT NOT NULL,
                creator TEXT, sealed BLOB NOT NULL, PRIMARY KEY (tree, id)
            );
            CREATE TABLE IF NOT EXISTS audit (
                seq INTEGER PRIMARY KEY, at INTEGER NOT NULL, operation TEXT NOT NULL,
                tree TEXT NOT NULL, reported_actor TEXT NOT NULL, item TEXT NOT NULL, field TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS release_keys (
                tree TEXT NOT NULL, item TEXT NOT NULL, role TEXT NOT NULL,
                fingerprint TEXT, PRIMARY KEY (tree, item)
            );
            CREATE TEMP TABLE signing_grants (
                tree TEXT NOT NULL, item TEXT NOT NULL, grant_json TEXT NOT NULL, PRIMARY KEY (tree, item)
            );
            CREATE TABLE IF NOT EXISTS release_ssh (fingerprint TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS moves (snapshot BLOB PRIMARY KEY, receipt TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS moved_rows (origin BLOB PRIMARY KEY);
            CREATE INDEX IF NOT EXISTS items_expiring
                ON items (CAST(json_extract(summary, '$.share.until') AS INTEGER))
                WHERE json_type(summary, '$.share.until') = 'integer';",
        )?;
        let has_items: bool = db.query_row("SELECT EXISTS (SELECT 1 FROM items)", [], |row| row.get(0))?;
        let crypto = if has_items { VaultCrypto::from_key(VaultCrypto::load_key(dir)?) } else { VaultCrypto::open(dir).map_err(|_| VaultError::Crypto)? };
        File::open(dir)?.sync_all()?;
        Ok(Self { db: Mutex::new(db), crypto })
    }

    pub fn list(&self, tree: &str, agent: bool, at: i64) -> Result<Vec<VaultItemSummary>, VaultError> {
        let db = self.db.lock().unwrap();
        Self::listed(&db, tree, agent, at)
    }

    fn listed(db: &Connection, tree: &str, agent: bool, at: i64) -> Result<Vec<VaultItemSummary>, VaultError> {
        let mut statement = db.prepare("SELECT summary FROM items WHERE tree = ?1")?;
        let mut items = Vec::<VaultItemSummary>::new();
        for row in statement.query_map([tree], |row| row.get::<_, String>(0))? {
            let item: VaultItemSummary = serde_json::from_str(&row?)?;
            if !agent || item.share.allows(at) {
                items.push(item);
            }
        }
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.title.cmp(&b.title)));
        Ok(items)
    }

    pub fn add(&self, mut item: VaultItemSummary, creator: Option<&str>, fields: &[VaultFieldPayload]) -> Result<VaultItemSummary, VaultError> {
        item.field_keys = fields.iter().map(|field| field.key.clone()).collect();
        let sealed = self.crypto.seal_fields(&item.tree_id, &item.item_id, fields).map_err(|_| VaultError::Crypto)?;
        let db = self.db.lock().unwrap();
        insert(&db, &item, creator, &sealed)?;
        Ok(item)
    }

    pub fn remove_many(&self, tree: &str, ids: &[String], creator: Option<&str>) -> Result<(), VaultError> {
        let db = self.db.lock().unwrap();
        let tx = write_tx(&db)?;
        for id in ids {
            let added_by: Option<String> = tx
                .query_row("SELECT creator FROM items WHERE tree = ?1 AND id = ?2", [tree, id], |row| row.get(0))
                .optional()?
                .ok_or(VaultError::Missing)?;
            if creator.is_some() && creator != added_by.as_deref() {
                return Err(VaultError::NotCreator);
            }
            Self::forget_signer(&tx, tree, id)?;
            tx.execute("DELETE FROM release_keys WHERE tree = ?1 AND item = ?2", [tree, id])?;
            tx.execute("DELETE FROM items WHERE tree = ?1 AND id = ?2", [tree, id])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn share_many(&self, tree: &str, ids: &[String], share: VaultShare, actor: &str, at: i64) -> Result<(), VaultError> {
        if matches!(share, VaultShare::Until(end) if end <= at) {
            return Err(VaultError::Invalid("Choose a time in the future."));
        }
        let db = self.db.lock().unwrap();
        let tx = write_tx(&db)?;
        for id in ids {
            let mut summary = Self::summary(&tx, tree, id)?;
            if !summary.share.allows(at) || share == VaultShare::Off {
                Self::forget_signer(&tx, tree, id)?;
            }
            summary.share = share;
            save_summary(&tx, &summary)?;
            audit(&tx, "share_changed", tree, id, "", actor)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn expire(&self, at: i64) -> Result<(Vec<VaultItemSummary>, Option<i64>), VaultError> {
        let db = self.db.lock().unwrap();
        let tx = write_tx(&db)?;
        let expired = {
            let mut statement = tx.prepare(
                "SELECT summary FROM items WHERE json_type(summary, '$.share.until') = 'integer'
                 AND CAST(json_extract(summary, '$.share.until') AS INTEGER) <= ?1",
            )?;
            let rows = statement.query_map([at], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            let mut expired = Vec::with_capacity(rows.len());
            for row in rows {
                let mut item: VaultItemSummary = serde_json::from_str(&row)?;
                Self::forget_signer(&tx, &item.tree_id, &item.item_id)?;
                item.share = VaultShare::Off;
                save_summary(&tx, &item)?;
                audit(&tx, "share_expired", &item.tree_id, &item.item_id, "", "Vault service")?;
                expired.push(item);
            }
            expired
        };
        let next = tx.query_row(
            "SELECT MIN(CAST(json_extract(summary, '$.share.until') AS INTEGER)) FROM items
             WHERE json_type(summary, '$.share.until') = 'integer'",
            [], |r| r.get(0),
        )?;
        tx.commit()?;
        Ok((expired, next))
    }

    pub fn reserve(&self, tree: &str, item: &str, role: VaultReleaseRole, access: &VaultAccess, at: i64) -> Result<Option<String>, VaultError> {
        if access.agent {
            return Err(VaultError::Invalid("Only a person can reserve a release key."));
        }
        let db = self.db.lock().unwrap();
        let tx = write_tx(&db)?;
        let (summary, fields) = self.fields(&tx, tree, item)?;
        if summary.share.allows(at) {
            return Err(VaultError::Invalid("Stop sharing the item before reserving it for releases."));
        }
        if let Some(existing) = Self::role(&tx, tree, item)?
            && existing != role.name()
        {
            return Err(VaultError::Invalid("The key already has a different release role."));
        }
        let ssh = crate::vault_release::open(&fields, role)?.ssh_identity().as_deref().map(fingerprint);
        tx.execute("INSERT OR IGNORE INTO release_keys (tree, item, role, fingerprint) VALUES (?1, ?2, ?3, ?4)", params![tree, item, role.name(), ssh])?;
        if let Some(id) = &ssh {
            // Keep the fingerprint even if the item goes. SSH must still refuse a copy.
            tx.execute("INSERT OR IGNORE INTO release_ssh (fingerprint) VALUES (?1)", [id])?;
        }
        audit(&tx, "release_reserved", tree, item, role.name(), &access.reported_actor)?;
        tx.commit()?;
        Ok(ssh)
    }

    pub fn allow_ssh(&self, id: &str, access: &VaultAccess) -> Result<(), VaultError> {
        if access.agent {
            return Err(VaultError::Invalid("Only a person can clear a release key’s SSH fingerprint."));
        }
        let db = self.db.lock().unwrap();
        let tx = write_tx(&db)?;
        if tx.query_row("SELECT EXISTS (SELECT 1 FROM release_keys WHERE fingerprint = ?1)", [id], |r| r.get::<_, bool>(0))? {
            return Err(VaultError::Invalid("A project still has this key reserved for releases."));
        }
        if tx.execute("DELETE FROM release_ssh WHERE fingerprint = ?1", [id])? == 0 {
            return Err(VaultError::Invalid("The Vault has no release key with this SSH fingerprint."));
        }
        audit(&tx, "release_ssh_allowed", "", "", id, &access.reported_actor)?;
        tx.commit()?;
        Ok(())
    }

    fn role(db: &Connection, tree: &str, item: &str) -> Result<Option<String>, VaultError> {
        Ok(db.query_row("SELECT role FROM release_keys WHERE tree = ?1 AND item = ?2", [tree, item], |r| r.get(0)).optional()?)
    }

    fn reserved_identity(db: &Connection, blob: &[u8]) -> Result<bool, VaultError> {
        Ok(db.query_row("SELECT EXISTS (SELECT 1 FROM release_ssh WHERE fingerprint = ?1)", [fingerprint(blob)], |r| r.get(0))?)
    }

    pub fn ssh_keys(&self, tree: &str, at: i64) -> Result<Vec<(Vec<u8>, String, String)>, VaultError> {
        let db = self.db.lock().unwrap();
        let items = Self::listed(&db, tree, true, at)?;
        let mut keys = Vec::new();
        for item in items {
            if Self::role(&db, tree, &item.item_id)?.is_some() {
                continue;
            }
            let fields = match self.fields(&db, tree, &item.item_id) {
                Ok((_, fields)) => fields,
                Err(VaultError::Missing) => continue,
                Err(e) => return Err(e),
            };
            for field in fields.iter().filter(|f| looks_like_private_key(&f.value)) {
                if let Some(blob) = private_key(&field.value).ok().as_ref().and_then(public_blob)
                    && !Self::reserved_identity(&db, &blob)?
                {
                    keys.push((blob, item.title.clone(), item.item_id.clone()));
                }
            }
        }
        Ok(keys)
    }

    pub fn read(&self, tree: &str, item: &str, field: Option<&str>, access: &VaultAccess, use_for: FieldUse, at: i64) -> Result<VaultItemDetail, VaultError> {
        let db = self.db.lock().unwrap();
        Self::check_share(&db, tree, item, access, at)?;
        let (mut summary, fields) = self.fields(&db, tree, item)?;
        let fields = without_private_keys(fields);
        let fields = match field {
            Some(field) => vec![field_named(fields, field).ok_or(VaultError::Field)?],
            None => fields,
        };
        summary.field_keys = fields.iter().map(|f| f.key.clone()).collect();
        let tx = write_tx(&db)?;
        for field in &fields {
            audit(&tx, use_for.audit(), tree, item, &field.key, &access.reported_actor)?;
        }
        tx.commit()?;
        Ok(VaultItemDetail { item: summary, fields })
    }

    pub fn ssh_sign(&self, (tree, item): (&str, &str), blob: &[u8], data: &[u8], flags: u32, reported_actor: &str, at: i64) -> Result<Vec<u8>, VaultError> {
        let db = self.db.lock().unwrap();
        Self::check_share(&db, tree, item, &VaultAccess { agent: true, reported_actor: reported_actor.to_owned() }, at)?;
        // The agent may still have the identity it listed before the reservation.
        if Self::role(&db, tree, item)?.is_some() || Self::reserved_identity(&db, blob)? {
            audit(&db, "ssh_sign_refused", tree, item, "", reported_actor)?;
            return Err(VaultError::SshKey);
        }
        let (_, fields) = self.fields(&db, tree, item)?;
        for field in fields.iter().filter(|f| looks_like_private_key(&f.value)) {
            let Ok(key) = private_key(&field.value) else { continue };
            if public_blob(&key).as_deref() != Some(blob) {
                continue;
            }
            let signature = olo_ssh_sign::sign(&key, data, flags).map_err(|_| VaultError::Sign)?;
            audit(&db, "ssh_sign", tree, item, &field.key, reported_actor)?;
            return Ok(signature);
        }
        Err(VaultError::SshKey)
    }

    fn summary(db: &Connection, tree: &str, item: &str) -> Result<VaultItemSummary, VaultError> {
        let json: String = db
            .query_row("SELECT summary FROM items WHERE tree = ?1 AND id = ?2", [tree, item], |row| row.get(0))
            .optional()?
            .ok_or(VaultError::Missing)?;
        Ok(serde_json::from_str(&json)?)
    }

    fn check_share(db: &Connection, tree: &str, item: &str, access: &VaultAccess, at: i64) -> Result<(), VaultError> {
        if access.agent && !Self::summary(db, tree, item)?.share.allows(at) {
            audit(db, "share_refused", tree, item, "", &access.reported_actor)?;
            return Err(VaultError::Unshared);
        }
        Ok(())
    }

    fn fields(&self, db: &Connection, tree: &str, item: &str) -> Result<(VaultItemSummary, Vec<VaultFieldPayload>), VaultError> {
        let (summary, sealed) = db
            .query_row("SELECT summary, sealed FROM items WHERE tree = ?1 AND id = ?2", [tree, item], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)))
            .optional()?
            .ok_or(VaultError::Missing)?;
        let fields = self.crypto.unseal_fields(tree, item, &sealed).map_err(|_| VaultError::Crypto)?;
        Ok((serde_json::from_str(&summary)?, fields))
    }

    /// The source keeps its key and rows until this call succeeds. Each sealed row is checked
    /// before the receipt is written. An interrupted transaction can be submitted again.
    pub fn move_legacy(&self, key: Zeroizing<[u8; 32]>, rows: &[StoredVaultItem]) -> Result<MoveReceipt, VaultError> {
        let snapshot = snapshot_of(&key, rows)?;
        let db = self.db.lock().unwrap();
        if let Some(receipt) = db.query_row("SELECT receipt FROM moves WHERE snapshot = ?1", [&snapshot.snapshot[..]], |row| row.get::<_, String>(0)).optional()? {
            return Ok(serde_json::from_str(&receipt)?);
        }
        let origin = Sha256::digest(key.as_slice());
        let legacy = VaultCrypto::from_key(key);
        let tx = write_tx(&db)?;
        let mut verified = BTreeMap::new();
        for row in rows {
            let mut item = row.summary.clone();
            let fields = legacy.unseal_fields(&item.tree_id, &item.item_id, &row.sealed_fields).map_err(|_| VaultError::Crypto)?;
            let row_origin = row_fingerprint(&origin, row)?;
            let seen: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM moved_rows WHERE origin = ?1)", [&row_origin[..]], |r| r.get(0))?;
            if !seen {
                // A rollback can create a new item with a previously used ID. Preserve the
                // protected item and give the incoming one a new ID.
                while tx.query_row("SELECT EXISTS (SELECT 1 FROM items WHERE tree = ?1 AND id = ?2)", [&item.tree_id, &item.item_id], |r| r.get(0))? {
                    item.item_id = olo_armada_proto::short_id("vi");
                }
                let sealed = self.crypto.seal_fields(&item.tree_id, &item.item_id, &fields).map_err(|_| VaultError::Crypto)?;
                insert(&tx, &item, row.created_by_agent.as_deref(), &sealed)?;
                let (saved, opened) = self.fields(&tx, &item.tree_id, &item.item_id)?;
                if item != saved || field_hash(&fields)? != field_hash(&opened)? {
                    return Err(VaultError::Invalid("The Vault service could not verify a moved item."));
                }
                tx.execute("INSERT INTO moved_rows (origin) VALUES (?1)", [&row_origin[..]])?;
            }
            *verified.entry(item.tree_id).or_default() += 1;
        }
        if verified != snapshot.projects {
            return Err(VaultError::Invalid("The Vault service could not verify the project item counts."));
        }
        tx.execute("INSERT INTO moves (snapshot, receipt) VALUES (?1, ?2)", params![&snapshot.snapshot[..], serde_json::to_string(&snapshot)?])?;
        tx.commit()?;
        Ok(snapshot)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct VaultAccess {
    pub reported_actor: String,
    pub agent: bool,
}

fn save_summary(db: &Connection, item: &VaultItemSummary) -> Result<(), VaultError> {
    db.execute("UPDATE items SET summary = ?1 WHERE tree = ?2 AND id = ?3", params![serde_json::to_string(item)?, item.tree_id, item.item_id])?;
    Ok(())
}

fn insert(db: &Connection, item: &VaultItemSummary, creator: Option<&str>, sealed: &[u8]) -> Result<(), VaultError> {
    db.execute("INSERT INTO items (tree, id, summary, creator, sealed) VALUES (?1, ?2, ?3, ?4, ?5)", params![item.tree_id, item.item_id, serde_json::to_string(item)?, creator, sealed])?;
    Ok(())
}

fn audit(db: &Connection, operation: &str, tree: &str, item: &str, field: &str, reported_actor: &str) -> Result<(), VaultError> {
    db.execute("INSERT INTO audit (at, operation, tree, reported_actor, item, field) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![now_ms(), operation, tree, reported_actor, item, field])?;
    Ok(())
}

fn field_hash(fields: &[VaultFieldPayload]) -> Result<[u8; 32], VaultError> {
    let bytes = Zeroizing::new(serde_json::to_vec(fields)?);
    Ok(Sha256::digest(&*bytes).into())
}

fn row_fingerprint(origin: &[u8], row: &StoredVaultItem) -> Result<[u8; 32], VaultError> {
    let mut hash = Sha256::new();
    hash.update(b"olo-vault-legacy-row-v1");
    hash.update(origin);
    hash.update(serde_json::to_vec(row)?);
    Ok(hash.finalize().into())
}

pub(crate) fn snapshot_of(key: &[u8; 32], rows: &[StoredVaultItem]) -> Result<MoveReceipt, VaultError> {
    let origin = Sha256::digest(key);
    let mut receipt = MoveReceipt { snapshot: [0; 32], projects: BTreeMap::new() };
    let mut fingerprints = Vec::with_capacity(rows.len());
    let mut ids = HashSet::with_capacity(rows.len());
    for row in rows {
        if !ids.insert((&row.summary.tree_id, &row.summary.item_id)) {
            return Err(VaultError::Invalid("The old Vault has more than one copy of an item."));
        }
        fingerprints.push(row_fingerprint(&origin, row)?);
        *receipt.projects.entry(row.summary.tree_id.clone()).or_default() += 1;
    }
    fingerprints.sort_unstable();
    let mut hash = Sha256::new();
    hash.update(b"olo-vault-legacy-snapshot-v1");
    hash.update(origin);
    for row in fingerprints {
        hash.update(row);
    }
    receipt.snapshot = hash.finalize().into();
    Ok(receipt)
}
