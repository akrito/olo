//! What a daemon's build says it takes from the build before it, when that one hands itself
//! over in place (an update): a word kept in a section of its own executable,
//! [`SECTION`], which the build handing over reads in the file it is about to execute,
//! before it hands anything to it. A build that doesn't say it (every one before
//! 2026-12-09) is handed what it was always handed, and binds the people's socket itself.
//!
//! And that it takes the jobs' terminals (ARMADA-HOST-8 B-2), in a section of its own,
//! [`JOBS_SECTION`]: a build that doesn't say it (one from before jobs had terminals) is
//! handed none, and the build handing over hangs each up as it goes, so the job ends and
//! that build takes its end up by its process.
//!
//! Read with bounds from a file that may be anything (another program, a script, a file cut
//! short or made to mislead): no more than [`MAX_READ`] bytes are asked of it in all, and any
//! doubt is "it doesn't say". (std alone: the daemon's build script reads the daemon it built
//! with this very file, which fails the build where the word isn't there.)

/// The section of a daemon's executable that holds its word.
pub const SECTION: &str = ".olo.handover";

/// A build's word that it takes the people's socket open from the build before: the socket
/// the person's `oa` and app ask, kept listening across the update, so an ask made meanwhile
/// waits to be answered instead of being refused.
pub const TAKES_PEOPLES_SOCKET: &[u8; 38] = b"olo-armadad takes the people's socket\n";

/// The section of a daemon's executable that holds its word for the jobs' terminals.
pub const JOBS_SECTION: &str = ".olo.handover.jobs";

/// A build's word that it takes the jobs' terminals from the build before: each job on a
/// terminal goes on across the update, its terminal read and its log kept by this build.
pub const TAKES_JOB_TERMINALS: &[u8; 38] = b"olo-armadad takes the jobs' terminals\n";

/// The role matters. A desktop pool cannot take a host pool's place.
pub const ACCOUNT_DAEMON: &[u8; 27] = b"olo-armadad Account Pool 1\n";
pub const ACCOUNT_HOST: &[u8; 29] = b"olo-pool-host Account Pool 1\n";
pub const ACCOUNT_DESKTOP: &[u8; 24] = b"olo-pool Account Pool 1\n";

/// A daemon with the original accounts marker knows when to hold a
/// launch. Taking over a writer and its terminal needs a separate promise.
pub const ACCOUNT_RUNS: &[u8; 32] = b"olo-armadad Account Pool runs 1\n";

pub fn takes_account_runs(file: &std::fs::File) -> bool {
    file_says(file, ".olo.account.runs", ACCOUNT_RUNS)
}

pub fn takes_accounts(file: &std::fs::File, role: &[u8]) -> bool {
    file_says(file, ".olo.accounts", role)
}

/// Set Up asks the staged program before installing it. Read the same
/// section that a running owner will check when asked to hand over.
pub fn report_accounts(role: &[u8]) -> std::process::ExitCode {
    if std::fs::File::open("/proc/self/exe").is_ok_and(|file| takes_accounts(&file, role)) {
        print!("{}", String::from_utf8_lossy(role));
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

/// The pool needs this folder exclusively to begin an account change.
/// Keep it shared until a launch or a replacement has finished.
pub fn account_lock(folder: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    let file = match std::fs::File::open(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    file.lock_shared()?;
    Ok(Some(file))
}

/// The most a look at a file reads of it, all told: its header, its section headers (at
/// most [`MAX_SECTIONS`]), their names, and the word.
pub const MAX_READ: u64 = 64 + MAX_SECTIONS * 64 + MAX_NAMES + MAX_WORD;

/// The longest word.
const MAX_WORD: u64 = 64;
const _: () = assert!(TAKES_PEOPLES_SOCKET.len() as u64 <= MAX_WORD && TAKES_JOB_TERMINALS.len() as u64 <= MAX_WORD);

/// The most section headers read (a daemon has about forty).
const MAX_SECTIONS: u64 = 4096;
/// The most bytes of section names read (a daemon's are well under a kilobyte).
const MAX_NAMES: u64 = 64 * 1024;

/// Whether the executable `file` says it takes the people's socket ([`TAKES_PEOPLES_SOCKET`]).
/// Anything but a regular file, or one that isn't a 64-bit little-endian ELF executable with
/// the section and the word in it whole, doesn't.
pub fn takes_peoples_socket(file: &std::fs::File) -> bool {
    file_says(file, SECTION, TAKES_PEOPLES_SOCKET)
}

/// Whether the executable `file` says it takes the jobs' terminals ([`TAKES_JOB_TERMINALS`]
/// in [`JOBS_SECTION`]), read as [`takes_peoples_socket`] reads its word.
pub fn takes_job_terminals(file: &std::fs::File) -> bool {
    file_says(file, JOBS_SECTION, TAKES_JOB_TERMINALS)
}

/// Whether `file`, a regular file, has `word` whole in its section `section`.
fn file_says(file: &std::fs::File, section: &str, word: &[u8]) -> bool {
    use std::os::unix::fs::FileExt as _;
    let Ok(meta) = file.metadata() else { return false };
    if !meta.is_file() {
        return false;
    }
    says(meta.len(), |at, into| file.read_exact_at(into, at).is_ok(), section, word)
}

/// Whether a file `len` bytes long, read by `read` (`read(at, into)`: whether `into` was
/// filled from offset `at`), has `word` whole in its section `section`.
fn says(len: u64, read: impl Fn(u64, &mut [u8]) -> bool, section: &str, word: &[u8]) -> bool {
    word_in(len, &read, section, word.len() as u64).is_some_and(|said| said == word)
}

/// The bytes of section `name`, where the file is an ELF of this machine's kind (64-bit,
/// little-endian) and the section is whole, and `size` bytes long (a word's).
fn word_in(len: u64, read: &impl Fn(u64, &mut [u8]) -> bool, name: &str, size: u64) -> Option<Vec<u8>> {
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default());
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default());
    // (A span of the file: within it, and its end no overflow.)
    let within = |at: u64, size: u64| at.checked_add(size).is_some_and(|end| end <= len);
    let mut header = [0u8; 64];
    if !within(0, 64) || !read(0, &mut header) {
        return None;
    }
    // (ELF, 64-bit, little-endian, version 1.)
    if header[..4] != *b"\x7fELF" || header[4] != 2 || header[5] != 1 || header[6] != 1 {
        return None;
    }
    let (table_at, entry_size, count, names_index) = (u64_at(&header, 0x28), u16_at(&header, 0x3a), u64::from(u16_at(&header, 0x3c)), u64::from(u16_at(&header, 0x3e)));
    // (A count of 0 says the real one is elsewhere, past 65,279: no daemon has that many.)
    if entry_size != 64 || count == 0 || count > MAX_SECTIONS || names_index >= count || !within(table_at, count * 64) {
        return None;
    }
    let mut table = vec![0u8; (count * 64) as usize];
    if !read(table_at, &mut table) {
        return None;
    }
    let entry = |i: u64| &table[(i * 64) as usize..(i * 64 + 64) as usize];
    // (`sh_type`, `sh_offset`, `sh_size`.)
    let (names_type, names_at, names_size) = (u32_at(entry(names_index), 4), u64_at(entry(names_index), 24), u64_at(entry(names_index), 32));
    const STRTAB: u32 = 3;
    const PROGBITS: u32 = 1;
    if names_type != STRTAB || names_size > MAX_NAMES || !within(names_at, names_size) {
        return None;
    }
    let mut names = vec![0u8; names_size as usize];
    if !read(names_at, &mut names) {
        return None;
    }
    let named = |i: u64| -> Option<&[u8]> {
        let from = usize::try_from(u32_at(entry(i), 0)).ok().filter(|&from| from < names.len())?;
        let rest = &names[from..];
        rest.iter().position(|&b| b == 0).map(|end| &rest[..end])
    };
    let i = (0..count).find(|&i| named(i) == Some(name.as_bytes()))?;
    let (kind, at, its) = (u32_at(entry(i), 4), u64_at(entry(i), 24), u64_at(entry(i), 32));
    if kind != PROGBITS || its != size || size > MAX_WORD || !within(at, size) {
        return None;
    }
    let mut word = vec![0u8; size as usize];
    read(at, &mut word).then_some(word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// An ELF executable as a linker lays one out where it matters here: its header, `word`
    /// in a section named `name`, the section names, then the section headers (a null one,
    /// the names', the word's).
    fn elf(name: &str, word: &[u8]) -> Vec<u8> {
        let names = format!("\0.shstrtab\0{name}\0").into_bytes();
        let word_at = 64u64;
        let names_at = word_at + word.len() as u64;
        let table_at = names_at + names.len() as u64;
        let mut file = vec![0u8; 64];
        file[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        file[0x28..0x30].copy_from_slice(&table_at.to_le_bytes());
        file[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        file[0x3c..0x3e].copy_from_slice(&3u16.to_le_bytes());
        file[0x3e..0x40].copy_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(word);
        file.extend_from_slice(&names);
        let section = |name_at: u32, kind: u32, at: u64, size: u64| {
            let mut entry = vec![0u8; 64];
            entry[0..4].copy_from_slice(&name_at.to_le_bytes());
            entry[4..8].copy_from_slice(&kind.to_le_bytes());
            entry[24..32].copy_from_slice(&at.to_le_bytes());
            entry[32..40].copy_from_slice(&size.to_le_bytes());
            entry
        };
        file.extend(section(0, 0, 0, 0));
        file.extend(section(1, 3, names_at, names.len() as u64));
        file.extend(section(11, 1, word_at, word.len() as u64));
        file
    }

    /// What [`says`] answers of `file`, and how much it asked to read of it in all.
    fn look(file: &[u8]) -> (bool, u64) {
        let asked = Cell::new(0u64);
        let read = |at: u64, into: &mut [u8]| {
            asked.set(asked.get() + into.len() as u64);
            let Some(end) = usize::try_from(at).ok().and_then(|at| at.checked_add(into.len())).filter(|&end| end <= file.len()) else { return false };
            into.copy_from_slice(&file[at as usize..end]);
            true
        };
        let said = says(file.len() as u64, read, SECTION, TAKES_PEOPLES_SOCKET);
        (said, asked.get())
    }

    /// The next build is handed the people's socket only where its own file says it takes
    /// it, whole: a file that is anything else (not ELF, a script, 32-bit, cut short at any
    /// byte, another word, its counts and places in the billions) says nothing, and no look
    /// reads more than [`MAX_READ`] bytes or panics. (Handed to a build that doesn't take it,
    /// the daemon was gone: that build finds the socket answering, its own, and ends.)
    #[test]
    fn only_a_file_that_says_it_whole_takes_the_peoples_socket() {
        let good = elf(SECTION, TAKES_PEOPLES_SOCKET);
        assert!(look(&good).0, "a build that says it wasn't believed");
        for (what, file) in [
            ("nothing", Vec::new()),
            ("a script", b"#!/bin/sh\nexec /usr/local/bin/olo-armadad \"$@\"\n".to_vec()),
            ("another section", elf(".olo.handovers", TAKES_PEOPLES_SOCKET)),
            ("another word", elf(SECTION, b"olo-armadad takes the people's socket!")),
            ("a word cut short", elf(SECTION, &TAKES_PEOPLES_SOCKET[..37])),
        ] {
            let (said, asked) = look(&file);
            assert!(!said && asked <= MAX_READ, "{what}: believed {said}, {asked} bytes asked of it");
        }
        let changed = |at: usize, bytes: &[u8]| {
            let mut file = good.clone();
            file[at..at + bytes.len()].copy_from_slice(bytes);
            file
        };
        let table_at = good.len() - 3 * 64;
        for (what, file) in [
            ("32-bit", changed(4, &[1])),
            ("big-endian", changed(5, &[2])),
            ("headers of another size", changed(0x3a, &56u16.to_le_bytes())),
            ("no headers counted", changed(0x3c, &0u16.to_le_bytes())),
            ("65,535 headers", changed(0x3c, &u16::MAX.to_le_bytes())),
            ("the names' header past the count", changed(0x3e, &3u16.to_le_bytes())),
            ("the headers at the end of the numbers", changed(0x28, &(u64::MAX - 10).to_le_bytes())),
            ("the names a billion bytes", changed(table_at + 64 + 32, &1_000_000_000u64.to_le_bytes())),
            ("the names past the end", changed(table_at + 64 + 24, &(u64::MAX - 4).to_le_bytes())),
            ("the word's name past the names", changed(table_at + 128, &u32::MAX.to_le_bytes())),
            ("the word a billion bytes", changed(table_at + 128 + 32, &1_000_000_000u64.to_le_bytes())),
            ("the word past the end", changed(table_at + 128 + 24, &u64::MAX.to_le_bytes())),
            ("the word in a section of no bytes", changed(table_at + 128 + 4, &8u32.to_le_bytes())),
        ] {
            let (said, asked) = look(&file);
            assert!(!said, "{what} was believed");
            assert!(asked <= MAX_READ, "{what}: {asked} bytes asked of it");
        }
        for cut in 0..good.len() {
            let (said, asked) = look(&good[..cut]);
            assert!(!said && asked <= MAX_READ, "cut at {cut} of {}: believed {said}, {asked} bytes asked", good.len());
        }
    }
}
