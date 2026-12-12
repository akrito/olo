//! Lifetime of a Podman host used by the Set Up tests.

use std::{
    fs,
    io::{self, BufRead, BufReader},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
};

const PREFIX: &str = "olo-armada-host-test-";

/// A different checkout or PID namespace cannot judge whether our
/// process is still running. Keep each one's containers separate.
fn label() -> String {
    let namespace = fs::read_link("/proc/self/ns/pid").unwrap();
    format!("io.olo.armada.host-test={}:{}", env!("CARGO_MANIFEST_DIR"), namespace.display())
}

fn start_ticks(pid: u32) -> io::Result<u64> {
    // comm can contain spaces and closing parentheses. Field 3 follows
    // the last ')', and field 22 is the start time.
    let stat = fs::read(format!("/proc/{pid}/stat"))?;
    stat.rsplit(|&b| b == b')')
        .next()
        .and_then(|rest| std::str::from_utf8(rest).ok())
        .and_then(|rest| rest.split_whitespace().nth(19))
        .and_then(|ticks| ticks.parse().ok())
        .ok_or_else(|| io::Error::other("cannot read the test process start time"))
}

fn full_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A runner might have lost its whole process group, including the
/// cleanup child. Only reap hosts with our exact label and a dead owner.
fn reap(label: &str) {
    let list = Command::new("podman").args(["ps", "--all", "--no-trunc", "--filter", &format!("label={label}"), "--format", "{{.ID}} {{.Names}}"]).output().expect("list Set Up test hosts");
    assert!(list.status.success(), "cannot list Set Up test hosts: {}", String::from_utf8_lossy(&list.stderr));
    for line in String::from_utf8_lossy(&list.stdout).lines() {
        let Some((id, name)) = line.split_once(' ') else { continue };
        let Some(rest) = name.strip_prefix(PREFIX).filter(|_| full_id(id)) else { continue };
        let mut parts = rest.splitn(3, '-');
        let Some(pid) = parts.next().and_then(|s| s.parse::<u32>().ok()).filter(|p| *p != 0) else { continue };
        let Some(start) = parts.next().and_then(|s| s.parse::<u64>().ok()) else { continue };
        let Some(_) = parts.next().filter(|s| !s.is_empty()) else { continue };
        let gone = match start_ticks(pid) {
            Ok(now) => now != start,
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        if gone {
            // Another test may already have removed this host. A new
            // container with the same name has a different ID.
            remove(id);
        }
    }
}

fn remove(id: &str) {
    match Command::new("podman").args(["rm", "--ignore", "-f", "-t", "0", id]).status() {
        Ok(status) if status.success() => {}
        result => eprintln!("could not remove test host {id}: {result:?}"),
    }
}

pub(super) struct Container {
    pub(super) id: String,
    holder: Child,
}

impl Container {
    pub(super) fn start(tag: &str, args: &[&str]) -> Self {
        let label = label();
        reap(&label);
        let pid = std::process::id();
        let name = format!("{PREFIX}{pid}-{}-{tag}", start_ticks(pid).unwrap());
        // The child owns the launch too. If the test dies while Podman
        // starts the host, the pipe is already closed when read runs.
        // Keep the child out of the test's group so a group SIGTERM
        // leaves it able to clean up. It never receives the test's input.
        let script = r#"
            id=$(podman run -d --rm --http-proxy=false "$@" </dev/null) || exit 1
            [[ $id =~ ^[0-9a-f]{64}$ ]] || exit 1
            trap '' PIPE
            trap 'podman rm --ignore -f -t 0 "$id" >/dev/null || exit 1' EXIT
            printf '%s\n' "$id" || exit 1
            read -r _ || :
        "#;
        let mut holder = Command::new("bash")
            .args(["-c", script, "armada-test-host", "--label", &label, "--name", &name])
            .args(args)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the test host");
        let mut id = String::new();
        let read = BufReader::new(holder.stdout.take().unwrap()).read_line(&mut id);
        let id = id.trim().to_owned();
        if read.is_err() || !full_id(&id) {
            let result = holder.wait();
            panic!("the test host did not start: {read:?}, {result:?}");
        }
        Self { id, holder }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // wait closes stdin, including when an assertion unwinds.
        if !self.holder.wait().is_ok_and(|s| s.success()) {
            remove(&self.id);
        }
    }
}
