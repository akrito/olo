//! Exercise both sides of exec in a child of the test.
//! A child that ran no matching test would return zero. Expect 42 instead.

use std::{io::Write as _, process::Command};

#[test]
fn a_self_exec_keeps_sigpipe_ignored_and_passes_the_new_environment() {
    const CHILD: &str = "OLO_TEST_SELF_EXEC";
    if std::env::var_os(CHILD).is_some() {
        let err = olo_xdg::exec_self(&Command::new("/dev/null/missing"));
        assert_eq!(err.kind(), std::io::ErrorKind::NotADirectory);
        let (_, mut writer) = std::io::pipe().unwrap();
        assert_eq!(writer.write(b"x").unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);

        // A Rust replacement would set SIGPIPE back to ignored at startup.
        let mut next = Command::new(if cfg!(target_os = "linux") { "sh" } else { "/bin/sh" });
        next.env_remove(CHILD).env("DISPLAY_NAME", "Blue").args(["-c", r#"
            test -z "${OLO_TEST_SELF_EXEC+x}" && test "$DISPLAY_NAME" = "$1" || exit 1
            kill -PIPE $$ && exit 42
        "#, "next", "Blue"]);
        panic!("could not execute the stand-in: {}", olo_xdg::exec_self(&next));
    }
    let status = Command::new(std::env::current_exe().unwrap()).arg("a_self_exec").env(CHILD, "1").env("DISPLAY_NAME", "Amber").env("PATH", "/bin").status().unwrap();
    assert_eq!(status.code(), Some(42), "the upgrade child ended with {status}");
}
