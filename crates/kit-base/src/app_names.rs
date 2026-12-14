//! The names Deskbar's Other Applications and the command palette give
//! other programs' apps. Fedora's GNOME apps include a Terminal, a
//! Calendar, a Weather and a Camera, and Chrome can install a Slack web
//! app. Each would otherwise be listed under the same name as one of
//! Olo's apps. Olo's apps keep their names, and the other app gets where
//! it comes from after its own: "Terminal (GNOME)", "Slack (web app)".

use std::collections::HashSet;

use olo_xdg::desktop_entry::DesktopEntry;

/// The names `entries` are listed by, in their order. An entry keeps its
/// own name unless an installed Olo app is listed under the same name
/// (`ours`: those apps' names as the list shows them, in the language
/// chosen). Letter case doesn't count. Then the entry's name is followed
/// by where the app comes from (`origins`): "web app" for one a browser
/// installed, "GNOME" or "KDE" for their apps, "Flatpak" or "Snap" for
/// one installed that way, or else the program it starts. When two
/// entries of the same name would read the same, the next of their
/// origins tells them apart.
pub fn others_named(entries: &[&DesktopEntry], ours: &[&str]) -> Vec<String> {
    let ours: HashSet<String> = ours.iter().map(|n| n.trim().to_lowercase()).collect();
    let keys: Vec<String> = entries.iter().map(|e| e.name.trim().to_lowercase()).collect();
    let origins: Vec<Vec<String>> = entries.iter().zip(&keys).map(|(e, k)| if ours.contains(k) { origins(e) } else { Vec::new() }).collect();
    let mut names = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        if origins[i].is_empty() {
            names.push(e.name.clone());
            continue;
        }
        // Its first origin no other entry of its name has.
        let twins: Vec<&Vec<String>> = (0..entries.len()).filter(|&j| j != i && keys[j] == keys[i]).map(|j| &origins[j]).collect();
        let own = &origins[i];
        let from = own.iter().find(|o| twins.iter().all(|t| !t.contains(o))).unwrap_or(&own[own.len() - 1]);
        names.push(crate::tr!("{} ({})", e.name, from));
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
    let mut command = words.iter().map(String::as_str).skip_while(|w| *w == "env" || (w.contains('=') && !w.starts_with('-')));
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
        if said(&o) != name && !out.contains(&o) {
            out.push(o);
        }
    }
    if out.is_empty() {
        out.push(if written.is_empty() { e.id.clone() } else { written.to_owned() });
    }
    out
}
