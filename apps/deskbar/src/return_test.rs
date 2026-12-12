use super::*;
use std::process::Command;

const HANG_GUARD: Duration = Duration::from_secs(75);
static CHILD: std::sync::OnceLock<Order> = std::sync::OnceLock::new();

#[derive(Debug, PartialEq)]
enum Order {
    StillListed,
    EmptyFirst,
    CloseFirst,
}

/// Run the actual Deskbar on a private desktop. Its window looper must
/// stay alive until the app has handled both Closed and the return.
#[test]
#[ignore = "live: Deskbar on one headless output, with app_server and olo-bus built"]
fn bar_returns_while_the_old_window_is_still_closing() {
    if let Ok(order) = std::env::var("OLO_DESKBAR_RETURN_CHILD") {
        assert_eq!(std::env::var("OLO_TEST_DESKTOP").as_deref(), Ok("bar"));
        CHILD.set(match order.as_str() {
            "still-listed" => Order::StillListed,
            "empty-first" => Order::EmptyFirst,
            "close-first" => Order::CloseFirst,
            _ => panic!("unknown display event order"),
        }).unwrap();
        let (done, wait) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            if let Err(mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(HANG_GUARD) {
                eprintln!("hang guard waiting for Deskbar to replace the old bar");
                std::process::exit(1);
            }
        });
        main();
        drop(done);
        if CHILD.get() != Some(&Order::StillListed) {
            assert_eq!(GAP.get(), Some(&true), "{order} kept a bar after the empty display list");
        }
        assert!(REPLACED.load(std::sync::atomic::Ordering::Acquire), "Deskbar kept the closing window instead of opening its replacement");
        return;
    }

    use std::os::unix::fs::DirBuilderExt;
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target")));
    for bin in ["olo-app-server", "olo-bus"] {
        assert!(target.join("debug").join(bin).is_file(), "build app_server and olo-bus first");
    }
    let dir = std::env::temp_dir().join(format!("db{}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let home = dir.join("home");
    std::fs::create_dir(&home).unwrap();
    let session = |action: &str| {
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.args(["-I", concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/dev/tsession"), action, "bar"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", &dir)
            .env("CARGO_TARGET_DIR", &target)
            .env("OLO_REALTIME", "0")
            .env("OLO_POOL_PORT", "0")
            .env("OLO_POOL_PROXY_PORT", "0")
            .env("TSESSION_DIR", &dir)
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
    assert!(session("start").args(["2560x1600", "--owner", "none", "--home"]).arg(&home).status().unwrap().success());
    let env: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("desks/bar/env.json")).unwrap()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", &dir)
        .env("OLO_REALTIME", "0")
        .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/no-bus", dir.display()))
        .env("PULSE_SERVER", format!("unix:{}/no-sound", dir.display()));
    for (key, value) in env.as_object().unwrap() {
        if let Some(value) = value.as_str() {
            child.env(key, value);
        }
    }
    child.args(["--ignored", "--exact", std::thread::current().name().unwrap()]);
    // A close can also reach the app while the display stays listed.
    // The window ID must rule out that closing bar on its own.
    let results = ["still-listed", "empty-first", "close-first"].map(|order| child.env("OLO_DESKBAR_RETURN_CHILD", order).status().unwrap());
    drop(stop);
    std::fs::remove_dir_all(dir).unwrap();
    assert!(results.iter().all(|s| s.success()), "{results:?}");
}

static REPLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The old window drops its state after window_closing, before its
/// looper ends. Send the returning display then and wait for the app.
#[derive(Default)]
struct Return(Vec<OutputInfo>);

struct Gap;
static GAP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn depart() {
    tell(Msg::Outputs(Vec::new()));
    olo_kit::proxy().send(Gap);
}

struct Check(olo_kit::WindowId, mpsc::Sender<()>);

impl Drop for Return {
    fn drop(&mut self) {
        let (done, wait) = mpsc::channel();
        if CHILD.get() == Some(&Order::CloseFirst) {
            depart();
        }
        tell(Msg::Outputs(std::mem::take(&mut self.0)));
        olo_kit::proxy().send(Check(*OLD.get().unwrap(), done));
        wait.recv().unwrap();
    }
}

static OLD: std::sync::OnceLock<olo_kit::WindowId> = std::sync::OnceLock::new();

pub(super) fn observe(hub: &Hub, message: &dyn std::any::Any) {
    if CHILD.get().is_none() {
        return;
    }
    if message.is::<Gap>() {
        GAP.set(hub.bars.is_empty()).unwrap();
    } else if let Some(Check(old, done)) = message.downcast_ref::<Check>() {
        if let [(_, bar)] = hub.bars.as_slice()
            && bar.id() != *old
        {
            // The replacement must have a real surface and answer on its
            // own looper while the old one is still finishing its close.
            let done = done.clone();
            bar.with(move |cx| {
                REPLACED.store(cx.surface_id().is_some(), std::sync::atomic::Ordering::Release);
                done.send(()).unwrap();
                olo_kit::quit();
            });
        } else {
            done.send(()).unwrap();
            olo_kit::quit();
        }
    } else if let Some(Msg::Outputs(outputs)) = message.downcast_ref::<Msg>()
        && !outputs.is_empty()
        && let [(_, bar)] = hub.bars.as_slice()
        && OLD.set(bar.id()).is_ok()
    {
        let outputs = outputs.clone();
        bar.with(move |cx| {
            cx.window_state::<Return>().0 = outputs;
            if CHILD.get() == Some(&Order::EmptyFirst) {
                depart();
            }
            cx.close_window();
        });
    }
}
