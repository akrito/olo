//! Run the provider on Deskbar's worker, then replace the test process in place.
use super::*;
use std::{fs, os::unix::process::CommandExt, process::Command, sync::mpsc, thread};

const HANG_GUARD: Duration = Duration::from_secs(75);
const CHILD: &str = "OLO_TEST_GLANCE";

#[test]
#[ignore = "live: Weather and Rex providers on a private display"]
fn providers_follow_deskbar_across_exec_and_exit_with_it() {
    let name = thread::current().name().unwrap().to_owned();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", &name, "--ignored", "--nocapture"]);
    if let Ok(app) = std::env::var(CHILD) {
        thread::spawn(|| {
            thread::sleep(HANG_GUARD);
            eprintln!("provider hang guard expired");
            std::process::exit(1);
        });
        let p = g::provider(&app).unwrap();
        let dir = g::dir();
        let previous = std::env::var("OLD_PROVIDER").ok();
        let changed = std::env::var_os("CHANGE_PROGRAM").is_some();
        let id = if previous.is_some() { 2 } else { 1 };
        let content = g::content_path(&dir, id);
        let (tx, rx) = mpsc::channel();
        let _watch = olo_kit::watch::watch([content.clone()], move |_| {
            let _ = tx.send(());
        })
        .unwrap();
        let (send, recv) = mpsc::channel();
        let folder = dir.clone();
        let ask = || {
            let w = Request { widget: id, kind: p.kinds[0].id.into(), options: Default::default(), size: Default::default() };
            g::write_json(&g::requests_path(&dir, p.app), &Requests { widgets: vec![w] }).unwrap();
        };
        if previous.is_none() {
            ask();
        }
        thread::spawn(move || {
            let mut provider = launch(&folder, p).unwrap();
            send.send(provider.id()).unwrap();
            provider.wait().unwrap();
        });
        let pid = recv.recv().unwrap();
        if let Some(old) = previous {
            assert_eq!(pid != old.parse::<u32>().unwrap(), changed, "{app} changed its process on the wrong reload");
            ask();
        }
        while !content.exists() {
            rx.recv().unwrap();
        }
        assert_eq!(fs::read_to_string(g::lock_path(&dir, &app)).unwrap().trim(), pid.to_string());
        if id == 1 {
            if changed {
                let installed = dir.join(p.program);
                fs::copy(&installed, dir.join("update")).unwrap();
                fs::rename(dir.join("update"), installed).unwrap();
            }
            panic!("{}", child.env("OLD_PROVIDER", pid.to_string()).exec());
        }
        return;
    }

    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target")));
    for (app, change) in [("weather", false), ("rex", false), ("weather", true)] {
        let program = g::provider(app).unwrap().program;
        let installed = target.join("debug").join(program);
        if !installed.exists() {
            eprintln!("not tried: build {program} for the provider test");
            return;
        }
        let scratch = crate::test_dir::new("glance");
        let dir = scratch.path();
        std::os::unix::fs::symlink(installed, dir.join(program)).unwrap();
        child
            .env_clear()
            .env(CHILD, app)
            .env("PATH", dir)
            .env(g::DIR_ENV, dir)
            .env("HOME", dir)
            .env("TMPDIR", dir)
            .env("XDG_RUNTIME_DIR", dir)
            .env("REX_SERVER_SOCKET", format!("unix://{}/absent", dir.display()))
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/no-bus", dir.display()))
            .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/no-bus", dir.display()));
        if change {
            child.env("CHANGE_PROGRAM", "1");
        }
        let status = child.status().unwrap();
        let lock = fs::File::open(g::lock_path(dir, app)).unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || tx.send(lock.lock()).unwrap());
        rx.recv_timeout(HANG_GUARD).expect("Deskbar ended but its provider kept the lock").unwrap();
        assert!(status.success(), "{app}, changed program: {change}");
    }
}
