use super::*;
use crate::vault_backend::{Backend, Refusal, unavailable};
use crate::vault_store::{FieldUse, VaultAccess};
use crate::vault_wire::{Call, Reply};
use olo_armada_proto::{VaultItemSummary, VaultShare, VaultStorage};

impl ArmadaEngine {
    pub(super) fn vault_request(&self, caller: &CallerContext, req: Request) -> Result<ResponseData, Refusal> {
        let agent = self.resolve_caller_agent(caller)?;
        let access = VaultAccess {
            reported_actor: agent.as_ref().map(|a| a.manifest.handle.as_str()).or_else(|| caller.user.as_ref().map(|u| u.handle.as_str())).filter(|name| !name.trim().is_empty())
                .unwrap_or("a person").to_owned(),
            agent: agent.is_some(),
        };
        match req {
            Request::VaultActivate => {
                self.vault.activate(&self.state_dir)?;
                Ok(ResponseData::Ok)
            }
            Request::VaultList { tree_id, from_shell, .. } => {
                let mut snap = self.build_vault_snapshot(&tree_id, access.agent)?;
                if from_shell && snap.storage == VaultStorage::Legacy {
                    if access.agent {
                        if let Some(became) = snap.became_shared.as_mut() {
                            became.shell_told = true;
                        }
                    } else {
                        snap.became_shared = self.db.vault_became_shared_for_shell(&tree_id).map_err(|e| e.refusal())?;
                    }
                }
                Ok(ResponseData::VaultSnapshot(snap))
            }
            Request::VaultImport { tree_id, title, category, url, username, source_op_ref, fields, share } => {
                if caller.wire.is_some_and(|wire| wire < olo_armada_proto::VAULT_SHARED_WIRE) {
                    let words = if matches!(*self.vault.backend.read().unwrap(), Backend::Legacy(_)) {
                        "This host’s Vault is now shared with every agent of a project. Update Olo Agent Armada on this computer to add to it."
                    } else {
                        "Update Olo Agent Armada on this computer to add to the Vault."
                    };
                    return Err(("vault_client_too_old".into(), words.into()));
                }
                if access.agent && (source_op_ref.as_deref().is_some_and(|s| !s.trim().is_empty()) || share != VaultShare::On) {
                    return Err(("vault_forbidden".into(), "Only people can import from a password store or choose how an item is shared.".into()));
                }
                if title.trim().is_empty() {
                    return Err(("invalid_request".into(), "An item in the Vault needs a title.".into()));
                }
                if matches!(share, VaultShare::Until(_)) {
                    return Err(("invalid_request".into(), "Set a share duration after adding the item.".into()));
                }
                let at = now_ms();
                let creator = agent.as_ref().map(|a| a.agent_id.as_str());
                let summary = VaultItemSummary {
                    item_id: olo_armada_proto::short_id("vi"),
                    tree_id: tree_id.clone(),
                    title: title.trim().to_owned(),
                    category: if category.trim().is_empty() { "LOGIN".into() } else { category.trim().to_owned() },
                    url: url.filter(|s| !s.trim().is_empty()),
                    username: username.filter(|s| !s.trim().is_empty()),
                    source_op_ref: source_op_ref.filter(|s| !s.trim().is_empty()),
                    field_keys: fields.iter().map(|f| f.key.clone()).collect(),
                    created_by: access.reported_actor,
                    created_at: at,
                    updated_at: at,
                    added_by_agent: access.agent,
                    share,
                };
                let summary = {
                    let backend = self.vault.backend.read().unwrap();
                    if let Backend::Legacy(crypto) = &*backend {
                        if share != VaultShare::On {
                            return Err(("vault_setup_required".into(), "Set up the Vault service before adding an unshared item.".into()));
                        }
                        let sealed = crypto.seal_fields(&tree_id, &summary.item_id, &fields).map_err(|e| ("vault_crypto".into(), e))?;
                        self.db.upsert_vault_item(
                            &summary.item_id, &tree_id, &summary.title, &summary.category, summary.url.as_deref(), summary.username.as_deref(),
                            summary.source_op_ref.as_deref(), &summary.field_keys, &sealed, (&summary.created_by, creator),
                        ).map_err(|e| e.refusal())?
                    } else {
                        if !self.db.has_tree(&tree_id).map_err(|e| e.refusal())? {
                            return Err(("not_found".into(), format!("This host has no project `{tree_id}`.")));
                        }
                        let Reply::Added(item) = backend.call(Call::Add { item: summary, creator: creator.map(str::to_owned), fields })? else { return Err(unavailable()) };
                        item
                    }
                };
                let _ = self.db.record_audit(
                    caller.user.as_ref(), if summary.source_op_ref.is_some() { "vault_import" } else { "vault_add" },
                    &format!("{}/{}", summary.tree_id, summary.item_id),
                    serde_json::json!({ "by": summary.created_by }),
                );
                self.broadcast_vault(&tree_id);
                Ok(ResponseData::VaultItem(summary))
            }
            Request::VaultRemove { tree_id, item_id } => self.remove_vault_items(caller, agent.as_ref(), &tree_id, vec![item_id]),
            Request::VaultRemoveMany { tree_id, item_ids } => self.remove_vault_items(caller, agent.as_ref(), &tree_id, item_ids),
            Request::VaultReserve { tree_id, item_id, role } => {
                let request = Call::Reserve { tree: tree_id, item: item_id, role, access };
                let Reply::Reserved(ssh_fingerprint) = self.vault.backend.read().unwrap().call(request)? else { return Err(unavailable()) };
                Ok(ResponseData::VaultReserved { ssh_fingerprint })
            }
            Request::VaultAllowSsh { fingerprint } => {
                let request = Call::AllowSsh { fingerprint, access };
                if !matches!(self.vault.backend.read().unwrap().call(request)?, Reply::Ok) {
                    return Err(unavailable());
                }
                Ok(ResponseData::Ok)
            }
            Request::VaultShare { tree_id, item_ids, share } => {
                let request = Call::ShareMany { tree: tree_id.clone(), items: item_ids, share, reported_actor: access.reported_actor };
                if !matches!(self.vault.backend.read().unwrap().call(request)?, Reply::Ok) {
                    return Err(unavailable());
                }
                self.vault.wake();
                self.broadcast_vault(&tree_id);
                Ok(ResponseData::Ok)
            }
            Request::VaultGrant { .. } | Request::VaultRevoke { .. } => Err((
                "vault_shares_gone".into(), "Update Olo Agent Armada on this computer to manage project shares.".into(),
            )),
            Request::VaultRead { tree_id, item_id, field, .. } => {
                let mut detail = self.read_vault(&tree_id, &item_id, field.as_deref(), &access, FieldUse::Read)?;
                if field.is_none() {
                    return Ok(ResponseData::VaultItemDetail(detail));
                }
                let mut found = detail.fields.pop().ok_or_else(field_missing)?;
                Ok(ResponseData::VaultSecret(VaultSecretValue {
                    item_id: detail.item.item_id, title: detail.item.title, field: std::mem::take(&mut found.key), value: std::mem::take(&mut found.value),
                }))
            }
            _ => Err(("invalid_request".into(), "Unknown Vault request.".into())),
        }
    }

    fn remove_vault_items(&self, caller: &CallerContext, agent: Option<&StoredAgent>, tree: &str, mut ids: Vec<String>) -> Result<ResponseData, Refusal> {
        ids.sort_unstable();
        ids.dedup();
        {
            let backend = self.vault.backend.read().unwrap();
            if matches!(*backend, Backend::Legacy(_)) {
                let creator = agent.map(|a| (a.agent_id.as_str(), a.manifest.handle.as_str()));
                self.db.remove_vault_items(tree, &ids, creator)?;
            } else {
                let request = Call::RemoveMany { tree: tree.to_owned(), items: ids.clone(), creator: agent.map(|a| a.agent_id.clone()) };
                if !matches!(backend.call(request)?, Reply::Ok) {
                    return Err(unavailable());
                }
            }
        }
        for id in ids {
            let _ = self.db.record_audit(caller.user.as_ref(), "vault_remove", &format!("{tree}/{id}"), serde_json::json!({ "agent": agent.map(|a| &a.manifest.handle) }));
        }
        self.vault.wake();
        self.broadcast_vault(tree);
        Ok(ResponseData::Ok)
    }

    pub(super) fn read_vault(&self, tree: &str, item: &str, field: Option<&str>, access: &VaultAccess, use_for: FieldUse) -> Result<VaultItemDetail, Refusal> {
        let backend = self.vault.backend.read().unwrap();
        if let Backend::Legacy(crypto) = &*backend {
            let stored = self.db.get_vault_item(tree, item).map_err(|_| ("not_found".into(), format!("This project’s Vault has no item `{item}`.")))?;
            let fields = crypto.unseal_fields(tree, item, &stored.sealed_fields).map_err(|e| ("vault_crypto".into(), e))?;
            let fields = crate::vault::without_private_keys(fields);
            if access.agent {
                let _ = self.db.record_audit(None, "vault_read", &format!("{tree}/{item}"), serde_json::json!({ "agent": access.reported_actor, "field": field }));
            }
            let fields = match field {
                Some(field) => vec![crate::vault::field_named(fields, field).ok_or_else(field_missing)?],
                None => fields,
            };
            let mut summary = stored.summary;
            summary.field_keys = fields.iter().map(|f| f.key.clone()).collect();
            return Ok(VaultItemDetail { item: summary, fields });
        }
        let reply = backend.call(Call::Read {
            tree: tree.to_owned(), item: item.to_owned(), field: field.map(str::to_owned), access: access.clone(), use_for,
        });
        drop(backend);
        match reply {
            Ok(Reply::Read(detail)) => Ok(detail),
            Ok(_) => Err(unavailable()),
            Err(error) => {
                if error.0 == "vault_unshared" {
                    self.vault_share_refused(tree, &access.reported_actor, item);
                }
                Err(error)
            }
        }
    }

    pub(super) fn vault_share_refused(&self, tree: &str, actor: &str, item: &str) {
        let _ = self.emit(tree, None, None, EventKind::DaemonNotice, format!("Vault item {item} is unshared. The service refused a request from {actor}."), serde_json::json!({ "vault_share_refused": item }), None);
    }

    pub(crate) fn build_vault_snapshot(&self, tree: &str, agent: bool) -> Result<VaultSnapshot, Refusal> {
        let backend = self.vault.backend.read().unwrap();
        let mut storage = backend.storage();
        let (items, became_shared) = match &*backend {
            Backend::Legacy(_) => (self.db.list_vault_items(tree).map_err(|e| e.refusal())?, self.db.vault_became_shared(tree).map_err(|e| e.refusal())?),
            Backend::Service(_) => match backend.call(Call::List { tree: tree.to_owned(), agent }) {
                Ok(Reply::List(items)) => (items, None),
                Ok(_) => return Err(unavailable()),
                Err((code, _)) if code == "vault_unavailable" => {
                    storage = VaultStorage::Unavailable;
                    (Vec::new(), None)
                }
                Err(why) => return Err(why),
            },
            _ => (Vec::new(), None),
        };
        let service_update = storage == VaultStorage::Service && self.vault.service_update.load(std::sync::atomic::Ordering::Acquire);
        Ok(VaultSnapshot { service_update, tree_id: tree.to_owned(), owner_handle: self.tree_owner_handle(tree), items, shared_with_project: true, became_shared, storage })
    }

    fn broadcast_vault(&self, tree: &str) {
        if let Ok(snapshot) = self.build_vault_snapshot(tree, false) {
            self.broadcast(ServerPush::VaultUpdated(snapshot));
        }
    }

    pub(crate) fn broadcast_vaults(&self) {
        let trees = self.db.list_trees().unwrap_or_default();
        if trees.is_empty() {
            self.broadcast_vault("");
        }
        for tree in trees {
            self.broadcast_vault(&tree.tree_id);
        }
    }
}

fn field_missing() -> Refusal {
    ("vault_field_forbidden".into(), "The chosen Vault field is missing or is an SSH key. Use SSH keys through the agent’s SSH agent.".into())
}
