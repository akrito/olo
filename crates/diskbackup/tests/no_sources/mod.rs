//! The same failed backup through the desktop and host services.
#[path = "../../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{cell::Cell, sync::Arc};

use olo_diskbackup::{Key, LocalStore, Repo, backup::Sources};
use olo_protocol::diskbackup::{Settings, Target};

thread_local! {
    pub(super) static FORGET: Cell<u32> = const { Cell::new(0) };
}

#[test]
fn an_excluded_home_cannot_displace_an_older_backup() {
    cannot_back_up(true);
}

#[test]
fn missing_sources_cannot_displace_an_older_backup() {
    cannot_back_up(false);
}

fn cannot_back_up(mounted: bool) {
    let scratch = test_dir::new("no-source-");
    let dir = scratch.path();
    let home = dir.join("home");
    if mounted {
        std::fs::create_dir(&home).unwrap();
    }
    let table = dir.join("mountinfo");
    let info = if mounted {
        let path = home.display().to_string().replace('\\', "\\134").replace(' ', "\\040").replace('\t', "\\011").replace('\n', "\\012");
        format!("2 1 0:50 / {path} rw - nfs4 server rw\n")
    } else {
        String::new()
    };
    std::fs::write(&table, info).unwrap();
    let settings = Settings { target: Target::Folder { path: dir.join("store").display().to_string() }, ..Settings::default() };
    let repo = Repo::init(Arc::new(LocalStore::new(dir.join("store"))), Key::generate(), Some(dir.join("cache"))).unwrap();
    let mut open = Some(super::Opened { repo, parent: None, target: settings.target.clone(), leftover: None });
    let paths = if mounted { settings.paths.clone() } else { vec!["first".into(), "second".into()] };
    let expand = |p: &str| if p == "~" { home.clone() } else { home.join(p) };
    let sources = Sources::new(&paths, expand).with_table(table);
    FORGET.set(0);
    let result = super::try_backup(&settings, &mut open, sources);
    let saved = open.unwrap().repo.snapshots().unwrap();
    assert_eq!((saved.len(), FORGET.get()), (0, 0), "{result:?}");
    let error = result.unwrap_err();
    for path in paths {
        assert!(error.contains(&expand(&path).display().to_string()), "{error}");
    }
    if mounted {
        assert!(error.contains("network") && error.contains("source"), "{error}");
    }
}
