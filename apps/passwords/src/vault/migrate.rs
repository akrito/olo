//! The rename of passwords.vault commits the entire generation. Until
//! that rename a v1 reader can still use every original attachment.
//! Once the parent directory is durable we can retire the old files and
//! finally the one key which opened them.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
};

use olo_system::secrets;
use sha2::{Digest, Sha256};

use super::{
    sealed::{self, Blob, Header, Key, Store},
    *,
};

#[derive(Debug)]
pub(crate) enum Problem {
    Io(io::Error),
    Changed,
    Newer,
    Damaged,
    Previous,
    Missing,
    Keyring,
    AlreadyOpen,
}

impl From<io::Error> for Problem {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

type Checked<T> = std::result::Result<T, Problem>;

macro_rules! checkpoint {
    ($point:ident, $path:expr) => {
        #[cfg(test)]
        super::migration_tests::checkpoint(stringify!($point), $path)?;
    };
}

pub(super) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn existing(file: &Path) -> io::Result<Option<Vec<u8>>> {
    match read(file) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn parent(file: &Path) -> io::Result<&Path> {
    file.parent().ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

fn sync_parent(file: &Path) -> io::Result<()> {
    File::open(parent(file)?)?.sync_all()
}

fn stage(file: &Path, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::Builder::new().prefix(".passwords-").suffix(".tmp").tempfile_in(parent(file)?)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

pub(super) fn save(file: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(file, bytes)?.persist(file).map_err(|e| e.error)?;
    sync_parent(file)
}

fn acquire(file: &Path, confirmed: bool) -> Checked<File> {
    fs::create_dir_all(parent(file)?)?;
    let lock = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(file.with_extension("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Err(Problem::AlreadyOpen),
        Err(fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    guard_old_saves(file, confirmed)?;
    Ok(lock)
}

// Every v1 save creates or truncates this exact name, then renames
// it over the vault. Reserve the name before reading any bytes. If a
// file is there, even a closed one might still be about to be renamed.
fn guard_old_saves(file: &Path, confirmed: bool) -> Checked<()> {
    let staging = file.with_extension("tmp");
    match fs::DirBuilder::new().mode(0o700).create(&staging) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let meta = staging.symlink_metadata()?;
            if !meta.is_dir() {
                if !confirmed || !meta.is_file() {
                    return Err(Problem::AlreadyOpen);
                }
                exchange(&staging, &kept_save(file))?;
                checkpoint!(Exchanged, file);
            }
        }
        Err(e) => return Err(e.into()),
    }
    let guard = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&staging)?;
    if guard.metadata()?.permissions().mode() & 0o7777 != 0o700 {
        guard.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    guard.sync_all()?;
    // The old rename may have won before exchange. Only remove an
    // empty directory from that interrupted preparation.
    let kept = kept_save(file);
    if kept.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        fs::remove_dir(kept)?;
    }
    sync_parent(file)?;
    Ok(())
}

fn kept_save(file: &Path) -> PathBuf {
    file.with_extension("uncommitted.tmp")
}

// The person confirmed every older copy has quit. A mistaken confirmation
// must still leave any racing writer with an error and its bytes intact.
fn exchange(staging: &Path, kept: &Path) -> Checked<()> {
    use std::ffi::CString;
    let path = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| Problem::AlreadyOpen);
    let a = path(staging)?;
    let b = path(kept)?;
    match fs::DirBuilder::new().mode(0o700).create(kept) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // A stop before the exchange can leave the empty directory.
            if !kept.symlink_metadata()?.is_dir() || fs::read_dir(kept)?.next().is_some() {
                return Err(Problem::AlreadyOpen);
            }
        }
        Err(e) => return Err(e.into()),
    }
    File::open(kept)?.sync_all()?;
    sync_parent(kept)?;
    // SAFETY: a and b are live, nul-terminated paths. Only an atomic
    // exchange keeps the old writer from reopening the staging file.
    if unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_EXCHANGE) } != 0 {
        return Err(Problem::AlreadyOpen);
    }
    sync_parent(kept)?;
    Ok(())
}

fn verify(file: &Path, expected: &Header, blob: &Blob, key: &Key, plain: &[u8]) -> Checked<()> {
    let bytes = read(file)?;
    let header = Header::read(&bytes)?;
    if &header != expected {
        return Err(Problem::Damaged);
    }
    let recovered = header.unwrap(blob).ok_or(Problem::Damaged)?;
    if recovered != *key || header.decode(&recovered, &bytes)?.as_slice() != plain {
        return Err(Problem::Damaged);
    }
    Ok(())
}

fn install(file: &Path, before: Option<&[u8]>, header: &Header, key: &Key, blob: &Blob, plain: &[u8]) -> Checked<()> {
    let tmp = stage(file, &header.encode(key, plain))?;
    checkpoint!(Written, tmp.path());
    verify(tmp.path(), header, blob, key, plain)?;
    checkpoint!(Verified, file);
    if existing(file)?.as_deref() != before {
        return Err(Problem::Changed);
    }
    if before.is_some() {
        tmp.persist(file).map_err(|e| e.error)?;
    } else {
        tmp.persist_noclobber(file).map_err(|e| e.error)?;
    }
    checkpoint!(Switched, file);
    sync_parent(file)?;
    verify(file, header, blob, key, plain)?;
    checkpoint!(Reopened, file);
    Ok(())
}

fn attachments(dir: &Path) -> io::Result<Vec<String>> {
    match dir.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => return Err(io::ErrorKind::InvalidData.into()),
        _ => {}
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().into_string().ok().filter(|s| file_id_ok(s)) else { continue };
        if !entry.file_type()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        names.push(name);
    }
    names.sort_unstable();
    Ok(names)
}

fn copy_files(file: &Path, header: &Header, old: &Key, key: &Key) -> Checked<()> {
    let source = file.with_file_name("passwords-files");
    let dir = header.files_dir(file);
    let names = attachments(&source)?;
    if names.is_empty() {
        return Ok(());
    }
    // A crash can strand a directory before the switch. Record its
    // random id under the v1 key before putting any files there.
    let marker = file.with_extension("migration.tmp");
    save(&marker, &sealed::encrypt(old, b"olo-migration", header.id()))?;
    checkpoint!(Marked, &dir);
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    for name in &names {
        let plain = open(old, &read(&source.join(name))?).map_err(|_| Problem::Damaged)?;
        let path = dir.join(name);
        let aad = header.attachment(name);
        save(&path, &sealed::encrypt(key, &aad, &plain))?;
        checkpoint!(Attachment, &path);
        if sealed::decrypt(key, &aad, &read(&path)?).as_deref() != Some(&plain) {
            return Err(Problem::Damaged);
        }
    }
    if attachments(&source)? != names || attachments(&dir)? != names {
        return Err(Problem::Changed);
    }
    sync_parent(&dir)?;
    checkpoint!(FilesReady, &dir);
    Ok(())
}

fn discard_staging(file: &Path, old: &Key) -> Checked<()> {
    let marker = file.with_extension("migration.tmp");
    let Some(bytes) = existing(&marker)? else { return Ok(()) };
    let id = sealed::decrypt(old, b"olo-migration", &bytes).ok_or(Problem::Damaged)?;
    let id = u128::from_be_bytes(id.as_slice().try_into().map_err(|_| Problem::Damaged)?);
    let dir = file.with_file_name(format!("passwords-files-{id:032x}"));
    for name in attachments(&dir)? {
        fs::remove_file(dir.join(name))?;
    }
    remove_empty(&dir)?;
    fs::remove_file(marker)?;
    sync_parent(file)?;
    Ok(())
}

fn remove_empty(dir: &Path) -> io::Result<()> {
    match fs::remove_dir(dir) {
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty) => Ok(()),
        result => result,
    }
}

fn retire(file: &Path, header: &Header, key: &Key) -> Checked<()> {
    // Also sync after a restart between the rename and its fsync.
    sync_parent(file)?;
    let marker = file.with_extension("migration.tmp");
    if marker.try_exists()? {
        retire_files(file, header, key)?;
        fs::remove_file(marker)?;
        sync_parent(file)?;
    }
    match fs::remove_file(kept_save(file)) {
        Ok(()) => sync_parent(file)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Once the marker is gone, a v1 writer's late attachment belongs
    // only to that writer. Never import or remove it on a retry.
    checkpoint!(BeforeDelete, file);
    secrets::retire_passwords_key(header.retire()).map_err(|_| Problem::Keyring)?;
    checkpoint!(Deleted, file);
    Ok(())
}

fn retire_files(file: &Path, header: &Header, key: &Key) -> Checked<()> {
    let source = file.with_file_name("passwords-files");
    let dir = header.files_dir(file);
    let names = attachments(&source)?;
    if !names.is_empty() {
        let old = legacy_key()?;
        if Sha256::digest(&old[..]).as_slice() != header.retire() {
            return Err(Problem::Changed);
        }
        for name in names {
            // A v1 writer can still save attachments. Reserve this
            // one's staging name while comparing and removing it.
            let path = source.join(&name);
            let staging = path.with_extension("tmp");
            match fs::DirBuilder::new().mode(0o700).create(&staging) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && staging.symlink_metadata()?.is_dir() => {}
                Err(e) => return Err(e.into()),
            }
            let checked = (|| {
                let plain = open(&old, &read(&path)?).map_err(|_| Problem::Damaged)?;
                if sealed::decrypt(key, &header.attachment(&name), &read(&dir.join(&name))?).as_deref() != Some(&plain) {
                    return Err(Problem::Damaged);
                }
                fs::remove_file(path)?;
                Ok::<_, Problem>(())
            })();
            fs::remove_dir(staging)?;
            checked?;
            checkpoint!(Removed, &source);
        }
        File::open(&source)?.sync_all()?;
    }
    remove_empty(&source)?;
    Ok(())
}

fn legacy_key() -> Checked<Key> {
    let bytes = secrets::legacy_passwords_key().map_err(|_| Problem::Keyring)?.ok_or(Problem::Missing)?;
    if bytes.len() != 32 {
        return Err(Problem::Damaged);
    }
    let mut key = Zeroizing::new([0; 32]);
    key.copy_from_slice(&bytes);
    Ok(key)
}

type Contents = (Zeroizing<Vec<u8>>, Zeroizing<Data>);

fn legacy_data(file: &Path, bytes: Option<&[u8]>, old: &Key, use_save: bool) -> Checked<Contents> {
    let committed = if let Some(bytes) = bytes {
        let plain = open(old, bytes).map_err(|_| Problem::Damaged)?;
        let data = parse(&plain)?;
        Some((plain, data))
    } else {
        None
    };
    // A successful old save would have renamed this file. Use a
    // complete save even if only fields outside next_rev changed.
    if use_save
        && let Some(save) = existing(&kept_save(file))?
        && let Ok(plain) = open(old, &save)
    {
        let data = parse(&plain)?;
        if committed.as_ref().is_some_and(|(_, prior)| data.next_rev < prior.next_rev) {
            return Err(Problem::Changed);
        }
        return Ok((plain, data));
    }
    committed.ok_or(Problem::Damaged)
}

fn parse(plain: &[u8]) -> Checked<Zeroizing<Data>> {
    serde_json::from_slice(plain).map(Zeroizing::new).map_err(|_| Problem::Damaged)
}

// The offer describes the two files the person saw. If either has
// changed by the time they answer, ask again before moving anything.
pub struct Kept {
    committed: Option<[u8; 32]>,
    saved: [u8; 32],
    retire: Option<[u8; 32]>,
    pub original: PathBuf,
    pub copy: Option<PathBuf>,
}

impl Kept {
    pub fn first(&self) -> bool {
        self.committed.is_none()
    }

    pub fn inspect(file: &Path) -> Option<Self> {
        let _lock = acquire(file, false).ok()?;
        let saved = read(&kept_save(file)).ok()?;
        let committed = existing(file).ok()?;
        if committed.as_deref().is_some_and(|b| !b.starts_with(b"TABV\x01")) {
            return None;
        }
        let name = format!("passwords-{}-{:08x}", chrono::Utc::now().format("%Y%m%d-%H%M%S"), u32::from_be_bytes(random()));
        let original = file.with_file_name(format!("{name}.original"));
        // Never set a readable save aside without also sealing a copy.
        let (readable, retire) = match legacy_key() {
            Ok(old) => {
                if let Some(bytes) = &committed {
                    parse(&open(&old, bytes).ok()?).ok()?;
                }
                (open(&old, &saved).ok().and_then(|plain| parse(&plain).ok()).is_some(), Some(Sha256::digest(&old[..]).into()))
            }
            Err(Problem::Missing) if committed.is_none() => (false, None),
            _ => return None,
        };
        let copy = readable.then(|| file.with_file_name(format!("{name}.vault")));
        Some(Self { committed: committed.map(|b| Sha256::digest(b).into()), saved: Sha256::digest(saved).into(), retire, original, copy })
    }

    fn preserve(&self, file: &Path, before: Option<&[u8]>, blob: &Blob) -> Checked<()> {
        let kept = kept_save(file);
        let bytes = read(&kept)?;
        if before.map(|b| <[u8; 32]>::from(Sha256::digest(b))) != self.committed || Sha256::digest(&bytes).as_slice() != self.saved {
            return Err(Problem::Changed);
        }
        let old = match legacy_key() {
            Ok(old) if Some(Sha256::digest(&old[..]).into()) == self.retire => Some(old),
            Err(Problem::Missing) if self.retire.is_none() => None,
            Err(Problem::Keyring) => return Err(Problem::Keyring),
            _ => return Err(Problem::Changed),
        };
        if let Some(path) = &self.copy {
            let old = old.ok_or(Problem::Missing)?;
            let plain = open(&old, &bytes).map_err(|_| Problem::Damaged)?;
            parse(&plain)?;
            let key = working_key()?;
            let header = Header::wrap(blob, &random(), &[0; 32], &key);
            copy_files(path, &header, &old, &key)?;
            install(path, None, &header, &key, blob, &plain)?;
            let marker = path.with_extension("migration.tmp");
            if marker.try_exists()? {
                fs::remove_file(marker)?;
            }
        }
        // Keep both names until the new vault is durable. A restart
        // before the switch must still offer the same choice.
        fs::hard_link(&kept, &self.original)?;
        sync_parent(file)?;
        Ok(())
    }
}

enum Mode<'a> {
    Normal,
    Confirm,
    Keep(&'a Kept),
    Cached([u8; 16]),
}

impl Vault {
    pub fn id(&self) -> [u8; 16] {
        *self.protected.as_ref().expect("sealed vault").header.id()
    }

    pub fn keep_committed(file: PathBuf, blob: &Blob, save: &Kept) -> Checked<Self> {
        Self::open_sealed(file, blob, None, Mode::Keep(save))
    }

    pub fn cached(file: PathBuf, blob: &Blob, id: [u8; 16]) -> Checked<Self> {
        Self::open_sealed(file, blob, None, Mode::Cached(id))
    }

    /// Try Again runs on the store worker with the open vault's lock.
    pub fn retry_cleanup(&mut self, blob: &Blob) {
        let Some(store) = self.protected.as_mut() else { return };
        let header = &store.header;
        if *header.retire() == [0; 32] || header.unwrap(blob).as_ref() != Some(&self.key) {
            return;
        }
        let Ok(committed) = read(&self.file) else { return };
        let Ok(plain) = header.decode(&self.key, &committed) else { return };
        if retire(&self.file, header, &self.key).is_err() {
            return;
        }
        let cleared = Header::wrap(blob, header.id(), &[0; 32], &self.key);
        if install(&self.file, Some(&committed), &cleared, &self.key, blob, &plain).is_ok() {
            store.header = cleared;
        }
    }

    /// The store is open. A later open will retry the remaining cleanup.
    pub fn cleanup_pending(&self) -> bool {
        self.protected.as_ref().is_some_and(|store| *store.header.retire() != [0; 32])
    }

    /// A password verified by the caller, plus the old password key if
    /// the person is recovering a vault after a password change.
    pub fn verified(file: PathBuf, blob: &Blob, previous: Option<&Blob>) -> Checked<Self> {
        Self::open_sealed(file, blob, previous, Mode::Normal)
    }

    /// Only after the person has closed other copies and confirmed that
    /// Passwords may recover the save left in passwords.tmp.
    pub fn confirmed_alone(file: PathBuf, blob: &Blob) -> Checked<Self> {
        Self::open_sealed(file, blob, None, Mode::Confirm)
    }

    fn open_sealed(file: PathBuf, blob: &Blob, previous: Option<&Blob>, mode: Mode<'_>) -> Checked<Self> {
        if blob[0] != 1 {
            return Err(Problem::Newer);
        }
        let lock = acquire(&file, matches!(mode, Mode::Confirm))?;
        let before = existing(&file)?;
        let mut keeping = None;
        match mode {
            Mode::Keep(save) => {
                save.preserve(&file, before.as_deref(), blob)?;
                keeping = Some(save);
            }
            Mode::Cached(id) => {
                let header = Header::read(before.as_deref().ok_or(Problem::Changed)?)?;
                if header.id() != &id {
                    return Err(Problem::Changed);
                }
            }
            _ => {}
        }
        let (mut header, key, plain, mut data) = match before.as_deref() {
            Some(bytes) if bytes.starts_with(sealed::PREFIX) => {
                let header = Header::read(bytes)?;
                if *header.salt() != blob[1..17] {
                    return Err(Problem::Changed);
                }
                let key = header.unwrap(previous.unwrap_or(blob)).ok_or(Problem::Previous)?;
                let plain = header.decode(&key, bytes)?;
                let data = parse(&plain)?;
                (header, key, plain, data)
            }
            _ if previous.is_some() => return Err(Problem::Changed),
            bytes if bytes.is_some_and(|b| b.starts_with(b"TABV\x01")) || (bytes.is_none() && keeping.is_none() && kept_save(&file).is_file()) => {
                let old = legacy_key()?;
                if let Some(save) = keeping
                    && Some(Sha256::digest(&old[..]).into()) != save.retire
                {
                    return Err(Problem::Changed);
                }
                let (plain, data) = legacy_data(&file, bytes, &old, keeping.is_none())?;
                checkpoint!(Decoded, &file);
                discard_staging(&file, &old)?;
                let key = working_key()?;
                let header = Header::wrap(blob, &random(), &Sha256::digest(&old[..]).into(), &key);
                copy_files(&file, &header, &old, &key)?;
                install(&file, bytes, &header, &key, blob, &plain)?;
                (header, key, plain, data)
            }
            Some(bytes) if bytes.starts_with(MAGIC) && bytes.get(4).is_some_and(|v| *v > 2) => return Err(Problem::Newer),
            Some(_) => return Err(Problem::Damaged),
            None => {
                let data = Zeroizing::new(Data { vaults: vec![local_vault()], ..Default::default() });
                let plain = Zeroizing::new(serde_json::to_vec(&*data).map_err(|_| Problem::Damaged)?);
                let key = working_key()?;
                let retire = keeping.and_then(|save| save.retire);
                let header = Header::wrap(blob, &random(), &retire.unwrap_or_default(), &key);
                install(&file, None, &header, &key, blob, &plain)?;
                if keeping.is_some() && retire.is_none() {
                    fs::remove_file(kept_save(&file))?;
                    sync_parent(&file)?;
                }
                (header, key, plain, data)
            }
        };
        if *header.retire() != [0; 32] || previous.is_some() {
            let committed = read(&file)?;
            if header.decode(&key, &committed)? != plain {
                return Err(Problem::Changed);
            }
            // Access depends on the authenticated v2 data alone. If
            // retirement fails, carry the digest through saves and
            // even through a change of login password.
            let cleared = *header.retire() != [0; 32] && retire(&file, &header, &key).is_ok();
            if previous.is_some() || cleared {
                let digest = if cleared { &[0; 32] } else { header.retire() };
                header = Header::wrap(blob, header.id(), digest, &key);
                install(&file, Some(&committed), &header, &key, blob, &plain)?;
                checkpoint!(Finished, &file);
            }
        }
        data.attribute_vaults();
        let mut vault = Self { key, file, data: std::mem::take(&mut *data), protected: Some(Store { header, _lock: lock }), sync_lost: false };
        vault.record_send();
        Ok(vault)
    }
}

fn working_key() -> Checked<Key> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(key.as_mut()).map_err(|_| Problem::Damaged)?;
    Ok(key)
}
