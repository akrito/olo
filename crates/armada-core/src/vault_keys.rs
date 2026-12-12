//! List and use a project's shared SSH keys through the agent's SSH agent.
//! The Vault service signs without sending the key to the daemon.

use olo_armada_proto::VaultFieldPayload;
use olo_ssh_sign::{looks_like_private_key, private_key, public_blob};

use crate::db::StoredAgent;
use crate::engine::ArmadaEngine;
use crate::vault::VaultCrypto;
use crate::vault_backend::Backend;
use crate::vault_wire::{Call, Reply};

impl ArmadaEngine {
    /// The fields of item `item_id` of `agent`'s project's Vault, every one (None: the
    /// project has no such item, or no longer: an item of another project's is none).
    fn usable_fields(&self, crypto: &VaultCrypto, agent: &StoredAgent, item_id: &str) -> Option<Vec<VaultFieldPayload>> {
        let tree = &agent.manifest.tree_id;
        let stored = self.db.get_vault_item(tree, item_id).ok()?;
        crypto.unseal_fields(tree, item_id, &stored.sealed_fields).ok()
    }

    /// The SSH keys of `agent`'s project's Vault, each as (public key blob, what it is
    /// called, its item). The service omits keys reserved for releases. Keys that need
    /// a passphrase stay out too.
    pub fn vault_ssh_keys(&self, agent: &StoredAgent) -> Vec<(Vec<u8>, String, String)> {
        let backend = self.vault.backend.read().unwrap();
        let Backend::Legacy(crypto) = &*backend else {
            return match backend.call(Call::SshKeys { tree: agent.manifest.tree_id.clone() }) {
                Ok(Reply::SshKeys(keys)) => keys,
                _ => Vec::new(),
            };
        };
        let Ok(items) = self.db.list_vault_items(&agent.manifest.tree_id) else { return Vec::new() };
        let mut out = Vec::new();
        for item in items {
            let Some(fields) = self.usable_fields(crypto, agent, &item.item_id) else { continue };
            for f in fields.iter().filter(|f| looks_like_private_key(&f.value)) {
                if let Some(blob) = private_key(&f.value).ok().as_ref().and_then(public_blob) {
                    out.push((blob, item.title.clone(), item.item_id.clone()));
                }
            }
        }
        out
    }

    /// `data` signed for agent `agent_id` with the key of Vault item `item_id` whose public
    /// blob is `blob`, `flags` as the agent protocol gives them. Whether it may is asked
    /// again now (the item removed, or the agent pruned, a moment ago holds), and each
    /// signature is kept in the audit log.
    pub fn vault_sign(&self, agent_id: &str, item_id: &str, blob: &[u8], data: &[u8], flags: u32) -> Result<Vec<u8>, String> {
        let agent = self.db.get_agent_by_id(agent_id).map_err(|_| "the agent is no longer kept".to_owned())?;
        let backend = self.vault.backend.read().unwrap();
        let Backend::Legacy(crypto) = &*backend else {
            let tree = &agent.manifest.tree_id;
            let actor = &agent.manifest.handle;
            let reply = backend.call(Call::SshSign {
                tree: tree.clone(), item: item_id.to_owned(), blob: blob.to_vec(), data: data.to_vec(), flags, reported_actor: actor.clone(),
            });
            drop(backend);
            return match reply {
                Ok(Reply::Signature(signature)) if self.db.get_agent_by_id(agent_id).is_ok() => Ok(signature),
                Ok(_) => Err("The Vault could not return the signature.".into()),
                Err((code, message)) => {
                    if code == "vault_unshared" {
                        self.vault_share_refused(tree, actor, item_id);
                    }
                    Err(message)
                }
            };
        };
        let fields = self.usable_fields(crypto, &agent, item_id).ok_or("the key is no longer in the agent’s project’s Vault")?;
        for f in fields.iter().filter(|f| looks_like_private_key(&f.value)) {
            let Ok(key) = private_key(&f.value) else { continue };
            if public_blob(&key).as_deref() != Some(blob) {
                continue;
            }
            let signature = olo_ssh_sign::sign(&key, data, flags)?;
            // (Asked again with it made: the item removed, or the agent pruned, while it was
            // being made holds. And a signature the audit log doesn't keep isn't given.)
            let still = self.db.get_agent_by_id(agent_id).ok().and_then(|now| self.usable_fields(crypto, &now, item_id));
            if !still.is_some_and(|now| now.iter().any(|g| g.key == f.key)) {
                return Err("the key is no longer in the agent’s project’s Vault".into());
            }
            let weak = olo_ssh_sign::weak_algorithm(&key);
            self.db
                .record_audit(
                    None,
                    "vault_ssh_sign",
                    &format!("{}/{}", agent.manifest.tree_id, agent.manifest.handle),
                    serde_json::json!({ "item_id": item_id, "field": f.key, "weak_algorithm": weak }),
                )
                .map_err(|_| "the signature couldn’t be kept in the audit log, so it isn’t given".to_owned())?;
            return Ok(signature);
        }
        Err("the item has no such key".into())
    }

    /// The agent a screen is for, as (tree, handle): the agent that started it.
    pub(crate) fn screen_owner(&self, screen_id: &str) -> Option<(String, String)> {
        let (_, run) = screen_id.rsplit_once('@')?;
        self.endpoints.all().into_iter().find(|ep| ep.run.file_name().is_some_and(|n| n.to_string_lossy() == run)).map(|ep| (ep.tree_id.clone(), ep.handle.clone()))
    }
}
