//! olo-installer: the Installer (Olo Setup, as it was first called).
//! This program comes from the Olo releases. It changes a stock Fedora
//! Workstation into Olo. It also runs on Arch Linux and CachyOS, without
//! the parts that are made for Fedora. It does these steps:
//! - It shows the BeOS Installer for Olo in full screen (ui.rs): first
//!   the licence, then one window with the Begin button.
//! - It installs the packages that Olo needs from the repositories of the
//!   system, through PackageKit on Fedora and libalpm on Arch.
//! - It downloads Olo, checks it and puts it in the home folder.
//! - It adds Olo to the menu of the login screen.
//! - If the person selects them, it installs the Olo login screen, the
//!   boot splash and RPM Fusion (plan.rs).
//!
//! For the work that needs root, the program uses the privileged helper
//! of Olo Doctor: it runs this program again through pkexec. You can stop
//! the program and run it again. Each stage does only the work that is
//! not done.
//!
//! ```text
//! olo-installer                    the window
//! olo-installer --yes [--login-screen] [--boot-splash] [--rpm-fusion]
//!                                  agrees, begins and quits by itself,
//!                                  those chosen (tests; an agent)
//! olo-installer --bundle URL|FILE  that archive (its .sha256 beside it),
//!                                  not the newest release's
//! olo-installer --without-wallpapers
//!                                  do not download the Olo wallpapers
//!                                  (1.6 GB); use with the other options
//! olo-installer --console [--yes] [--login-screen] [--boot-splash] [--rpm-fusion]
//!                                  the same, in the terminal, with no
//!                                  window: a Fedora with no desktop (a
//!                                  minimal install); sudo asks for the
//!                                  password (console.rs)
//! olo-installer --check            whether this computer can have Olo,
//!                                  as JSON; opens nothing
//! olo-installer --helper           the privileged helper (pkexec runs it)
//! ```

mod assets;
mod bundle;
mod console;
mod plan;
#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
mod session;
mod ui;

use olo_kit::WindowOptions;

const APP_ID: &str = "olo.installer";

fn main() {
    olo_crash::install();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).try_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--helper") {
        olo_doctor::helper::serve();
    }
    if args.iter().any(|a| a == "--check") {
        let c = plan::look();
        let why = plan::unsuitable(&c);
        let v = serde_json::json!({"fedora": c.fedora, "arch_linux": c.arch, "variant": c.variant, "user": c.user, "arch": bundle::arch(), "free": c.free, "nvidia": c.nvidia, "installed": c.installed, "suitable": why.is_none(), "why": why});
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        std::process::exit(if why.is_none() { 0 } else { 1 });
    }
    let given = args.iter().position(|a| a == "--bundle").and_then(|i| args.get(i + 1).cloned());
    let auto = args.iter().any(|a| a == "--yes");
    plan::WITHOUT_WALLPAPERS.store(args.iter().any(|a| a == "--without-wallpapers"), std::sync::atomic::Ordering::Relaxed);
    let choices =
        plan::Choices { login_screen: args.iter().any(|a| a == "--login-screen"), boot_splash: args.iter().any(|a| a == "--boot-splash"), rpm_fusion: args.iter().any(|a| a == "--rpm-fusion") };
    if args.iter().any(|a| a == "--console") {
        std::process::exit(if console::run(choices, given, auto) == std::process::ExitCode::SUCCESS { 0 } else { 1 });
    }
    // The kit's fonts and Setup's icons, from what it carries.
    if let Some(dir) = assets::unpack() {
        // SAFETY: single-threaded, before anything else starts.
        unsafe { std::env::set_var("OLO_DATA", dir) };
    }
    olo_kit::run(APP_ID, move |app| {
        let window = olo_kit::open_window(WindowOptions { fullscreen: true, ..WindowOptions::new("Olo Installer", 1024.0, 768.0) }, move |_| ui::Setup::new(given, auto, choices));
        // What the worker says (and `--yes`), to the window.
        olo_kit::message_handler(app, move |message, _| {
            if let Ok(message) = message.downcast::<ui::Msg>() {
                window.messenger().send(*message);
            }
        });
        // --yes: on every few seconds (each thing shown long enough to see).
        if auto {
            let proxy = olo_kit::proxy();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(4));
                    proxy.send(ui::Msg::Advance);
                }
            });
        }
    });
}
