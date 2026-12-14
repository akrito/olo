//! A private terminal owns a clean home. Only an explicit close after
//! process exit may turn that home into an account.
use super::*;
use super::super::native::Match;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, Weak};

/// One live writer per program. A login can ask that writer for a full
/// save under the same mutex as the writer's own S and F commands.
#[derive(Default)]
pub(crate) struct Writers(Mutex<std::collections::BTreeMap<Provider, Weak<Mutex<Writer>>>>);

impl Writers {
    pub(super) fn register(&self, writer: Writer) -> Arc<Mutex<Writer>> {
        let p = writer.run.provider;
        let shared = Arc::new(Mutex::new(writer));
        self.0.lock().unwrap().insert(p, Arc::downgrade(&shared));
        shared
    }

    fn pin(&self, pool: &Shared, p: Provider) -> Result<File> {
        let program = program(p)?;
        if program.try_lock().is_ok() {
            if present(&at(&program).join(".writer"))? { return Err(Busy) }
            return Ok(program);
        }
        let writer = self.0.lock().unwrap().get(&p).and_then(Weak::upgrade).ok_or(Busy)?;
        let writer = writer.lock().unwrap();
        writer.sync(pool)?;
        // This open file description keeps the program lock even if the
        // writer finishes before the person closes the terminal.
        writer.program.try_clone().map_err(|_| Store)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    operation: String,
    generation: u64,
    digest: [u8; 32],
}

struct Login {
    provider: Provider,
    generation: u64,
    operation: String,
    program: File,
    _exclusive: File,
    home: File,
    pending: Option<Pending>,
    offered: Option<(String, u64)>,
    confirmed: bool,
}

pub(super) const PENDING: &str = ".pending-login";

impl Login {
    fn open(pool: &Shared, provider: Provider, mut operation: String) -> Result<Self> {
        if !valid_id(&operation) { return Err(Invalid) }
        let program = pool.writers.pin(pool, provider)?;
        // A change might have found no program folder before pin created it.
        // Exclude that change while reading the generation.
        let folder = File::open(olo_xdg::config_dir()).map_err(|_| Store)?;
        folder.try_lock_shared().map_err(|_| Busy)?;
        let generation = Account::login_generation(provider)?;
        drop(folder);
        let exclusive = directory(&at(&program).join(".login"), true)?;
        exclusive.try_lock().map_err(|_| Busy)?;
        let pending = if present(&at(&program).join(PENDING))? {
            let prior: Pending = serde_json::from_slice(&read(&program, PENDING)?).map_err(|_| Invalid)?;
            if !valid_id(&prior.operation) || prior.generation != generation { return Err(Stale) }
            operation.clone_from(&prior.operation);
            Some(prior)
        } else {
            None
        };
        let path = at(&program).join(format!(".login-{operation}"));
        // A pool crash can leave homes behind. Under the sign-in lock
        // only the home named by the receipt can still be needed.
        for entry in fs::read_dir(at(&program)).map_err(|_| Store)? {
            let entry = entry.map_err(|_| Store)?;
            if entry.file_name().as_encoded_bytes().starts_with(b".login-")
                && (pending.is_none() || entry.path() != path)
                && entry.file_type().map_err(|_| Store)?.is_dir()
            {
                fs::remove_dir_all(entry.path()).map_err(|_| Store)?;
            }
        }
        if pending.is_none() {
            fs::DirBuilder::new().mode(0o700).create(&path).map_err(|_| Store)?;
        }
        let home = directory(&path, false)?;
        let login = Self { provider, generation, operation, program, _exclusive: exclusive, home, pending, offered: None, confirmed: false };
        if login.pending.is_none() {
            directory(&at(&login.home).join("tmp"), true)?;
            login.root(true)?;
        }
        Ok(login)
    }

    fn root(&self, create: bool) -> Result<File> {
        let path = at(&self.program).join(format!(".login-{}", self.operation));
        let current = directory(&path, false)?;
        let same = |f: &File| f.metadata().map(|m| (m.dev(), m.ino())).map_err(|_| Store);
        if same(&current)? != same(&self.home)? { return Err(Stale) }
        match self.provider {
            Provider::Claude => directory(&at(&self.home).join(".claude"), create),
            Provider::Codex => directory(&at(&self.home).join(".codex"), create),
            Provider::Antigravity => self.home.try_clone().map_err(|_| Store),
        }
    }

    fn capture(&mut self, pool: &Shared) -> Result<u8> {
        let next = snapshot(&self.root(false)?, self.provider)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&next).map_err(|_| Invalid)?);
        let digest: [u8; 32] = Sha256::digest(&*bytes).into();
        let pending = self.pending.get_or_insert_with(|| Pending { operation: self.operation.clone(), generation: self.generation, digest });
        if pending.digest != digest { return Err(Stale) }
        write(&self.program, PENDING, pending)?;
        let account = Account { provider: self.provider, generation: self.generation, id: &self.operation };
        match account.matches(pool, &next)? {
            Match::Saved => {}
            Match::Active => {
                return Ok(if present(&at(&self.program).join(".writer"))? { b'B' } else { b'=' });
            }
            Match::Standby(id, previous) => {
                let offered = (id.clone(), previous.revision);
                if self.offered.as_ref().is_some_and(|old| *old != offered) { return Err(Stale) }
                if !self.confirmed {
                    self.offered = Some(offered);
                    return Ok(b'?');
                }
                Account { id: &id, ..account }.commit(pool, &self.operation, Save::Replace(&previous), next)?;
            }
            Match::New => {
                if self.offered.is_some() { return Err(Stale) }
                account.commit(pool, &self.operation, Save::First, next)?;
            }
        }
        Ok(b'A')
    }

    fn discard(&mut self) {
        if self.pending.is_some() && let Err(err) = fs::remove_file(at(&self.program).join(PENDING))
            && err.kind() != io::ErrorKind::NotFound {
            return;
        }
        self.pending = None;
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        // The write can fail before the rename or during the directory
        // sync after it. Only the on-disk receipt distinguishes the two.
        if self.pending.is_some() {
            // The sign-in lock excludes any other receipt writer. If
            // metadata is unavailable, leave the decision to the next open.
            match fs::symlink_metadata(at(&self.program).join(PENDING)) {
                Ok(m) if m.is_file() => return,
                Err(e) if e.kind() != io::ErrorKind::NotFound => return,
                _ => {}
            }
        }
        let path = at(&self.program).join(format!(".login-{}", self.operation));
        let _ = fs::remove_dir_all(path);
        let _ = self.program.sync_all();
    }
}

pub(super) fn serve(pool: &Shared, mut stream: UnixStream, provider: Provider, operation: String) -> io::Result<()> {
    let Ok(mut login) = Login::open(pool, provider, operation) else { return stream.write_all(b"N") };
    stream.set_read_timeout(None)?;
    let mut state = if login.pending.is_some() { b'R' } else { b'O' };
    stream.write_all(&[state])?;
    let mut command = [0];
    while stream.read_exact(&mut command).is_ok() {
        match (state, command[0]) {
            (_, b'X') => { login.discard(); break }
            (b'O', b'C') | (b'R', b'R') => {}
            (b'?', b'Y') => login.confirmed = true,
            _ => break,
        }
        state = match login.capture(pool) {
            Ok(answer) => answer,
            Err(Busy | Temporary | Store) => b'R',
            Err(_) => b'N',
        };
        stream.write_all(&[state])?;
        // Keep the receipt until the daemon has heard the outcome.
        // A retry of a committed operation verifies it without a second write.
        if state == b'A' {
            stream.read_exact(&mut command)?;
            if command != *b"D" { break }
        }
        if !matches!(state, b'?' | b'R') {
            login.discard();
            break;
        }
    }
    Ok(())
}
