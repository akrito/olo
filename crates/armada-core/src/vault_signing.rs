//! The service keeps grants only for its lifetime. A new run of an agent
//! gets a different socket folder even if its handle and agent ID stay the same.

use super::*;
use base64::engine::general_purpose::STANDARD;
use olo_armada_proto::release_manifest::{MAX_MANIFEST, ReleaseManifest, release_target};
use olo_armada_proto::{GrantedKey, ReleaseSigning, SigningGrant};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub agent_id: String,
    pub spawn: u64,
    pub socket_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Grant {
    pub target: SigningGrant,
    pub run: Run,
}

#[derive(Serialize, Deserialize)]
struct Permission {
    id: String,
    by: String,
    role: VaultReleaseRole,
    grant: Grant,
}

#[derive(Serialize, Deserialize)]
pub struct Signed {
    pub signature: String,
    pub digest: String,
    pub grant_id: String,
    pub granted_by: String,
}

impl VaultStore {
    fn reserved_role(db: &Connection, tree: &str, item: &str) -> Result<VaultReleaseRole, VaultError> {
        match Self::role(db, tree, item)?.as_deref() {
            Some("crx") => Ok(VaultReleaseRole::Crx),
            Some("ed25519") => Ok(VaultReleaseRole::Ed25519),
            Some("ml-dsa-87") => Ok(VaultReleaseRole::MlDsa87),
            _ => Err(VaultError::Invalid("Reserve this key for releases first.")),
        }
    }

    pub(super) fn forget_signer(db: &Connection, tree: &str, item: &str) -> Result<(), VaultError> {
        db.execute("DELETE FROM signing_grants WHERE tree = ?1 AND item = ?2", [tree, item])?;
        Ok(())
    }

    pub(crate) fn grant_signing(&self, tree: &str, only: Option<&str>, grant: Option<Grant>, access: &VaultAccess, at: i64) -> Result<Vec<GrantedKey>, VaultError> {
        if access.agent {
            return Err(VaultError::Invalid("Only a person can change signing permission."));
        }
        if let Some(grant) = &grant
            && !release_target(&grant.target.repo, &grant.target.tag)
        {
            return Err(VaultError::Invalid("Give a repository as OWNER/NAME and a release tag."));
        }
        let db = self.db.lock().unwrap();
        let tx = write_tx(&db)?;
        // Select once in the same transaction as the grants. A later share
        // or reservation must never inherit permission.
        let mut granted = Vec::new();
        let query = if grant.is_some() {
            "SELECT item FROM release_keys WHERE tree = ?1 AND (?2 IS NULL OR item = ?2) ORDER BY item"
        } else {
            "SELECT item FROM signing_grants WHERE tree = ?1 AND (?2 IS NULL OR item = ?2) ORDER BY item"
        };
        let items = tx.prepare(query)?.query_map(params![tree, only], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        for item in items {
            let role = Self::reserved_role(&tx, tree, &item)?;
            let Some(grant) = &grant else {
                Self::forget_signer(&tx, tree, &item)?;
                audit(&tx, "signing_revoked", tree, &item, role.name(), &access.reported_actor)?;
                continue;
            };
            if !Self::summary(&tx, tree, &item)?.share.allows(at) {
                if only.is_some() {
                    return Err(VaultError::Unshared);
                }
                continue;
            }
            let (_, fields) = self.fields(&tx, tree, &item)?;
            let public = crate::vault_release::open(&fields, role)?.spki()?;
            let permission = Permission { id: olo_armada_proto::new_id(), by: access.reported_actor.clone(), role, grant: grant.clone() };
            let record = serde_json::to_string(&permission)?;
            tx.execute("INSERT OR REPLACE INTO signing_grants VALUES (?1, ?2, ?3)", [tree, &item, &record])?;
            audit(&tx, "signing_granted", tree, &item, &record, &access.reported_actor)?;
            granted.push(GrantedKey { item_id: item, role, fingerprint: fingerprint(public.as_ref()) });
        }
        if grant.is_some() && granted.is_empty() {
            return Err(VaultError::Invalid("No shared release key matched. Reserve a key and share it before granting permission."));
        }
        tx.commit()?;
        Ok(granted)
    }

    pub(crate) fn public_key(&self, tree: &str, item: &str, access: &VaultAccess) -> Result<(VaultReleaseRole, String, String), VaultError> {
        if access.agent {
            return Err(VaultError::Invalid("Only a person can export a release public key."));
        }
        let db = self.db.lock().unwrap();
        let role = Self::reserved_role(&db, tree, item)?;
        let (_, fields) = self.fields(&db, tree, item)?;
        let public = crate::vault_release::open(&fields, role)?.spki()?;
        Ok((role, fingerprint(public.as_ref()), STANDARD.encode(public.as_ref())))
    }

    fn permission(db: &Connection, tree: &str, item: &str, request: &ReleaseSigning, run: &Run, access: &VaultAccess, at: i64) -> Result<Permission, VaultError> {
        let denied = VaultError::Invalid("Ask a person to grant this run permission to sign this release with this key.");
        if !access.agent {
            return Err(denied);
        }
        Self::check_share(db, tree, item, access, at)?;
        let record: Option<String> = db.query_row("SELECT grant_json FROM signing_grants WHERE tree = ?1 AND item = ?2", [tree, item], |row| row.get(0)).optional()?;
        let Some(record) = record else { return Err(denied) };
        let permission: Permission = serde_json::from_str(&record)?;
        let target = &permission.grant.target;
        if permission.grant.run != *run
            || target.handle != access.reported_actor
            || target.repo != request.repo
            || target.tag != request.tag
            || permission.role != request.role
            || Self::reserved_role(db, tree, item)? != request.role
        {
            return Err(denied);
        }
        Ok(permission)
    }

    pub(crate) fn sign_release(&self, tree: &str, item: &str, request: &ReleaseSigning, run: &Run, access: &VaultAccess, at: i64) -> Result<Option<Signed>, VaultError> {
        let db = self.db.lock().unwrap();
        let permission = Self::permission(&db, tree, item, request, run, access, at)?;
        let (_, fields) = self.fields(&db, tree, item)?;
        let key = crate::vault_release::open(&fields, permission.role)?;
        if fingerprint(key.spki()?.as_ref()) != request.fingerprint {
            return Err(VaultError::Invalid("The public key does not match the release pin."));
        }
        let Some(encoded) = &request.input else { return Ok(None) };
        let limit = if request.role == VaultReleaseRole::Crx { 32 } else { MAX_MANIFEST };
        if encoded.len() > limit.div_ceil(3) * 4 {
            return Err(VaultError::Invalid("The input exceeds the signing limit for this key."));
        }
        let input = STANDARD.decode(encoded).map_err(|_| VaultError::Invalid("The signing input is not valid base64."))?;
        let digest = if request.role == VaultReleaseRole::Crx {
            if input.len() != 32 {
                return Err(VaultError::Invalid("Give the 32 bytes of the CRX SHA-256 digest."));
            }
            input.iter().map(|b| format!("{b:02x}")).collect::<String>()
        } else {
            ReleaseManifest::parse(&input, &request.repo, &request.tag).ok_or(VaultError::Invalid("Expected an olo-release-v1 manifest for this repository and tag."))?;
            Sha256::digest(&input).iter().map(|b| format!("{b:02x}")).collect()
        };
        let signature = STANDARD.encode(key.sign(&input)?);
        let record = serde_json::json!({ "role": request.role, "grant": permission.id, "by": permission.by, "sha256": digest });
        audit(&db, "release_signed", tree, item, &record.to_string(), &access.reported_actor)?;
        Ok(Some(Signed { signature, digest, grant_id: permission.id, granted_by: permission.by }))
    }
}
