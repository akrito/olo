//! Start an empty host after an interrupted change. A replacement must
//! keep the hold even when a client from before Account Pool asks.
use olo_token_pool::{
    gateway::Shared, host, model::Provider,
    ownership::{self, Change, Mode},
    store::Store, upstream::Upstreams,
};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    process::{Child, Command},
    time::{Duration, Instant},
};

const HANG_GUARD: Duration = Duration::from_secs(75);

fn ask(verb: &str) -> Option<Value> {
    let mut s = UnixStream::connect(host::socket()).ok()?;
    writeln!(s, "{{\"do\":\"{verb}\"}}").unwrap();
    serde_json::from_str(&host::read_said(&s, HANG_GUARD).unwrap()).ok()
}

struct Host(Child);

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "live: pool host handover using a private socket, empty vault and port zero"]
fn a_change_survives_an_upgrade_and_the_old_host_stays_on_refusal() {
    let Some(root) = std::env::var_os("OLO_TEST_REPLACE").map(std::path::PathBuf::from) else {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "a_change_survives_an_upgrade_and_the_old_host_stays_on_refusal"])
            .env_clear()
            .current_dir(root)
            .env("OLO_TEST_REPLACE", root)
            .env("TMPDIR", root)
            .env("HOME", root)
            .env("CODEX_HOME", root.join("codex"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("PATH", root.join("bin"))
            .env("XDG_CONFIG_HOME", root.join("cfg"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("OLO_POOL_KEYFILE", root.join("key"))
            .env("OLO_POOL_PORT", "0")
            .env("OLO_POOL_PROXY_PORT", "0")
            .env("OLO_POOL_NO_TUNNEL", "1")
            .status().unwrap();
        assert!(status.success());
        return;
    };
    assert_eq!(root, std::env::current_dir().unwrap());
    assert_eq!(host::socket(), root.join("state/olo/pool-host.sock"));
    assert_eq!(olo_token_pool::store::path(), root.join("cfg/olo/pool.vault"));
    fs::create_dir(root.join("run")).unwrap();
    let (store, saved) = Store::open().unwrap();
    store.save(&saved).unwrap();
    ownership::start();
    let mock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let pool = Shared::new(saved, Some(store), Upstreams::fake(&format!("http://{}", mock.local_addr().unwrap())), || {});
    // On first use, systemd still restarts the service. The first
    // ownership change must wait until that restart has finished.
    assert!(std::path::Path::new("/usr/bin/flock").is_file());
    fs::create_dir(root.join("bin")).unwrap();
    let ctl = root.join("bin/systemctl");
    fs::write(&ctl, r#"#!/bin/sh
if [ "$2" = restart ]; then
  echo restarted > "$HOME/restarted"
  /usr/bin/flock -xn "$XDG_CONFIG_HOME/olo" /bin/true && echo raced > "$HOME/raced"
fi
exit 0
"#).unwrap();
    fs::set_permissions(&ctl, fs::Permissions::from_mode(0o700)).unwrap();

    let live = root.join("olo-pool-host-old");
    let next = root.join("olo-pool-host");
    fs::copy(env!("CARGO_BIN_EXE_olo-pool-host"), &live).unwrap();
    let mut host = Host(Command::new(&live).arg("serve").spawn().unwrap());
    let view = |pid, pending| {
        let guard = Instant::now() + HANG_GUARD;
        loop {
            if let Some(answer) = ask("view")
                && answer["pid"] == pid && answer["loaded"] == true && answer["port"].as_u64().is_some_and(|p| p > 0)
            {
                if pending {
                    assert_eq!(answer["account_pool"]["held"]["claude"], "unfinished");
                } else {
                    assert!(answer["account_pool"].is_null());
                }
                break;
            }
            assert!(Instant::now() < guard, "the pool did not answer");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    view(host.0.id(), false);
    let service = Command::new(&live).args(["service", "restart"]).output().unwrap();
    assert!(service.status.success() && root.join("restarted").exists());
    assert!(!root.join("raced").exists(), "the first change raced the systemd restart");
    fs::remove_file(root.join("restarted")).unwrap();
    ask("stop").unwrap();
    host.0.wait().unwrap();

    Change { provider: Provider::Claude, generation: 0, id: "change".into(), target: Mode::AccountPool }.begin(&pool).unwrap();
    drop(pool);
    let mut host = Host(Command::new(&live).arg("serve").spawn().unwrap());
    let pid = host.0.id();
    view(pid, true);
    fs::copy("/bin/false", &next).unwrap();
    for verb in ["upgrade", "restart"] {
        assert!(ask(verb).unwrap()["error"].is_string(), "an older host took over");
        view(pid, true);
    }
    // A service restart must also go through the current owner. A unit
    // restart here would lose the running program before checking the next.
    let service = Command::new(&live).args(["service", "restart"]).output().unwrap();
    assert!(!root.join("restarted").exists(), "systemd stopped the running owner");
    assert!(!service.status.success());
    view(pid, true);

    fs::copy(&live, &next).unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(ask("upgrade").unwrap()["error"].is_string());
    view(pid, true);
    fs::set_permissions(&next, fs::Permissions::from_mode(0o700)).unwrap();
    let reply = ask("upgrade").unwrap();
    let new = u32::try_from(reply["pid"].as_u64().expect("no new host")).unwrap();
    assert_ne!(pid, new);
    view(new, true);
    ask("stop").unwrap();
    let guard = Instant::now() + HANG_GUARD;
    while host.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < guard, "the keeper did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
}
