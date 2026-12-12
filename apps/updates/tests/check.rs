//! `olo-updates --check`, the check Olo's session starts every hour.

use std::process::Command;

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

/// The check writes down that it looked before it exits, so the next
/// hour's check waits 12 hours. It saved on the store's thread and
/// returned from `main` first, so nothing was written and every hourly
/// run looked again and told the same updates again.
#[test]
fn the_check_keeps_when_it_looked() {
    let tmp = test_dir::new("olo-updates-check-");
    let dir = tmp.path().to_path_buf();
    // An Arch with nothing installed and no repositories: nothing waits,
    // so the check notifies nothing and only writes what it keeps.
    let root = dir.join("root");
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::create_dir_all(root.join("var/lib/pacman/local")).unwrap();
    std::fs::write(root.join("etc/pacman.conf"), "[options]\nArchitecture = auto\n").unwrap();
    std::fs::write(root.join("var/lib/pacman/local/ALPM_DB_VERSION"), "9\n").unwrap();
    let state = dir.join("state");
    let out = Command::new(env!("CARGO_BIN_EXE_olo-updates"))
        .arg("--check")
        .env("OLO_PACMAN_ROOT", &root)
        .env("HOME", &dir)
        .env("XDG_STATE_HOME", &state)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let kept = std::fs::read_to_string(state.join("olo/os-updates-check.json")).expect("the check wrote what it keeps");
    assert!(kept.contains("\"looked\""), "{kept}");
}
