//! A made-up Arch for tests: installed packages under a root, and a
//! repository of real package files beside them (`file://`, unsigned), for
//! libalpm to update against.

use std::path::Path;

fn write(root: &Path, p: &str, text: &str) {
    let p = root.join(p);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A package file for `name` `version` holding `files` (each a one-line
/// program), in `dir`: its name and size, for the repository's list.
/// What it says of itself must match the list, or libalpm refuses it.
fn package(dir: &Path, name: &str, version: &str, replaces: &str, files: &[&str]) -> (String, u64) {
    let file = format!("{name}-{version}-x86_64.pkg.tar");
    let mut t = tar::Builder::new(std::fs::File::create(dir.join(&file)).unwrap());
    let mut add = |path: &str, body: &[u8]| {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o755);
        h.set_mtime(1_700_000_000);
        h.set_cksum();
        t.append_data(&mut h, path, body).unwrap();
    };
    add(".PKGINFO", format!("pkgname = {name}\npkgbase = {name}\npkgver = {version}\npkgdesc = {name}\nbuilddate = 1700000000\npackager = Olo\nsize = 100\narch = x86_64\n{}", if replaces.is_empty() { String::new() } else { format!("replaces = {replaces}\n") }).as_bytes());
    for f in files {
        add(f, format!("#!/bin/sh\necho {name} {version}\n").as_bytes());
    }
    t.finish().unwrap();
    drop(t);
    let size = std::fs::metadata(dir.join(&file)).unwrap().len();
    (file, size)
}

/// The repository `[core]` at `root/repo`, listing each package
/// (name, version, what it replaces, its files).
pub fn repository(root: &Path, packages: &[(&str, &str, &str, &[&str])]) {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let mut list = tar::Builder::new(Vec::new());
    for (name, version, replaces, files) in packages {
        let (file, size) = package(&repo, name, version, replaces, files);
        let replaces = if replaces.is_empty() { String::new() } else { format!("%REPLACES%\n{replaces}\n\n") };
        let desc = format!("%FILENAME%\n{file}\n\n%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%CSIZE%\n{size}\n\n%ISIZE%\n100\n\n%ARCH%\nx86_64\n\n{replaces}");
        let mut h = tar::Header::new_gnu();
        h.set_size(desc.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        list.append_data(&mut h, format!("{name}-{version}/desc"), desc.as_bytes()).unwrap();
    }
    let db = repo.join("core.db");
    // (Newer than the list written before, as a mirror's would be.)
    let before = std::fs::metadata(&db).and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::now());
    std::fs::write(&db, list.into_inner().unwrap()).unwrap();
    let later = before + std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(&db).unwrap().set_modified(later).unwrap();
}

/// An Arch under `root` with `installed` (name, version, its files).
pub fn installed(root: &Path, installed: &[(&str, &str, &[&str])]) {
    write(root, "etc/pacman.conf", &format!("[options]\nArchitecture = x86_64\nSigLevel = Never\n\n[core]\nServer = file://{}/repo\n", root.display()));
    write(root, "var/lib/pacman/local/ALPM_DB_VERSION", "9\n");
    std::fs::create_dir_all(root.join("var/log")).unwrap();
    for (name, version, files) in installed {
        let dir = format!("var/lib/pacman/local/{name}-{version}");
        write(root, &format!("{dir}/desc"), &format!("%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%ARCH%\nx86_64\n\n%SIZE%\n100\n\n%REASON%\n0\n\n"));
        write(root, &format!("{dir}/files"), &format!("%FILES%\n{}\n\n", files.join("\n")));
        for f in *files {
            write(root, f, "old\n");
        }
    }
}
