//! The names Deskbar's Other Applications and the command palette give
//! other programs' apps. Fedora's GNOME apps include a Terminal, a
//! Calendar, a Weather and a Camera, and Chrome can install a Slack web
//! app. Each would otherwise be listed under the same name as one of
//! Olo's apps. Olo's apps keep their names, and the other app gets where
//! it comes from after its own: "Terminal (GNOME)", "Slack (web app)".

use std::collections::{HashMap, HashSet};

use olo_xdg::desktop_entry::DesktopEntry;

/// Deskbar and the Palette show these labels in the order of `entries`.
/// Olo keeps its translated names. If another app shares a name, prefer
/// its source ("GNOME", "web app"), then its program or desktop ID.
pub fn others_named(entries: &[&DesktopEntry], ours: &[&str]) -> Vec<String> {
    let key = |name: &str| name.trim().to_lowercase();
    let mut used: HashSet<_> = ours.iter().map(|n| key(n)).collect();
    let mut names: Vec<_> = entries.iter().map(|e| e.name.clone()).collect();
    let mut groups: HashMap<_, Vec<usize>> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        groups.entry(key(&e.name)).or_default().push(i);
    }

    // Reserve every unchanged label before assigning any suffix. For
    // example, an entry can already be called "Terminal (GNOME)".
    let mut pending = Vec::new();
    for (name, group) in groups {
        if group.len() == 1 && used.insert(name) {
            continue;
        }
        let mut counts = HashMap::new();
        let choices: Vec<_> = group.into_iter().map(|i| (i, origins(entries[i]))).collect();
        for (_, options) in &choices {
            for o in options {
                *counts.entry(key(o)).or_insert(0) += 1;
            }
        }
        for (i, mut options) in choices {
            options.retain(|o| counts[&key(o)] == 1 || *o == entries[i].id);
            pending.push((i, options));
        }
    }
    // Desktop IDs are unique. Use the same tie breaker even when two
    // profiles launch the same program or the directory order changes.
    pending.sort_unstable_by_key(|(i, _)| &entries[*i].id);
    for (i, mut options) in pending {
        let e = entries[i];
        options.push(format!("{}.desktop", e.id));
        let candidates = options.into_iter().chain((2..).map(|n| format!("{}.desktop #{n}", e.id)));
        for origin in candidates {
            let label = crate::tr!("{} ({})", e.name, origin);
            if used.insert(key(&label)) {
                names[i] = label;
                break;
            }
        }
    }
    names
}

/// Where `e` comes from, each more precise than the one before: its
/// desktop or how it was installed ("GNOME", "web app", "Flatpak"), the
/// program it starts, its entry's id. One that says the app's name again
/// ("Telegram" running `Telegram`) says nothing and is left out; with
/// none left, the program as its command writes it ("/usr/bin/slack").
fn origins(e: &DesktopEntry) -> Vec<String> {
    let words = e.exec_words();
    // (Past `env VAR=value`.)
    let mut command = words.iter().map(String::as_str).skip_while(|w| w.rsplit('/').next() == Some("env") || (w.contains('=') && !w.starts_with('-')));
    let written = command.next().unwrap_or_default();
    let file = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
    let rest: Vec<&str> = command.collect();
    let flatpak = file(written) == "flatpak";
    // A Flatpak's program: what it runs in its sandbox.
    let program = match flatpak {
        true => rest.iter().find_map(|w| w.strip_prefix("--command=")).map(file),
        false => (!written.is_empty()).then(|| file(written)),
    };
    let from = if words.iter().any(|w| w.starts_with("--app-id=") || w.starts_with("--application-mode")) {
        Some(crate::words::tr("web app").to_owned())
    } else if e.id.starts_with("org.gnome.") {
        Some("GNOME".to_owned())
    } else if e.id.starts_with("org.kde.") {
        Some("KDE".to_owned())
    } else if flatpak {
        Some("Flatpak".to_owned())
    } else if written.starts_with("/snap/") {
        Some("Snap".to_owned())
    } else {
        None
    };
    let said = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let name = said(&e.name);
    let mut out: Vec<String> = Vec::with_capacity(3);
    for o in [from, program, Some(e.id.clone())].into_iter().flatten() {
        if !o.trim().is_empty() && said(&o) != name && !out.contains(&o) {
            out.push(o);
        }
    }
    if out.is_empty() && written.contains('/') {
        out.push(written.to_owned());
    }
    out
}
