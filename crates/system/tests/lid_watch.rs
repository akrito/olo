use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    time::Duration,
};

const DEST: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";

struct FakeLid(Arc<AtomicBool>);

#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl FakeLid {
    #[zbus(property)]
    fn lid_closed(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct TestBus(Child);

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn follows_the_lid_without_accessing_the_host_bus() {
    // Nix's isolated build has no /var/tmp; its TMPDIR is in its build
    // directory, which the builder puts under /var/tmp on the host.
    let parent = if std::path::Path::new("/var/tmp").is_dir() { "/var/tmp".into() } else { std::env::temp_dir() };
    let dir = tempfile::Builder::new().prefix("olo-lid-test-").tempdir_in(parent).unwrap();
    let address = format!("unix:path={}", dir.path().join("bus").display());
    let config = dir.path().join("bus.conf");
    std::fs::write(
        &config,
        format!(
            "<busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>\
             <policy context=\"default\"><allow user=\"*\"/><allow own=\"*\"/>\
             <allow send_destination=\"*\"/><allow receive_sender=\"*\"/></policy></busconfig>"
        ),
    )
    .unwrap();
    let mut process = Command::new("dbus-daemon")
        .args(["--nofork", "--print-address=1"])
        .arg(format!("--config-file={}", config.display()))
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the private D-Bus daemon");
    let stdout = process.stdout.take().unwrap();
    let _bus = TestBus(process);
    let mut ready = String::new();
    BufReader::new(stdout).read_line(&mut ready).unwrap();
    assert!(ready.trim().starts_with(&address), "private bus address: {ready}");
    // This integration test is a separate process and has one test.
    unsafe { std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", &address) };

    let lid = Arc::new(AtomicBool::new(false));
    let server = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name(DEST)
        .unwrap()
        .serve_at(PATH, FakeLid(lid.clone()))
        .unwrap()
        .build()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    olo_system::power::watch_lid(move |closed| tx.send(closed).unwrap()).unwrap();
    assert!(!rx.recv_timeout(Duration::from_secs(5)).expect("initial lid state"));

    for closed in [true, false] {
        lid.store(closed, Ordering::SeqCst);
        let changed = HashMap::from([("LidClosed", zvariant::Value::from(closed))]);
        server
            .emit_signal(None::<&str>, PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged", &(MANAGER, changed, Vec::<String>::new()))
            .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("lid change"), closed);
    }
}
