//! Both windows show the helper's package errors. Keep the catalog in a
//! process of its own so the other Doctor tests can run in English.

use olo_doctor::fix::{Step, package_refusal};

#[test]
fn the_helper_keeps_english_but_the_package_failure_names_the_problem_in_german() {
    olo_kit::words::set("de");
    let step = Step::InstallPackages { names: ["tree", "git", "unzip", "curl", "zip"].map(str::to_owned).to_vec() };
    let error = format!("{}: pacman.conf excludes tree.", step.describe());
    assert_eq!(error, "Installing tree, git, unzip and 2 more: pacman.conf excludes tree.");
    assert_eq!(package_refusal(&error).unwrap(), "Installation fehlgeschlagen (tree, git, unzip und 2 weitere). pacman.conf schließt tree aus.");
    assert_eq!(package_refusal("On Arch, update the whole system in OS Updates.").unwrap(), "Aktualisieren Sie unter Arch das gesamte System in „Betriebssystem-Updates“.");
    assert_eq!(package_refusal("Installing tree: tree: failed to commit transaction"), None);
}
