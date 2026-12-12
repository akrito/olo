//! A release key can also be a perfectly good SSH key. Match the public
//! identity as well as the Vault item so a second import cannot offer it.

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair, ML_DSA_87_SIGNING, PqdsaKeyPair, RsaKeyPair};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use olo_armada_proto::{VaultFieldPayload, VaultReleaseRole};
use zeroize::Zeroizing;

use crate::agent_keys::put;
use crate::vault_store::VaultError;

pub(super) fn ssh_identity(fields: &[VaultFieldPayload], role: VaultReleaseRole) -> Result<Option<Vec<u8>>, VaultError> {
    let mut keys = fields.iter().filter(|field| olo_ssh_sign::looks_like_private_key(&field.value));
    let (Some(key), None) = (keys.next(), keys.next()) else {
        return Err(VaultError::Invalid("Choose an item with exactly one private key."));
    };
    let invalid = || VaultError::Invalid("This item needs a PKCS#8 private key that matches the release role.");
    let body = key.value.trim().strip_prefix("-----BEGIN PRIVATE KEY-----").and_then(|s| s.strip_suffix("-----END PRIVATE KEY-----")).ok_or_else(invalid)?;
    let mut encoded = Zeroizing::new(String::with_capacity(body.len()));
    for word in body.split_ascii_whitespace() {
        encoded.push_str(word);
    }
    let mut der = Zeroizing::new(Vec::with_capacity(encoded.len()));
    STANDARD.decode_vec(encoded.as_bytes(), &mut der).map_err(|_| invalid())?;

    let mut blob = Vec::new();
    match role {
        VaultReleaseRole::Crx => {
            let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| invalid())?;
            let public = key.public_key();
            let n = public.modulus().big_endian_without_leading_zero();
            if n.len() != 512 || n[0] < 128 {
                return Err(VaultError::Invalid("Olo requires a 4096-bit RSA key for its Chrome extension."));
            }
            put(&mut blob, b"ssh-rsa");
            // SSH encodes both positive integers as signed mpints.
            for bytes in [public.exponent().big_endian_without_leading_zero(), n] {
                if bytes[0] >= 128 {
                    put(&mut blob, &[&[0][..], bytes].concat());
                } else {
                    put(&mut blob, bytes);
                }
            }
        }
        VaultReleaseRole::Ed25519 => {
            let key = Ed25519KeyPair::from_pkcs8(&der).map_err(|_| invalid())?;
            put(&mut blob, b"ssh-ed25519");
            put(&mut blob, key.public_key().as_ref());
        }
        VaultReleaseRole::MlDsa87 => {
            PqdsaKeyPair::from_pkcs8(&ML_DSA_87_SIGNING, &der).map_err(|_| invalid())?;
            return Ok(None);
        }
    }
    Ok(Some(blob))
}
