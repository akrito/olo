//! A release key can also be a perfectly good SSH key. Match the public
//! identity as well as the Vault item so a second import cannot offer it.

use aws_lc_rs::digest::{Digest, SHA256};
use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair, ML_DSA_87_SIGNING, PqdsaKeyPair, RSA_PKCS1_SHA256, RsaKeyPair};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use olo_armada_proto::{VaultFieldPayload, VaultReleaseRole};
use zeroize::Zeroizing;

use crate::agent_keys::put;
use crate::vault_store::VaultError;

pub(super) enum Key {
    Crx(RsaKeyPair),
    Ed(Ed25519KeyPair),
    Ml(PqdsaKeyPair),
}

pub(super) fn open(fields: &[VaultFieldPayload], role: VaultReleaseRole) -> Result<Key, VaultError> {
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

    match role {
        VaultReleaseRole::Crx => {
            let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| invalid())?;
            let public = key.public_key();
            let n = public.modulus().big_endian_without_leading_zero();
            if n.len() != 512 || n[0] < 128 {
                return Err(VaultError::Invalid("Olo requires a 4096-bit RSA key for its Chrome extension."));
            }
            Ok(Key::Crx(key))
        }
        VaultReleaseRole::Ed25519 => Ed25519KeyPair::from_pkcs8(&der).map(Key::Ed).map_err(|_| invalid()),
        VaultReleaseRole::MlDsa87 => PqdsaKeyPair::from_pkcs8(&ML_DSA_87_SIGNING, &der).map(Key::Ml).map_err(|_| invalid()),
    }
}

impl Key {
    pub(super) fn ssh_identity(&self) -> Option<Vec<u8>> {
        let mut blob = Vec::new();
        match self {
            Self::Crx(key) => {
                let public = key.public_key();
                let n = public.modulus().big_endian_without_leading_zero();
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
            Self::Ed(key) => {
                put(&mut blob, b"ssh-ed25519");
                put(&mut blob, key.public_key().as_ref());
            }
            Self::Ml(_) => return None,
        }
        Some(blob)
    }

    pub(super) fn spki(&self) -> Result<PublicKeyX509Der<'static>, VaultError> {
        match self {
            Self::Crx(key) => key.public_key().as_der(),
            Self::Ed(key) => key.public_key().as_der(),
            Self::Ml(key) => key.public_key().as_der(),
        }
        .map_err(|_| VaultError::Crypto)
    }

    pub(super) fn sign(&self, input: &[u8]) -> Result<Vec<u8>, VaultError> {
        match self {
            Self::Crx(key) => {
                // Chrome hashes the prefix, SignedData length, SignedData and ZIP once.
                let digest = Digest::import_less_safe(input, &SHA256).map_err(|_| VaultError::Sign)?;
                let mut bytes = vec![0; key.public_modulus_len()];
                key.sign_digest(&RSA_PKCS1_SHA256, &digest, &mut bytes).map_err(|_| VaultError::Sign)?;
                Ok(bytes)
            }
            Self::Ed(key) => Ok(key.sign(input).as_ref().to_vec()),
            Self::Ml(key) => {
                let mut bytes = vec![0; ML_DSA_87_SIGNING.signature_len()];
                let n = key.sign(input, &mut bytes).map_err(|_| VaultError::Sign)?;
                bytes.truncate(n);
                Ok(bytes)
            }
        }
    }
}
