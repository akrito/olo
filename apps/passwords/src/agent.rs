//! Passwords is the session's SSH agent (Ben, 2026-11-05: "build and enable
//! by default ssh agent support in olo passwords so that the ssh keys in it
//! are available for use automatically"): the SSH keys kept in it sign for
//! ssh, git and the rest, natively (the agent protocol,
//! draft-miller-ssh-agent; RustCrypto's `ssh-key` to read keys and sign), no
//! `ssh-agent`, no key ever written out.
//!
//! The socket is `olo_xdg::ssh_agent_socket()` (olo-session sets
//! `SSH_AUTH_SOCK` to it as the session starts). Each request of a program
//! of the person's own (its uid checked) goes to Passwords as a keychain
//! request ([`Request::SshKeys`], [`Request::SshSign`]) carrying the
//! program's process, so it's answered as `op`'s are: once unlocked, a
//! signature once the person allowed that terminal session (or the
//! program, outside one), and the keys themselves only in the store's
//! worker ([`keys`], [`sign`]).

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use olo_keychain::{Incoming, Request, Response, SshKey};
use onepassword::{ItemFieldType, ItemState};

use crate::vault::Data;

// (The agent protocol's messages are read in `olo_keychain::agent`:
// Rex reads them the same way, for a host's terminals.)
use olo_keychain::agent::MAX_MESSAGE;

/// Listen on `path`, each request going to `deliver` (Passwords' UI
/// thread) and its answer back to the program that asked.
pub fn serve(path: &Path, deliver: impl Fn(Incoming) + Send + Sync + 'static) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    // (Left by a Passwords that ended: taken over.)
    if UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "another Passwords is the SSH agent here"));
    }
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let deliver = std::sync::Arc::new(deliver);
    std::thread::Builder::new().name("ssh-agent".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let deliver = deliver.clone();
            let _ = std::thread::Builder::new().name("ssh-agent client".into()).spawn(move || client(stream, &*deliver));
        }
    })?;
    Ok(())
}

/// The process at the other end of `stream`, if it's the person's own.
fn peer(stream: &UnixStream) -> Option<i32> {
    use std::os::fd::AsRawFd as _;
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED into a ucred of ours.
    let r = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) };
    // SAFETY: getuid can't fail.
    (r == 0 && cred.uid == unsafe { libc::getuid() }).then_some(cred.pid)
}

/// One program's conversation: requests answered in turn till it hangs up.
fn client(stream: UnixStream, deliver: &(impl Fn(Incoming) + ?Sized)) {
    let Some(pid) = peer(&stream) else { return };
    let caller = std::sync::Arc::new(stream);
    let mut stream = &*caller;
    let from = std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|c| c.trim().to_owned()).unwrap_or_else(|_| "a program".into());
    loop {
        let mut len = [0u8; 4];
        if stream.read_exact(&mut len).is_err() {
            return;
        }
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 || len > MAX_MESSAGE {
            return;
        }
        let mut msg = vec![0u8; len];
        if stream.read_exact(&mut msg).is_err() {
            return;
        }
        let ask = |request: Request| -> Option<Response> {
            let (incoming, stream) = Incoming::local(request, from.clone(), pid).ok()?;
            deliver(incoming.forwarded(caller.clone()));
            olo_keychain::read_reply(&stream)
        };
        if stream.write_all(&olo_keychain::agent::framed(olo_keychain::agent::answer(&msg, None, &ask))).is_err() {
            return;
        }
    }
}

// (Reading a key and what follows from it, and signing with it, are
// `olo_ssh_sign`'s: Olo Agent Armada's vault agents sign the same way.)
pub use olo_ssh_sign::{Derived, derived, private_key};

/// The fields 1Password lists beside SSH key field `f`, from [`Derived`]
/// `d`: "public key" and "fingerprint" (shown over it) and "key type"
/// (under it), by the ids and labels 1Password gives them (`op item get`
/// lists them; `op://vault/item/public key` reads one), in its section.
pub fn derived_fields_from(f: &onepassword::ItemField, d: &Derived) -> [onepassword::ItemField; 3] {
    let field = |id: &str, label: &str, value: &str| {
        let mut x = onepassword::ItemField::new(id, label, ItemFieldType::Text, value);
        x.section_id = f.section_id.clone();
        x
    };
    [field(PUBLIC_KEY, "public key", &d.public), field(FINGERPRINT, "fingerprint", &d.fingerprint), field(KEY_TYPE, "key type", &d.kind)]
}

/// The ids of [`derived_fields_from`]'s fields.
pub const PUBLIC_KEY: &str = "public_key";
pub const FINGERPRINT: &str = "fingerprint";
pub const KEY_TYPE: &str = "key_type";

/// Item `i`'s fields worked out from SSH key field `f` that it has none
/// of its own for (by id or label: one brought in with them keeps its
/// own).
pub fn derived_fields(i: &onepassword::Item, f: &onepassword::ItemField, d: &Derived) -> Vec<onepassword::ItemField> {
    derived_fields_from(f, d).into_iter().filter(|x| !i.fields.iter().any(|o| o.id == x.id || o.title.eq_ignore_ascii_case(&x.title))).collect()
}

/// Item `i`'s field `key` (an id, else a label) among those worked out
/// from its SSH key, for copying it and its reference and for `op read`.
pub fn derived_field(i: &onepassword::Item, key: &str) -> Option<onepassword::ItemField> {
    i.fields
        .iter()
        .filter(|f| f.field_type == ItemFieldType::SshKey && !f.value.is_empty())
        .filter_map(|f| derived(&f.value).map(|d| derived_fields(i, f, &d)))
        .flatten()
        .find(|x| x.id == key || x.title.eq_ignore_ascii_case(key))
}

#[cfg(test)]
pub(crate) use olo_ssh_sign::test_keys::{LOCKED_KEY, RSA_KEY};

/// The SSH keys in `data` (active items' SSH key fields), with each one's
/// item title, public key blob and field: the agent's identities.
fn ssh_fields(data: &Data) -> impl Iterator<Item = (&str, &onepassword::ItemField)> {
    data.entries
        .iter()
        .filter(|e| e.state == ItemState::Active)
        .flat_map(|e| e.item.fields.iter().filter(|f| f.field_type == ItemFieldType::SshKey && !f.value.is_empty()).map(move |f| (e.item.title.as_str(), f)))
}

/// What `SshKeys` answers: every SSH key Passwords can sign with.
pub fn keys(data: &Data) -> Vec<SshKey> {
    let mut out: Vec<SshKey> = Vec::new();
    for (title, f) in ssh_fields(data) {
        // (A key that can't be offered is said, by its item's name and
        // why: left out without a word, two of a person's three keys
        // were simply not there for a host, and nothing said so.)
        let key = match private_key(&f.value) {
            Ok(key) => key,
            Err(why) => {
                tracing::warn!(key = title, why, "an SSH key in Passwords can't be offered");
                continue;
            }
        };
        let Some(blob) = olo_ssh_sign::public_blob(&key) else { continue };
        let key = B64.encode(blob);
        if !out.iter().any(|k| k.key == key) {
            out.push(SshKey { key, comment: title.to_owned() });
        }
    }
    out
}

/// Result of [`sign`]: SSH-encoded signature, the key's item title, and an
/// optional warning label when the key uses a legacy/weak algorithm (e.g.
/// `RSA 2048-bit` or `DSA`). Signing always succeeds rather than locking the
/// user out.
#[derive(Debug, Clone)]
pub struct Signed {
    pub signature: Vec<u8>,
    pub title: String,
    pub weak_algorithm: Option<String>,
}

/// What `SshSign` answers: `data` signed with the key whose public key
/// blob is `key` (RSA with the SHA-2 `flags` ask for, else SHA-1 as an
/// old server wants), the signature in SSH's encoding; and the key's item.
pub fn sign(data: &Data, key: &[u8], message: &[u8], flags: u32) -> Result<Signed, String> {
    for (title, f) in ssh_fields(data) {
        let Ok(private) = private_key(&f.value) else { continue };
        if olo_ssh_sign::public_blob(&private).as_deref() != Some(key) {
            continue;
        }
        let signature = olo_ssh_sign::sign(&private, message, flags)?;
        return Ok(Signed { signature, title: title.to_owned(), weak_algorithm: olo_ssh_sign::weak_algorithm(&private) });
    }
    Err("Passwords has no such SSH key".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_keychain::agent::RSA_SHA2_256;
    use ssh_key::{
        PrivateKey,
        private::{EcdsaKeypair, Ed25519Keypair, KeypairData},
    };

    fn ed25519() -> PrivateKey {
        PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&[3u8; 32])), "test").unwrap()
    }

    fn p256_key() -> PrivateKey {
        use p256::elliptic_curve::sec1::ToSec1Point as _;
        let secret = p256::SecretKey::from_slice(&[9u8; 32]).unwrap();
        PrivateKey::new(KeypairData::Ecdsa(EcdsaKeypair::NistP256 { public: secret.public_key().to_sec1_point(false), private: secret.into() }), "test").unwrap()
    }

    #[test]
    fn lists_and_signs_with_a_vaults_keys() {
        use crate::vault::Entry;
        use onepassword::{Item, ItemCategory, ItemField};
        let mut data = Data::default();
        for (title, key) in [("GitHub", ed25519()), ("Server", p256_key())] {
            let now = chrono::Utc::now();
            let item = Item {
                id: title.to_lowercase(),
                title: title.into(),
                category: ItemCategory::SshKey,
                vault_id: "v1".into(),
                fields: vec![ItemField::new("private_key", "private key", ItemFieldType::SshKey, key.to_openssh(ssh_key::LineEnding::LF).unwrap().as_str())],
                sections: vec![],
                notes: String::new(),
                tags: vec![],
                websites: vec![],
                version: 1,
                files: vec![],
                document: None,
                created_at: now,
                updated_at: now,
            };
            data.entries.push(Entry { item, state: ItemState::Active, remote: None, dirty: false, rev: 0 });
        }
        let listed = keys(&data);
        assert_eq!(listed.iter().map(|k| k.comment.as_str()).collect::<Vec<_>>(), ["GitHub", "Server"]);
        for (k, key) in listed.iter().zip([ed25519(), p256_key()]) {
            let blob = B64.decode(&k.key).unwrap();
            let signed = sign(&data, &blob, b"session to sign", 0).unwrap();
            assert_eq!(signed.weak_algorithm, None);
            let sig = ssh_key::Signature::try_from(&signed.signature[..]).unwrap();
            signature::Verifier::verify(key.public_key().key_data(), b"session to sign", &sig).unwrap();
        }
        // A legacy 2048-bit RSA key still signs cleanly (never blocks) and
        // reports a weak_algorithm warning label so Passwords can notify.
        let mut rsa_data = Data::default();
        let now = chrono::Utc::now();
        rsa_data.entries.push(Entry {
            item: onepassword::Item {
                id: "rsa-2048".into(),
                title: "Old Server".into(),
                vault_id: "v".into(),
                category: onepassword::ItemCategory::SshKey,
                fields: vec![ItemField::new("private_key", "private key", ItemFieldType::SshKey, RSA_KEY)],
                sections: vec![],
                notes: String::new(),
                tags: vec![],
                websites: vec![],
                version: 1,
                files: vec![],
                document: None,
                created_at: now,
                updated_at: now,
            },
            state: ItemState::Active,
            remote: None,
            dirty: false,
            rev: 0,
        });
        let rsa_listed = keys(&rsa_data);
        let rsa_blob = B64.decode(&rsa_listed[0].key).unwrap();
        let rsa_signed = sign(&rsa_data, &rsa_blob, b"session to sign", RSA_SHA2_256).unwrap();
        assert_eq!(rsa_signed.weak_algorithm.as_deref(), Some("RSA 2048-bit"));
        assert!(sign(&data, b"no such key", b"x", 0).is_err());
    }
}
