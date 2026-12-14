//! Locking the session (the lock screen, apps/lock): a window the app
//! makes on every output, and on any output added while locked, until
//! [`unlock_session`]. Over app_server's ext-session-lock.

use std::sync::Arc;

use olo_interface::{AppCx, Cx, SessionLockEvent, View, WindowHandle};

use crate::WindowOptions;

/// Locks the session: `build` makes the view covering each output
/// (named), in a window on a looper of its own; `on_event` hears, on the
/// app's looper, `Locked` (once), `Outputs` (each time the outputs
/// covered changed) and `Finished` (the lock was refused or ended:
/// quit), with the windows covering outputs now. A window whose output
/// went is closed and forgotten, and the output covered again if it
/// comes back, under the same name or another.
pub fn lock_session<V: View>(
    app: &mut AppCx,
    build: impl Fn(&str, &mut Cx<V>) -> V + Send + Sync + 'static,
    mut on_event: impl FnMut(SessionLockEvent, &[(String, WindowHandle<V>)], &mut AppCx) + 'static,
) -> olo_interface::Result<()> {
    let build = Arc::new(build);
    // Each window with the display it covers and that display's arrival:
    // a display plugged back in under the same name is covered again at
    // once, though the window of the one that went may still be closing.
    let mut covered: Vec<(String, u64, WindowHandle<V>)> = Vec::new();
    let mut told = false;
    olo_interface::lock_session(app, move |event, app| {
        let list = |covered: &[(String, u64, WindowHandle<V>)]| covered.iter().map(|(name, _, window)| (name.clone(), window.clone())).collect::<Vec<_>>();
        if event == SessionLockEvent::Finished {
            return on_event(event, &list(&covered), app);
        }
        let now: Vec<(String, u64)> = olo_interface::display_arrivals().into_iter().filter_map(|(name, arrival)| Some((name?, arrival))).collect();
        let before = covered.len();
        // A window whose display went (or came back as another) is closed
        // and forgotten.
        covered.retain(|(name, arrival, window)| {
            let here = now.iter().any(|(n, a)| n == name && a == arrival);
            if !here {
                window.close();
            }
            here && window.is_open()
        });
        let mut changed = covered.len() != before;
        for (name, arrival) in now {
            if covered.iter().any(|(n, a, _)| *n == name && *a == arrival) {
                continue;
            }
            let options = WindowOptions { lock_output: Some(name.clone()), panel: false, ..WindowOptions::new("Locked", 1.0, 1.0) };
            let (build, output) = (build.clone(), name.clone());
            covered.push((name, arrival, crate::open_window(options, move |cx| build(&output, cx))));
            changed = true;
        }
        if event == SessionLockEvent::Locked && !told {
            told = true;
            on_event(event, &list(&covered), app);
        } else if changed {
            on_event(SessionLockEvent::Outputs, &list(&covered), app);
        }
    })
}

/// Ends the lock (the person was let in): app_server has been told by
/// the time this returns.
pub fn unlock_session() {
    olo_interface::unlock_session();
}
