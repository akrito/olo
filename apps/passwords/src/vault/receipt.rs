//! An approved send can finish after Close. Give that send a one-use
//! key and keep only its sealed key in the vault. The thread can finish
//! its receipt without keeping the vault open.
use super::*;
use std::{fs, io};

const KEY: &[u8] = b"olo-passwords/sync-key/1";
const RESULT: &[u8] = b"olo-passwords/sync-result/1";

pub(crate) struct Receipt {
    file: PathBuf,
    id: [u8; 16],
    key: sealed::Key,
    // A second process must not read the pending key before the send
    // has finished replacing passwords.sync.
    _lock: fs::File,
}

impl Receipt {
    pub fn write(self, changes: &[Change]) -> io::Result<()> {
        // Pulls can be planned again. Keep the replies with the remote
        // ids, revisions and archive states, in the order they arrived.
        let sent: Vec<_> =
            changes.iter().filter(|c| matches!(c, Change::VaultMade { .. } | Change::VaultEdited { .. } | Change::VaultDeleted { .. } | Change::Pushed { .. } | Change::Buried(_))).collect();
        let plain = Zeroizing::new(serde_json::to_vec(&sent)?);
        let bytes = sealed::encrypt(&self.key, &[RESULT, &self.id].concat(), &plain);
        migrate::save(&self.file, &bytes)
    }
}

impl Vault {
    pub(crate) fn prepare_send(&mut self) -> Result<Option<Receipt>> {
        let Some(store) = &self.protected else { return Ok(None) };
        let id = self.id();
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(&mut key[..]).map_err(|e| fail(e.to_string()))?;
        let lock = store._lock.try_clone().map_err(|e| fail(e.to_string()))?;
        self.data.sync_key = Some(sealed::encrypt(&self.key, &[KEY, &id].concat(), &key[..]));
        self.save()?;
        Ok(Some(Receipt { file: self.file.with_extension("sync"), id, key, _lock: lock }))
    }

    fn sent_changes(&self, wrapped: &[u8]) -> io::Result<Vec<Change>> {
        let id = self.id();
        let key = sealed::decrypt(&self.key, &[KEY, &id].concat(), wrapped).ok_or(io::ErrorKind::InvalidData)?;
        let bytes = migrate::read(&self.file.with_extension("sync"))?;
        let plain = sealed::decrypt(key.as_slice().try_into().map_err(|_| io::ErrorKind::InvalidData)?, &[RESULT, &id].concat(), &bytes).ok_or(io::ErrorKind::InvalidData)?;
        Ok(serde_json::from_slice(&plain)?)
    }

    pub(super) fn record_send(&mut self) {
        if let Some(wrapped) = &self.data.sync_key {
            self.sync_lost = match self.sent_changes(wrapped) {
                Ok(changes) => self.apply(changes).is_err(),
                Err(_) => true,
            };
        }
    }

    pub(super) fn save_sync(&mut self) -> Result<()> {
        // Save the ids and forget the receipt together. A crash before
        // this save leaves both files intact for the next open. After
        // the save even a leftover receipt cannot be read a second time.
        let retire = self.data.sync_key.take().is_some();
        self.save()?;
        if retire {
            let _ = fs::remove_file(self.file.with_extension("sync"));
        }
        Ok(())
    }
}
