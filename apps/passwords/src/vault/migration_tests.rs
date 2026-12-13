//! Only the child created here can use the fake Secret Service. It has
//! its own home, bus and display, even when the parent runs other tests.

use std::{
    fs,
    process::Command,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use super::*;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const HANG_GUARD: Duration = Duration::from_secs(75);
const SERVICE: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const ITEM: &str = "/org/freedesktop/secrets/collection/login/1";
const SESSION: &str = "/org/freedesktop/secrets/session/test";

fn object(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path).unwrap()
}

#[derive(Default)]
struct State {
    present: bool,
    fail_delete: bool,
    acknowledge_only: bool,
    replaced: bool,
    extra: bool,
    searches: usize,
    deletes: usize,
}
#[derive(Clone)]
struct Peer(Arc<Mutex<State>>);

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Peer {
    fn search_items(&self, attrs: HashMap<String, String>) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        assert_eq!(attrs, attributes());
        let mut state = self.0.lock().unwrap();
        state.searches += 1;
        (if state.present { vec![object(ITEM)] } else { vec![] }, vec![])
    }

    fn open_session(&self, algorithm: &str, _input: OwnedValue) -> zbus::fdo::Result<(OwnedValue, OwnedObjectPath)> {
        if algorithm != "plain" {
            return Err(zbus::fdo::Error::NotSupported("plain only".into()));
        }
        Ok((Value::from("").try_into().unwrap(), object(SESSION)))
    }
}

fn attributes() -> HashMap<String, String> {
    KEY_ATTRS.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
}

struct Item(Arc<Mutex<State>>);

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    #[zbus(property)]
    fn attributes(&self) -> HashMap<String, String> {
        // Both Olo and GNOME add a generic schema to items created
        // without one. A further attribute identifies a different item.
        let mut attrs = attributes();
        attrs.insert("xdg:schema".into(), "org.freedesktop.Secret.Generic".into());
        if self.0.lock().unwrap().extra {
            attrs.insert("account".into(), "ana".into());
        }
        attrs
    }

    #[zbus(out_args("secret"))]
    fn get_secret(&self, session: OwnedObjectPath) -> ((OwnedObjectPath, Vec<u8>, Vec<u8>, String),) {
        let state = self.0.lock().unwrap();
        assert!(state.present);
        ((session, vec![], vec![if state.replaced { 8 } else { 7 }; 32], "application/octet-stream".into()),)
    }

    fn delete(&self) -> zbus::fdo::Result<OwnedObjectPath> {
        let mut state = self.0.lock().unwrap();
        if state.fail_delete {
            return Err(zbus::fdo::Error::Failed("try again".into()));
        }
        if state.acknowledge_only {
            return Ok(object("/"));
        }
        state.deletes += 1;
        state.present = false;
        Ok(object("/"))
    }
}

struct Session;
#[zbus::interface(name = "org.freedesktop.Secret.Session")]
impl Session {
    fn close(&self) {}
}

#[test]
fn passwords_survive_an_interrupted_migration() {
    with_service("vault::migration_tests::passwords_survive_an_interrupted_migration", interruptions);
}

#[test]
fn a_bad_copy_or_a_failed_retirement_is_retried() {
    with_service("vault::migration_tests::a_bad_copy_or_a_failed_retirement_is_retried", failures);
}

fn with_service(test: &str, run: fn(&Path, &Mutex<State>, &Connection)) {
    let Some(dir) = std::env::var_os("MIGRATION_CHILD") else {
        let dir = crate::test_dir::TestDir::new("migrate");
        let bus = format!("unix:path={}/bus", dir.display());
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env_clear()
            .env("MIGRATION_CHILD", &*dir)
            .env("HOME", &*dir)
            .env("TMPDIR", &*dir)
            .env("XDG_RUNTIME_DIR", &*dir)
            .env("XDG_CONFIG_HOME", &*dir)
            .env("DBUS_SESSION_BUS_ADDRESS", bus)
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/nonexistent")
            .env("WAYLAND_DISPLAY", "test-display")
            .status()
            .unwrap();
        assert!(child.success());
        assert!(dir.join("finished").is_file(), "the migration child ran no test");
        return;
    };
    let (_done, guard) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if matches!(guard.recv_timeout(HANG_GUARD), Err(mpsc::RecvTimeoutError::Timeout)) {
            eprintln!("private migration child stalled");
            std::process::exit(1);
        }
    });
    let dir = PathBuf::from(dir);
    let address = format!("unix:path={}/bus", dir.display());
    assert_eq!(std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(), address);
    let mut bus = smol::block_on(olo_bus::bus::Bus::for_address(Some(&address))).unwrap();
    let _bus = smol::spawn(async move { bus.run().await.unwrap() });
    let state = Arc::new(Mutex::new(State::default()));
    let service = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .serve_at(ROOT, Peer(state.clone()))
        .unwrap()
        .serve_at(ITEM, Item(state.clone()))
        .unwrap()
        .serve_at(SESSION, Session)
        .unwrap()
        .name(SERVICE)
        .unwrap()
        .build()
        .unwrap();
    let scratch = crate::test_dir::TestDir::new("stores-");
    run(&scratch, &state, &service);
    fs::write(dir.join("finished"), []).unwrap();
}

fn old_store(dir: &Path, state: &Mutex<State>) -> PathBuf {
    *state.lock().unwrap() = State { present: true, ..State::default() };
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("passwords.vault");
    let mut old = Vault::open_at(file.clone(), None).unwrap();
    super::tests::login(&mut old, "sam");
    old.keep_file("ana", b"notes").unwrap();
    old.keep_file("kim", b"draft").unwrap();
    old.data.next_rev = 13;
    old.save().unwrap();
    file
}

thread_local! {
    static STOP: std::cell::Cell<Option<(&'static str, bool)>> = const { std::cell::Cell::new(None) };
}

pub(super) fn checkpoint(point: &str, path: &Path) -> std::io::Result<()> {
    let Some((at, corrupt)) = STOP.get() else { return Ok(()) };
    if at != point {
        return Ok(());
    }
    STOP.set(None);
    if corrupt { fs::write(path, b"incomplete") } else { Err(std::io::Error::other("interrupted")) }
}

fn interruptions(dir: &Path, state: &Mutex<State>, _: &Connection) {
    let blob = olo_login_key::vault_key(b"sam", [5; 16]);
    let before = ["Decoded", "Marked", "Attachment", "FilesReady", "Written", "Verified"];
    let after = ["Switched", "Reopened", "Removed", "BeforeDelete", "Deleted", "Finished"];
    for step in before.into_iter().chain(after) {
        eprintln!("interrupt at {step}");
        let file = old_store(&dir.join(step), state);
        let old = fs::read(&file).unwrap();
        STOP.set(Some((step, false)));
        let result = Vault::verified(file.clone(), &blob, None);
        if matches!(step, "Removed" | "BeforeDelete" | "Deleted") {
            assert!(result.unwrap().cleanup_pending());
        } else {
            assert!(result.is_err(), "{step}");
        }
        if step == "Marked" {
            assert!(!fs::read_dir(file.parent().unwrap()).unwrap().flatten().any(|e| e.file_name().as_encoded_bytes().starts_with(b"passwords-files-")), "created a folder before recording its name");
        }
        assert!(STOP.get().is_none(), "did not reach {step}");
        let interrupted = fs::read(&file).unwrap();
        if before.contains(&step) {
            assert_eq!(old, interrupted);
            let v = Vault::open_at(file.clone(), None).unwrap();
            assert_eq!(v.data.next_rev, 13);
            assert_eq!(v.file("ana").unwrap().as_slice(), b"notes");
        } else {
            assert!(interrupted.starts_with(b"TABV\x02"));
            // Run the original open path both before and after retirement.
            let error = Vault::open_at(file.clone(), None).err().expect("old reader accepted v2");
            let expected = if state.lock().unwrap().present { "newer" } else { "missing" };
            assert!(error.to_string().contains(expected), "{error}");
            assert_eq!(fs::read(&file).unwrap(), interrupted);
        }
        let v = Vault::verified(file.clone(), &blob, None).unwrap();
        assert_eq!(v.data.next_rev, 13);
        assert_eq!(v.file("ana").unwrap().as_slice(), b"notes");
        assert_eq!(v.data.entries[0].item.title, "sam");
        assert_eq!(v.file("kim").unwrap().as_slice(), b"draft");
        assert!(!file.with_file_name("passwords-files/ana").exists());
        assert_eq!(state.lock().unwrap().deletes, 1);
        assert!(!state.lock().unwrap().present, "the old key is still in the login keyring");
        let searches = state.lock().unwrap().searches;
        v.save().unwrap();
        drop(v);
        let reopened = Vault::verified(file, &blob, None).unwrap();
        assert_eq!(reopened.data.entries[0].item.fields[0].value, "hunter2");
        assert_eq!(reopened.file("ana").unwrap().as_slice(), b"notes");
        assert_eq!(state.lock().unwrap().searches, searches, "a completed migration used the keyring");
    }
}

fn failures(dir: &Path, state: &Mutex<State>, _: &Connection) {
    use super::migrate::Problem;
    let blob = olo_login_key::vault_key(b"sam", [5; 16]);
    let next = olo_login_key::vault_key(b"ana", [5; 16]);
    for step in ["Attachment", "Written"] {
        let file = old_store(&dir.join(format!("corrupt-{step}")), state);
        let original = fs::read(&file).unwrap();
        STOP.set(Some((step, true)));
        assert!(Vault::verified(file.clone(), &blob, None).is_err());
        assert!(STOP.get().is_none());
        assert_eq!(fs::read(&file).unwrap(), original);
        assert!(state.lock().unwrap().present);
        assert_eq!(Vault::open_at(file.clone(), None).unwrap().file("ana").unwrap().as_slice(), b"notes");
        assert_eq!(Vault::verified(file, &blob, None).unwrap().data.next_rev, 13);
    }
    let file = old_store(&dir.join("switched"), state);
    STOP.set(Some(("Switched", false)));
    assert!(Vault::verified(file.clone(), &blob, None).is_err());
    let installed = fs::read(&file).unwrap();
    let mut damaged = installed.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&file, &damaged).unwrap();
    assert!(Vault::verified(file.clone(), &blob, None).is_err());
    assert_eq!(fs::read(&file).unwrap(), damaged);
    assert_eq!(state.lock().unwrap().deletes, 0);
    assert!(file.with_file_name("passwords-files/ana").exists());
    fs::write(&file, installed).unwrap();
    assert_eq!(Vault::verified(file, &blob, None).unwrap().data.next_rev, 13);

    let file = old_store(&dir.join("retry"), state);
    state.lock().unwrap().fail_delete = true;
    assert!(Vault::verified(file.clone(), &blob, None).unwrap().cleanup_pending());
    let installed = fs::read(&file).unwrap();
    assert!(installed.starts_with(b"TABV\x02"));
    assert!(matches!(Vault::verified(file.clone(), &next, None), Err(Problem::Previous)));
    assert_eq!(fs::read(&file).unwrap(), installed);
    state.lock().unwrap().fail_delete = false;
    state.lock().unwrap().acknowledge_only = true;
    assert!(Vault::verified(file.clone(), &blob, None).unwrap().cleanup_pending());
    assert_eq!(fs::read(&file).unwrap(), installed);
    state.lock().unwrap().acknowledge_only = false;
    state.lock().unwrap().replaced = true;
    assert!(Vault::verified(file.clone(), &blob, None).unwrap().cleanup_pending());
    assert_eq!(state.lock().unwrap().deletes, 0);
    state.lock().unwrap().replaced = false;
    state.lock().unwrap().extra = true;
    assert!(Vault::verified(file.clone(), &blob, None).unwrap().cleanup_pending());
    assert_eq!(state.lock().unwrap().deletes, 0);
    state.lock().unwrap().extra = false;
    let v = Vault::verified(file.clone(), &blob, None).unwrap();
    assert_eq!(state.lock().unwrap().deletes, 1);
    assert!(matches!(Vault::verified(file.clone(), &blob, None), Err(Problem::AlreadyOpen)));
    assert!(matches!(Vault::confirmed_alone(file.clone(), &blob), Err(Problem::AlreadyOpen)));
    drop(v);
    let original = fs::read(&file).unwrap();
    let other = olo_login_key::vault_key(b"sam", [6; 16]);
    assert!(matches!(Vault::verified(file.clone(), &other, None), Err(Problem::Changed)));
    assert!(matches!(Vault::verified(file.clone(), &next, Some(&other)), Err(Problem::Previous)));
    assert!(matches!(Vault::verified(file.clone(), &next, Some(&next)), Err(Problem::Previous)));
    assert_eq!(fs::read(&file).unwrap(), original);
    drop(Vault::verified(file.clone(), &next, Some(&blob)).unwrap());
    assert!(matches!(Vault::verified(file.clone(), &blob, None), Err(Problem::Previous)));
    assert_eq!(Vault::verified(file, &next, None).unwrap().file("ana").unwrap().as_slice(), b"notes");
}

#[test]
fn a_sealed_vault_opens_while_cleanup_waits() {
    with_service("vault::migration_tests::a_sealed_vault_opens_while_cleanup_waits", |dir, state, service| {
        let blob = olo_login_key::vault_key(b"kim", [3; 16]);
        let next = olo_login_key::vault_key(b"ana", [3; 16]);
        for case in ["missing", "offline", "refused", "unverified", "saving"] {
            let file = old_store(&dir.join(case), state);
            let old = file.with_file_name("passwords-files/ana");
            let original = fs::read(&old).unwrap();
            STOP.set(Some(("Switched", false)));
            assert!(Vault::verified(file.clone(), &blob, None).is_err());
            assert!(STOP.get().is_none());
            match case {
                "missing" => state.lock().unwrap().present = false,
                "offline" => assert!(service.release_name(SERVICE).unwrap()),
                "unverified" => fs::write(&old, b"incomplete").unwrap(),
                "saving" => fs::write(old.with_extension("tmp"), b"pending").unwrap(),
                _ => state.lock().unwrap().fail_delete = true,
            }
            let unchanged = fs::read(&old).unwrap();
            let v = Vault::verified(file.clone(), &blob, None).unwrap();
            assert!(v.cleanup_pending(), "{case}");
            assert_eq!(v.file("ana").unwrap().as_slice(), b"notes");
            assert_eq!(v.data.entries[0].item.title, "sam");
            v.save().unwrap();
            drop(v);
            if case != "refused" {
                assert_eq!(fs::read(&old).unwrap(), unchanged);
            }
            if case == "unverified" {
                fs::write(&old, original).unwrap();
            }
            if case == "saving" {
                assert_eq!(fs::read(old.with_extension("tmp")).unwrap(), b"pending");
                fs::remove_file(old.with_extension("tmp")).unwrap();
            }
            if case == "offline" {
                let v = Vault::verified(file.clone(), &next, Some(&blob)).unwrap();
                assert!(v.cleanup_pending());
            }
            assert_eq!(state.lock().unwrap().deletes, 0);
            if case == "offline" {
                service.request_name(SERVICE).unwrap();
            }
            state.lock().unwrap().present = true;
            state.lock().unwrap().fail_delete = false;
            let v = Vault::verified(file, if case == "offline" { &next } else { &blob }, None).unwrap();
            assert!(!v.cleanup_pending());
            assert_eq!(v.file("ana").unwrap().as_slice(), b"notes");
            assert!(!old.exists());
            assert_eq!(state.lock().unwrap().deletes, 1);
        }
    });
}

#[test]
fn an_older_writer_cannot_replace_a_sealed_vault() {
    with_service("vault::migration_tests::an_older_writer_cannot_replace_a_sealed_vault", |dir, state, _| {
        let file = old_store(dir, state);
        let mut older = Vault::open_at(file.clone(), None).unwrap();
        let blob = olo_login_key::vault_key(b"kim", [7; 16]);
        state.lock().unwrap().fail_delete = true;
        assert!(Vault::verified(file.clone(), &blob, None).unwrap().cleanup_pending());
        let committed = fs::read(&file).unwrap();
        assert!(committed.starts_with(b"TABV\x02"));
        older.data.next_rev += 1;
        assert!(older.save().is_err(), "the older writer replaced v2");
        assert_eq!(fs::read(&file).unwrap(), committed);
        older.keep_file("ana", b"late change").unwrap();
        let late = file.with_file_name("passwords-files/ana");
        let unchanged = fs::read(&late).unwrap();
        state.lock().unwrap().fail_delete = false;
        let mut v = Vault::verified(file.clone(), &blob, None).unwrap();
        assert_eq!(v.data.next_rev, 13);
        assert!(!v.cleanup_pending());
        assert_eq!(state.lock().unwrap().deletes, 1);
        assert_eq!(v.file("ana").unwrap().as_slice(), b"notes");
        assert_eq!(fs::read(&late).unwrap(), unchanged);
        v.reset().unwrap();
        drop(v);
        let guard = file.with_extension("tmp");
        fs::remove_dir(&guard).unwrap();
        let v = Vault::verified(file, &blob, None).unwrap();
        assert!(v.data.entries.is_empty());
        assert!(older.save().is_err());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(guard.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert!(fs::read_dir(guard).unwrap().next().is_none());
    });
}

#[test]
fn an_opening_that_lost_the_salt_race_cannot_replace_the_new_store() {
    use super::migrate::Problem;
    let dir = crate::test_dir::TestDir::new("salt-race");
    let file = dir.join("passwords.vault");
    let first = olo_login_key::vault_key(b"kim", olo_login_key::vault_salt(&file).unwrap());
    let last = olo_login_key::vault_key(b"kim", olo_login_key::vault_salt(&file).unwrap());
    let mut unknown = first.clone();
    unknown[0] = 2;
    assert!(matches!(Vault::verified(file.clone(), &unknown, None), Err(Problem::Newer)));
    assert!(!file.exists());
    let mut v = Vault::verified(file.clone(), &first, None).unwrap();
    let login = super::tests::login(&mut v, "sam");
    v.keep_file("notes", b"draft").unwrap();
    v.save().unwrap();
    drop(v);
    let new_store = fs::read(&file).unwrap();
    assert!(matches!(Vault::verified(file.clone(), &last, None), Err(Problem::Changed)));
    assert_eq!(fs::read(&file).unwrap(), new_store);
    let retry = olo_login_key::vault_key(b"kim", olo_login_key::vault_salt(&file).unwrap());
    let v = Vault::verified(file, &retry, None).unwrap();
    assert_eq!(v.get(&login.vault_id, &login.id).unwrap().title, login.title);
    assert_eq!(v.file("notes").unwrap().as_slice(), b"draft");
}

#[test]
fn a_save_waiting_for_rename_needs_confirmation() {
    with_service("vault::migration_tests::a_save_waiting_for_rename_needs_confirmation", |dir, state, _| {
        use super::migrate::Problem;
        let blob = olo_login_key::vault_key(b"kim", [6; 16]);
        for case in ["complete", "cut", "older", "interrupted", "rename"] {
            let file = old_store(&dir.join(case), state);
            let mut older = Vault::open_at(file.clone(), None).unwrap();
            let committed = fs::read(&file).unwrap();
            let tmp = file.with_extension("tmp");
            let kept = file.with_extension("uncommitted.tmp");
            older.data.next_rev = if case == "older" { 12 } else { 14 };
            older.data.entries[0].item.title = "ana".into();
            let mut bytes = seal(&older.key, &Zeroizing::new(serde_json::to_vec(&older.data).unwrap()));
            if case == "cut" {
                bytes.pop();
            }
            fs::write(&tmp, &bytes).unwrap();
            let searches = state.lock().unwrap().searches;
            assert!(matches!(Vault::verified(file.clone(), &blob, None), Err(Problem::AlreadyOpen)));
            assert_eq!(state.lock().unwrap().searches, searches);
            assert_eq!(fs::read(&tmp).unwrap(), bytes);
            assert_eq!(fs::read(&file).unwrap(), committed);
            assert_eq!(state.lock().unwrap().deletes, 0);
            let v = match case {
                "rename" => {
                    fs::rename(&tmp, &file).unwrap();
                    Vault::verified(file.clone(), &blob, None).unwrap()
                }
                "older" => {
                    assert!(matches!(Vault::confirmed_alone(file.clone(), &blob), Err(Problem::Changed)));
                    assert_eq!(fs::read(&kept).unwrap(), bytes);
                    assert_eq!(fs::read(&file).unwrap(), committed);
                    assert_eq!(state.lock().unwrap().deletes, 0);
                    continue;
                }
                "interrupted" => {
                    STOP.set(Some(("Exchanged", false)));
                    assert!(Vault::confirmed_alone(file.clone(), &blob).is_err());
                    assert!(STOP.get().is_none());
                    assert_eq!(fs::read(&kept).unwrap(), bytes);
                    assert_eq!(fs::read(&file).unwrap(), committed);
                    Vault::verified(file.clone(), &blob, None).unwrap()
                }
                _ => Vault::confirmed_alone(file.clone(), &blob).unwrap(),
            };
            assert_eq!(v.data.entries[0].item.title, if case == "cut" { "sam" } else { "ana" });
            assert_eq!(state.lock().unwrap().deletes, 1);
            assert!(!v.cleanup_pending());
            assert!(!kept.exists());
            drop(v);
            let sealed = fs::read(&file).unwrap();
            assert!(older.save().is_err());
            assert_eq!(fs::read(&file).unwrap(), sealed);
        }
    });
}

use crate::store::{FromStore, Job, Need, Open, OpenSource, Reply, Store};

fn worker() -> (Store, impl Fn(&Store) -> Reply) {
    let (tx, rx) = mpsc::channel();
    let store = Store::new(olo_kit::Proxy::new(move |message| {
        if let Ok(answer) = message.downcast::<FromStore>() {
            let _ = tx.send(*answer);
        }
    }));
    let next = move |store: &Store| loop {
        let response = rx.recv_timeout(HANG_GUARD).expect("waiting for the store worker");
        if response.generation == store.generation {
            break response.reply;
        }
    };
    (store, next)
}

#[test]
fn a_locked_store_waits_for_a_verified_password() {
    with_service("vault::migration_tests::a_locked_store_waits_for_a_verified_password", |_, state, _| {
        let file = super::path();
        assert!(file.starts_with(std::env::var_os("MIGRATION_CHILD").unwrap()));
        let blob = olo_login_key::vault_key(b"kim", [8; 16]);
        let mut v = Vault::verified(file.clone(), &blob, None).unwrap();
        super::tests::login(&mut v, "ana");
        v.save().unwrap();
        drop(v);
        let before = fs::read(&file).unwrap();
        let (mut store, next) = worker();
        store.connect();
        assert!(matches!(next(&store), Reply::Locked(_, Need::Password)));
        store.open(Open::Cached);
        assert!(matches!(next(&store), Reply::Locked(OpenSource::Biometric, Need::Password)));
        assert_eq!(state.lock().unwrap().searches, 0, "opening a sealed store without a password used the keyring");
        assert_eq!(fs::read(&file).unwrap(), before);

        let opened = |store: &Store, source| {
            assert!(matches!(next(store), Reply::Opened(reply) if reply.source == source));
            while !matches!(next(store), Reply::Loaded) {}
        };
        store.open(Open::Verified(blob, OpenSource::Prompt));
        opened(&store, OpenSource::Prompt);
        store.close(false);
        store.open(Open::Cached);
        opened(&store, OpenSource::Biometric);
        store.close(true);
        store.open(Open::Cached);
        assert!(matches!(next(&store), Reply::Locked(_, Need::Password)));

        let changed = olo_login_key::vault_key(b"ana", [8; 16]);
        store.open(Open::Verified(changed.clone(), OpenSource::Screen));
        assert!(matches!(next(&store), Reply::Locked(OpenSource::Screen, Need::Previous)));
        store.close(true);
        store.open(Open::Previous(Zeroizing::new("kim".into())));
        assert!(matches!(next(&store), Reply::Locked(_, Need::Password)));
        store.open(Open::Verified(changed.clone(), OpenSource::Deskbar));
        assert!(matches!(next(&store), Reply::Locked(_, Need::Previous)));
        store.open(Open::Previous(Zeroizing::new("sam".into())));
        assert!(matches!(next(&store), Reply::Locked(_, Need::Previous)));
        assert_eq!(fs::read(&file).unwrap(), before);
        store.open(Open::Previous(Zeroizing::new("kim".into())));
        opened(&store, OpenSource::Deskbar);
        store.close(true);
        store.open(Open::Verified(changed, OpenSource::Screen));
        opened(&store, OpenSource::Screen);
    });
}

#[test]
fn keeping_the_committed_vault_preserves_the_other_save() {
    with_service("vault::migration_tests::keeping_the_committed_vault_preserves_the_other_save", |dir, state, _| {
        let file = old_store(dir, state);
        let blob = olo_login_key::vault_key(b"kim", [6; 16]);
        let mut older = Vault::open_at(file.clone(), None).unwrap();
        older.data.next_rev = 12;
        let bytes = seal(&older.key, &Zeroizing::new(serde_json::to_vec(&older.data).unwrap()));
        fs::write(file.with_extension("tmp"), &bytes).unwrap();
        assert!(matches!(Vault::confirmed_alone(file.clone(), &blob), Err(migrate::Problem::Changed)));
        let save = migrate::Kept::inspect(&file).expect("cannot choose the committed vault");
        assert!(!save.first());
        state.lock().unwrap().replaced = true;
        assert!(matches!(Vault::keep_committed(file.clone(), &blob, &save), Err(migrate::Problem::Changed)));
        assert!(!save.original.exists());
        assert_eq!(state.lock().unwrap().deletes, 0);
        state.lock().unwrap().replaced = false;
        let opened = Vault::keep_committed(file.clone(), &blob, &save).unwrap();
        assert_eq!(fs::read(save.original).unwrap(), bytes);
        assert_eq!(state.lock().unwrap().deletes, 1);
        let other = Vault::verified(save.copy.unwrap(), &blob, None).unwrap();
        assert_ne!(other.id(), opened.id());
        assert_eq!(other.data.next_rev, 12);
        assert_eq!(other.file("ana").unwrap().as_slice(), b"notes");
        assert_eq!(opened.data.next_rev, 13);
        assert_eq!(opened.file("ana").unwrap().as_slice(), b"notes");
    });
}

#[test]
fn an_interrupted_first_save_allows_a_fresh_start() {
    with_service("vault::migration_tests::an_interrupted_first_save_allows_a_fresh_start", |dir, state, _| {
        let file = dir.join("passwords.vault");
        state.lock().unwrap().present = true;
        let blob = olo_login_key::vault_key(b"kim", [6; 16]);
        fs::write(file.with_extension("tmp"), b"incomplete").unwrap();
        assert!(matches!(Vault::confirmed_alone(file.clone(), &blob), Err(migrate::Problem::Damaged)));
        let save = migrate::Kept::inspect(&file).expect("cannot start after an interrupted first save");
        assert!(save.first() && save.copy.is_none());
        fs::write(file.with_extension("uncommitted.tmp"), b"changed").unwrap();
        assert!(matches!(Vault::keep_committed(file.clone(), &blob, &save), Err(migrate::Problem::Changed)));
        assert!(!file.exists());
        let save = migrate::Kept::inspect(&file).unwrap();
        let opened = Vault::keep_committed(file.clone(), &blob, &save).unwrap();
        assert_eq!(fs::read(save.original).unwrap(), b"changed");
        assert_eq!(state.lock().unwrap().deletes, 1, "the interrupted first save left its old key behind");
        assert!(file.is_file());
        assert!(opened.data.entries.is_empty());
        assert!(!file.with_extension("uncommitted.tmp").exists());

        let first = dir.join("empty.vault");
        fs::write(first.with_extension("tmp"), b"cut").unwrap();
        assert!(matches!(Vault::confirmed_alone(first.clone(), &blob), Err(migrate::Problem::Missing)));
        let interrupted = migrate::Kept::inspect(&first).unwrap();
        assert!(interrupted.first());
        let new = Vault::keep_committed(first.clone(), &blob, &interrupted).unwrap();
        assert!(new.data.entries.is_empty());
        assert_eq!(fs::read(interrupted.original).unwrap(), b"cut");
        assert!(!first.with_extension("uncommitted.tmp").exists());
        assert_eq!(state.lock().unwrap().deletes, 1);
    });
}

#[test]
fn a_save_in_progress_needs_a_second_answer_before_it_can_move() {
    with_service("vault::migration_tests::a_save_in_progress_needs_a_second_answer_before_it_can_move", |_, state, _| {
        let file = super::path();
        assert!(file.starts_with(std::env::var_os("MIGRATION_CHILD").unwrap()));
        assert_eq!(old_store(file.parent().unwrap(), state), file);
        let committed = fs::read(&file).unwrap();
        let tmp = file.with_extension("tmp");
        let kept = file.with_extension("uncommitted.tmp");
        fs::write(&tmp, &committed).unwrap();
        fs::write(&kept, b"other save").unwrap();
        let key = olo_login_key::vault_key(b"kim", [7; 16]);
        let (mut store, next) = worker();
        for proceed in [false, true] {
            store.open(Open::Verified(key.clone(), OpenSource::Prompt));
            assert!(matches!(next(&store), Reply::Locked(_, Need::AlreadyOpen)));
            store.open(Open::Retry);
            assert!(matches!(next(&store), Reply::Locked(_, Need::Confirm)));
            assert_eq!(fs::read(&tmp).unwrap(), committed);
            assert_eq!(fs::read(&file).unwrap(), committed);
            assert_eq!(state.lock().unwrap().deletes, 0);
            store.open(Open::Confirm);
            if !proceed {
                assert!(matches!(next(&store), Reply::Locked(_, Need::Exchange)));
                assert_eq!(fs::read(&tmp).unwrap(), committed);
                assert_eq!(fs::read(&kept).unwrap(), b"other save");
                assert_eq!(fs::read(&file).unwrap(), committed);
                fs::remove_file(&kept).unwrap();
                state.lock().unwrap().fail_delete = true;
            }
        }
        assert!(matches!(next(&store), Reply::Opened(reply) if reply.pending));
        while !matches!(next(&store), Reply::Loaded) {}
        assert!(tmp.is_dir());
        assert!(file.is_file());
        state.lock().unwrap().fail_delete = false;
        store.send(Job::Cleanup);
        assert!(matches!(next(&store), Reply::Cleanup(false)));
        assert_eq!(state.lock().unwrap().deletes, 1);
        store.close(true);
        store.open(Open::Verified(key, OpenSource::Prompt));
        assert!(matches!(next(&store), Reply::Opened(reply) if !reply.pending));
        while !matches!(next(&store), Reply::Loaded) {}
    });
}

#[test]
fn a_newer_vault_is_not_reported_as_damaged() {
    with_service("vault::migration_tests::a_newer_vault_is_not_reported_as_damaged", |_, _, _| {
        let file = super::path();
        assert!(file.starts_with(std::env::var_os("MIGRATION_CHILD").unwrap()));
        let (mut store, next) = worker();
        let key = olo_login_key::vault_key(b"sam", [7; 16]);
        for bytes in [b"TABV\x03".as_slice(), b"cut"] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, bytes).unwrap();
            store.open(Open::Verified(key.clone(), OpenSource::Prompt));
            let reply = next(&store);
            if bytes == b"cut" {
                assert!(matches!(reply, Reply::Locked(_, Need::Damaged)));
            } else {
                assert!(matches!(reply, Reply::Locked(_, Need::Newer)), "a newer vault was called damaged");
            }
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
    });
}

#[test]
fn a_lock_protects_a_changed_editor_until_the_next_verified_open() {
    with_service("vault::migration_tests::a_lock_protects_a_changed_editor_until_the_next_verified_open", |_, _, _| {
        use crate::edit::Editor;
        let blob = olo_login_key::vault_key(b"ana", [3; 16]);
        let mut editor = Editor::new_item(onepassword::ItemCategory::Login, 0, None);
        editor.title = "Maps".to_owned();
        editor.fields[1].value = "unfinished".to_owned();
        editor.fields[1].reveal = true;
        let (mut store, next) = worker();
        let open = |store: &mut Store| {
            store.open(Open::Verified(blob.clone(), OpenSource::Prompt));
            let mut draft = None;
            loop {
                match next(store) {
                    Reply::Draft(editor) => draft = Some(editor),
                    Reply::Loaded => return draft,
                    Reply::Locked(..) => panic!("the verified open failed"),
                    _ => (),
                }
            }
        };
        assert!(open(&mut store).is_none());
        store.close_with_draft(true, Some(Box::new(editor)));
        store.open(Open::Cached);
        assert!(matches!(next(&store), Reply::Locked(OpenSource::Biometric, Need::Password)));
        // The next lock arrives before the UI takes the first reply.
        assert!(open(&mut store).is_some(), "File Lock dropped the draft");
        store.close(false);
        let restored = open(&mut store).expect("a second lock lost the draft");
        assert!(restored.title == "Maps" && restored.fields[1].value == "unfinished");
        assert!(!restored.fields[1].reveal);
        store.send(crate::store::Job::DraftTaken);
        store.close(false);
        assert!(open(&mut store).is_none(), "a discarded edit returned");

        // A different vault under the same login must not inherit an edit.
        store.close_with_draft(true, Some(restored));
        store.open(Open::Cached);
        assert!(matches!(next(&store), Reply::Locked(OpenSource::Biometric, Need::Password)));
        let file = super::path();
        fs::rename(&file, file.with_extension("saved")).unwrap();
        assert!(open(&mut store).is_none(), "a replacement store received the old draft");
    });
}

#[test]
fn a_reload_preserves_only_a_verified_open_and_its_draft() {
    with_service("vault::migration_tests::a_reload_preserves_only_a_verified_open_and_its_draft", |_, _, _| {
        let key = olo_login_key::vault_key(b"ana", [4; 16]);
        let (mut store, next) = worker();
        store.open(Open::Verified(key.clone(), OpenSource::Prompt));
        loop {
            match next(&store) {
                Reply::Loaded => break,
                Reply::Locked(..) => panic!("initial open failed"),
                _ => (),
            }
        }
        let mut editor = crate::edit::Editor::new_item(onepassword::ItemCategory::Login, 0, None);
        editor.title = "Maps".to_owned();
        editor.fields[1].value = "unfinished".to_owned();
        let carry = |mut store: Store, draft| {
            use crate::reload::Resume;
            use olo_protocol::passwords_link::{Role, reload::Exchange};
            store.close_with_draft(false, draft);
            let held = store.carry().recv_timeout(HANG_GUARD).expect("worker did not hand off the closed store");
            let x = Exchange { login: [7; 16], serial: 9, old: 3, new: 4, server: std::process::id() as i32, replacing: Role::Server };
            let last_use = std::time::Instant::now();
            let saved = Resume { held, manual: false, last_use };
            let fd = saved.record(x).unwrap();
            drop(store);
            let restored = Resume::read(x, fd).unwrap();
            assert!(restored.last_use <= last_use, "reload reset the idle clock");
            restored.held
        };
        let held = carry(store, Some(Box::new(editor)));
        assert!(held.open, "the replacement lost an open vault");
        let (mut replacement, next) = worker();
        replacement.resume(held);
        replacement.open(Open::Reload);
        let mut drafts = Vec::new();
        loop {
            match next(&replacement) {
                Reply::Loaded => break,
                Reply::Locked(..) => panic!("the replacement lost an open vault"),
                Reply::Draft(e) => drafts.push(e),
                _ => (),
            }
        }
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].fields[1].value, "unfinished");
        replacement.send(crate::store::Job::DraftTaken);
        replacement.close(false);
        let locked = carry(replacement, None);
        assert!(!locked.open && locked.cached.is_some() && locked.draft.is_none(), "reload undid an idle lock or repeated the edit");
        let (mut last, next) = worker();
        last.resume(locked);
        last.open(Open::Cached);
        assert!(matches!(next(&last), Reply::Opened(_)));
        last.close(true);
        let forgotten = carry(last, None);
        assert!(!forgotten.open && forgotten.cached.is_none(), "File Lock left an opening key behind");
    });
}
