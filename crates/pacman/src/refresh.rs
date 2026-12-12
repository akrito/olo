//! The repositories' lists, fetched afresh into Olo's copy of pacman's
//! databases (`$XDG_CACHE_HOME/olo/pacman`), as `checkupdates` does:
//! `local` there is a link to pacman's own installed packages, `sync`
//! holds each repository's list (and its signature). Where Olo hasn't a
//! newer list than pacman's, the copy links to pacman's (an update run
//! in a terminal is seen at once). pacman's own lists are never written:
//! checking for updates doesn't leave the system's lists newer than its
//! packages, which would make a later `pacman -S` a partial upgrade.
//!
//! A list is asked for as pacman asks (`If-Modified-Since` its file's
//! time), from each server in turn until one answers; `file://` servers
//! are read from disk.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::Config;

/// Where Olo keeps its copy.
pub fn copy_dir() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    cache.join("olo/pacman")
}

/// How fetching a list goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// `repo`'s list: bytes so far, of how many (if said).
    Fetching { repo: String, done: u64, total: Option<u64> },
    /// `repo`'s list is as new as the server's (`changed`: it was fetched).
    Done { repo: String, changed: bool },
    /// No server gave `repo`'s list: why, from the last tried.
    Failed { repo: String, why: String },
}

/// Olo's copy at `copy` made ready to read: `local` linking to pacman's,
/// each repository's list (and signature) Olo's own where it's newer than
/// pacman's, else a link to pacman's.
pub fn prepare(config: &Config, copy: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(copy.join("sync"))?;
    let local = copy.join("local");
    let want = config.db_path.join("local");
    if std::fs::read_link(&local).ok().as_deref() != Some(want.as_path()) {
        let _ = std::fs::remove_file(&local);
        std::os::unix::fs::symlink(&want, &local)?;
    }
    for r in &config.repos {
        for suffix in [".db", ".db.sig"] {
            let name = format!("{}{suffix}", r.name);
            let (ours, theirs) = (copy.join("sync").join(&name), config.db_path.join("sync").join(&name));
            let own = std::fs::symlink_metadata(&ours).is_ok_and(|m| m.file_type().is_file());
            if own && modified(&ours) >= modified(&theirs) {
                continue;
            }
            let _ = std::fs::remove_file(&ours);
            if theirs.exists() {
                std::os::unix::fs::symlink(&theirs, &ours)?;
            }
        }
    }
    Ok(())
}

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Fetch every repository's list that the mirrors have newer into Olo's
/// copy at `copy`, telling `progress`; `stop` ends it between reads.
/// What couldn't be fetched is said ([`Progress::Failed`]) and the list
/// there is kept.
pub fn refresh(config: &Config, copy: &Path, progress: &mut dyn FnMut(Progress), stop: &AtomicBool) -> std::io::Result<()> {
    prepare(config, copy)?;
    for r in &config.repos {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let ours = copy.join("sync").join(format!("{}.db", r.name));
        let since = modified(&ours);
        let mut why = String::from("it has no servers");
        let mut done = false;
        for server in &r.servers {
            let url = format!("{server}/{}.db", r.name);
            match fetch(&url, since, &ours, &r.name, progress, stop) {
                Ok(changed) => {
                    if changed {
                        // Its signature, where there is one (a list without
                        // one loses the old one's).
                        let sig = copy.join("sync").join(format!("{}.db.sig", r.name));
                        let _ = std::fs::remove_file(&sig);
                        let _ = fetch(&format!("{url}.sig"), None, &sig, &r.name, &mut |_| {}, stop);
                    }
                    progress(Progress::Done { repo: r.name.clone(), changed });
                    done = true;
                    break;
                }
                Err(e) => why = e,
            }
        }
        if !done {
            progress(Progress::Failed { repo: r.name.clone(), why });
        }
    }
    Ok(())
}

// Allow room for repository growth without letting a mirror fill the disk.
const MAX_LIST: u64 = 64 << 20;

/// Replace a list only after the server has sent the whole file.
fn fetch(url: &str, since: Option<SystemTime>, to: &Path, repo: &str, progress: &mut dyn FnMut(Progress), stop: &AtomicBool) -> Result<bool, String> {
    let mut save = |body: &mut dyn Read, total: Option<u64>, when| {
        let limit = if url.ends_with(".sig") { 1 << 20 } else { MAX_LIST };
        let too_large = || format!("{url}: the file exceeds {limit} bytes");
        if total.is_some_and(|size| size > limit) {
            return Err(too_large());
        }
        let mut out = tempfile::NamedTempFile::new_in(to.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 64 << 10];
        let mut done = 0u64;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            let n = body.read(&mut buf).map_err(|e| format!("{url}: {e}"))?;
            if n == 0 {
                break;
            }
            done += n as u64;
            if done > limit {
                return Err(too_large());
            }
            out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", to.display()))?;
            progress(Progress::Fetching { repo: repo.to_owned(), done, total });
        }
        if let Some(size) = total && size != done {
            return Err(format!("{url}: it ended early ({done} of {size} bytes)"));
        }
        let _ = out.as_file().set_modified(when);
        out.persist(to).map_err(|e| format!("{}: {e}", to.display()))?;
        Ok(true)
    };
    if let Some(path) = url.strip_prefix("file://") {
        let mut from = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
        let meta = from.metadata().map_err(|e| e.to_string())?;
        let when = meta.modified().map_err(|e| e.to_string())?;
        if since.is_some_and(|s| when <= s) {
            return Ok(false);
        }
        return save(&mut from, Some(meta.len()), when);
    }
    let agent = agent();
    let mut req = agent.get(url);
    if let Some(s) = since {
        req = req.header("If-Modified-Since", http_date(s));
    }
    let resp = req.call().map_err(|e| format!("{url}: {e}"))?;
    match resp.status().as_u16() {
        304 => return Ok(false),
        200 => {}
        s => return Err(format!("{url}: the server answered {s}")),
    }
    let total = resp.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok());
    let when = resp.headers().get("last-modified").and_then(|v| parse_http_date(v.to_str().ok()?)).unwrap_or_else(SystemTime::now);
    save(&mut resp.into_body().into_reader(), total, when)
}

/// The HTTPS client, certificates as the computer has them.
fn agent() -> ureq::Agent {
    static AGENT: std::sync::OnceLock<olo_net::PerNetwork<ureq::Agent>> = std::sync::OnceLock::new();
    AGENT
        .get_or_init(|| {
            olo_net::watch();
            olo_net::PerNetwork::new(|| {
                olo_pqc::tls::install_default();
                let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
                ureq::Agent::config_builder()
                    .tls_config(tls)
                    .user_agent(concat!("olo-updates/", env!("CARGO_PKG_VERSION")))
                    .http_status_as_error(false)
                    .timeout_connect(Some(Duration::from_secs(15)))
                    .timeout_per_read(Some(Duration::from_secs(60)))
                    .build()
                    .into()
            })
        })
        .get()
}

const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// A time as HTTP says it ("Thu, 11 Dec 2026 10:13:39 GMT").
pub fn http_date(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, rest) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let (y, m, d) = civil(days);
    format!("{}, {d:02} {} {y} {:02}:{:02}:{:02} GMT", DAYS[days.rem_euclid(7) as usize], MONTHS[(m - 1) as usize], rest / 3600, rest / 60 % 60, rest % 60)
}

/// [`http_date`]'s words read back.
pub fn parse_http_date(s: &str) -> Option<SystemTime> {
    let mut w = s.split_whitespace().skip(1);
    let d: i64 = w.next()?.parse().ok()?;
    let m = MONTHS.iter().position(|x| Some(*x) == w.clone().next())? as i64 + 1;
    w.next();
    let y: i64 = w.next()?.parse().ok()?;
    let mut hms = w.next()?.split(':').map(|v| v.parse::<i64>());
    let (h, mi, se) = (hms.next()?.ok()?, hms.next()?.ok()?, hms.next()?.ok()?);
    let secs = days_from_civil(y, m, d) * 86400 + h * 3600 + mi * 60 + se;
    (secs >= 0).then(|| UNIX_EPOCH + Duration::from_secs(secs as u64))
}

/// Days since 1970-01-01 → (year, month, day) (Howard Hinnant's).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{scratch, write};

    #[test]
    fn a_mirror_cannot_replace_the_list_with_an_oversized_download() {
        let tmp = scratch("large");
        let root = tmp.path();
        let list = root.join("mirror/core.db");
        write(root, "mirror/core.db", "");
        std::fs::File::options().write(true).open(&list).unwrap().set_len((64 << 20) + 1).unwrap();
        write(root, "etc/pacman.conf", &format!("[options]\n[core]\nServer = file://{}/mirror\n", root.display()));
        write(root, "var/lib/pacman/sync/core.db", "old");
        let old = root.join("var/lib/pacman/sync/core.db");
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(UNIX_EPOCH).unwrap();
        let copy = root.join("copy");
        let mut last = None;
        refresh(&Config::read(root).unwrap(), &copy, &mut |p| last = Some(p), &AtomicBool::new(false)).unwrap();
        assert!(matches!(last, Some(Progress::Failed { .. })));
        assert_eq!(std::fs::read_link(copy.join("sync/core.db")).unwrap(), old);
    }

    /// Checking for updates: each list fetched into Olo's copy from the
    /// first server that has it (here `file://` ones), its signature with
    /// it, pacman's own lists never written; a list no newer than the
    /// copy's isn't fetched again; one pacman has newer (an update run in
    /// a terminal) is linked in its place; a repository no server has is
    /// said, its list kept.
    #[test]
    fn lists_are_fetched_into_olos_copy() {
        let tmp = scratch("refresh");
        let root = tmp.path().to_path_buf();
        let mirror = root.join("mirror");
        write(&mirror, "core.db", "core list v2");
        write(&mirror, "core.db.sig", "sig v2");
        write(&root, "etc/pacman.conf", &format!("[options]\n[core]\nServer = file://{0}/gone\nServer = file://{0}\n[extra]\nServer = file://{0}/nowhere\n", mirror.display()));
        write(&root, "var/lib/pacman/sync/core.db", "core list v1");
        write(&root, "var/lib/pacman/sync/extra.db", "extra list v1");
        std::fs::create_dir_all(root.join("var/lib/pacman/local")).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        for f in ["var/lib/pacman/sync/core.db", "var/lib/pacman/sync/extra.db"] {
            std::fs::File::options().write(true).open(root.join(f)).unwrap().set_modified(old).unwrap();
        }
        let c = Config::read(&root).unwrap();
        let copy = root.join("copy");
        let stop = AtomicBool::new(false);
        let mut said = Vec::new();
        refresh(&c, &copy, &mut |p| said.push(p), &stop).unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(&copy.join("sync/core.db")), "core list v2");
        assert_eq!(read(&copy.join("sync/core.db.sig")), "sig v2");
        assert_eq!(read(&root.join("var/lib/pacman/sync/core.db")), "core list v1", "pacman's own untouched");
        assert_eq!(read(&copy.join("sync/extra.db")), "extra list v1", "kept: pacman's, linked");
        assert_eq!(std::fs::read_link(copy.join("local")).unwrap(), root.join("var/lib/pacman/local"));
        assert!(said.contains(&Progress::Done { repo: "core".into(), changed: true }));
        assert!(matches!(said.iter().find(|p| matches!(p, Progress::Failed { .. })), Some(Progress::Failed { repo, .. }) if repo == "extra"));
        // Again: nothing newer.
        said.clear();
        refresh(&c, &copy, &mut |p| said.push(p), &stop).unwrap();
        assert!(said.contains(&Progress::Done { repo: "core".into(), changed: false }));
        // pacman's newer now (`pacman -Sy` in a terminal): its own, linked.
        write(&root, "var/lib/pacman/sync/core.db", "core list v3");
        prepare(&c, &copy).unwrap();
        assert_eq!(read(&copy.join("sync/core.db")), "core list v3");
        assert!(std::fs::symlink_metadata(copy.join("sync/core.db")).unwrap().file_type().is_symlink());
    }
}
