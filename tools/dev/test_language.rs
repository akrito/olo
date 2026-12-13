//! A real catalog and time zone for one test. Neither setting can
//! change under other tests sharing the same process.

pub fn in_language(lang: &str, run: impl FnOnce()) {
    in_zone(lang, "UTC", run);
}

pub fn in_zone(lang: &str, zone: &str, run: impl FnOnce()) {
    const CHILD: &str = "OLO_TEST_LANGUAGE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        olo_kit::words::set(lang);
        run();
        return;
    }
    let thread = std::thread::current();
    let name = thread.name().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .env("OLO_LANGUAGE", lang)
        .env("LC_ALL", "en_US.UTF-8")
        .env("TZ", zone)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // With --nocapture, a full pipe can block the child before it prints the test result.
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
    assert!(status.success() && report.contains("1 passed"), "{name} ({status})\n{report}");
}
