//! Codex owns its OAuth storage. Keep only the pending process and the
//! requesting operator in memory. Timeout or cancellation
//! drops the pipe and reaps the child.
use super::{Callback, CallerContext, Mutex, Path, Reply, ResponseData, Result, Server, SignIn, Transport, alias, error, now_ms, transport};
use olo_armada_proto::UserIdentity;
use std::{
    collections::HashMap,
    io::Write,
    os::fd::AsRawFd,
    os::unix::net::UnixStream,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const WAIT: Duration = Duration::from_secs(10);
const LIFE: Duration = Duration::from_secs(300);
struct Pending {
    owner: Option<UserIdentity>,
    expires: Instant,
    starting: Option<Arc<UnixStream>>,
    sender: mpsc::Sender<(Zeroizing<String>, mpsc::Sender<bool>)>,
}

#[derive(Default)]
pub(super) struct Flows(Mutex<HashMap<String, Pending>>);

fn unavailable() -> super::Error {
    error("Codex could not complete this sign-in. Start a new sign-in for this server.")
}

fn authorization_url(pipe: &mut std::io::BufReader<UnixStream>) -> Result<url::Url> {
    let deadline = Instant::now() + WAIT;
    loop {
        let line = transport::line(pipe, deadline).map_err(|_| unavailable())?;
        let Some(url) = std::str::from_utf8(&line).ok().and_then(|s| url::Url::parse(s.trim()).ok()) else { continue };
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() || !url.query_pairs().any(|(k, v)| k == "state" && !v.is_empty()) {
            return Err(unavailable());
        }
        return Ok(url);
    }
}

impl Flows {
    pub(super) fn invalidate(&self, revision: &str) {
        // Dropping the sender wakes a waiting child. If Codex has yet to
        // print a URL, wake the reader so it can reap the child too.
        if let Some(p) = self.0.lock().unwrap().remove(revision)
            && let Some(pipe) = p.starting
        {
            let _ = pipe.shutdown(std::net::Shutdown::Both);
        }
    }

    pub(super) fn begin(&self, caller: &CallerContext, row: &Server, home: &Path, program: &Path, current: impl FnOnce() -> Result<bool>) -> Reply {
        let Transport::Http { url, .. } = &row.transport else { return Err(unavailable()) };
        let name = alias(row);
        let settings = format!("mcp_servers={{{name}={{url={}}}}}", toml::Value::String(url.clone()));
        let mut command = olo_armada_proto::fds::command(program);
        command.current_dir(home).env_clear().env("HOME", home).env("PATH", "/usr/local/bin:/usr/bin:/bin").args(["-c", &settings, "mcp", "login", &name, "--no-browser"]);
        let mut all = self.0.lock().unwrap();
        all.retain(|_, p| p.expires > Instant::now());
        if all.len() >= 16 || all.contains_key(&row.revision) {
            return Err(error("A sign-in is pending. Cancel it or wait for it to expire."));
        }
        if !current()? {
            return Err(unavailable());
        }
        let (mut child, mut pipe) = transport::pipe(&mut command).map_err(|_| unavailable())?;
        let exit = crate::pool::managed::process(child.0.id() as i32).map_err(|_| unavailable())?;
        let (sender, input) = mpsc::channel();
        let started = Arc::new(pipe.get_ref().try_clone().map_err(|_| unavailable())?);
        all.insert(row.revision.clone(), Pending { owner: caller.user.clone(), expires: Instant::now() + WAIT + LIFE, starting: Some(started.clone()), sender });
        drop(all);

        let result = authorization_url(&mut pipe);
        let mut all = self.0.lock().unwrap();
        let pending = all.get_mut(&row.revision).filter(|p| p.starting.as_ref().is_some_and(|s| Arc::ptr_eq(&started, s))).ok_or_else(unavailable)?;
        let Ok(url) = result else {
            all.remove(&row.revision);
            return Err(unavailable());
        };
        pending.starting = None;
        pending.expires = Instant::now() + LIFE;
        drop(all);
        std::thread::spawn(move || {
            let Ok((callback, reply)) = input.recv_timeout(LIFE) else { return };
            let sent = pipe.get_ref().set_write_timeout(Some(WAIT)).is_ok() && writeln!(pipe.get_ref(), "{}", callback.as_str()).is_ok();
            let end = Instant::now() + WAIT;
            if sent {
                while transport::line(&mut pipe, end).is_ok() {}
            }
            // The last output descriptor can close before wait reports the exit.
            let mut fd = libc::pollfd { fd: exit.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
            // SAFETY: one live descriptor of this child and space for its result.
            let done = sent && unsafe { libc::poll(&mut fd, 1, left) } > 0;
            let _ = reply.send(done && child.0.try_wait().ok().flatten().is_some_and(|s| s.success()));
        });
        Ok(ResponseData::McpSignIn(SignIn { url: url.into(), expires_at: now_ms() + LIFE.as_millis() as i64 }))
    }

    fn take(&self, caller: &CallerContext, row: &Server) -> Result<Pending> {
        let mut all = self.0.lock().unwrap();
        if !all.get(&row.revision).is_some_and(|p| p.starting.is_none() && p.owner == caller.user && p.expires > Instant::now()) {
            return Err(unavailable());
        }
        all.remove(&row.revision).ok_or_else(unavailable)
    }

    pub(super) fn cancel(&self, caller: &CallerContext, row: &Server) -> Reply {
        self.take(caller, row)?;
        Ok(ResponseData::Ok)
    }

    pub(super) fn finish(&self, caller: &CallerContext, row: &Server, callback: Callback) -> Result<()> {
        let url = Zeroizing::new(callback.0);
        if url.len() > 8192 || url.contains(['\n', '\r']) {
            return Err(unavailable());
        }
        let pending = self.take(caller, row)?;
        let (reply, result) = mpsc::channel();
        pending.sender.send((url, reply)).map_err(|_| unavailable())?;
        if !result.recv_timeout(WAIT).unwrap_or(false) {
            return Err(unavailable());
        }
        Ok(())
    }
}
