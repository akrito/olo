//! What a connection watching a window of its own is told
//! (`Request::WatchSight`), with live Wayland clients on the test panels.

use std::{
    io::{BufRead, BufReader},
    os::{fd::AsRawFd, unix::net::UnixStream},
};

use olo_protocol::{Event, Hidden, Reply, Request, Sight};
use smithay::reexports::wayland_server::Resource as _;

use super::touch_input_tests::Window;
use crate::{
    ipc::Conn,
    state::Backend as _,
    test_panels::{Rig, isolated, ready},
};

/// What the watcher was sent since it last read.
fn heard(peer: &mut BufReader<UnixStream>) -> Vec<Reply> {
    let mut out = Vec::new();
    while peer.buffer().contains(&b'\n') || ready(peer.get_ref().as_raw_fd(), 0) {
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        out.push(serde_json::from_str(&line).unwrap());
    }
    out
}

fn sights(peer: &mut BufReader<UnixStream>) -> Vec<Sight> {
    as_sights(heard(peer))
}

fn as_sights(replies: Vec<Reply>) -> Vec<Sight> {
    replies
        .into_iter()
        .map(|r| match r {
            Reply::Event { event: Event::SightChanged { sight } } => sight,
            other => panic!("a watcher was sent {other:?}"),
        })
        .collect()
}

fn hidden(why: Hidden, output: &str) -> Sight {
    Sight { seen: false, hidden: Some(why), output: Some(output.into()), local: true }
}

fn seen(output: &str) -> Sight {
    Sight { seen: true, hidden: None, output: Some(output.into()), local: true }
}

#[test]
fn a_watcher_hears_when_its_window_is_covered_hidden_or_its_display_goes() {
    isolated("input_handler::sight_tests::a_watcher_hears_when_its_window_is_covered_hidden_or_its_display_goes", || {
        let mut rig = Rig::start();
        let mut amber_client = Window::framed(&mut rig, 0);
        amber_client.resize(&mut rig, 200, 150);
        let _blue_client = Window::framed_apart(&mut rig, 1, 1);
        let by_app = |rig: &Rig, n: u32| rig.state.space.elements().find(|w| w.app_id() == format!("olo.test.touch-{n}")).cloned().unwrap();
        let (amber, blue) = (&by_app(&rig, 0), &by_app(&rig, 1));
        for w in [amber, blue] {
            w.meta().placed.set(true);
        }
        rig.state.space.map_element(amber.clone(), (100, 100), false);
        let surface = amber.wl_surface().unwrap().id().protocol_id();

        // (A window the process doesn't have.)
        let (stranger, peer) = Conn::test_pair();
        let mut peer = BufReader::new(peer);
        assert!(rig.state.handle_ipc(Request::WatchSight { surface: surface + 1000 }, &stranger).is_none());
        assert!(matches!(heard(&mut peer)[..], [Reply::Ok, Reply::Event { event: Event::SightChanged { sight: Sight { seen: false, hidden: Some(Hidden::NoWindow), local: false, .. } } }]));

        let (conn, peer) = Conn::test_pair();
        let mut peer = BufReader::new(peer);
        assert!(rig.state.handle_ipc(Request::WatchSight { surface }, &conn).is_none());
        let mut first = heard(&mut peer);
        assert!(matches!(first.remove(0), Reply::Ok));
        assert_eq!(as_sights(first), [seen("DSI-1")]);
        // (Told only of a change.)
        rig.state.tell_sight_watchers();
        assert_eq!(sights(&mut peer), []);

        rig.state.space.map_element(blue.clone(), (200, 150), true);
        rig.state.tell_sight_watchers();
        assert_eq!(sights(&mut peer), [hidden(Hidden::Covered, "DSI-1")]);
        rig.state.space.map_element(blue.clone(), (640, 0), false);
        rig.state.tell_sight_watchers();
        assert_eq!(sights(&mut peer), [seen("DSI-1")]);

        rig.state.space.map_element(amber.clone(), (500, 100), false);
        rig.state.tell_sight_watchers();
        // (Across two displays: counted on the one with more of it.)
        assert!(matches!(&sights(&mut peer)[..], [Sight { seen: false, hidden: Some(Hidden::OffScreen), .. }]));
        rig.state.space.map_element(amber.clone(), (100, 100), false);

        let panel = rig.panels[0].clone();
        rig.state.backend_data.set_output_on(&panel, false);
        rig.state.tell_sight_watchers();
        assert_eq!(sights(&mut peer), [hidden(Hidden::ScreenOff, "DSI-1")]);
        rig.state.backend_data.set_output_on(&panel, true);
        rig.state.tell_sight_watchers();
        assert_eq!(sights(&mut peer), [seen("DSI-1")]);

        // (Seen on a display that is unplugged: disconnected, wherever the
        // window goes after. The monitor is 320 × 240 points, at 2×.)
        let monitor = rig.attach("HDMI-A-1");
        let there = rig.state.space.output_geometry(&monitor).unwrap().loc;
        rig.state.space.map_element(amber.clone(), (there.x + 60, there.y + 40), false);
        rig.state.tell_sight_watchers();
        assert_eq!(sights(&mut peer), [seen("HDMI-A-1")]);
        rig.state.plug_display("HDMI-A-1", false).unwrap();
        rig.state.tell_sight_watchers();
        assert!(matches!(&sights(&mut peer)[..], [Sight { seen: false, hidden: Some(Hidden::Disconnected), .. }]));

        rig.state.minimize(amber);
        rig.state.tell_sight_watchers();
        assert!(matches!(&sights(&mut peer)[..], [Sight { seen: false, hidden: Some(Hidden::Minimized), .. }]));

        // (Nothing is kept for a connection that has gone.)
        drop(peer);
        rig.state.ipc_closed(&conn);
        assert_eq!(rig.state.ipc.sight.len(), 1);
    });
}
