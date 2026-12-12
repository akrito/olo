//! The fuzzers' sandbox is sealed: a program in it sees nothing of the
//! person's home, runtime directory, environment, processes or network,
//! can't write to the build or the system, and can write its results.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use rustix::fs::inotify::{self, CreateFlags, Reader, WatchFlags};
use std::fs;

#[test]
fn the_sandbox_is_sealed() {
    let scratch = test_dir::new("fuzz-");
    let root = scratch.path().join("chosen");
    let other = scratch.path().join("other");
    let results = root.join("olo-fuzz");
    let dead = "olo-fuzz-sandbox-4294967295";
    fs::create_dir_all(root.join(dead)).unwrap();
    fs::create_dir_all(other.join(dead)).unwrap();
    fs::create_dir(&results).unwrap();

    // The probe removes both its backing folder and its results file.
    // Watch their creation so a write in the wrong place still shows up.
    let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    let watch = |path: &std::path::Path| inotify::add_watch(&fd, path, WatchFlags::CREATE).unwrap();
    let backing = watch(&root);
    let output = watch(&results);
    let unused = watch(&other);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_olo-fuzz"))
        .arg("sandbox-probe")
        .env_remove("OLO_FUZZ_SANDBOX")
        .env("OLO_FUZZ_ROOT", &root)
        .env("TMPDIR", &other)
        .output()
        .expect("olo-fuzz runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(other.join(dead).is_dir(), "swept a different parent");
    assert!(!root.join(dead).exists(), "left a dead run in the chosen parent");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1, "left a backing folder");
    assert_eq!(fs::read_dir(&results).unwrap().count(), 0, "left the probe file");
    let mut buf = [std::mem::MaybeUninit::uninit(); 4096];
    let mut events = Reader::new(&fd, &mut buf);
    let mut created = Vec::new();
    loop {
        match events.next() {
            Ok(event) => created.push(event.wd()),
            Err(rustix::io::Errno::AGAIN) => break,
            Err(e) => panic!("{e}"),
        }
    }
    assert!(!created.contains(&unused), "wrote outside OLO_FUZZ_ROOT");
    assert!(created.contains(&backing), "missing backing folder in OLO_FUZZ_ROOT: {err}");
    // (Where the kernel refuses a user namespace to whoever asks, as
    // Ubuntu's AppArmor does (`apparmor_restrict_unprivileged_userns`),
    // there is no sandbox to look at, and the fuzzers refuse to run
    // without one: said, not failed. Any other refusal fails.)
    if !out.status.success() && err.contains("no sandbox:") && (err.contains("setgroups: Permission denied") || err.contains("unshare: Operation not permitted")) {
        eprintln!("no user namespace here ({}): the sandbox not tested", err.trim());
        return;
    }
    assert!(out.status.success() && !text.contains("LEAK") && text.lines().count() >= 10, "{text}{err}");
    assert!(created.contains(&output), "the probe wrote outside the chosen results folder");
}
