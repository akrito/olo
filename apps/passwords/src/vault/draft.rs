//! The store worker keeps a single unfinished edit across locks. The
//! vault file and the kit's saved window state contain none of it.
use super::*;
use crate::edit::Editor;

pub(crate) struct Draft {
    pub id: [u8; 16],
    pub generation: u64,
    pub ciphertext: Vec<u8>,
}

impl Draft {
    fn purpose(id: &[u8; 16], generation: u64) -> Vec<u8> {
        [b"olo-passwords-draft-v1\0".as_slice(), id, &generation.to_le_bytes()].concat()
    }

    pub fn seal(vault: &Vault, generation: u64, editor: &Editor) -> Option<Self> {
        let id = *vault.protected.as_ref()?.header.id();
        let mut plain = Zeroizing::new(Vec::new());
        // The order of the vaults can change before the next open.
        let target = vault.data.vaults.get(editor.vault).map(|v| &v.id);
        serde_json::to_writer(&mut *plain, &(target, editor)).expect("writing an edit to memory");
        Some(Self { id, generation, ciphertext: sealed::encrypt(&vault.key, &Self::purpose(&id, generation), &plain) })
    }

    pub fn restore(&self, vault: &Vault, generation: u64) -> Option<Editor> {
        if self.id != vault.id() || self.generation >= generation {
            return None;
        }
        let bytes = sealed::decrypt(&vault.key, &Self::purpose(&self.id, self.generation), &self.ciphertext)?;
        let (target, mut editor): (Option<String>, Editor) = serde_json::from_slice(&bytes).ok()?;
        let index = |id: &str| vault.data.vaults.iter().position(|v| v.id == id);
        editor.vault = index(target.as_deref()?)?;
        editor.base_vault = editor.base.as_ref().and_then(|b| index(&b.vault_id)).unwrap_or(editor.vault);
        Some(editor)
    }
}
