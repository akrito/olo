//! One writer per program. A run owns the program directory until its
//! last save. Only the pool handles the contents of a managed folder.
use super::native::{Account, Failure, Record, valid_id};
use crate::{gateway::Shared, model::Provider, store::write_private};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::{fs::{DirBuilderExt, MetadataExt, OpenOptionsExt}, net::UnixStream}},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

use Failure::{Busy, Invalid, Stale, Store, Temporary};
type Result<T> = std::result::Result<T, Failure>;
const LIMIT: u64 = 2 << 20;

#[path = "login.rs"]
mod login;
pub(crate) use login::Writers;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Run {
    pub provider: Provider,
    pub generation: u64,
    pub id: String,
    pub operation: String,
}

impl Run {
    fn account(&self) -> Account<'_> {
        Account { provider: self.provider, id: &self.id, generation: self.generation }
    }

    fn name(&self) -> String {
        format!("{}-{}", self.generation, self.id)
    }
}

fn owned(m: &fs::Metadata, mode: u32) -> bool {
    // SAFETY: geteuid has no preconditions.
    m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7777 == mode
}

// Pin each parent. Opening a path with O_NOFOLLOW protects only its
// final component. All children below are fixed names or validated IDs.
fn at(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Store),
    }
}

// A lost socket releases the file lock but leaves .writer. The next
// daemon must reconcile that generation before changing owners.
pub(super) fn idle(provider: Provider) -> Result<Option<File>> {
    let base = olo_xdg::config_dir().join("managed");
    if !present(&base)? {
        return Ok(None);
    }
    let base = directory(&base, false)?;
    let path = at(&base).join(provider.key());
    if !present(&path)? {
        return Ok(None);
    }
    let program = directory(&path, false)?;
    program.try_lock().map_err(|_| Busy)?;
    if present(&at(&program).join(".writer"))? || present(&at(&program).join(login::PENDING))? {
        return Err(Busy);
    }
    Ok(Some(program))
}

fn directory(path: &Path, create: bool) -> Result<File> {
    if create && let Err(e) = fs::DirBuilder::new().mode(0o700).create(path) && e.kind() != io::ErrorKind::AlreadyExists {
        return Err(Store);
    }
    let dir = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path).map_err(|_| Invalid)?;
    owned(&dir.metadata().map_err(|_| Store)?, 0o700).then_some(dir).ok_or(Invalid)
}

fn files(root: &File, provider: Provider, create: bool) -> Result<File> {
    if provider != Provider::Antigravity {
        return root.try_clone().map_err(|_| Store);
    }
    let gemini = directory(&at(root).join(".gemini"), create)?;
    directory(&at(&gemini).join("antigravity-cli"), create)
}

fn names(provider: Provider) -> (&'static str, Option<&'static str>) {
    match provider {
        Provider::Claude => (".credentials.json", Some(".claude.json")),
        Provider::Codex => ("auth.json", None),
        Provider::Antigravity => ("antigravity-oauth-token", None),
    }
}

fn write(dir: &File, name: &str, value: &impl Serialize) -> Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|_| Invalid)?);
    if bytes.len() as u64 > LIMIT {
        return Err(Invalid);
    }
    write_private(&at(dir).join(name), &bytes).and_then(|()| dir.sync_all()).map_err(|_| Store)
}

fn read(dir: &File, name: &str) -> Result<Zeroizing<Vec<u8>>> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(at(dir).join(name)).map_err(|_| Invalid)?;
    let m = file.metadata().map_err(|_| Store)?;
    if !m.is_file() || !owned(&m, 0o600) || m.nlink() != 1 || m.len() > LIMIT {
        return Err(Invalid);
    }
    let mut bytes = Zeroizing::new(vec![0; m.len() as usize]);
    let mut file = file;
    file.read_exact(&mut bytes).map_err(|_| Stale)?;
    if file.metadata().map_err(|_| Store)?.len() != m.len() {
        return Err(Stale);
    }
    Ok(bytes)
}

fn snapshot(root: &File, p: Provider) -> Result<Record> {
    let (auth, metadata) = names(p);
    let pair = || -> Result<_> {
        let dir = files(root, p, false)?;
        Ok((read(&dir, auth)?, metadata.map(|name| read(&dir, name)).transpose()?))
    };
    // A rename of either file between these reads invalidates the pair.
    let first = pair()?;
    if first != pair()? {
        return Err(Stale);
    }
    let parse = |bytes: &Zeroizing<Vec<u8>>| serde_json::from_slice(bytes).map_err(|_| Invalid);
    Record::files(p, parse(&first.0)?, first.1.as_ref().map(parse).transpose()?)
}

// Written after the sealed record. If the pool stops between writes,
// only the corresponding complete operation may advance this receipt.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    operation: String,
    revision: u64,
}

pub(crate) struct Writer {
    run: Run,
    program: File,
    root: File,
}

fn program(provider: Provider) -> Result<File> {
    let config = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(olo_xdg::config_dir()).map_err(|_| Invalid)?;
    let m = config.metadata().map_err(|_| Store)?;
    // SAFETY: geteuid has no preconditions.
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(Invalid);
    }
    let base = directory(&at(&config).join("managed"), true)?;
    directory(&at(&base).join(provider.key()), true)
}

impl Writer {
    pub fn open(pool: &Shared, run: Run) -> Result<Self> {
        if !valid_id(&run.id) || !valid_id(&run.operation) {
            return Err(Invalid);
        }
        let program = program(run.provider)?;
        program.try_lock().map_err(|_| Busy)?;
        let saved = run.account().active(pool)?;
        let path = at(&program).join(run.name());
        let pending = at(&program).join(".writer");
        let resume = present(&pending)?;
        if resume && serde_json::from_slice::<String>(&read(&program, ".writer")?).map_err(|_| Invalid)? != run.name() {
            return Err(Stale);
        }
        if !present(&path)? {
            if resume {
                return Err(Invalid);
            }
            let stage = at(&program).join(format!(".new-{}", run.operation));
            fs::DirBuilder::new().mode(0o700).create(&stage).map_err(|_| Store)?;
            let root = directory(&stage, false)?;
            let dir = files(&root, run.provider, true)?;
            let (auth, metadata) = names(run.provider);
            write(&dir, auth, &saved.auth)?;
            if let Some(name) = metadata {
                write(&dir, name, saved.metadata.as_ref().ok_or(Invalid)?)?;
            }
            write(&root, ".revision", &Receipt { operation: run.operation.clone(), revision: saved.revision })?;
            fs::rename(stage, &path).and_then(|()| program.sync_all()).map_err(|_| Store)?;
        }
        drop(saved);
        let root = directory(&path, false)?;
        if !resume {
            write(&program, ".writer", &run.name())?;
        }
        let writer = Self { run, program, root };
        writer.sync(pool)?;
        Ok(writer)
    }

    pub fn finish(&self, pool: &Shared) -> Result<()> {
        finish(|| self.sync(pool))?;
        fs::remove_file(at(&self.program).join(".writer")).and_then(|()| self.program.sync_all()).map_err(|_| Store)
    }

    pub fn path(&self) -> PathBuf {
        olo_xdg::config_dir().join("managed").join(self.run.provider.key()).join(self.run.name())
    }

    pub fn sync(&self, pool: &Shared) -> Result<()> {
        let run = &self.run;
        let root = directory(&at(&self.program).join(run.name()), false)?;
        let same = |file: &File| file.metadata().map(|m| (m.dev(), m.ino())).map_err(|_| Store);
        if same(&root)? != same(&self.root)? || same(&directory(&self.path(), false)?)? != same(&root)? {
            return Err(Stale);
        }
        let receipt: Receipt = serde_json::from_slice(&read(&root, ".revision")?).map_err(|_| Invalid)?;
        if !valid_id(&receipt.operation) {
            return Err(Invalid);
        }
        let operation = format!("{}-{}-{}", run.id, receipt.operation, receipt.revision);
        let account = run.account();
        let saved = account.active(pool)?;
        let next = snapshot(&root, run.provider)?;
        let unchanged = saved.auth == next.auth && saved.metadata == next.metadata;
        let revision = if saved.revision == receipt.revision {
            if unchanged {
                return Ok(());
            }
            account.commit(pool, &operation, Some(&saved), next)?
        } else if saved.saved_by(&operation) && receipt.revision.checked_add(1) == Some(saved.revision) && unchanged {
            File::open(olo_xdg::config_dir()).and_then(|dir| dir.sync_all()).map_err(|_| Store)?;
            saved.revision
        } else {
            return Err(Stale);
        };
        write(&root, ".revision", &Receipt { operation: run.operation.clone(), revision })
    }
}

// A conflict gets one complete reread after the writers have left.
// Contention on the store lock is a separate, retryable outcome.
pub(super) fn finish(mut sync: impl FnMut() -> Result<()>) -> Result<()> {
    let mut result = sync();
    if matches!(result, Err(Stale | Invalid)) {
        result = sync();
    }
    if result == Err(Temporary) {
        result = sync();
    }
    result
}

// This request never goes through answer(), which also serves forwarded
// requests. The kernel must name the process listening for this account.
#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Manage { run: Run },
    Login { provider: Provider, operation: String },
}

fn peer(stream: &UnixStream) -> Option<i32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = std::mem::size_of_val(&cred) as libc::socklen_t;
    // SAFETY: cred and its size are writable for the duration of getsockopt.
    let result = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut size) };
    // SAFETY: geteuid has no preconditions.
    (result == 0 && cred.pid > 0 && cred.uid == unsafe { libc::geteuid() }).then_some(cred.pid)
}

fn verified(stream: &UnixStream) -> bool {
    let Some(pid) = peer(stream) else { return false };
    // Use the host's own settings in armadad's default_socket_path order.
    let setting = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let path = setting("OLO_ARMADA_SOCK").or_else(|| {
        let state = setting("OLO_ARMADA_STATE_DIR").or_else(|| Some(setting("HOME")?.join(".local/state/olo-armada")))?;
        Some(state.join("armadad.sock"))
    });
    path.filter(|p| p.is_absolute()).and_then(|p| UnixStream::connect(p).ok()).as_ref().and_then(peer) == Some(pid)
}

fn reply(socket: &mut UnixStream, result: Result<()>) -> io::Result<()> {
    let state = match result {
        Ok(()) => "ok",
        Err(Busy) => "busy",
        Err(Temporary | Store) => "retry",
        Err(Invalid) => "incomplete",
        Err(_) => "conflict",
    };
    writeln!(socket, "{{\"managed\":\"{state}\"}}")
}

pub(crate) fn serve(pool: &Shared, mut stream: UnixStream, request: Request) -> io::Result<()> {
    let provider = match &request {
        Request::Manage { run } => run.provider,
        Request::Login { provider, .. } => *provider,
    };
    if !super::holds().contains(&(provider, super::Hold::Managed)) || !verified(&stream) {
        return reply(&mut stream, Err(Invalid));
    }
    let run = match request {
        Request::Manage { run } => run,
        Request::Login { provider, operation } => return login::serve(pool, stream, provider, operation),
    };
    let writer = match Writer::open(pool, run) {
        Ok(writer) => pool.writers.register(writer),
        Err(e) => return reply(&mut stream, Err(e)),
    };
    reply(&mut stream, Ok(()))?;
    // The connection owns one run. No idle deadline or polling.
    stream.set_read_timeout(None)?;
    let mut command = [0];
    while stream.read_exact(&mut command).is_ok() {
        match command[0] {
            b'S' => reply(&mut stream, writer.lock().unwrap().sync(pool))?,
            b'F' => {
                let result = writer.lock().unwrap().finish(pool);
                if result.is_ok() {
                    drop(writer);
                    return reply(&mut stream, Ok(()));
                }
                reply(&mut stream, result)?;
            }
            _ => break,
        }
    }
    Ok(())
}
