//! TABV 2. The public prefix and the pending retirement digest are
//! authenticated by the key box. Each save authenticates that entire
//! header as well. Replacing the password never changes the key used
//! for attachments.

use super::*;
use std::{fs::File, io};

pub(super) const PREFIX: &[u8; 5] = b"TABV\x02";
pub(super) const HEADER: usize = 5 + 16 + 16 + 32 + 24 + 48;
pub(super) type Key = Zeroizing<[u8; 32]>;
pub(super) type Blob = [u8; 49];

pub(super) struct Store {
    pub header: Header,
    pub _lock: File,
}

#[derive(PartialEq, Eq)]
pub(super) struct Header([u8; HEADER]);

impl Header {
    pub fn read(bytes: &[u8]) -> io::Result<Self> {
        if !bytes.starts_with(PREFIX) || bytes.len() < HEADER + 24 + 16 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(bytes[..HEADER].try_into().unwrap()))
    }

    pub fn wrap(blob: &Blob, id: &[u8; 16], retire: &[u8; 32], key: &Key) -> Self {
        let mut h = [0; HEADER];
        h[..5].copy_from_slice(PREFIX);
        h[5..21].copy_from_slice(&blob[1..17]);
        h[21..37].copy_from_slice(id);
        h[37..69].copy_from_slice(retire);
        let (prefix, slot) = h.split_at_mut(69);
        slot.copy_from_slice(&encrypt(blob[17..].try_into().unwrap(), prefix, key.as_ref()));
        Self(h)
    }

    pub fn salt(&self) -> &[u8; 16] {
        self.0[5..21].try_into().unwrap()
    }

    pub fn id(&self) -> &[u8; 16] {
        self.0[21..37].try_into().unwrap()
    }

    pub fn retire(&self) -> &[u8; 32] {
        self.0[37..69].try_into().unwrap()
    }

    pub fn unwrap(&self, blob: &Blob) -> Option<Key> {
        if blob[0] != 1 || blob[1..17] != *self.salt() {
            return None;
        }
        let plain = decrypt(blob[17..].try_into().unwrap(), &self.0[..69], &self.0[69..])?;
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(&plain);
        Some(key)
    }

    pub fn encode(&self, key: &Key, plain: &[u8]) -> Vec<u8> {
        let mut bytes = self.0.to_vec();
        bytes.extend(encrypt(key, &self.0, plain));
        bytes
    }

    pub fn decode(&self, key: &Key, bytes: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        let data = bytes.strip_prefix(self.0.as_slice()).ok_or(io::ErrorKind::InvalidData)?;
        decrypt(key, &self.0, data).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    pub fn files_dir(&self, path: &Path) -> PathBuf {
        path.with_file_name(format!("passwords-files-{:032x}", u128::from_be_bytes(*self.id())))
    }

    pub fn attachment(&self, name: &str) -> Vec<u8> {
        [b"olo-attachment-v2\0".as_slice(), self.id(), name.as_bytes()].concat()
    }
}

pub(super) fn encrypt(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce = random::<24>();
    let mut bytes = nonce.to_vec();
    bytes.extend(XChaCha20Poly1305::new(key.into()).encrypt(&XNonce::from(nonce), Payload { msg: plain, aad }).expect("sealing"));
    bytes
}

pub(super) fn decrypt(key: &[u8; 32], aad: &[u8], bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (nonce, msg) = bytes.split_at_checked(24)?;
    XChaCha20Poly1305::new(key.into()).decrypt(&XNonce::try_from(nonce).ok()?, Payload { msg, aad }).ok().map(Zeroizing::new)
}
