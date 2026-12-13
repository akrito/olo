//! What remains of a window icon after a client releases one of its buffers.
use std::os::fd::{AsFd, AsRawFd};

use smithay::wayland::{compositor::with_states, xdg_toplevel_icon::ToplevelIconCachedState};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_shm::Format};
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1::Error;

use super::{Rig, Window, isolated};

fn square(window: &Window, side: i32) -> WlBuffer {
    let qh = window.queue.handle();
    let file = tempfile::tempfile().unwrap();
    let bytes = side * side * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = window.client.shm.as_ref().unwrap().create_pool(file.as_fd(), bytes, &qh, ());
    let buffer = pool.create_buffer(0, side, side, side * 4, Format::Argb8888, &qh, ());
    pool.destroy();
    buffer
}

#[test]
fn an_icon_keeps_its_name_and_surviving_sizes() {
    isolated("input_handler::touch_input_tests::icon_tests::an_icon_keeps_its_name_and_surviving_sizes", || {
        let mut rig = Rig::start();
        let mut window = Window::framed(&mut rig, 0);
        let manager = window.client.icons.as_ref().unwrap();
        let icon = manager.create_icon(&window.queue.handle(), ());
        icon.set_name("amber".into());
        let first = square(&window, 16);
        icon.add_buffer(&first, 1);
        first.destroy();
        let second = square(&window, 32);
        let third = square(&window, 48);
        icon.add_buffer(&second, 2);
        icon.add_buffer(&second, 1);
        icon.add_buffer(&third, 3);
        manager.set_icon(&window._toplevel, Some(&icon));
        window._surface.commit();
        window.sync(&mut rig);

        let check = |rig: &Rig, scales: &[i32]| {
            let w = rig.state.space.elements().next().unwrap();
            with_states(&w.wl_surface().unwrap(), |states| {
                let mut cache = states.cached_state.get::<ToplevelIconCachedState>();
                let current = cache.current();
                assert_eq!(current.icon_name(), Some("amber"));
                assert_eq!(current.buffers().iter().map(|(_, scale)| *scale).collect::<Vec<_>>(), scales);
            });
        };
        check(&rig, &[2, 1, 3]);
        second.destroy();
        window.sync(&mut rig);
        check(&rig, &[3]);
        icon.destroy();
        third.destroy();
        window.sync(&mut rig);
        check(&rig, &[]);
    });
}

fn check_immutable(change_name: bool) {
    let mut rig = Rig::start();
    let mut window = Window::framed(&mut rig, 0);
    let manager = window.client.icons.as_ref().unwrap();
    let icon = manager.create_icon(&window.queue.handle(), ());
    icon.set_name("amber".into());
    manager.set_icon(&window._toplevel, Some(&icon));
    if change_name {
        icon.set_name("blue".into());
    } else {
        icon.add_buffer(&square(&window, 32), 1);
    }
    let before = window.client.synced;
    let _callback = window.connection.display().sync(&window.queue.handle(), ());
    window.queue.flush().unwrap();
    loop {
        rig.step();
        if let Some(guard) = window.queue.prepare_read()
            && super::ready(guard.connection_fd().as_raw_fd(), 0)
            && guard.read().is_err()
        {
            break;
        }
        window.queue.dispatch_pending(&mut window.client).unwrap();
        assert_eq!(window.client.synced, before, "the compositor accepted a change to an assigned icon");
    }
    let error = window.connection.protocol_error().expect("the client got a protocol error");
    assert_eq!(error.object_interface, "xdg_toplevel_icon_v1");
    assert_eq!(error.code, Error::Immutable as u32);
}

#[test]
fn renaming_an_assigned_icon_reports_immutable() {
    isolated("input_handler::touch_input_tests::icon_tests::renaming_an_assigned_icon_reports_immutable", || check_immutable(true));
}

#[test]
fn adding_to_an_assigned_icon_reports_immutable() {
    isolated("input_handler::touch_input_tests::icon_tests::adding_to_an_assigned_icon_reports_immutable", || check_immutable(false));
}
