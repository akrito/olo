//! What Setup carries of Olo's data (build.rs: fonts, icons,
//! the wordmark and translations), unpacked where the kit is pointed at it
//! (`OLO_DATA`): none of Olo is installed when Setup starts.

use std::path::PathBuf;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// Two versions of a translation can have the same length. Always
/// unpack the small catalogs, even when the fonts and icons are in place.
pub fn unpack() -> Option<PathBuf> {
    let dir = olo_xdg::runtime_dir().join("olo-installer-data");
    for (path, bytes) in ASSETS {
        let to = dir.join(path);
        if !path.starts_with("words/") && std::fs::metadata(&to).is_ok_and(|m| m.len() == bytes.len() as u64) {
            continue;
        }
        std::fs::create_dir_all(to.parent()?).ok()?;
        std::fs::write(&to, bytes).ok()?;
    }
    Some(dir)
}

#[cfg(test)]
#[test]
fn setup_has_its_words_before_olo_is_installed() {
    // Run the kit with only Setup's data. A test under target/ would
    // otherwise find the checkout's catalogs beside it.
    const CHILD: &str = "OLO_SETUP_WORDS_TEST";
    if std::env::var_os(CHILD).is_none() {
        let home = crate::test_dir::new("setup-words");
        let exe = home.path().join("setup-test");
        let source = std::env::current_exe().unwrap();
        if std::fs::hard_link(&source, &exe).is_err() {
            std::fs::copy(source, &exe).unwrap();
        }
        let thread = std::thread::current();
        let name = thread.name().unwrap();
        let mut child = std::process::Command::new(exe)
            .args(["--exact", name, "--nocapture"])
            .current_dir(home.path())
            .env_clear()
            .env(CHILD, "1")
            .env("HOME", home.path())
            .env("XDG_RUNTIME_DIR", home.path())
            .env("OLO_DATA", home.path().join("olo-installer-data"))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Drain stdout while the test runs so a full pipe cannot hold up its exit.
        let mut stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            use std::io::Read;
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).unwrap();
            bytes
        });
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap()
                && reader.is_finished()
            {
                break status;
            }
            if started.elapsed() >= HANG_GUARD {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{name} did not finish within {HANG_GUARD:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let bytes = reader.join().unwrap();
        let report = String::from_utf8_lossy(&bytes);
        // An exact filter that matches no tests also exits successfully.
        let passed = report.lines().any(|line| line.starts_with("test result: ok. 1 passed;"));
        assert!(status.success() && passed, "{name} ({status})\n{report}");
        return;
    }
    let data = unpack().unwrap();
    let keys = include_str!("../../../data/words/installer.keys");
    for language in &olo_kit::words::LANGUAGES {
        assert!(data.join(format!("words/{}.txt", language.code)).is_file(), "Setup left out {}", language.code);
        let text = std::fs::read_to_string(data.join(format!("words/{}.txt", language.code))).unwrap();
        let entries = text.split(if language.code == "en" { "\n" } else { "\n\n" }).filter_map(|block| block.lines().next());
        assert!(entries.eq(keys.lines()), "Setup unpacked different words for {}", language.code);
    }
    olo_kit::words::set("de");
    assert_eq!(olo_kit::tr!("Try Again"), "Erneut versuchen");
    assert_eq!(olo_kit::tr!("{} of {}", 3, 6), "3 von 6");

    // Take the same check as the real installation, outside demo mode.
    let old = crate::plan::Computer { fedora: Some(43), ..Default::default() };
    assert_eq!(crate::plan::unsuitable(&old).unwrap(), "Olo benötigt Fedora 44 oder neuer. Aktualisieren Sie zuerst Fedora 43.");
}
