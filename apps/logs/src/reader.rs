//! Reading this user's journal on a worker thread: every file, oldest
//! first, sent on in batches as lines, then the file being written,
//! followed as it grows (woken by its changes, `olo_kit_base::watch`: journald
//! touches the file for readers after each write) and across journald
//! rotating it. Or a log file an app writes beside the journal, the
//! same way (`run_file`).

use std::{sync::Arc, time::Duration};

use crate::{
    journal::{self, Journal},
    model::{self, Builder, Built, Line},
};

pub enum Update {
    /// New lines, and more text for lines already sent (by index).
    Lines {
        new: Vec<Line>,
        more: Vec<(usize, String)>,
    },
    /// Everything there was has been read; new lines follow as written.
    Loaded,
    Failed(String),
}

const BATCH: usize = 4000;
/// How often to look anyway: without inotify, or for a write that
/// slipped by.
const POLL: Duration = Duration::from_millis(500);
const LOOK: Duration = Duration::from_secs(30);
/// At most one read of what's being written this often: a busy journal
/// is written to many times a second, each a frame of the window (90 a
/// second, a full screen of lines at 1× on a big display: 5 ms each),
/// where people read a line a tenth of a second late as well.
const PACE: Duration = Duration::from_millis(100);

/// Waits till `PACE` has gone by since `last` read (writes come in bursts:
/// read together).
fn pace(last: Option<std::time::Instant>) {
    if let Some(t) = last {
        std::thread::sleep(PACE.saturating_sub(t.elapsed()));
    }
}

/// Read the journal, giving `on` each update; with `follow`, keep going
/// as it is written. Stops when `on` returns false. `from`: nothing
/// older than this (microseconds since the epoch) is wanted, so a file
/// that ends before it isn't read.
pub fn run(follow: bool, from: Option<u64>, on: &mut dyn FnMut(Update) -> bool) {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let files = journal::user_files(uid);
    if files.is_empty() {
        on(Update::Failed(olo_kit::words::tr("There is no journal for this user to read (in /var/log/journal or /run/log/journal).").into()));
        return;
    }
    run_files(&files, follow, from, on)
}

/// [`run`] of these files (oldest first, the one being written last).
fn run_files(files: &[std::path::PathBuf], follow: bool, from: Option<u64>, on: &mut dyn FnMut(Update) -> bool) {
    // Where each begins: a file ends before the next one's first entry,
    // so one whose next begins at or before `from` holds nothing wanted.
    let begins: Vec<u64> = match from {
        Some(_) => files.iter().map(|p| Journal::open(p).map_or(0, |j| j.head_realtime())).collect(),
        None => Vec::new(),
    };
    let wanted = |i: usize| match (from, begins.get(i + 1)) {
        (Some(from), Some(&next)) => next == 0 || next > from,
        _ => true,
    };
    let mut builder = Builder::default();
    let mut entries = Vec::new();
    let mut active: Option<Journal> = None;
    let last = files.len() - 1;
    // (What's read goes to the window at most every `PACE` while it
    // loads, the first batch at once: a frame each batch was every
    // vblank for the seconds a long journal takes, for a count going up.)
    let mut pending = Pending::new(&builder);
    let mut sent: Option<std::time::Instant> = None;
    for (i, path) in files.iter().enumerate().filter(|(i, _)| wanted(*i)) {
        let mut j = match Journal::open(path) {
            Ok(j) => j,
            Err(e) if i == last => {
                on(Update::Failed(olo_kit::tr!("The journal couldn't be read: {}", e)));
                return;
            }
            Err(_) => continue,
        };
        loop {
            entries.clear();
            if j.read_new(BATCH, &mut entries).is_err() {
                break;
            }
            if entries.is_empty() {
                break;
            }
            pending.add(&mut builder, &entries);
            if sent.is_none_or(|t| t.elapsed() >= PACE) {
                if !on(std::mem::replace(&mut pending, Pending::new(&builder)).update()) {
                    return;
                }
                sent = Some(std::time::Instant::now());
            }
        }
        if i == last {
            active = Some(j);
        }
    }
    if !pending.is_empty() && !on(pending.update()) {
        return;
    }
    if !on(Update::Loaded) || !follow {
        return;
    }
    let Some(mut j) = active else { return };
    let (tx, woken) = std::sync::mpsc::channel();
    let watch = olo_kit_base::watch::watch([j.path.clone()], move |_| {
        let _ = tx.send(());
    });
    let wait = if watch.is_some() { LOOK } else { POLL };
    // (What was written before the watch began is read at once.)
    let mut first = true;
    let mut last_read: Option<std::time::Instant> = None;
    loop {
        if !std::mem::take(&mut first) {
            let _ = woken.recv_timeout(wait);
            pace(last_read);
        }
        while woken.try_recv().is_ok() {}
        last_read = Some(std::time::Instant::now());
        loop {
            entries.clear();
            if j.read_new(BATCH, &mut entries).is_err() || entries.is_empty() {
                break;
            }
            if !on(build(&mut builder, &entries)) {
                return;
            }
        }
        // Rotated: what was written to the old file is read above (we
        // still have it open); go on with the new one.
        if j.replaced()
            && let Ok(new) = Journal::open(&j.path)
        {
            j = new;
        }
        // Nothing new: check the receiver is still there.
        if !on(Update::Lines { new: Vec::new(), more: Vec::new() }) {
            return;
        }
    }
}

fn build(builder: &mut Builder, entries: &[journal::Entry]) -> Update {
    let mut p = Pending::new(builder);
    p.add(builder, entries);
    p.update()
}

/// Lines made and not yet sent: those from index `first` on, and more
/// text for lines sent before.
struct Pending {
    first: usize,
    new: Vec<Line>,
    more: Vec<(usize, String)>,
}

impl Pending {
    fn new(builder: &Builder) -> Pending {
        Pending { first: builder.count, new: Vec::new(), more: Vec::new() }
    }

    fn add(&mut self, builder: &mut Builder, entries: &[journal::Entry]) {
        self.new.reserve(entries.len());
        for e in entries {
            match builder.add(e) {
                Some(Built::New(l)) => self.new.push(l),
                // A continuation of a line not sent yet goes straight onto it.
                Some(Built::Continues { index, text }) if index >= self.first => {
                    let l = &mut self.new[index - self.first];
                    l.message.push('\n');
                    l.message.push_str(&text);
                }
                Some(Built::Continues { index, text }) => self.more.push((index, text)),
                None => {}
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.new.is_empty() && self.more.is_empty()
    }

    fn update(self) -> Update {
        Update::Lines { new: self.new, more: self.more }
    }
}

/// Read the log file `path` (one an app writes beside the journal: an
/// Agent Screen's), giving `on` each update; with `follow`, keep going as
/// it grows (from the start again if it is cut short, as a screen started
/// again under the same name does). Its lines are its name's; those
/// without a time of their own take the file's (as first read) or the
/// time they came.
pub fn run_file(path: &std::path::Path, follow: bool, on: &mut dyn FnMut(Update) -> bool) {
    use std::io::{Read, Seek, SeekFrom};
    let program: Arc<str> = Arc::from(path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
    let boot = model::current_boot().unwrap_or_default();
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
    let written = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or_else(now, |d| d.as_micros() as u64);
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            on(Update::Failed(olo_kit::tr!("“{}” couldn't be read: {}", path.display(), e)));
            return;
        }
    };
    let (mut at, mut count) = (0u64, 0usize);
    // A line not yet ended.
    let mut partial: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 1 << 20];
    // Read what has been written since `at`, as lines.
    let mut read = |f: &mut std::fs::File, at: &mut u64, count: &mut usize, partial: &mut Vec<u8>, fallback: u64, on: &mut dyn FnMut(Update) -> bool| -> bool {
        let len = f.metadata().map_or(0, |m| m.len());
        if len < *at {
            // Cut short: from the start again.
            *at = 0;
            partial.clear();
        }
        if f.seek(SeekFrom::Start(*at)).is_err() {
            return true;
        }
        loop {
            let n = match f.read(&mut buf) {
                Ok(0) | Err(_) => return true,
                Ok(n) => n,
            };
            *at += n as u64;
            partial.extend_from_slice(&buf[..n]);
            let Some(end) = partial.iter().rposition(|b| *b == b'\n') else { continue };
            let whole: Vec<u8> = partial.drain(..=end).collect();
            let (mut new, mut more): (Vec<Line>, Vec<(usize, String)>) = (Vec::new(), Vec::new());
            let first = *count;
            for raw in String::from_utf8_lossy(&whole).lines() {
                if raw.trim().is_empty() {
                    continue;
                }
                if *count > 0 && model::continues_line(raw) {
                    let text = model::strip_ansi(raw).trim_end().to_owned();
                    match new.last_mut() {
                        Some(l) => {
                            l.message.push('\n');
                            l.message.push_str(&text);
                        }
                        None => more.push((first - 1, text)),
                    }
                    continue;
                }
                new.push(model::file_line(raw, &program, fallback, boot));
                *count += 1;
            }
            if !on(Update::Lines { new, more }) {
                return false;
            }
        }
    };
    if !read(&mut f, &mut at, &mut count, &mut partial, written, on) || !on(Update::Loaded) || !follow {
        return;
    }
    let (tx, woken) = std::sync::mpsc::channel();
    let watch = olo_kit_base::watch::watch([path.to_path_buf()], move |_| {
        let _ = tx.send(());
    });
    let wait = if watch.is_some() { LOOK } else { POLL };
    // (What was written before the watch began is read at once.)
    let mut first = true;
    let mut last_read: Option<std::time::Instant> = None;
    loop {
        if !std::mem::take(&mut first) {
            let _ = woken.recv_timeout(wait);
            pace(last_read);
        }
        while woken.try_recv().is_ok() {}
        last_read = Some(std::time::Instant::now());
        if !read(&mut f, &mut at, &mut count, &mut partial, now(), on) {
            return;
        }
        // Nothing new: check the receiver is still there.
        if !on(Update::Lines { new: Vec::new(), more: Vec::new() }) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asked for what is recent, a journal's old files aren't read at all:
    /// `olo-logs --print --since 10m` read every file of a journal of
    /// gigabytes before its first line (a minute, where a script waited
    /// twenty seconds and took the log for silent: BUG-13). Everything from
    /// the time asked for on still comes, and with no time asked, all of it.
    #[test]
    fn files_that_end_before_what_is_asked_for_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let s = 1_000_000u64;
        let mut files = Vec::new();
        for (name, times) in [("old", [100, 200]), ("middle", [300, 400]), ("written", [500, 600])] {
            let path = dir.path().join(format!("{name}.journal"));
            let said: Vec<String> = times.iter().map(|t| format!("{name} at {t}")).collect();
            let entries: Vec<(u64, Vec<(&str, &str)>)> = times.iter().zip(&said).map(|(t, m)| (t * s, vec![("MESSAGE", m.as_str()), ("_COMM", "olo-app-serv")])).collect();
            let entries: Vec<(u64, &[(&str, &str)])> = entries.iter().map(|(t, f)| (*t, f.as_slice())).collect();
            journal::tests::write_journal(&path, false, false, &entries);
            files.push(path);
        }
        let read = |from: Option<u64>| {
            let mut messages = Vec::new();
            run_files(&files, false, from, &mut |u| {
                if let Update::Lines { new, .. } = u {
                    messages.extend(new.into_iter().map(|l| l.message));
                }
                true
            });
            messages
        };
        // (From 450 s: the file being written, and the one before it, which may reach that far.)
        assert_eq!(read(Some(450 * s)), ["middle at 300", "middle at 400", "written at 500", "written at 600"]);
        assert_eq!(read(Some(700 * s)), ["written at 500", "written at 600"], "the file being written is always read");
        assert_eq!(read(None).len(), 6);
    }
}
