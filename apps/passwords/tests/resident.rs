//! Drive the built program through its windows and its own desktop's sockets.

use std::{path::Path, process::Command};

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

#[test]
#[ignore = "live: Passwords on a private desktop with app_server and olo-bus"]
fn passwords_keeps_serving_after_its_windows_close() {
    let binary = Path::new(env!("CARGO_BIN_EXE_olo-passwords"));
    let target = std::env::var_os("CARGO_TARGET_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let dir = test_dir::new("pw");
    let root = dir.path();
    let status = Command::new("/usr/bin/python3")
        .args(["-I", "tests/resident.py"])
        .arg(binary)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("TMPDIR", root)
        .env("TSESSION_DIR", root)
        .env("CARGO_TARGET_DIR", target)
        .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/no-bus", root.display()))
        .env("OLO_REALTIME", "0")
        .env("OLO_POOL_PORT", "0")
        .env("OLO_POOL_PROXY_PORT", "0")
        .status()
        .unwrap();
    assert!(status.success(), "Passwords on the private desktop exited with {status}");
}
