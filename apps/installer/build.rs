//! Olo Setup carries what Olo's kit draws with (fonts, icons,
//! the wordmark and the words its pages show): none of Olo is installed when it starts.
//! Listed here as `ASSETS` (a path under Olo's data folder, and the
//! bytes), unpacked at start into a folder the kit is pointed at
//! (`OLO_DATA`).

use std::{collections::HashMap, fmt::Write as _, fs, path::Path};

/// The icons the pages show: their drawings, rendered for whatever size
/// and scale Setup runs at.
const ICONS: &[&str] = &["installer", "olo", "document", "preferences", "archive", "warning", "info", "about", "restart", "log-out", "desktop", "software-update"];

fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            walk(&p, base, out);
        } else {
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
        }
    }
}

// tools/dev/words gather writes the keys. Keep a whole entry for each
// one, including all the forms of a count.
fn catalogs(words: &Path, out: &Path, code: &mut String) {
    println!("cargo:rerun-if-changed={}", words.display());
    let keys = fs::read_to_string(words.join("installer.keys")).unwrap();
    let mut names = Vec::new();
    walk(words, words, &mut names);
    for name in names.into_iter().filter(|n| n.ends_with(".txt")) {
        let text = fs::read_to_string(words.join(&name)).unwrap();
        let english = name == "en.txt";
        let mut entries = HashMap::new();
        for block in text.split(if english { "\n" } else { "\n\n" }) {
            let mut lines = block.lines().filter(|l| !l.is_empty() && !l.starts_with('#'));
            if let Some(key) = lines.next()
                && (english || lines.next().is_some())
            {
                entries.insert(key, block.trim_end_matches('\n'));
            }
        }
        let mut selected = String::new();
        for key in keys.lines() {
            let entry = entries.get(key).unwrap_or_else(|| panic!("Installer: {name} has no entry for {key}"));
            selected.push_str(entry);
            selected.push_str(if english { "\n" } else { "\n\n" });
        }
        let path = out.join(&name);
        fs::write(&path, selected).unwrap();
        writeln!(code, "    (\"words/{name}\", include_bytes!({:?})),", path).unwrap();
    }
}

fn main() {
    // (Its folder as Cargo runs it, not as it was compiled: kache gave a
    // build of the main checkout this script compiled in a worktree since
    // removed, its path in it, and it found no data folder, 2026-11-19.)
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo runs a build script with CARGO_MANIFEST_DIR");
    let data = Path::new(&manifest).join("../../data").canonicalize().unwrap();
    let mut files = Vec::new();
    walk(&data.join("fonts"), &data, &mut files);
    walk(&data.join("brand"), &data, &mut files);
    for name in ICONS {
        let p = format!("icons/svg/{name}.svg");
        assert!(data.join(&p).is_file(), "Olo has no drawing of {name}");
        files.push(p);
    }
    let mut code = String::from("/// Olo's data Setup carries: (path under the data folder, bytes).\npub const ASSETS: &[(&str, &[u8])] = &[\n");
    for f in &files {
        let _ = writeln!(code, "    ({f:?}, include_bytes!({:?})),", data.join(f).display().to_string());
        println!("cargo:rerun-if-changed={}", data.join(f).display());
    }
    let out = std::env::var_os("OUT_DIR").unwrap();
    catalogs(&data.join("words"), Path::new(&out), &mut code);
    code.push_str("];\n");
    std::fs::write(Path::new(&out).join("assets.rs"), code).unwrap();
}
