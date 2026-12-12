//! Versioned messages between the Armada daemon and the Vault service. This module takes
//! an established connection. The service entry point decides which connections to give it.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use olo_armada_proto::{VaultFieldPayload, VaultItemDetail, VaultItemSummary, VaultShare, now_ms};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::db::StoredVaultItem;
use crate::vault_store::signing::{Grant, Run, Signed};
use crate::vault_store::{FieldUse, MoveReceipt, VaultAccess, VaultError, VaultStore};

pub const CONFIG: &str = "/etc/olo-armada/vault.json";
pub const ACTIVE_CONFIG: &str = "/etc/olo-armada/vault-active.json";
pub const SOCKET: &str = "/run/olo-agent-armada-vault/vault.sock";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Installation {
    pub daemon_uid: u32,
    pub vault_uid: u32,
    pub state_dir: PathBuf,
}

impl Installation {
    pub fn read() -> io::Result<Option<Self>> {
        Self::read_at(Path::new(CONFIG))
    }

    pub fn active() -> io::Result<Option<Self>> {
        Self::read_at(Path::new(ACTIVE_CONFIG))
    }

    fn read_at(path: &Path) -> io::Result<Option<Self>> {
        let parent = path.parent().unwrap();
        match fs::symlink_metadata(parent) {
            Ok(meta) if meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0 => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            _ => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The Vault configuration directory must belong to root.")),
        }
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 || meta.len() > 16384 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The Vault configuration file must belong to root."));
        }
        let installation: Self = serde_json::from_reader(file).map_err(io::Error::other)?;
        if installation.daemon_uid == 0 || installation.vault_uid == 0 || installation.daemon_uid == installation.vault_uid || !installation.state_dir.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The Vault service needs a separate account from the daemon."));
        }
        Ok(Some(installation))
    }

    pub fn connect(&self) -> io::Result<UnixStream> {
        #[cfg(test)]
        let stream = UnixStream::connect(self.state_dir.join("v.sock"))?;
        #[cfg(not(test))]
        let stream = UnixStream::connect(SOCKET)?;
        if peer_uid(&stream)? != self.vault_uid {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The Vault socket belongs to the wrong account."));
        }
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        Ok(stream)
    }
}

pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let mut info = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the kernel writes at most len bytes into info and updates len.
    let ret = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut info as *mut libc::ucred).cast(), &mut len) };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != size_of::<libc::ucred>() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Could not verify the Vault peer’s UID."));
    }
    Ok(info.uid)
}

const VERSION: u16 = 1;
// A legacy item includes a ciphertext encoded as a JSON byte array. Allow up to four times
// the public daemon's 4 MiB request limit, plus its envelope and metadata.
const MAX_FRAME: usize = 20 * 1024 * 1024;
const MAX_ITEMS_IN_MOVE: usize = 100_000;
const MAX_MOVE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Message {
    version: u16,
    request: Call,
}

#[derive(Serialize, Deserialize)]
pub enum Call {
    List { tree: String, #[serde(default)] agent: bool },
    Add { item: VaultItemSummary, creator: Option<String>, fields: Vec<VaultFieldPayload> },
    RemoveMany { tree: String, items: Vec<String>, creator: Option<String> },
    ShareMany { tree: String, items: Vec<String>, share: VaultShare, reported_actor: String },
    Read { tree: String, item: String, field: Option<String>, access: VaultAccess, use_for: FieldUse },
    Reserve {
        tree: String,
        item: String,
        role: olo_armada_proto::VaultReleaseRole,
        access: VaultAccess,
    },
    AllowSsh {
        fingerprint: String,
        access: VaultAccess,
    },
    SigningGrant {
        tree: String,
        item: Option<String>,
        grant: Option<Grant>,
        access: VaultAccess,
    },
    PublicKey {
        tree: String,
        item: String,
        access: VaultAccess,
    },
    SignRelease {
        tree: String,
        item: String,
        request: olo_armada_proto::ReleaseSigning,
        run: Run,
        access: VaultAccess,
    },
    SshKeys { tree: String },
    SshSign { tree: String, item: String, blob: Vec<u8>, data: Vec<u8>, flags: u32, reported_actor: String },
    Move { rows: usize },
    Expire,
    Check,
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Build(Option<String>),
    List(Vec<VaultItemSummary>),
    Added(VaultItemSummary),
    Ok,
    Read(VaultItemDetail),
    Reserved(Option<String>),
    PublicKey(olo_armada_proto::VaultReleaseRole, String, String),
    Granted(Vec<olo_armada_proto::GrantedKey>),
    Signed(Signed),
    SshKeys(Vec<(Vec<u8>, String, String)>),
    Signature(Vec<u8>),
    Moved(MoveReceipt),
    Expired { items: Vec<VaultItemSummary>, next: Option<i64> },
    Refused { code: String, message: String },
}

fn read_frame<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    read_budgeted_frame(stream, &mut (MAX_FRAME + 4))
}

fn read_budgeted_frame<T: DeserializeOwned>(stream: &mut impl Read, remaining: &mut usize) -> io::Result<T> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let len = u32::from_be_bytes(size) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Vault message is too large"));
    }
    *remaining = remaining.checked_sub(4 + len).ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "The old Vault exceeds the byte limit for a move."))?;
    let mut body = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Vault message could not be decoded"))
}

fn write_frame(stream: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    write_budgeted_frame(stream, value, &mut (MAX_FRAME + 4))
}

fn write_budgeted_frame(stream: &mut impl Write, value: &impl Serialize, remaining: &mut usize) -> io::Result<()> {
    let mut body = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *body, value).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Vault message could not be encoded"))?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Vault message is too large"));
    }
    *remaining = remaining.checked_sub(4 + body.len()).ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "The old Vault exceeds the byte limit for a move."))?;
    stream.write_all(&(body.len() as u32).to_be_bytes())?;
    stream.write_all(&body)
}

pub fn ask(mut stream: impl Read + Write, request: Call) -> io::Result<Reply> {
    write_frame(&mut stream, &Message { version: VERSION, request })?;
    read_frame(&mut stream)
}

pub fn move_legacy(mut stream: impl Read + Write, key: Zeroizing<[u8; 32]>, rows: &[StoredVaultItem]) -> Result<MoveReceipt, VaultError> {
    if rows.len() > MAX_ITEMS_IN_MOVE {
        return Err(VaultError::Invalid("The old Vault has too many items to move in one request."));
    }
    write_frame(&mut stream, &Message { version: VERSION, request: Call::Move { rows: rows.len() } })?;
    let mut remaining = MAX_MOVE_BYTES - key.len();
    stream.write_all(&*key)?;
    drop(key);
    for row in rows {
        write_budgeted_frame(&mut stream, row, &mut remaining).map_err(move_frame_error)?;
    }
    match read_frame(&mut stream)? {
        Reply::Moved(receipt) => Ok(receipt),
        Reply::Refused { message, .. } => Err(VaultError::Move(message)),
        _ => Err(VaultError::Invalid("The Vault service did not confirm the move. The old Vault is intact.")),
    }
}

pub fn serve_one(store: &VaultStore, mut stream: impl Read + Write) -> io::Result<()> {
    serve_with_move_limit(store, &mut stream, MAX_MOVE_BYTES, now_ms)
}

pub(crate) fn serve_with_move_limit(store: &VaultStore, mut stream: impl Read + Write, move_limit: usize, clock: impl FnOnce() -> i64) -> io::Result<()> {
    let Message { version, request } = read_frame(&mut stream)?;
    let answer =
        if version == VERSION { answer(store, &mut stream, request, move_limit, clock()) } else { Err(VaultError::Invalid("The Vault service and the Armada daemon use different protocol versions.")) };
    let reply = answer.unwrap_or_else(|error| {
        let code = match error {
            VaultError::Missing => "not_found",
            VaultError::Unshared => "vault_unshared",
            VaultError::NotCreator => "vault_forbidden",
            VaultError::Field => "vault_field_forbidden",
            VaultError::SshKey => "vault_key_missing",
            _ => "vault_service_error",
        };
        Reply::Refused { code: code.to_owned(), message: error.to_string() }
    });
    write_frame(&mut stream, &reply)
}

fn answer(store: &VaultStore, stream: &mut impl Read, request: Call, move_limit: usize, at: i64) -> Result<Reply, VaultError> {
    Ok(match request {
        Call::List { tree, agent } => Reply::List(store.list(&tree, agent, at)?),
        Call::Add { item, creator, fields } => Reply::Added(store.add(item, creator.as_deref(), &fields)?),
        Call::RemoveMany { tree, mut items, creator } => {
            items.sort_unstable();
            items.dedup();
            store.remove_many(&tree, &items, creator.as_deref())?;
            Reply::Ok
        }
        Call::ShareMany { tree, mut items, share, reported_actor } => {
            items.sort_unstable();
            items.dedup();
            store.share_many(&tree, &items, share, &reported_actor, at)?;
            Reply::Ok
        }
        Call::Read { tree, item, field, access, use_for } => Reply::Read(store.read(&tree, &item, field.as_deref(), &access, use_for, at)?),
        Call::Reserve { tree, item, role, access } => Reply::Reserved(store.reserve(&tree, &item, role, &access, at)?),
        Call::AllowSsh { fingerprint, access } => {
            store.allow_ssh(&fingerprint, &access)?;
            Reply::Ok
        }
        Call::SigningGrant { tree, item, grant, access } => Reply::Granted(store.grant_signing(&tree, item.as_deref(), grant, &access, at)?),
        Call::PublicKey { tree, item, access } => {
            let (role, fingerprint, spki) = store.public_key(&tree, &item, &access)?;
            Reply::PublicKey(role, fingerprint, spki)
        }
        Call::SignRelease { tree, item, request, run, access } => store.sign_release(&tree, &item, &request, &run, &access, at)?.map_or(Reply::Ok, Reply::Signed),
        Call::SshKeys { tree } => Reply::SshKeys(store.ssh_keys(&tree, at)?),
        Call::SshSign { tree, item, blob, data, flags, reported_actor } => Reply::Signature(store.ssh_sign((&tree, &item), &blob, &data, flags, &reported_actor, at)?),
        Call::Check => Reply::Build(crate::engine::own_build_sha256()),
        Call::Expire => {
            let (items, next) = store.expire(at)?;
            Reply::Expired { items, next }
        }
        Call::Move { rows } => {
            if rows > MAX_ITEMS_IN_MOVE {
                return Err(VaultError::Invalid("The old Vault has too many items to move in one request."));
            }
            let mut key = Zeroizing::new([0; 32]);
            let mut remaining = move_limit.checked_sub(key.len()).ok_or(VaultError::Invalid("The old Vault exceeds the byte limit for a move."))?;
            stream.read_exact(&mut *key)?;
            let mut items: Vec<StoredVaultItem> = Vec::new();
            for _ in 0..rows {
                items.push(read_budgeted_frame(stream, &mut remaining).map_err(move_frame_error)?);
            }
            Reply::Moved(store.move_legacy(key, &items)?)
        }
    })
}

fn move_frame_error(why: io::Error) -> VaultError {
    if why.kind() == io::ErrorKind::FileTooLarge { VaultError::Invalid("The old Vault exceeds the byte limit for a move.") } else { why.into() }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use olo_armada_proto::VaultFieldPayload;

    use super::*;
    use crate::engine::tests::TestDir;
    use crate::{Db, VaultCrypto, vault::KEY_FILE};

    fn scratch() -> TestDir {
        TestDir(std::env::temp_dir().join(format!("armada-vault-test-{}", olo_armada_proto::new_id())))
    }

    fn with_service<T>(store: &VaultStore, ask: impl FnOnce(UnixStream) -> T) -> T {
        let (client, server) = UnixStream::pair().unwrap();
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(30);
        for stream in [&client, &server] {
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            stream.set_write_timeout(Some(HANG_GUARD)).unwrap();
        }
        std::thread::scope(|scope| {
            let request = scope.spawn(|| serve_one(store, server).unwrap());
            let answer = ask(client);
            request.join().unwrap();
            answer
        })
    }

    fn field(key: &str, value: &str) -> VaultFieldPayload {
        VaultFieldPayload { key: key.to_owned(), label: key.to_owned(), value: value.to_owned(), secret: true }
    }

    fn old_item(db: &Db, crypto: &VaultCrypto, tree: &str, id: &str, title: &str, field: VaultFieldPayload) {
        let name = field.key.clone();
        let sealed = crypto.seal_fields(tree, id, &[field]).unwrap();
        db.upsert_vault_item(id, tree, title, "LOGIN", None, None, None, &[name], &sealed, ("dana", None)).unwrap();
    }

    fn ssh_pem() -> Zeroizing<String> {
        let mut der = Zeroizing::new([0; 48]);
        der[..16].copy_from_slice(&[0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20]);
        getrandom::fill(&mut der[16..]).unwrap();
        let body = Zeroizing::new(STANDARD.encode(der.as_slice()));
        Zeroizing::new(format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", body.as_str()))
    }

    #[test]
    fn a_move_without_a_receipt_can_resume_and_a_rollback_cannot_replace_an_item() {
        let test = scratch();
        let old = test.join("old");
        let new = test.join("new");
        let db = Db::open(old.join("armada.db")).unwrap();
        let pem = ssh_pem();
        let crypto = VaultCrypto::open(&old).unwrap();
        old_item(&db, &crypto, "docs", "login", "Test login", field("password", "fixture-password"));
        old_item(&db, &crypto, "site", "deploy", "Test SSH key", field("private_key", &pem));
        drop(crypto);

        let store = VaultStore::open(&new).unwrap();
        assert!(
            db.move_legacy_vault(|key, rows| {
                with_service(&store, |client| move_legacy(client, key, rows))?;
                Err(VaultError::Invalid("test lost the receipt after commit"))
            })
            .is_err()
        );
        assert!(old.join(KEY_FILE).is_file());
        assert!(db.get_vault_item("site", "deploy").is_ok());
        drop(store);

        let store = VaultStore::open(&new).unwrap();
        let migrate = |key, rows: &[StoredVaultItem]| with_service(&store, |client| move_legacy(client, key, rows));
        db.move_legacy_vault(migrate).unwrap();
        assert!(!old.join(KEY_FILE).exists());
        assert!(db.list_vault_items("site").unwrap().is_empty());
        assert!(db.list_vault_items("docs").unwrap().is_empty());
        assert_eq!(store.list("site", false, now_ms()).unwrap().len(), 1);
        assert_ne!(db.create_project("Site", "/workspace").unwrap(), "site", "a new project inherited an orphaned Vault");

        let rolled_back = VaultCrypto::open(&old).unwrap();
        old_item(&db, &rolled_back, "docs", "login", "Rollback login", field("password", "another-fixture-password"));
        drop(rolled_back);
        db.move_legacy_vault(migrate).unwrap();
        assert_eq!(store.list("docs", false, now_ms()).unwrap().len(), 2);
        let response = with_service(&store, |client| {
            ask(client, Call::Read { tree: "docs".into(), item: "login".into(), field: Some("password".into()), access: VaultAccess { reported_actor: "kim".into(), agent: false }, use_for: FieldUse::Fill }).unwrap()
        });
        assert!(matches!(response, Reply::Read(item) if item.fields[0].value == "fixture-password"));
    }

    #[test]
    fn a_corrupt_row_leaves_the_old_store_intact_and_the_service_publishes_nothing() {
        let test = scratch();
        let old = test.join("old");
        let db = Db::open(old.join("armada.db")).unwrap();
        let crypto = VaultCrypto::open(&old).unwrap();
        old_item(&db, &crypto, "a", "valid", "Test login", field("password", "fixture-password"));
        db.upsert_vault_item("invalid", "z", "Broken row", "LOGIN", None, None, None, &[], b"bad ciphertext", ("dana", None)).unwrap();
        let store = VaultStore::open(&test.join("new")).unwrap();
        assert!(db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).is_err());
        assert!(db.get_vault_item("a", "valid").is_ok());
        assert!(db.get_vault_item("z", "invalid").is_ok());
        assert!(old.join(KEY_FILE).is_file());
        assert!(store.list("a", false, now_ms()).unwrap().is_empty());
        assert!(store.list("z", false, now_ms()).unwrap().is_empty());
    }

    #[test]
    fn the_vault_refuses_a_move_that_exceeds_its_byte_budget_before_reading_the_body() {
        let test = scratch();
        let old = test.join("old");
        let db = Db::open(old.join("armada.db")).unwrap();
        old_item(&db, &VaultCrypto::open(&old).unwrap(), "docs", "fixture", "Test login", field("password", "fixture-password"));
        let row = db.get_vault_item("docs", "fixture").unwrap();
        let store = VaultStore::open(&test.join("new")).unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(15);
        client.set_read_timeout(Some(HANG_GUARD)).unwrap();
        server.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let limit = 32 + 4 + serde_json::to_vec(&row).unwrap().len() + 4;
        std::thread::scope(|scope| {
            let server = scope.spawn(|| serve_with_move_limit(&store, server, limit, now_ms));
            write_frame(&mut client, &Message { version: VERSION, request: Call::Move { rows: 2 } }).unwrap();
            client.write_all(&*VaultCrypto::load_key(&old).unwrap()).unwrap();
            write_frame(&mut client, &row).unwrap();
            // The header exceeds the remaining budget by one byte. Keep its body so that a
            // reply proves the server checked the length before trying to read that byte.
            client.write_all(&1u32.to_be_bytes()).unwrap();
            let answer: Reply = read_frame(&mut client).unwrap();
            assert!(matches!(answer, Reply::Refused { message, .. } if message == "The old Vault exceeds the byte limit for a move."));
            server.join().unwrap().unwrap();
        });
        assert!(store.list("docs", false, now_ms()).unwrap().is_empty());
    }

    #[test]
    fn a_reader_that_prevents_wal_cleanup_keeps_the_old_key_until_the_next_start() {
        let test = scratch();
        let old = test.join("old");
        let db_path = old.join("armada.db");
        let db = Db::open(&db_path).unwrap();
        old_item(&db, &VaultCrypto::open(&old).unwrap(), "docs", "login", "Test login", field("password", "fixture-password"));
        let store = VaultStore::open(&test.join("new")).unwrap();

        let mut reader = rusqlite::Connection::open(&db_path).unwrap();
        let reading = reader.transaction().unwrap();
        let before: i64 = reading.query_row("SELECT COUNT(*) FROM vault_items", [], |r| r.get(0)).unwrap();
        assert_eq!(before, 1);
        assert!(db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).is_err());
        assert!(db.list_vault_items("docs").unwrap().is_empty());
        assert!(old.join(KEY_FILE).is_file());
        assert_eq!(store.list("docs", false, now_ms()).unwrap().len(), 1);

        drop(reading);
        drop(reader);
        drop(db);
        Db::open(db_path).unwrap().move_legacy_vault(|_, _| panic!("a source with a committed receipt must resume cleanup without sending the key again")).unwrap();
        assert!(!old.join(KEY_FILE).exists());
    }

    #[test]
    fn an_ssh_key_signs_after_a_move_and_no_read_returns_the_key() {
        let test = scratch();
        let old = test.join("old");
        let new = test.join("new");
        let db = Db::open(old.join("armada.db")).unwrap();
        let pem = ssh_pem();
        old_item(&db, &VaultCrypto::open(&old).unwrap(), "site", "deploy", "Test SSH key", field("private_key", &pem));
        let store = VaultStore::open(&new).unwrap();
        db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).unwrap();

        // Reopen a store from before release reservations. Its ordinary SSH key still works.
        drop(store);
        rusqlite::Connection::open(new.join("vault.db")).unwrap().execute_batch("DROP TABLE release_keys; DROP TABLE release_ssh;").unwrap();
        let store = VaultStore::open(&new).unwrap();
        assert_eq!(store.ssh_keys("site", now_ms()).unwrap().len(), 1);
        let key = olo_ssh_sign::private_key(&pem).unwrap();
        let blob = olo_ssh_sign::public_blob(&key).unwrap();
        let data = b"test SSH request";
        let expect = olo_ssh_sign::sign(&key, data, 0).unwrap();
        let sign = Call::SshSign { tree: "site".into(), item: "deploy".into(), blob, data: data.to_vec(), flags: 0, reported_actor: "kim".into() };
        assert!(matches!(with_service(&store, |client| ask(client, sign).unwrap()), Reply::Signature(s) if s == expect));
        let read = Call::Read { tree: "site".into(), item: "deploy".into(), field: None, access: VaultAccess { reported_actor: "kim".into(), agent: false }, use_for: FieldUse::Read };
        let result = with_service(&store, |client| ask(client, read).unwrap());
        assert!(matches!(result, Reply::Read(item) if item.fields.len() == 1 && item.fields[0].key == "private_key_public" && item.fields[0].value.starts_with("ssh-ed25519 ")));

        let audit = rusqlite::Connection::open(new.join("vault.db")).unwrap();
        let mut rows = audit.prepare("SELECT operation, tree, reported_actor, item, field FROM audit ORDER BY seq").unwrap();
        let events = rows.query_map([], |r| Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(events, [["ssh_sign", "site", "kim", "deploy", "private_key"], ["read", "site", "kim", "deploy", "private_key_public"]]);
    }

    #[test]
    fn an_expiring_share_stops_agent_reads_fills_and_cached_ssh_keys_at_the_deadline() {
        let test = scratch();
        let old = test.join("old");
        let db = Db::open(old.join("armada.db")).unwrap();
        let pem = ssh_pem();
        let crypto = VaultCrypto::open(&old).unwrap();
        old_item(&db, &crypto, "site", "deploy", "Deploy key", field("private_key", &pem));
        old_item(&db, &crypto, "site", "login", "Staging login", field("password", "fixture-password"));
        let store = VaultStore::open(&test.join("new")).unwrap();
        db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).unwrap();
        let deadline = 200;
        let before = deadline - 1;
        let ids = vec!["deploy".into(), "login".into()];
        let agent = VaultAccess { agent: true, reported_actor: "kim".into() };
        let person = VaultAccess { agent: false, reported_actor: "Dana".into() };
        let turn_off = Call::ShareMany { tree: "site".into(), items: ids.clone(), share: VaultShare::Off, reported_actor: "Dana".into() };
        assert!(matches!(with_service(&store, |client| ask(client, turn_off).unwrap()), Reply::Ok));
        assert!(store.list("site", true, 100).unwrap().is_empty());
        store.share_many("site", &ids, VaultShare::On, "Dana", 100).unwrap();
        assert!(matches!(store.share_many("site", &["login".into(), "missing".into()], VaultShare::Off, "Dana", 100), Err(VaultError::Missing)));
        assert_eq!(store.list("site", true, 100).unwrap().len(), 2, "a failed batch left the first item unshared");
        store.share_many("site", &ids, VaultShare::Until(deadline), "Dana", 100).unwrap();
        assert_eq!(store.expire(before).unwrap(), (Vec::new(), Some(deadline)));
        let (blob, _, _) = store.ssh_keys("site", before).unwrap().pop().unwrap();
        let sign = |at| store.ssh_sign(("site", "deploy"), &blob, b"fixture challenge", 0, "kim", at);
        assert!(sign(before).is_ok());
        assert!(matches!(sign(deadline), Err(VaultError::Unshared)));
        assert!(store.ssh_keys("site", deadline).unwrap().is_empty());
        assert!(store.list("site", true, deadline).unwrap().is_empty());
        for purpose in [FieldUse::Read, FieldUse::Fill] {
            let read = |who, at| store.read("site", "login", Some("password"), who, purpose, at);
            assert_eq!(read(&agent, before).unwrap().fields[0].value, "fixture-password");
            assert!(matches!(read(&agent, deadline), Err(VaultError::Unshared)));
            assert_eq!(read(&person, deadline).unwrap().fields[0].value, "fixture-password");
        }
        assert!(matches!(store.read("docs", "login", None, &agent, FieldUse::Read, before), Err(VaultError::Missing)));
        let (expired, next) = store.expire(deadline).unwrap();
        assert_eq!(expired.len(), 2);
        assert_eq!(next, None);
        assert_eq!(store.expire(deadline).unwrap(), (Vec::new(), None));
        assert!(matches!(store.remove_many("site", &["login".into(), "missing".into()], None), Err(VaultError::Missing)));
        assert_eq!(store.list("site", false, deadline).unwrap().len(), 2, "a failed batch deleted the first item");
        store.remove_many("site", &ids, None).unwrap();
        assert!(store.list("site", false, deadline).unwrap().is_empty());
    }
}
