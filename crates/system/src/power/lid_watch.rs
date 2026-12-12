use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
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

// Closing the watching connection ends the signal iterator even when
// an assertion fails. The scope joins both threads before the test folder goes away.
struct Watch(zbus::blocking::Connection);

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.0.clone().close();
    }
}

#[test]
fn follows_the_lid_without_accessing_the_host_bus() {
    let dir = crate::test_dir::with_limit("lid-", 103);
    let address = format!("unix:path={}", dir.path().join("bus").display());
    std::thread::scope(|scope| {
        let (stop, stopped) = async_channel::bounded::<()>(1);
        let (listening, ready) = mpsc::channel();
        let socket = &address;
        scope.spawn(move || {
            async_io::block_on(async {
                let mut bus = olo_bus::bus::Bus::for_address(Some(socket)).await.unwrap();
                listening.send(()).unwrap();
                futures_lite::future::or(bus.run(), async {
                    let _ = stopped.recv().await;
                    Ok(())
                })
                .await
                .unwrap();
                bus.cleanup().await.unwrap();
            });
        });
        ready.recv_timeout(HANG_GUARD).expect("private bus startup");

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
        let watch = Watch(client.clone());
        scope.spawn(move || {
            // Closing the connection at teardown may end the iterator with an error.
            let _ = super::follow_lid(&client, |closed| {
                let _ = tx.send(closed);
            });
        });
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

        server.release_name(DEST).unwrap();
        lid.store(false, Ordering::SeqCst);
        server.request_name(DEST).unwrap();
        assert!(!rx.recv_timeout(HANG_GUARD).expect("open when the service returns"));
        drop(watch);
        drop(stop);
    });
}
