//! Chooses the Vault backend for this daemon. Only a root-owned installation
//! record can switch off the legacy store.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, mpsc};
use std::time::Duration;

use olo_armada_proto::{EventKind, ServerPush, VaultStorage, now_ms};

use crate::engine::ArmadaEngine;
use crate::vault::VaultCrypto;
use crate::vault_wire::{self, Call, Installation, Reply};

pub(crate) type Refusal = (String, String);

pub(crate) enum Backend {
    Legacy(VaultCrypto),
    Moving(Installation),
    Service(Installation),
    Unavailable,
}

pub(crate) struct Vault {
    pub(crate) backend: RwLock<Backend>,
    wake: mpsc::SyncSender<()>,
    pub(crate) service_update: AtomicBool,
}

impl Vault {
    pub(crate) fn open(state: &Path, home: &Path, was_moved: bool) -> std::io::Result<(Self, mpsc::Receiver<()>)> {
        let backend = match installation_for(state) {
            Ok(Some(installation)) => Backend::Moving(installation),
            Err(why) if state == home.join(".local/state/olo-armada") => {
                tracing::warn!("Could not read the Vault configuration: {why}");
                Backend::Unavailable
            }
            _ if was_moved => Backend::Unavailable,
            _ => Backend::Legacy(VaultCrypto::open(state).map_err(std::io::Error::other)?),
        };
        let (wake, receiver) = mpsc::sync_channel(1);
        if matches!(backend, Backend::Moving(_)) {
            let _ = wake.try_send(());
        }
        Ok((Self { backend: RwLock::new(backend), wake, service_update: AtomicBool::new(false) }, receiver))
    }

    pub(crate) fn activate(&self, state: &Path) -> Result<(), Refusal> {
        let mut backend = self.backend.write().unwrap();
        if !matches!(*backend, Backend::Moving(_)) {
            let installation = installation_for(state).map_err(|_| unavailable())?
                .ok_or_else(|| ("vault_setup_required".into(), "Set Up has not installed the Vault service for this daemon.".into()))?;
            *backend = Backend::Moving(installation);
        }
        self.wake();
        Ok(())
    }

    pub(crate) fn wake(&self) {
        let _ = self.wake.try_send(());
    }

}

impl Backend {
    pub(crate) fn storage(&self) -> VaultStorage {
        match self {
            Self::Legacy(_) => VaultStorage::Legacy,
            Self::Moving(_) => VaultStorage::Moving,
            Self::Service(_) => VaultStorage::Service,
            Self::Unavailable => VaultStorage::Unavailable,
        }
    }

    pub(crate) fn call(&self, request: Call) -> Result<Reply, Refusal> {
        match self {
            Self::Service(installation) => call(installation, request),
            Self::Moving(_) => Err(("vault_moving".into(), "Armada is moving this host’s Vault. Try again when the move finishes.".into())),
            Self::Unavailable => Err(unavailable()),
            Self::Legacy(_) => {
                let why = match request {
                    Call::PublicKey { .. } | Call::SigningGrant { .. } | Call::SignRelease { .. } => "Release signing requires the Vault service. A legacy Vault offers release keys to SSH.",
                    Call::Reserve { .. } => "Set up the Vault service before importing a release key. A legacy Vault cannot keep it out of SSH.",
                    Call::AllowSsh { .. } => "Only the Vault service keeps release key fingerprints for SSH. This host still uses the legacy Vault.",
                    _ => "Set up the Vault service to share individual items.",
                };
                Err(("vault_setup_required".into(), why.into()))
            }
        }
    }
}

fn installation_for(state: &Path) -> std::io::Result<Option<Installation>> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    #[cfg(test)]
    if state.join("v.sock").exists() {
        return Ok(Some(Installation { daemon_uid: uid, vault_uid: uid, state_dir: state.to_owned() }));
    }
    Ok(Installation::active()?.filter(|installed| installed.daemon_uid == uid && installed.state_dir == state))
}

fn call(installation: &Installation, request: Call) -> Result<Reply, Refusal> {
    match installation.connect().and_then(|stream| vault_wire::ask(stream, request)) {
        Ok(Reply::Refused { code, message }) => Err((code, message)),
        Ok(reply) => Ok(reply),
        Err(why) => {
            tracing::debug!("Vault connection failed: {why}");
            Err(unavailable())
        }
    }
}

pub(crate) fn unavailable() -> Refusal {
    ("vault_unavailable".into(), "The Vault service is unavailable.".into())
}

pub(crate) fn worker(engine: &Arc<ArmadaEngine>, receiver: mpsc::Receiver<()>) -> std::io::Result<()> {
    let weak = Arc::downgrade(engine);
    std::thread::Builder::new().name("vault".into()).spawn(move || {
        let mut next: Option<i64> = None;
        let mut retry: Option<Duration> = None;
        loop {
            let wait = retry.or_else(|| next.map(|end| Duration::from_millis(end.saturating_sub(now_ms()).max(0) as u64)));
            match wait {
                Some(delay) => {
                    if let Err(mpsc::RecvTimeoutError::Disconnected) = receiver.recv_timeout(delay) {
                        break;
                    }
                }
                None if receiver.recv().is_err() => break,
                None => {}
            }
            let Some(engine) = weak.upgrade() else { break };
            let moving = {
                let backend = engine.vault.backend.read().unwrap();
                match &*backend {
                    Backend::Moving(installation) => Some(installation.clone()),
                    Backend::Unavailable if retry.is_some() => installation_for(&engine.state_dir).ok().flatten(),
                    _ => None,
                }
            };
            if let Some(installation) = moving {
                if retry.is_none() {
                    engine.broadcast_vaults();
                }
                let result = match call(&installation, Call::Check) {
                    Ok(Reply::Build(build)) => {
                        let current = build.is_some() && build == crate::engine::own_build_sha256();
                        engine.vault.service_update.store(!current, Ordering::Release);
                        engine.db.move_legacy_vault(|key, rows| {
                            let stream = installation.connect()?;
                            stream.set_read_timeout(Some(Duration::from_secs(120)))?;
                            vault_wire::move_legacy(stream, key, rows)
                        })
                    }
                    _ => Err(crate::vault_store::VaultError::Invalid("The Vault service is unavailable.")),
                };
                if let Err(why) = result {
                    *engine.vault.backend.write().unwrap() = Backend::Unavailable;
                    if retry.is_none() {
                        tracing::warn!("Armada could not move the Vault: {why}");
                        engine.broadcast_vaults();
                    }
                    retry = Some((retry.unwrap_or(Duration::from_millis(500)) * 2).min(Duration::from_secs(60)));
                    continue;
                }
                *engine.vault.backend.write().unwrap() = Backend::Service(installation);
                engine.broadcast_vaults();
            }
            retry = None;
            let expired = engine.vault.backend.read().unwrap().call(Call::Expire);
            match expired {
                Ok(Reply::Expired { items, next: end }) => {
                    let mut trees = std::collections::BTreeSet::new();
                    for item in items {
                        let _ = engine.emit(
                            &item.tree_id, None, None, EventKind::DaemonNotice,
                            format!("Sharing expired for Vault item {}.", item.item_id),
                            serde_json::json!({ "vault_share_expired": item.item_id }), None,
                        );
                        trees.insert(item.tree_id);
                    }
                    for tree in trees {
                        if let Ok(snapshot) = engine.build_vault_snapshot(&tree, false) {
                            engine.broadcast(ServerPush::VaultUpdated(snapshot));
                        }
                    }
                    next = end;
                }
                _ => {
                    let mut backend = engine.vault.backend.write().unwrap();
                    if matches!(*backend, Backend::Service(_)) {
                        *backend = Backend::Unavailable;
                        drop(backend);
                        engine.broadcast_vaults();
                        retry = Some(Duration::from_secs(1));
                    }
                    next = None;
                }
            }
        }
    })?;
    Ok(())
}
