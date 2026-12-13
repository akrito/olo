//! A backup to Google Drive while the network changes under it (Ben,
//! 2026-11-09: "make sure that if the active network changes mid backup
//! that diskbackup will seamlessly start using the new network and not
//! hang or error"), against the Google of our own: its connections cut
//! part way through a piece again and again, more often than a request is
//! tried, and the backup finishes, each piece going on from where Google
//! got to; then no network for a while: it waits (and says so), and goes
//! on when one comes back; and Stop ends a wait for the network at once.
//! (The changes are `olo_net::pretend_change`, which does what a real one
//! does: olo-net's own test makes real ones, in a network of its own.)

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
mod sources;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use olo_diskbackup::{
    Key, Limit, Options, Progress, Repo, Store, backup,
    drive::Drive,
    exclude::Excludes,
    oauth::{Client, Endpoints},
    restore::restore,
};

#[path = "support/google.rs"]
mod google;
use google::{Google, serve};

fn noise(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

const HANG_GUARD: Duration = Duration::from_secs(75);

#[test]
fn a_backup_goes_on_across_network_changes() {
    olo_net::testing::seed_online();
    let google = Arc::new(Mutex::new(Google { changes: 13, ..Google::default() }));
    let api = serve(google.clone());
    let endpoints = Endpoints { auth: format!("{api}/auth"), token: format!("{api}/token"), api: api.clone() };
    let client = Client { id: "123.apps.googleusercontent.com".into(), secret: "GOCSPX-secret".into() };
    let folder = Drive::folder(&client, "the-refresh", &endpoints).unwrap();
    let up = Arc::new(Limit::default());
    let stop = Arc::new(AtomicBool::new(false));
    let drive = Drive::new(client.clone(), "the-refresh".into(), "me@example.com".into(), folder.clone(), up.clone(), Arc::default(), endpoints.clone()).stopped_by(Some(stop.clone()));
    let store: Arc<dyn Store> = Arc::new(drive);

    let scratch = test_dir::new("network-");
    let base = scratch.path();
    let src = base.join("home");
    std::fs::create_dir_all(src.join("docs")).unwrap();
    std::fs::write(src.join("docs/note.txt"), "a note").unwrap();
    let big = noise(40 << 20, 5);
    std::fs::write(src.join("big.bin"), &big).unwrap();
    let key = Key::generate();
    let mut repo = Repo::init(store.clone(), key.clone(), Some(base.join("cache"))).unwrap();
    let excludes = Excludes::none();
    let opts = Options { sources: sources::home(base, &src), excludes: &excludes, host: "test".into(), one_file_system: true };
    let (cancel, progress) = (AtomicBool::new(false), Progress::default());
    let sent_before = up.passed();

    let snapshot = std::thread::scope(|s| {
        let (done, result) = std::sync::mpsc::channel();
        let (cancel, progress) = (&cancel, &progress);
        let backing_up = s.spawn(move || {
            let lock = repo.lock(false).unwrap();
            let r = backup(&mut repo, &opts, None, cancel, progress);
            drop(lock);
            done.send(r).unwrap();
        });
        // Google takes the first piece, then loses the connection more
        // often than the eight retries a request gets. The last cut leaves
        // the worker offline until we give it a route again.
        olo_net::testing::wait_for_waiter();
        assert!(!backing_up.is_finished());
        olo_net::pretend_change(true, None);
        let (_, snapshot) = result.recv_timeout(HANG_GUARD).expect("backup did not resume").unwrap();
        backing_up.join().unwrap();
        snapshot
    });
    let sent = up.passed() - sent_before;
    let g = google.lock().unwrap();
    assert!(g.cuts >= 13, "connections cut during upload: {}", g.cuts);
    assert_eq!(g.misplaced, 0, "every piece went on from where Google got to");
    drop(g);
    // (What a cut piece had sent goes again, nothing before it.)
    assert!(sent < big.len() as u64 + (12 + 2) * (8 << 20), "{sent}");

    // All there, restored from another copy of the repository.
    let repo2 = Repo::open(store.clone(), key.clone(), Some(base.join("cache2"))).unwrap();
    let out = base.join("out");
    restore(&repo2, &snapshot.tree, &src, &out, &cancel, &progress).unwrap();
    assert!(std::fs::read(out.join("big.bin")).unwrap() == big);
    assert_eq!(std::fs::read_to_string(out.join("docs/note.txt")).unwrap(), "a note");

    // Stop ends a wait for the network at once.
    olo_net::pretend_change(false, None);
    let (done, result) = std::sync::mpsc::channel();
    let putting = std::thread::spawn({
        let store = store.clone();
        move || done.send(store.put("index/stopped", b"x")).unwrap()
    });
    olo_net::testing::wait_for_waiter();
    stop.store(true, Relaxed);
    olo_net::nudge();
    let r = result.recv_timeout(HANG_GUARD).expect("Stop did not wake the upload");
    putting.join().unwrap();
    assert_eq!(r.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    olo_net::pretend_change(true, None);
}
