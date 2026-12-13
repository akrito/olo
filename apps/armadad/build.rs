//! A host may have only the daemon installed. Carry the quota helper's
//! one message in the executable so redraws never open a catalog.
use std::{fs, path::Path};

fn main() {
    const KEY: &str = "Quota unavailable";
    let words = Path::new("../../data/words");
    println!("cargo:rerun-if-changed={}", words.display());
    let mut rows = Vec::new();
    for entry in fs::read_dir(words).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "txt") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let translation =
            if name == "en" { text.lines().find(|line| *line == KEY) } else { text.split("\n\n").filter_map(|block| block.split_once('\n')).find_map(|(key, value)| (key == KEY).then_some(value)) };
        let value = translation.unwrap_or_else(|| panic!("{name} has no {KEY}"));
        rows.push((name.to_string(), value.to_string()));
    }
    rows.sort();
    let dir = std::env::var_os("OUT_DIR").unwrap();
    fs::write(Path::new(&dir).join("quota_words.rs"), format!("&{rows:?}")).unwrap();
}
