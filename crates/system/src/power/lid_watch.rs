use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    time::Duration,
};

use super::{DEST, MANAGER, PATH};

const HANG_GUARD: Duration = Duration::from_secs(75);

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
    // Linux allows 107 bytes in a Unix socket path, including "/bus".
    let dir = crate::test_dir::with_limit("lid-", 103);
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
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the private D-Bus daemon");
    let stdout = process.stdout.take().unwrap();
    let _bus = TestBus(process);
    let (sent, ready) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let _ = sent.send(line);
    });
    let line = ready.recv_timeout(HANG_GUARD).expect("private bus startup");
    assert!(line.trim().starts_with(&address), "private bus address: {line}");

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
    let client = zbus::blocking::connection::Builder::address(address.as_str()).unwrap().build().unwrap();
    std::thread::spawn(move || super::follow_lid(&client, |closed| tx.send(closed).unwrap()).unwrap());
    assert!(!rx.recv_timeout(HANG_GUARD).expect("initial lid state"));

    for closed in [true, false] {
        lid.store(closed, Ordering::SeqCst);
        let changed = HashMap::from([("LidClosed", zvariant::Value::from(closed))]);
        server
            .emit_signal(None::<&str>, PATH, "org.freedesktop.DBus.Properties", "PropertiesChanged", &(MANAGER, changed, Vec::<String>::new()))
            .unwrap();
        assert_eq!(rx.recv_timeout(HANG_GUARD).expect("lid change"), closed);
    }
}
