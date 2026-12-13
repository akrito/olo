//! The key that seals the working key in Passwords. Neither the login
//! keyring nor PAM needs this key.

use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use zeroize::Zeroizing;

/// Read the public salt from passwords.vault. For a new or legacy store
/// each caller proposes a salt. Passwords commits one with the new file.
/// A caller that lost that race must derive again with the committed salt.
pub fn vault_salt(path: &Path) -> io::Result<[u8; 16]> {
    let mut salt = [0; 16];
    match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(mut file) => {
            if !file.metadata()?.is_file() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut header = [0; 5];
            file.read_exact(&mut header)?;
            match &header {
                b"TABV\x02" => {
                    file.read_exact(&mut salt)?;
                    return Ok(salt);
                }
                b"TABV\x01" if file.metadata()?.len() >= 5 + 24 + 16 => {}
                _ if header.starts_with(b"TABV") && header[4] > 2 => return Err(io::ErrorKind::Unsupported.into()),
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    getrandom::fill(&mut salt).map_err(|_| io::Error::other("no random salt"))?;
    Ok(salt)
}

/// Derive on a worker after password verification. Only the private
/// connection may carry the result. Version 1 fixes the domain and
/// Argon2id profile for TABV 2. The version byte precedes the 16-byte
/// salt and 32-byte key. Keep the result in memory and wipe it after use.
pub fn vault_key(password: &[u8], salt: [u8; 16]) -> Zeroizing<[u8; 49]> {
    use argon2::{Algorithm, Argon2, Block, Params, Version};
    let params = Params::new(65536, 3, 4, Some(32)).expect("fixed Argon2id profile");
    let mut memory = Zeroizing::new(vec![Block::default(); params.block_count()]);
    let mut blob = Zeroizing::new([0; 49]);
    blob[0] = 1;
    blob[1..17].copy_from_slice(&salt);
    let domain_salt = [b"olo-passwords-v2\0".as_slice(), &salt].concat();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into_with_memory(password, &domain_salt, &mut blob[17..], memory.as_mut_slice())
        .expect("fixed salt, output and memory sizes");
    blob
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;
    use std::fs;

    #[test]
    fn version_one_opens_the_same_vault_after_an_upgrade() {
        let salt = std::array::from_fn(|i| i as u8);
        let blob = vault_key(b"sam", salt);
        assert_eq!(blob[0], 1);
        assert_eq!(blob[1..17], salt);
        assert_eq!(format!("{:x}", sha2::Sha256::digest(&blob[17..])), "9a9fe6b738b08faddfd91dc748da2b780800148459f16ca89a5cba4d751a2ab6");
    }

    #[test]
    fn only_an_existing_v2_salt_fixes_the_password_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwords.vault");
        let first = vault_salt(&path).unwrap();
        assert!(!path.exists());
        let old = [b"TABV\x01".as_slice(), &[7; 40]].concat();
        fs::write(&path, &old).unwrap();
        assert_ne!(vault_salt(&path).unwrap(), first);
        assert_eq!(fs::read(&path).unwrap(), old);
        let new = [b"TABV\x02".as_slice(), &first, &[9; 180]].concat();
        fs::write(&path, &new).unwrap();
        assert_eq!(vault_salt(&path).unwrap(), first);
        for bad in [b"TABV\x01".as_slice(), b"TABV\x02".as_slice(), b"TABV\x03", b"oops"] {
            fs::write(&path, bad).unwrap();
            let kind = vault_salt(&path).unwrap_err().kind();
            assert_eq!(kind == io::ErrorKind::Unsupported, bad == b"TABV\x03", "the login prompt must distinguish a newer vault");
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(vault_salt(&link).is_err());
    }
}
