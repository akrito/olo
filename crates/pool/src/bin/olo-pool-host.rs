//! `olo-pool-host`: Olo's Token Pool on a Rex host (`olo_token_pool::
//! host`). Put in the account's home by Olo Rex Client, built for the
//! host (statically, without the crate's `desktop` feature), and run as
//! the account's own service. The pool there is the host's own: its
//! accounts are added, signed in and removed there (from Rex's window of
//! it, over `ctl`), and it renews and claims for them by itself.
//!
//! - `olo-pool-host serve`: the pool (its gateway on loopback, the
//!   clients' proxy beside it, its own accounts), until it is stopped.
//!   Claude Code and Codex there are pointed at it as it first starts,
//!   and Codex's daemon kept on its settings.
//! - `olo-pool-host ctl`: one line of JSON from its input put to the
//!   service, and the answer written (what Rex runs over SSH).
//! - `olo-pool-host watch`: what a window shows of the pool, a line of
//!   JSON now and again at each change, until its output is closed.
//! - `olo-pool-host service [status|start|stop|restart]`: the account's
//!   service itself (its systemd user unit), and how it stands as one
//!   line of JSON: for when the pool doesn't answer, or to start it over.
//! - `olo-pool-host put-back`: Claude Code and Codex there as they were
//!   before the pool (as it is removed).
//! - `olo-pool-host forget`: what the pool kept on the host, removed.
//! - `olo-pool-host keep`: the service's own process once it has handed
//!   over to a newer version (`host::hand_over`), following it.
//! - `olo-pool-host --version`.

use std::io::Read as _;

use olo_token_pool::{clients, codex_daemon, gateway, host, intercept, model::Provider};

use olo_token_pool::replacement::ACCOUNT_HOST;

#[used]
#[unsafe(link_section = ".olo.accounts")]
static ACCOUNTS: [u8; ACCOUNT_HOST.len()] = *ACCOUNT_HOST;

fn main() -> std::process::ExitCode {
    std::hint::black_box(&ACCOUNTS);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--account-pool-revision") => olo_token_pool::replacement::report_accounts(ACCOUNT_HOST),
        Some("--version") => {
            println!("olo-pool-host {}", host::VERSION);
            std::process::ExitCode::SUCCESS
        }
        Some("--release") => {
            if let Some(rel) = host::release_display() {
                println!("{rel}");
            }
            std::process::ExitCode::SUCCESS
        }
        Some("ctl") => {
            // (No more than an asking holds: one longer is refused before
            // it's decoded, never read to its end; Astra's second review,
            // 2026-11-28, #43.)
            let mut line = String::new();
            if std::io::stdin().take(host::MOST_SAID as u64 + 1).read_to_string(&mut line).is_err() || line.len() > host::MOST_SAID {
                eprintln!("olo-pool-host: what was asked is longer than an asking is");
                return std::process::ExitCode::FAILURE;
            }
            match host::ask_here(&line) {
                Ok(said) => {
                    print!("{said}");
                    // Status and View can report a problem with the pool
                    // in an otherwise complete answer.
                    match serde_json::from_str::<serde_json::Value>(&said) {
                        Ok(reply) if reply["error"].is_null() || reply["accounts"].is_array() => std::process::ExitCode::SUCCESS,
                        _ => std::process::ExitCode::FAILURE,
                    }
                }
                Err(why) => {
                    eprintln!("olo-pool-host: {why}");
                    std::process::ExitCode::from(3)
                }
            }
        }
        Some("watch") => {
            use std::io::Write as _;
            // (Whoever reads it gone, Rex's window closed or its
            // connection lost: ended at once, never left waiting on a
            // quiet pool for a change to write and find nobody there.)
            let _ = std::thread::Builder::new().name("watch-reader-gone".into()).spawn(|| {
                let mut reader = libc::pollfd { fd: 1, events: 0, revents: 0 };
                // SAFETY: poll on one valid pollfd, this process's own stdout.
                while unsafe { libc::poll(&mut reader, 1, -1) } < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
                std::process::exit(0);
            });
            let out = std::io::stdout();
            let said = host::watch_here(|line| {
                let mut out = out.lock();
                out.write_all(line.as_bytes()).and_then(|()| out.write_all(b"\n")).and_then(|()| out.flush()).is_ok()
            });
            match said {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(why) => {
                    eprintln!("olo-pool-host: {why}");
                    std::process::ExitCode::from(3)
                }
            }
        }
        Some("service") => service(args.get(1).map(String::as_str).unwrap_or("status")),
        Some("put-back") => {
            olo_token_pool::ownership::start();
            let mut ok = true;
            for p in Provider::SERVED {
                if let Err(e) = clients::put_back(p) {
                    eprintln!("olo-pool-host: {e}");
                    ok = false;
                }
            }
            // (Antigravity's own setup, as builds that served it left it.)
            if let Err(e) = clients::retire_agy() {
                eprintln!("olo-pool-host: {e}");
                ok = false;
            }
            if ok { std::process::ExitCode::SUCCESS } else { std::process::ExitCode::FAILURE }
        }
        // (As the pool is removed from the host: what it kept there,
        // its sealed accounts and their key among it.)
        Some("forget") => {
            olo_token_pool::ownership::start();
            if let Some(status) = olo_token_pool::ownership::status() {
                let programs = status.held.keys().map(|p| p.client()).collect::<Vec<_>>().join(", ");
                eprintln!("{}", status.problem.unwrap_or_else(|| olo_token_pool::ownership::Hold::Managed.message(&programs)));
                return std::process::ExitCode::FAILURE;
            }
            let config = olo_xdg::config_dir();
            for name in [
                "pool.vault",
                olo_token_pool::store::LATER,
                olo_token_pool::store::OWNERS,
                "pool.key",
                "pool.lock",
                "pool-ca.pem",
                "pool-ca.key",
                "pool-ca-bundle.pem",
                "pool-agy-ca.pem",
                "pool-agy-ca.key",
                "pool-clients.json",
                "pool-agy.env",
                "pool-agy.sh",
            ] {
                let _ = std::fs::remove_file(config.join(name));
            }
            let _ = std::fs::remove_file(olo_xdg::state_dir().join("pool-activity.json"));
            let _ = std::fs::remove_file(host::socket());
            olo_token_pool::capture::remove_all();
            std::process::ExitCode::SUCCESS
        }
        Some("serve") => serve(),
        Some("keep") => keep(),
        _ => {
            eprintln!("olo-pool-host serve | ctl | watch | service [status|start|stop|restart] | put-back | forget | keep | --version | --release");
            std::process::ExitCode::from(2)
        }
    }
}

/// The account's service: `what` done to it, then how it stands, one line
/// of JSON (`unit`: its systemd user unit is there; `enabled`, `active`,
/// systemd's words for it; `pid` and `since`, the process systemd follows;
/// `answers`: the pool takes askings now). The service is the account's
/// own systemd unit (`olo-pool.service`, which Rex writes as it installs
/// the pool); a host without systemd has none to start or stop here.
fn service(what: &str) -> std::process::ExitCode {
    const UNIT: &str = "olo-pool.service";
    let systemctl = |args: &[&str]| -> Option<(bool, String)> {
        let mut cmd = std::process::Command::new("systemctl");
        cmd.arg("--user").args(args);
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            // SAFETY: getuid has no failure mode.
            cmd.env("XDG_RUNTIME_DIR", format!("/run/user/{}", unsafe { libc::getuid() }));
        }
        let out = cmd.output().ok()?;
        Some((out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_owned()))
    };
    let mut error: Option<String> = None;
    let did = match what {
        "status" => Some((true, String::new())),
        "start" => systemctl(&["start", UNIT]),
        // A host that answers can refuse Stop if the save failed.
        // With no answer the unit may still be starting or restarting.
        "stop" => match host::ask_here(r#"{"do":"stop"}"#) {
            Err(_) => systemctl(&["stop", UNIT]),
            Ok(said) => match serde_json::from_str::<serde_json::Value>(&said) {
                Ok(reply) if reply["stopping"] == true && reply["error"].is_null() => systemctl(&["stop", UNIT]),
                Ok(reply) => Some((false, reply["error"].as_str().unwrap_or("The Token Pool did not confirm that it stopped.").to_owned())),
                Err(why) => Some((false, why.to_string())),
            },
        },
        // A first change cannot start between reading the markers and
        // restarting the unit. With a marker, let the running owner
        // check its successor before giving up the listeners.
        "restart" => match olo_token_pool::replacement::lock() {
            Err(e) => Some((false, e.to_string())),
            Ok(_lock) if !olo_token_pool::replacement::required() => systemctl(&["restart", UNIT]),
            Ok(_lock) => {
                let said = host::ask_here(r#"{"do":"restart"}"#);
                Some(match said.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    Ok(reply) => (reply["upgrading"] == true, reply["error"].as_str().unwrap_or_default().to_owned()),
                    Err(e) => (false, e),
                })
            }
        },
        _ => {
            eprintln!("olo-pool-host service status | start | stop | restart");
            return std::process::ExitCode::from(2);
        }
    };
    match did {
        Some((true, _)) => {}
        Some((false, said)) => error = Some(if said.is_empty() { "systemd couldn’t do that.".to_owned() } else { said }),
        None => error = Some("This host has no systemd for its accounts: the Token Pool’s service can’t be started or stopped from here.".to_owned()),
    }
    // (Started: a moment for it to listen, so it's said answering.)
    if matches!(what, "start" | "restart") && error.is_none() {
        for _ in 0..40 {
            if host::ask_here("{\"do\":\"status\"}").is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
    let shown = systemctl(&["show", UNIT, "--property=LoadState,UnitFileState,ActiveState,SubState,MainPID,ExecMainStartTimestamp"]).map(|(_, said)| said).unwrap_or_default();
    let property = |name: &str| shown.lines().find_map(|l| l.strip_prefix(name).and_then(|v| v.strip_prefix('='))).unwrap_or_default().to_owned();
    let answers = host::ask_here("{\"do\":\"status\"}").is_ok();
    let said = serde_json::json!({
        "unit": property("LoadState") == "loaded",
        "enabled": property("UnitFileState"),
        "active": property("ActiveState"),
        "sub": property("SubState"),
        "pid": property("MainPID").parse::<u32>().unwrap_or(0),
        "since": property("ExecMainStartTimestamp"),
        "answers": answers,
        "version": host::VERSION,
        "release": host::release_display(),
        "error": error,
    });
    println!("{said}");
    if error.is_some() { std::process::ExitCode::FAILURE } else { std::process::ExitCode::SUCCESS }
}

/// Whether `exe` (the link target of `/proc/{pid}/exe`) is one of the
/// Token Pool's own host binaries (`olo-pool-host` or `olo-pool-host-<ID>`,
/// including after an upgrade unlinks an older binary and Linux appends
/// `" (deleted)"`).
fn is_pool_exe(exe: &std::path::Path) -> bool {
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else { return false };
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    name == "olo-pool-host" || name.starts_with("olo-pool-host-")
}

/// Whether process `pid` is a Token Pool host process. Checks
/// `/proc/{pid}/exe` for live processes; if `/proc/{pid}/exe` is unreadable
/// because the child already exited as a zombie before we scanned it, falls
/// back to `/proc/{pid}/comm` only when `/proc/{pid}/stat` reports state `Z`.
fn is_pool_process(pid: i32) -> bool {
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        return is_pool_exe(&exe);
    }
    let is_zombie =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()).map(|st| st == "Z")).unwrap_or(false);
    if !is_zombie {
        return false;
    }
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().is_some_and(|c| {
        let name = c.trim();
        name == "olo-pool-host" || name.starts_with("olo-pool-host-")
    })
}

/// The service's own process once it has handed over to a newer version
/// (`host::hand_over`), in place (systemd follows its pid): it follows its
/// own Token Pool children (the copy, and the newer ones each hands over
/// to, given to it as their subreaper when the one before ends), passes
/// the service's signals ONLY to them, and ends once none of them is left,
/// as the last of them ended, so systemd stops and restarts the service as
/// it did. Unrelated reparented children (such as a Codex daemon) are
/// still reaped if they exit, never signalled, and left alive (reparented
/// to systemd) when the pool ends. Asleep otherwise.
fn keep() -> std::process::ExitCode {
    // SAFETY: prctl, sigprocmask, signalfd, poll, read and waitpid with valid
    // arguments, on this process and its own children; kill on its pool
    // children only.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let signals = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
        let me = std::process::id();
        let children = || -> Vec<i32> { std::fs::read_to_string(format!("/proc/{me}/task/{me}/children")).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect() };
        let mut tracked: std::collections::HashSet<i32> = std::collections::HashSet::new();
        let mut last = 0;
        loop {
            // Recognize any new pool children before reaping so a pool child
            // that already exited is still tracked for its exit status.
            for pid in children() {
                if is_pool_process(pid) {
                    tracked.insert(pid);
                }
            }
            // Reap every exited child (including non-pool reparented ones so
            // no zombies linger), but only adopt `last` from tracked pool PIDs.
            loop {
                let mut status = 0;
                let reaped = libc::waitpid(-1, &mut status, libc::WNOHANG);
                if reaped <= 0 {
                    break;
                }
                if tracked.remove(&reaped) {
                    last = status;
                }
            }
            let follow: Vec<i32> = children()
                .into_iter()
                .filter(|&p| {
                    if is_pool_process(p) {
                        tracked.insert(p);
                        true
                    } else {
                        tracked.remove(&p);
                        false
                    }
                })
                .collect();
            if follow.is_empty() || signals < 0 {
                break;
            }
            let mut polled = libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 };
            while libc::poll(&mut polled, 1, -1) < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
            loop {
                let mut info: libc::signalfd_siginfo = std::mem::zeroed();
                let size = std::mem::size_of::<libc::signalfd_siginfo>();
                if libc::read(signals, (&raw mut info).cast(), size) != size as isize {
                    break;
                }
                if let s @ (libc::SIGTERM | libc::SIGINT | libc::SIGHUP) = info.ssi_signo as i32 {
                    for &p in &follow {
                        libc::kill(p, s);
                    }
                }
            }
        }
        if libc::WIFEXITED(last) {
            std::process::ExitCode::from(libc::WEXITSTATUS(last) as u8)
        } else if libc::WIFSIGNALED(last) {
            std::process::ExitCode::from((128 + libc::WTERMSIG(last)) as u8)
        } else {
            std::process::ExitCode::SUCCESS
        }
    }
}

fn serve() -> std::process::ExitCode {
    olo_token_pool::ownership::start();
    // (Ended by a signal, what is kept is written first: the vault is
    // saved a batch at a time. Blocked here, before any thread starts,
    // and waited for on the main one.)
    let mut signals: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: a signal set of this function's own, made empty, then two
    // signals added, and blocked for this thread and those it starts.
    unsafe {
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGTERM);
        libc::sigaddset(&mut signals, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
    }
    // (Antigravity's own setup put back, as builds that served it left it
    // pointed here: the host serves it no more either.)
    match clients::retire_agy() {
        Ok(r) => {
            for left in r.left {
                eprintln!("olo-pool-host: Antigravity’s setup was edited by hand and is left as it is: {left}");
            }
        }
        Err(e) => eprintln!("olo-pool-host: putting Antigravity’s setup back: {e}"),
    }
    let shared = gateway::Shared::launch(gateway::port(), || {});
    shared.set_hosted();
    if let Some(why) = shared.pool.lock().unwrap().error.clone().filter(|e| e.starts_with("Can’t listen")) {
        eprintln!("olo-pool-host: {why}");
        return std::process::ExitCode::FAILURE;
    }
    if let Err(e) = host::serve(shared.clone()) {
        eprintln!("olo-pool-host: {e}");
        return std::process::ExitCode::FAILURE;
    }
    // Capture installed Claude Code / Codex clients for each account on this
    // host so quota, reset-credit and claim requests go out as the clients
    // themselves send them (without a capture, Anthropic refuses cedar_ember
    // reads as the wrong surface).
    olo_token_pool::capture::follow(shared.clone(), std::time::Duration::from_secs(15));
    // Claude Code and Codex on this host use the pool (their settings as
    // they were are kept, for `put-back`), and Codex's daemon, which
    // outlives its windows, is kept on them.
    // Wait for CA + TLS proxy initialization before pointing clients.
    let ready = shared.wait_proxy_ready(std::time::Duration::from_secs(10));
    let proxy = intercept::port();
    if ready.finished {
        point_clients(&ready, proxy);
    } else {
        // CA initialization is still running; finish client setup once it
        // completes rather than abandoning configuration on slow startups.
        let s = shared.clone();
        let _ = std::thread::Builder::new().name("pool-host-clients".into()).spawn(move || {
            let later = s.wait_proxy_ready(std::time::Duration::from_secs(300));
            if later.finished {
                point_clients(&later, proxy);
            }
        });
    }
    codex_daemon::keep_following(std::time::Duration::from_secs(10));
    let mut got: libc::c_int = 0;
    // SAFETY: waits for one of the two signals blocked above.
    unsafe { libc::sigwait(&signals, &mut got) };
    // The user unit inherits the manager's stop timeout. Allow one
    // upstream renewal (30 s) and a little time for the vault write.
    let saved = shared.stop(std::time::Duration::from_secs(35));
    let _ = std::fs::remove_file(host::socket());
    match saved {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("olo-pool-host: stopping on signal {got} with unsaved accounts. {why}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn point_clients(ready: &gateway::ProxyReady, proxy: u16) {
    if ready.proxy_ok {
        for p in Provider::SERVED {
            if let Err(e) = clients::point_on_start(p, proxy) {
                eprintln!("olo-pool-host: {e}");
            }
        }
    } else if let Some(why) = &ready.error {
        eprintln!("olo-pool-host: proxy not ready; skipping client configuration: {why}");
    }
}

#[cfg(test)]
#[path = "../test_child.rs"]
mod test_child;

#[cfg(test)]
#[path = "../../../../tools/dev/test_dir.rs"]
mod test_dir;

#[test]
fn service_stop_reaches_the_unit_when_no_host_answers() {
    use std::{fs, os::unix::fs::PermissionsExt};

    if std::env::var_os("OLO_TEST_SERVICE_STOP").is_none() {
        let home = test_dir::new("stop-");
        let root = home.path();
        let stub = root.join("systemctl");
        fs::write(&stub, "#!/bin/sh\necho \"$@\" >> \"$HOME/commands\"\n").unwrap();
        fs::set_permissions(stub, fs::Permissions::from_mode(0o700)).unwrap();
        test_child::run(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .current_dir(root)
                .env("OLO_TEST_SERVICE_STOP", "1")
                .env("PATH", root)
                .env("HOME", root)
                .env("XDG_STATE_HOME", root)
                .env("XDG_RUNTIME_DIR", root)
                .env("TMPDIR", root),
        );
        return;
    }
    let root = std::env::current_dir().unwrap();
    assert_eq!(std::env::var_os("PATH").unwrap(), root);
    assert_eq!(host::socket(), root.join("olo/pool-host.sock"));
    assert_eq!(service("stop"), std::process::ExitCode::SUCCESS);
    assert!(fs::read_to_string(root.join("commands")).unwrap().lines().any(|line| line == "--user stop olo-pool.service"));
}

#[test]
#[ignore = "live: host startup with a loopback pool in a private home"]
fn restarting_the_host_repairs_the_proxy_without_losing_a_pause() {
    use olo_token_pool::{authority::Authority, store::Saved, upstream::Upstreams};
    use std::{fs, sync::Arc};

    // Run the host's startup code with its own client and state directories.
    if std::env::var_os("OLO_TEST_HOST_START").is_none() {
        let home = test_dir::new("pool-start-");
        let root = home.path();
        test_child::run(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--ignored")
                .env_clear()
                .current_dir(root)
                .env("OLO_TEST_HOST_START", "1")
                .env("HOME", root)
                .env("XDG_CONFIG_HOME", root.join("config"))
                .env("XDG_STATE_HOME", root.join("state"))
                .env("XDG_RUNTIME_DIR", root.join("run"))
                .env("CODEX_HOME", root.join("codex"))
                .env("CLAUDE_CONFIG_DIR", root.join("claude"))
                .env("TMPDIR", root)
                .env("OLO_POOL_PORT", "0")
                .env("OLO_POOL_PROXY_PORT", "0")
                .env("OLO_POOL_NO_TUNNEL", "1"),
        );
        return;
    }

    let root = std::env::current_dir().unwrap();
    assert_eq!(std::env::temp_dir(), root);
    assert_eq!(clients::claude_dir(), root.join("claude"));
    assert_eq!(clients::codex_dir(), root.join("codex"));
    assert_eq!(olo_xdg::config_dir(), root.join("config/olo"));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let upstream = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let start = || {
        let pool = gateway::Shared::new(Saved::default(), None, Upstreams::fake(&format!("http://{}", upstream.local_addr().unwrap())), || {});
        runtime.block_on(intercept::serve(pool, Arc::new(Authority::ephemeral()), 0, intercept::Who::Anyone)).unwrap().port()
    };
    let ready = gateway::ProxyReady { finished: true, proxy_ok: true, error: None };
    let port = start();
    let claude = clients::claude_dir().join("settings.json");
    let codex = clients::codex_dir().join(".env");
    fs::create_dir_all(clients::claude_dir()).unwrap();
    fs::create_dir_all(clients::codex_dir()).unwrap();
    let settings = serde_json::json!({"theme":"dark","env":{"HTTPS_PROXY":"http://sam.invalid:80"}});
    let dotenv = "OTHER=keep\nSSL_CERT_FILE=/ana/certs.pem\n";
    fs::write(&claude, settings.to_string()).unwrap();
    fs::write(&codex, dotenv).unwrap();
    point_clients(&ready, port);
    for p in Provider::SERVED {
        assert!(clients::enabled(p, port) && clients::pointed(p, port));
    }

    // A moved home leaves both clients naming the old CA. Only Codex is on.
    clients::set(Provider::Claude, false, port).unwrap();
    for path in [&claude, &codex] {
        let old = fs::read_to_string(path).unwrap().replace("/config/olo/pool-ca", "/previous/olo/pool-ca");
        fs::write(path, old).unwrap();
    }
    point_clients(&ready, port);
    assert!(clients::paused(Provider::Claude) && !clients::enabled(Provider::Claude, port));
    assert!(clients::pointed(Provider::Claude, port), "paused Claude still names the previous CA");
    assert!(clients::pointed(Provider::Codex, port));
    clients::set(Provider::Claude, true, port).unwrap();
    assert!(clients::enabled(Provider::Claude, port) && clients::pointed(Provider::Claude, port));

    // Pause Codex while the replacement host waits for readiness.
    let next = start();
    point_clients(&gateway::ProxyReady::default(), next);
    clients::set(Provider::Codex, false, port).unwrap();
    assert!(clients::pointed(Provider::Codex, port));
    point_clients(&ready, next);
    assert!(clients::paused(Provider::Codex) && !clients::enabled(Provider::Codex, next));
    assert!(clients::pointed(Provider::Codex, next) && clients::pointed(Provider::Claude, next));
    clients::set(Provider::Claude, false, next).unwrap();
    for p in Provider::SERVED {
        clients::put_back(p).unwrap();
    }
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(&claude).unwrap()).unwrap(), settings);
    assert_eq!(fs::read_to_string(&codex).unwrap(), dotenv);

    // A pause gives the host no claim on settings someone replaced or removed.
    point_clients(&ready, port);
    for p in Provider::SERVED {
        clients::set(p, false, port).unwrap();
    }
    let other = fs::read_to_string(&claude).unwrap().replace(&intercept::url(port), "http://kim.invalid:80");
    let cert = fs::read_to_string(&codex).unwrap().replace("/olo/pool-ca-bundle.pem", "/ana/certs.pem");
    fs::write(&claude, &other).unwrap();
    fs::write(&codex, &cert).unwrap();
    point_clients(&ready, next);
    assert_eq!(fs::read_to_string(&claude).unwrap(), other);
    assert_eq!(fs::read_to_string(&codex).unwrap(), cert);
    fs::remove_file(&claude).unwrap();
    fs::remove_file(&codex).unwrap();
    point_clients(&ready, next);
    assert!(!claude.exists() && !codex.exists());
    assert!(Provider::SERVED.into_iter().all(clients::paused));
}
