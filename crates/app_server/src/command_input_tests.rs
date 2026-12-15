//! The person's command shortcuts, pressed on a live server (Ben's
//! review of #70): how their programs start, and when they don't.

use std::{path::Path, time::Instant};

use olo_protocol::{Reply, Request, shortcuts::CommandShortcut};

use crate::test_panels::{HANG_GUARD, Rig, isolated_with_env};

const CTRL: u32 = 29;
const ALT: u32 = 56;
const T: u32 = 20;
const Y: u32 = 21;
const U: u32 = 22;

/// A stand-in program: it writes what it was started with (its process
/// group, where its output goes, its environment) to `out`.
fn stand_in(dir: &Path, out: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("stand-in");
    let body = format!(
        "#!/bin/sh\nout=$(readlink /proc/$$/fd/1)\n{{ echo \"pid $$\"; echo \"group $(cut -d' ' -f5 /proc/$$/stat)\"; echo \"out $out\"; env; }} > '{0}.part'\nmv '{0}.part' '{0}'\n",
        out.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script.display().to_string()
}

/// Waits for `done`, under the hang guard.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < HANG_GUARD, "hit the hang guard waiting for {what}");
        std::thread::yield_now();
    }
}

fn set(rig: &mut Rig, commands: Vec<CommandShortcut>) -> Reply {
    let (conn, _peer) = crate::ipc::Conn::test_pair();
    rig.state.handle_ipc(Request::SetCommands { commands }, &conn).unwrap()
}

#[test]
fn a_command_starts_its_program_apart_and_is_reaped() {
    isolated_with_env("input_handler::command_input_tests::a_command_starts_its_program_apart_and_is_reaped", &[("OLO_APP_SERVER_ONLY", "1"), ("PATH", "/usr/bin:/bin")], || {
        let dir = std::env::temp_dir();
        let out = dir.join("started");
        let program = stand_in(&dir, &out);
        let mut rig = Rig::start();
        let speak = CommandShortcut { name: "Speak".into(), command: format!("{program} 'one arg'"), keys: vec!["Ctrl+Alt+T".into()] };
        assert_eq!(set(&mut rig, vec![speak]), Reply::Ok);

        rig.state.press_physical(&[CTRL, ALT, T]);
        assert_eq!(crate::desktop::commands_started(), 1);
        until("the stand-in to start", || out.exists());
        let said = std::fs::read_to_string(&out).unwrap();
        let line = |key: &str| said.lines().find_map(|l| l.strip_prefix(key)).unwrap_or_default().to_owned();
        let pid = line("pid ");
        assert_eq!(line("group "), pid, "the program leads a process group of its own");
        assert_eq!(line("out "), "/dev/null", "its output isn't app_server's");
        assert!(said.lines().any(|l| l.starts_with("HOME=")), "the session's variables reach it");
        assert!(!said.contains("OLO_APP_SERVER_ONLY"), "app_server's own variables don't");
        // Once it ends, it is reaped: no zombie left under app_server.
        let proc = Path::new("/proc").join(&pid);
        until("the stand-in to be reaped", || !proc.exists());
    });
}

#[test]
fn commands_stay_off_while_locked_and_a_waiting_second_key_is_let_go() {
    isolated_with_env("input_handler::command_input_tests::commands_stay_off_while_locked_and_a_waiting_second_key_is_let_go", &[("PATH", "/usr/bin:/bin")], || {
        let dir = std::env::temp_dir();
        let program = stand_in(&dir, &dir.join("started"));
        let mut rig = Rig::start();
        let commands = vec![
            CommandShortcut { name: "Speak".into(), command: program.clone(), keys: vec!["Ctrl+Alt+T".into()] },
            CommandShortcut { name: "Two keys".into(), command: program, keys: vec!["Ctrl+Alt+Y U".into()] },
        ];
        assert_eq!(set(&mut rig, commands), Reply::Ok);

        // The first part of two, then the keyboard goes to a surface that
        // isn't a window (as the Palette's): the group is let go of.
        rig.state.press_physical(&[CTRL, ALT, Y]);
        assert!(rig.state.keymap.chord_waiting().is_some());
        let window = super::touch_input_tests::Window::framed(&mut rig, 0);
        let surface = rig.state.space.elements().next().and_then(|w| w.wl_surface()).map(|s| s.into_owned()).unwrap();
        let seat = rig.state.seat.clone();
        <crate::state::AnvilState<_> as smithay::input::SeatHandler>::focus_changed(&mut rig.state, &seat, Some(&crate::focus::KeyboardFocusTarget::Surface(surface)));
        assert!(rig.state.keymap.chord_waiting().is_none(), "the Palette taking the keyboard lets go of the group");
        rig.state.press_physical(&[U]);

        // New commands while a group waits: the group was of the old keys.
        rig.state.press_physical(&[CTRL, ALT, Y]);
        assert!(rig.state.keymap.chord_waiting().is_some());
        let again = rig.state.commands.clone();
        assert_eq!(set(&mut rig, again), Reply::Ok);
        assert!(rig.state.keymap.chord_waiting().is_none(), "changing the commands lets go of the group");

        // Locked: the first part again, then the lock; nothing waits, and
        // the command's own keys start nothing.
        let _locker = rig.locker();
        rig.state.press_physical(&[CTRL, ALT, Y]);
        rig.state.cover_screen();
        assert!(rig.state.keymap.chord_waiting().is_none(), "locking lets go of the group");
        assert!(!rig.state.commands_live());
        rig.state.press_physical(&[U]);
        rig.state.press_physical(&[CTRL, ALT, T]);
        rig.step();
        drop(window);
        assert_eq!(crate::desktop::commands_started(), 0, "a command started while the keyboard wasn't free for it");
    });
}

#[test]
fn a_bad_row_is_refused_with_its_reason_and_others_bind() {
    isolated_with_env("input_handler::command_input_tests::a_bad_row_is_refused_with_its_reason_and_others_bind", &[], || {
        let mut rig = Rig::start();
        let good = |name: &str, keys: &str| CommandShortcut { name: name.into(), command: "/bin/true".into(), keys: vec![keys.into()] };
        let refused = |rig: &mut Rig, row: CommandShortcut| match set(rig, vec![good("First", "Ctrl+Alt+T"), row, good("Last", "Ctrl+Alt+U")]) {
            Reply::Error { message } => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        // Its reason, never its arguments.
        let missing = refused(&mut rig, CommandShortcut { name: "Missing".into(), command: "/nowhere/speak --secret".into(), keys: vec!["Ctrl+Alt+Y".into()] });
        assert!(missing.contains("“Missing”") && !missing.contains("secret"), "{missing}");
        let quoting = refused(&mut rig, CommandShortcut { name: "Quotes".into(), command: "/bin/true 'secret".into(), keys: vec!["Ctrl+Alt+Y".into()] });
        assert!(quoting.contains("quotes") && !quoting.contains("secret"), "{quoting}");
        let lock = refused(&mut rig, good("Locker", "Ctrl+Cmd+Q"));
        assert!(lock.contains("locking the screen"), "{lock}");
        let (conn, _peer) = crate::ipc::Conn::test_pair();
        assert_eq!(rig.state.handle_ipc(Request::Commands, &conn), Some(Reply::Commands { commands: vec![] }), "nothing of a refused list is kept");

        // A list that can't be saved isn't bound either, or it would be
        // lost at the next start.
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(set(&mut rig, vec![good("Kept", "Ctrl+Alt+T")]), Reply::Ok);
        let dir = crate::desktop::commands_path().parent().unwrap().to_owned();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let unsaved = set(&mut rig, vec![]);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(&unsaved, Reply::Error { message } if message.contains("could not be saved")), "{unsaved:?}");
        assert_eq!(rig.state.commands, [good("Kept", "Ctrl+Alt+T")], "the live commands changed though the save failed");

        // A bad row written into the file by hand: both good rows bind,
        // the bad one's keys stay free, and the settings are untouched.
        let rows = [good("First", "Ctrl+Alt+T"), CommandShortcut { name: "Missing".into(), command: "/nowhere/speak".into(), keys: vec!["Ctrl+Alt+Y".into()] }, good("Last", "Ctrl+Alt+U")];
        std::fs::create_dir_all(crate::desktop::commands_path().parent().unwrap()).unwrap();
        std::fs::write(crate::desktop::commands_path(), serde_json::to_vec(&rows).unwrap()).unwrap();
        let settings = rig.state.settings.clone();
        drop(rig);
        let mut rig = Rig::start();
        let started = |rig: &mut Rig, keys: &[u32]| {
            let before = crate::desktop::commands_started();
            rig.state.press_physical(keys);
            crate::desktop::commands_started() - before
        };
        assert_eq!(started(&mut rig, &[CTRL, ALT, T]), 1);
        assert_eq!(started(&mut rig, &[CTRL, ALT, Y]), 0, "a command that can't start isn't bound");
        assert_eq!(started(&mut rig, &[CTRL, ALT, U]), 1);
        assert_eq!(rig.state.settings, settings);
    });
}
