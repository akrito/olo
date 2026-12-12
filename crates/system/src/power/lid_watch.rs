use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    time::Duration,
};

use super::{DEST, MANAGER, PATH};

const HANG_GUARD: Duration = Duration::from_secs(75);

struct FakeLid {
    closed: Arc<AtomicBool>,
    first: AtomicBool,
    read: mpsc::Sender<()>,
}

#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl FakeLid {
    #[zbus(property)]
    fn lid_closed(&self) -> zbus::fdo::Result<bool> {
        if self.first.swap(false, Ordering::SeqCst) {
            return Err(zbus::fdo::Error::Failed("lid not ready".into()));
        }
        let closed = self.closed.load(Ordering::SeqCst);
        self.read.send(()).unwrap();
        Ok(closed)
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

    let lid = Arc::new(AtomicBool::new(true));
    let (read, reads) = mpsc::channel();
    let server = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name(DEST)
        .unwrap()
        .serve_at(PATH, FakeLid { closed: lid.clone(), first: AtomicBool::new(true), read })
        .unwrap()
        .build()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let client = zbus::blocking::connection::Builder::address(address.as_str()).unwrap().build().unwrap();
    std::thread::spawn(move || super::follow_lid(&client, |closed| tx.send(closed).unwrap()).unwrap());
    assert!(rx.recv_timeout(HANG_GUARD).expect("already closed when the first read failed"));
    reads.recv_timeout(HANG_GUARD).unwrap();

    // Wait until the watcher has read the repeated state before opening the lid.
    // If it forwards the duplicate, the next message will still say closed.
    let properties = "org.freedesktop.DBus.Properties";
    let changed = HashMap::from([("LidClosed", zvariant::Value::from(true))]);
    server.emit_signal(None::<&str>, PATH, properties, "PropertiesChanged", &(MANAGER, changed, Vec::<String>::new())).unwrap();
    reads.recv_timeout(HANG_GUARD).expect("read the repeated state");
    lid.store(false, Ordering::SeqCst);
    let empty = HashMap::<&str, zvariant::Value>::new();
    server.emit_signal(None::<&str>, PATH, properties, "PropertiesChanged", &(MANAGER, empty, vec!["LidClosed"])).unwrap();
    assert!(!rx.recv_timeout(HANG_GUARD).expect("open after invalidation"));

    lid.store(true, Ordering::SeqCst);
    server.emit_signal(None::<&str>, PATH, MANAGER, "PrepareForSleep", &(false,)).unwrap();
    assert!(rx.recv_timeout(HANG_GUARD).expect("closed while asleep"));
}
