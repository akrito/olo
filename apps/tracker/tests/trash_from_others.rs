//! Another program's or an agent's Move to Trash and Empty Trash
//! (`olo-tracker --trash PATH…`, `olo-tracker --empty-trash`), on a
//! headless display: what `--trash` moves is Tracker's own job, which
//! Edit ▸ Undo in a Tracker window takes back, and `--empty-trash` asks
//! over the Trash's window and removes nothing by itself.

use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};

use olo_kit_base::commands;
use olo_protocol::{Client, Reply, Request, WindowInfo};

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

const HANG_GUARD: Duration = Duration::from_secs(75);

/// Set for the copy of this test that runs in the session.
const IN_SESSION: &str = "OLO_TRACKER_TRASH_CHILD";

#[test]
#[ignore = "live: Tracker on a headless display, with app_server built"]
fn another_programs_trash_is_trackers_own_and_undone_there() {
    if std::env::var_os(IN_SESSION).is_some() {
        return in_the_session();
    }
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target")));
    if !target.join("debug/olo-app-server").try_exists().unwrap() {
        eprintln!("not tried: olo-app-server is missing from the dev build. Run jato build -p app_server");
        return;
    }
    let scratch = test_dir::new("tt");
    let dir = scratch.path();
    let home = dir.join("home");
    std::fs::create_dir(&home).unwrap();
    let session = |action: &str| {
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.args(["-I", concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/dev/tsession"), action, "trash"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", dir)
            .env("CARGO_TARGET_DIR", &target)
            .env("OLO_REALTIME", "0")
            .env("OLO_POOL_PORT", "0")
            .env("OLO_POOL_PROXY_PORT", "0")
            .env("TSESSION_DIR", dir)
            .env("HOME", &home);
        cmd
    };
    struct Stop(Command);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.status();
        }
    }
    let stop = Stop(session("stop"));
    assert!(session("start").args(["1280x800", "--owner", "none", "--home"]).arg(&home).status().unwrap().success());
    let env: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("desks/trash/env.json")).unwrap()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", dir)
        .env("OLO_REALTIME", "0")
        .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/no-bus", dir.display()))
        .env("PULSE_SERVER", format!("unix:{}/no-sound", dir.display()));
    for (key, value) in env.as_object().unwrap() {
        if let Some(value) = value.as_str() {
            child.env(key, value);
        }
    }
    child.env(IN_SESSION, "1").args(["--ignored", "--exact", std::thread::current().name().unwrap()]);
    let ran = child.status().unwrap();
    drop(stop);
    scratch.close().unwrap();
    assert!(ran.success(), "{ran}");
}

/// In the session, as its programs are: Tracker started by `--trash`, a
/// window of it, its Undo, then `--empty-trash`.
fn in_the_session() {
    let tracker = env!("CARGO_BIN_EXE_olo-tracker");
    let home = PathBuf::from(std::env::var_os("HOME").expect("the session's home"));
    let trash = olo_files::trash::trash_files();
    let in_trash = |p: &Path| trash.join(p.file_name().unwrap()).exists();
    let (notes, photo) = (home.join("zoe-notes.txt"), home.join("kim-photo.txt"));
    std::fs::write(&notes, "notes").unwrap();
    std::fs::write(&photo, "photo").unwrap();

    // Both in one call, with no Tracker running: this one is Tracker.
    struct Ends(Child);
    impl Drop for Ends {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let running = Ends(Command::new(tracker).arg("--trash").arg(&notes).arg("--trash").arg(&photo).spawn().unwrap());
    let pid = running.0.id();
    until("both files in the Trash", || !notes.exists() && !photo.exists() && in_trash(&notes) && in_trash(&photo));

    // A window of it (another call, handed to it), and its Undo, once
    // its Edit menu offers the job as one step.
    assert!(Command::new(tracker).arg(&home).status().unwrap().success());
    let surface = until_some("a window of Tracker's", || windows().into_iter().find(|w| w.pid == Some(pid as i32)).and_then(|w| w.surface));
    until("Undo Move to Trash in its Edit menu", || {
        commands::menus_in(pid, surface).is_some_and(|m| m.entries.iter().any(|e| e.command == "undo" && e.enabled && e.label.starts_with("Undo Move to Trash")))
    });
    assert!(commands::invoke_in(pid, surface, "undo"), "the window takes Undo");
    until("both files back where they were", || notes.exists() && photo.exists() && !in_trash(&notes) && !in_trash(&photo));

    // Empty Trash asks, over the Trash's window, and nothing goes before
    // the person answers.
    let list = home.join("sam-list.txt");
    std::fs::write(&list, "list").unwrap();
    assert!(Command::new(tracker).arg("--trash").arg(&list).status().unwrap().success());
    until("the list in the Trash", || !list.exists() && in_trash(&list));
    assert!(Command::new(tracker).arg("--empty-trash").status().unwrap().success());
    until("the Trash's window, and Tracker asking over it", || {
        let ours: Vec<WindowInfo> = windows().into_iter().filter(|w| w.pid == Some(pid as i32)).collect();
        ours.iter().any(|w| w.title == "Trash") && ours.iter().any(|w| w.title == "Empty Trash")
    });
    assert!(in_trash(&list), "the Trash keeps what it holds until the person answers");
}

/// app_server's windows (none while it can't be asked).
fn windows() -> Vec<WindowInfo> {
    match Client::connect().and_then(|mut c| c.request(&Request::ListWindows)) {
        Ok(Reply::Windows { windows }) => windows,
        _ => Vec::new(),
    }
}

/// Waits for `done`, looking again every 50 ms, up to the hang guard.
fn until(what: &str, done: impl Fn() -> bool) {
    until_some(what, || done().then_some(()));
}

fn until_some<T>(what: &str, found: impl Fn() -> Option<T>) -> T {
    let by = Instant::now() + HANG_GUARD;
    loop {
        if let Some(it) = found() {
            return it;
        }
        assert!(Instant::now() < by, "{what}: not within {} s", HANG_GUARD.as_secs());
        std::thread::sleep(Duration::from_millis(50));
    }
}
