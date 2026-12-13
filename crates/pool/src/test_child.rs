// Both the host and its listener can exit the process. Check that the
// test itself ran to completion, even if the process returned success.
pub fn run(command: &mut std::process::Command) {
    use std::{
        io::Read,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };

    let current = thread::current();
    let name = current.name().unwrap();
    let mut child = command.args(["--exact", name, "--nocapture"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut report = Vec::new();
        stdout.read_to_end(&mut report).unwrap();
        report
    });
    let until = Instant::now() + Duration::from_secs(75);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap()
            && reader.is_finished()
        {
            break status;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} did not finish within 75 seconds");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader.join().unwrap();
    let report = String::from_utf8_lossy(&bytes);
    assert!(status.success() && report.contains("1 passed"), "{name} ({status})\n{report}");
}
