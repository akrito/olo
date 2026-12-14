//! A touchpad's own swipes (libinput's events, as the input thread hands
//! them over) on an app_server in this process: what an agent's
//! synthetic swipes can't show headless. libinput calling a swipe off as
//! its fingers lift one by one, the screen locking with the fingers down,
//! an agent's connection going mid-swipe, and another monitor put on the
//! connector of the display sliding.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    time::Instant,
};

use olo_protocol::{Reply, Request, SyntheticEvent as S};
use smithay::{
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    utils::Transform,
};

use crate::{
    input_thread::{Begin, Dev, End, Ev, Swipe as Moved, Threaded, test_touch_device},
    swipe::WORKSPACE_TRAVEL,
    test_panels::{HANG_GUARD, HEIGHT, Rig, WIDTH, isolated},
};

/// A touchpad's swipe events, each `ms` after the one before.
struct Pad {
    device: Dev,
    time: u64,
}

impl Pad {
    fn new() -> Self {
        Self { device: test_touch_device(7, "touchpad", "touchpad"), time: 1_000_000 }
    }

    fn ev<T>(&mut self, ms: u64, data: T) -> Ev<T> {
        self.time += ms * 1000;
        Ev { time: self.time, device: self.device.clone(), data }
    }

    fn begin(&mut self, rig: &mut Rig, fingers: u32) {
        let e = self.ev(0, Begin { fingers });
        rig.state.on_gesture_swipe_begin::<Threaded>(e);
    }

    /// The fingers moved `dx` to the side in all, a report every 10 ms.
    fn across(&mut self, rig: &mut Rig, dx: f64) {
        for _ in 0..10 {
            let e = self.ev(10, Moved { dx: dx / 10.0, dy: 0.0 });
            rig.state.on_gesture_swipe_update::<Threaded>(e);
        }
    }

    /// The fingers lifted after resting (no flick), `cancelled` as
    /// libinput says it.
    fn end(&mut self, rig: &mut Rig, cancelled: bool) {
        let e = self.ev(150, End { cancelled });
        rig.state.on_gesture_swipe_end::<Threaded>(e);
    }
}

/// An agent's connection to the rig's app_server.
struct Agent(BufReader<UnixStream>);

impl Agent {
    fn connect() -> Self {
        let stream = UnixStream::connect(olo_protocol::socket_path().unwrap()).unwrap();
        stream.set_nonblocking(true).unwrap();
        Self(BufReader::new(stream))
    }

    fn ask(&mut self, rig: &mut Rig, request: &Request) {
        serde_json::to_writer(self.0.get_mut(), request).unwrap();
        self.0.get_mut().write_all(b"\n").unwrap();
        let deadline = Instant::now() + HANG_GUARD;
        let mut line = String::new();
        loop {
            rig.step();
            match self.0.read_line(&mut line) {
                Ok(0) => panic!("the IPC connection closed before its reply"),
                Ok(_) if line.ends_with('\n') => break,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < deadline, "hit the IPC reply hang guard");
        }
        let reply: Reply = serde_json::from_str(&line).unwrap();
        assert!(matches!(reply, Reply::Ok), "{request:?} answered {reply:?}");
    }

    /// Gone, as an agent killed outright: its side shut, and waited for
    /// until app_server has ended its own, which it does once it has let
    /// go of what the connection held.
    fn end(mut self, rig: &mut Rig) {
        self.0.get_mut().shutdown(Shutdown::Write).unwrap();
        let deadline = Instant::now() + HANG_GUARD;
        let mut buf = [0; 256];
        loop {
            rig.step();
            match self.0.get_mut().read(&mut buf) {
                Ok(0) => return,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return,
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < deadline, "hit the hang guard waiting for app_server to end the connection");
        }
    }
}

/// libinput calls a swipe off when its fingers lift one by one, the last
/// more than 100 ms after the first, which people do all the time: past
/// half, the workspace switches all the same, as on a lift. The screen
/// locking with the fingers down takes the swipe: the workspace it held
/// past half springs back, and the fingers lifting switch nothing behind
/// the lock. A touchpad's call-off taken back, or a lift that still
/// switched behind the lock, would fail here.
#[test]
fn a_touchpads_call_off_lands_and_the_lock_takes_a_swipe() {
    isolated("input_handler::swipe_input_tests::a_touchpads_call_off_lands_and_the_lock_takes_a_swipe", || {
        let mut rig = Rig::start();
        let mut pad = Pad::new();
        let panel = rig.panels[0].clone();
        pad.begin(&mut rig, 4);
        pad.across(&mut rig, -0.75 * WORKSPACE_TRAVEL);
        pad.end(&mut rig, true);
        assert_eq!(rig.state.showing(&panel), 1, "a swipe libinput called off as its fingers lifted was taken back");

        pad.begin(&mut rig, 4);
        pad.across(&mut rig, -0.75 * WORKSPACE_TRAVEL);
        rig.state.lock_screen();
        pad.end(&mut rig, false);
        assert_eq!(rig.state.showing(&panel), 1, "a swipe lifted behind the lock switched the workspace");
    });
}

/// An agent that owns its input and goes mid-swipe calls its swipe off:
/// the workspace it held past half goes back. When the person's touchpad
/// began a swipe after the agent's, the agent going calls off nothing of
/// the person's, which lands where the fingers take it. An owner's going
/// that landed its swipe, or called off the touchpad's, would fail here.
#[test]
fn an_agent_going_calls_off_only_its_own_swipe() {
    isolated("input_handler::swipe_input_tests::an_agent_going_calls_off_only_its_own_swipe", || {
        let mut rig = Rig::start();
        let mut pad = Pad::new();
        let panel = rig.panels[0].clone();
        let mut agent = Agent::connect();
        agent.ask(&mut rig, &Request::OwnInput);
        agent.ask(&mut rig, &Request::Synthetic { events: vec![S::SwipeBegin { fingers: 4 }, S::SwipeMove { dx: -0.75 * WORKSPACE_TRAVEL, dy: 0.0, ms: None }] });
        agent.end(&mut rig);
        assert_eq!(rig.state.showing(&panel), 0, "an agent that went mid-swipe left its workspace switched");

        let mut agent = Agent::connect();
        agent.ask(&mut rig, &Request::OwnInput);
        agent.ask(&mut rig, &Request::Synthetic { events: vec![S::SwipeBegin { fingers: 4 }] });
        pad.begin(&mut rig, 4);
        pad.across(&mut rig, -0.75 * WORKSPACE_TRAVEL);
        agent.end(&mut rig);
        pad.end(&mut rig, false);
        assert_eq!(rig.state.showing(&panel), 1, "the agent's going called off the touchpad's swipe");
    });
}

/// Another monitor put on the connector of the display sliding ends the
/// slide, though it comes back on the workspace the slide began on (the
/// old monitor's second, kept for the new one from before): the fingers
/// lifting past half switch nothing on it. A slide kept by the connector's name alone switched the new
/// monitor to its third workspace (and, from its first with the fingers
/// to the right, app_server panicked at `0 - 1`).
#[test]
fn another_monitor_on_the_connector_ends_its_slide() {
    isolated("input_handler::swipe_input_tests::another_monitor_on_the_connector_ends_its_slide", || {
        let mut rig = Rig::start();
        let mut pad = Pad::new();
        let panel = rig.panels[0].clone();
        rig.state.switch_workspace_on(&panel, 1);
        pad.begin(&mut rig, 4);
        pad.across(&mut rig, -0.75 * WORKSPACE_TRAVEL);

        rig.state.space.unmap_output(&panel);
        let properties = PhysicalProperties { size: (150, 100).into(), subpixel: Subpixel::Unknown, make: "Test".into(), model: "Another".into(), serial_number: "9".into() };
        let other = Output::new(panel.name(), properties);
        let mode = Mode { size: (WIDTH, HEIGHT).into(), refresh: 60_000 };
        other.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Integer(1)), Some((0, 0).into()));
        other.set_preferred(mode);
        rig.state.space.map_output(&other, (0, 0));
        assert_ne!(crate::desktop::display_key(&other), crate::desktop::display_key(&panel));
        rig.state.showing.insert(crate::desktop::display_key(&other), 1);
        rig.state.displays_changed();

        pad.end(&mut rig, false);
        assert_eq!(rig.state.showing(&other), 1, "the new monitor was switched by a slide begun on the old one");
    });
}
