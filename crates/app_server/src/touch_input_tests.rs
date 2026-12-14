use std::{
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    time::Instant,
};

use olo_protocol::{Event as OloEvent, EventKind, OutputInfo, Reply, Request};
use smithay::backend::input::TouchSlot;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface, wl_touch},
};
use wayland_protocols::xdg::decoration::zv1::client::{zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols::xdg::toplevel_icon::v1::client::{xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1, xdg_toplevel_icon_v1::XdgToplevelIconV1};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1};

use super::*;
use crate::{input_thread::{Abs, Dev, Ev, Threaded, TouchAt, TouchOf, test_touch_device}, state::ClientState};

use crate::test_panels::{HANG_GUARD, HEIGHT, Rig, WIDTH, isolated, ready};

impl Rig {
    fn add(&mut self, device: &Dev) {
        let (output, capacity) = device.touch_info();
        self.state.touch_screen_added(device.touch_id(), output, capacity);
    }

    fn at(device: &Dev, slot: Option<u32>, fx: f64, fy: f64) -> Ev<TouchAt> {
        Ev { device: device.clone(), time: 1000, data: TouchAt { slot: TouchSlot::from(slot), at: Abs { x: fx, y: fy, fx, fy } } }
    }

    fn down(&mut self, device: &Dev, slot: Option<u32>, fx: f64, fy: f64) {
        self.state.on_touch_down::<Threaded>(device.touch_id(), Self::at(device, slot, fx, fy));
        self.state.touch_frame();
    }

    fn motion(&mut self, device: &Dev, slot: Option<u32>, fx: f64, fy: f64) {
        self.state.on_touch_motion::<Threaded>(device.touch_id(), Self::at(device, slot, fx, fy));
        self.state.touch_frame();
    }

    fn up(&mut self, device: &Dev, slot: Option<u32>) {
        let event = Ev { device: device.clone(), time: 2000, data: TouchOf { slot: TouchSlot::from(slot) } };
        self.state.on_touch_up::<Threaded>(device.touch_id(), event);
        self.state.touch_frame();
    }

    pub(super) fn request_ok(&mut self, request: Request) -> BufReader<UnixStream> {
        let stream = UnixStream::connect(olo_protocol::socket_path().unwrap()).unwrap();
        stream.set_nonblocking(true).unwrap();
        let mut listener = BufReader::new(stream);
        serde_json::to_writer(listener.get_mut(), &request).unwrap();
        listener.get_mut().write_all(b"\n").unwrap();
        assert!(matches!(self.read_reply(&mut listener), Reply::Ok));
        listener
    }

    fn read_reply(&mut self, listener: &mut BufReader<UnixStream>) -> Reply {
        let deadline = Instant::now() + HANG_GUARD;
        let mut line = String::new();
        loop {
            self.step();
            match listener.read_line(&mut line) {
                Ok(0) => panic!("the IPC connection closed before its reply"),
                Ok(_) if line.ends_with('\n') => return serde_json::from_str(&line).unwrap(),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < deadline, "hit the IPC reply hang guard");
        }
    }

    fn reported_touch(&mut self, listener: &mut BufReader<UnixStream>) -> [Option<bool>; 2] {
        let Reply::Event { event: OloEvent::OutputsChanged { outputs } } = self.read_reply(listener) else {
            panic!("Preferences' display subscription did not receive the change");
        };
        fn panel(outputs: &[OutputInfo], name: &str) -> Option<bool> {
            outputs.iter().find(|output| output.name == name).expect("the panel stays attached").touch
        }
        [panel(&outputs, "DSI-1"), panel(&outputs, "DSI-2")]
    }
}

#[derive(Debug, PartialEq)]
enum Touch {
    Down(i32),
    Motion(i32),
    Up(i32),
    Cancel,
}

struct SeenOutput {
    wl: wl_output::WlOutput,
    name: String,
    geometry: Option<(i32, i32)>,
    logical: Option<(i32, i32)>,
    // The kit reads both positions at wl_output.done.
    published: Option<((i32, i32), (i32, i32))>,
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    icons: Option<XdgToplevelIconManagerV1>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    wants_touch: bool,
    frame: bool,
    manager: Option<ZxdgDecorationManagerV1>,
    decoration: Option<ZxdgToplevelDecorationV1>,
    touch: Option<wl_touch::WlTouch>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keys: Vec<u32>,
    modifiers: Vec<u32>,
    received: Vec<Touch>,
    touch_frames: usize,
    buttons: Vec<wl_pointer::ButtonState>,
    closes: usize,
    synced: usize,
    outputs: std::collections::HashMap<u32, SeenOutput>,
    xdg_outputs: Option<ZxdgOutputManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            c.outputs.remove(&name);
        } else if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_output" => {
                    let wl = registry.bind(name, version.min(4), qh, name);
                    c.outputs.insert(name, SeenOutput { wl, name: String::new(), geometry: None, logical: None, published: None });
                }
                "zxdg_output_manager_v1" => c.xdg_outputs = Some(registry.bind(name, 3, qh, ())),
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "xdg_toplevel_icon_manager_v1" => c.icons = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.shell = Some(registry.bind(name, 1, qh, ())),
                "zxdg_decoration_manager_v1" if c.frame => c.manager = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => c.seat = Some(registry.bind(name, version.min(5), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for Client {
    fn event(c: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, global: &u32, _: &Connection, _: &QueueHandle<Self>) {
        let Some(seen) = c.outputs.get_mut(global) else { return };
        match event {
            wl_output::Event::Geometry { x, y, .. } => seen.geometry = Some((x, y)),
            wl_output::Event::Name { name } => seen.name = name,
            wl_output::Event::Done => seen.published = seen.geometry.zip(seen.logical),
            _ => {}
        }
    }
}

delegate_noop!(Client: ignore ZxdgOutputManagerV1);

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for Client {
    fn event(c: &mut Self, _: &zxdg_output_v1::ZxdgOutputV1, event: zxdg_output_v1::Event, global: &u32, _: &Connection, _: &QueueHandle<Self>) {
        if let zxdg_output_v1::Event::LogicalPosition { x, y } = event
            && let Some(seen) = c.outputs.get_mut(global)
        {
            seen.logical = Some((x, y));
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Client {
    fn event(c: &mut Self, seat: &wl_seat::WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: wayland_client::WEnum::Value(caps) } = event {
            if c.frame && c.keyboard.is_none() && caps.contains(wl_seat::Capability::Keyboard) {
                c.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if c.wants_touch && c.touch.is_none() && caps.contains(wl_seat::Capability::Touch) {
                c.touch = Some(seat.get_touch(qh, ()));
            }
            if !c.wants_touch && c.pointer.is_none() && caps.contains(wl_seat::Capability::Pointer) {
                c.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(c: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Enter { keys, .. } => c.keys.extend(keys.as_chunks::<4>().0.iter().copied().map(u32::from_ne_bytes)),
            wl_keyboard::Event::Key { key, .. } => c.keys.push(key),
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => c.modifiers.push(mods_depressed),
            _ => {}
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for Client {
    fn event(c: &mut Self, _: &wl_touch::WlTouch, event: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_touch::Event::Down { id, .. } => c.received.push(Touch::Down(id)),
            wl_touch::Event::Motion { id, .. } => c.received.push(Touch::Motion(id)),
            wl_touch::Event::Up { id, .. } => c.received.push(Touch::Up(id)),
            wl_touch::Event::Cancel => c.received.push(Touch::Cancel),
            wl_touch::Event::Frame => c.touch_frames += 1,
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(c: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { state: wayland_client::WEnum::Value(state), .. } = event {
            c.buttons.push(state);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(c: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        c.synced += 1;
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(_: &mut Self, shell: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, wl_surface::WlSurface> for Client {
    fn event(c: &mut Self, xdg: &xdg_surface::XdgSurface, event: xdg_surface::Event, surface: &wl_surface::WlSurface, _: &Connection, qh: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            let file = tempfile::tempfile().unwrap();
            let size = WIDTH * HEIGHT * 4;
            file.set_len(size as u64).unwrap();
            let pool = c.shm.as_ref().unwrap().create_pool(file.as_fd(), size, qh, ());
            let buffer = pool.create_buffer(0, WIDTH, HEIGHT, WIDTH * 4, wl_shm::Format::Xrgb8888, qh, ());
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
        }
    }
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore XdgToplevelIconManagerV1);
delegate_noop!(Client: ignore XdgToplevelIconV1);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore ZxdgDecorationManagerV1);
delegate_noop!(Client: ignore ZxdgToplevelDecorationV1);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(c: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Close = event {
            c.closes += 1;
        }
    }
}

pub(crate) struct Window {
    connection: Connection,
    queue: EventQueue<Client>,
    client: Client,
    _surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
}

impl Window {
    fn on_panel(rig: &mut Rig, n: i32, wants_touch: bool) -> Self {
        Self::open(rig, n, wants_touch, false)
    }

    pub(crate) fn framed(rig: &mut Rig, n: i32) -> Self {
        Self::open(rig, n, false, true)
    }

    fn open(rig: &mut Rig, n: i32, wants_touch: bool, frame: bool) -> Self {
        let (server, peer) = UnixStream::pair().unwrap();
        rig.state.display_handle.insert_client(server, std::sync::Arc::new(ClientState::default())).unwrap();
        let connection = Connection::from_socket(peer).unwrap();
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let mut client = Client { wants_touch, frame, ..Client::default() };
        let _registry = connection.display().get_registry(&qh, ());
        Self::roundtrip(rig, &connection, &mut queue, &mut client);
        Self::roundtrip(rig, &connection, &mut queue, &mut client);
        assert!(client.touch.is_some() == wants_touch && client.pointer.is_some() != wants_touch, "the client bound its Wayland input");
        let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = client.shell.as_ref().unwrap().get_xdg_surface(&surface, &qh, surface.clone());
        let toplevel = xdg.get_toplevel(&qh, ());
        if frame {
            toplevel.set_title(if n == 0 { "Amber" } else { "Blue" }.into());
            client.decoration = Some(client.manager.as_ref().unwrap().get_toplevel_decoration(&toplevel, &qh, ()));
        }
        let app_id = format!("olo.test.touch-{n}");
        toplevel.set_app_id(app_id.clone());
        surface.commit();
        let mut window = Self { connection, queue, client, _surface: surface, _xdg: xdg, _toplevel: toplevel };
        let deadline = Instant::now() + HANG_GUARD;
        let mapped = loop {
            window.sync(rig);
            if let Some(window) = rig.state.space.elements().find(|w| w.app_id() == app_id && w.content_size().w > 0 && w.content_size().h > 0).cloned() {
                break window;
            }
            assert!(Instant::now() < deadline, "hit the hang guard waiting for the Wayland surface to map");
        };
        // The fixture has two outputs. Further windows share those panels.
        let n = n % 2;
        rig.state.space.map_element(mapped, (n * WIDTH, 0), false);
        let center = (f64::from(n * WIDTH + WIDTH / 2), f64::from(HEIGHT / 2)).into();
        let target = rig.state.surface_under(center);
        assert!(matches!(&target, Some((PointerFocusTarget::WlSurface(_), _))), "the drawn client takes input on panel {n}: {target:?}");
        assert_eq!(rig.state.takes_touch(&target), wants_touch);
        window
    }

    fn roundtrip(rig: &mut Rig, connection: &Connection, queue: &mut EventQueue<Client>, client: &mut Client) {
        let before = client.synced;
        let _callback = connection.display().sync(&queue.handle(), ());
        let deadline = Instant::now() + HANG_GUARD;
        while client.synced == before {
            queue.flush().unwrap();
            rig.step();
            if let Some(guard) = queue.prepare_read()
                && ready(guard.connection_fd().as_raw_fd(), 0)
            {
                guard.read().unwrap();
            }
            queue.dispatch_pending(client).unwrap();
            assert!(Instant::now() < deadline, "hit the Wayland round-trip hang guard");
        }
    }

    fn sync(&mut self, rig: &mut Rig) {
        Self::roundtrip(rig, &self.connection, &mut self.queue, &mut self.client);
    }

    fn take_touch(&mut self, rig: &mut Rig) -> Vec<Touch> {
        self.sync(rig);
        std::mem::take(&mut self.client.received)
    }

    pub(super) fn title(&mut self, rig: &mut Rig, title: &str) {
        self._toplevel.set_title(title.into());
        self._surface.commit();
        self.sync(rig);
    }

    pub(super) fn resize(&mut self, rig: &mut Rig, width: i32, height: i32) {
        self._xdg.set_window_geometry(0, 0, width, height);
        self._surface.commit();
        self.sync(rig);
    }

    pub(super) fn closes(&mut self, rig: &mut Rig) -> usize {
        self.sync(rig);
        self.client.closes
    }

    pub(super) fn accept_close(&mut self, rig: &mut Rig) {
        self.client.decoration.take().unwrap().destroy();
        self._toplevel.destroy();
        self._xdg.destroy();
        self.sync(rig);
    }

    pub(super) fn take_keys(&mut self, rig: &mut Rig) -> Vec<u32> {
        self.sync(rig);
        assert!(self.client.keyboard.is_some());
        std::mem::take(&mut self.client.keys)
    }

    pub(super) fn take_modifiers(&mut self, rig: &mut Rig) -> Vec<u32> {
        self.sync(rig);
        std::mem::take(&mut self.client.modifiers)
    }

    pub(super) fn take_buttons(&mut self, rig: &mut Rig) -> Vec<wl_pointer::ButtonState> {
        self.sync(rig);
        std::mem::take(&mut self.client.buttons)
    }
}

#[test]
fn clients_learn_where_a_display_moves_to() {
    isolated("input_handler::touch_input_tests::clients_learn_where_a_display_moves_to", || {
        let mut rig = Rig::start();
        let mut window = Window::framed(&mut rig, 0);
        let manager = window.client.xdg_outputs.as_ref().unwrap();
        for (&global, seen) in &window.client.outputs {
            manager.get_xdg_output(&seen.wl, &window.queue.handle(), global);
        }
        let check = |window: &mut Window, rig: &mut Rig| {
            window.sync(rig);
            for panel in &rig.panels {
                let name = panel.name();
                let at: (i32, i32) = rig.state.space.output_geometry(panel).unwrap().loc.into();
                let seen = window.client.outputs.values().find(|o| o.name == name).unwrap();
                assert_eq!(seen.published, Some((at, at)), "{name} geometry and logical position at wl_output.done");
            }
        };
        check(&mut window, &mut rig);
        rig.state.configure_output("DSI-2", olo_protocol::OutputConfig { position: Some((-WIDTH, 0)), ..Default::default() }).unwrap();
        assert_ne!(rig.state.space.output_geometry(&rig.panels[0]).unwrap().loc.x, 0);
        check(&mut window, &mut rig);
    });
}

#[test]
fn overview_wakes_the_display_showing_a_parked_window() {
    use wayland_client::Proxy;

    isolated("input_handler::touch_input_tests::overview_wakes_the_display_showing_a_parked_window", || {
        let mut rig = Rig::start();
        let mut client = Window::framed(&mut rig, 1);
        let window = rig.state.space.elements().next().unwrap().clone();
        rig.state.move_to_workspace(&window, 1);
        client.sync(&mut rig);
        let damage = |rig: &mut Rig, client: &mut Window| {
            rig.state.backend_data.woken.clear();
            client._surface.damage(0, 0, 1, 1);
            client._surface.commit();
            client.sync(rig);
            std::mem::take(&mut rig.state.backend_data.woken)
        };
        assert!(damage(&mut rig, &mut client).is_empty(), "a hidden window woke a display");
        rig.state.open_overview();
        assert_eq!(rig.state.overview_info().windows[0].output, rig.panels[1].name());
        client.sync(&mut rig);
        assert_eq!(damage(&mut rig, &mut client), [rig.panels[1].name()].into());

        // Even without damage, the next frame must reach the client.
        rig.state.backend_data.woken.clear();
        let frame = client._surface.frame(&client.queue.handle(), ());
        client._surface.commit();
        client.sync(&mut rig);
        assert_eq!(rig.state.backend_data.woken, [rig.panels[1].name()].into());
        rig.state.pre_repaint(&rig.panels[1], rig.state.clock.now());
        client.sync(&mut rig);
        assert!(!frame.is_alive(), "the parked window missed its frame");
        // A surface without a window has no display to narrow the wake to.
        let unknown = client.client.compositor.as_ref().unwrap().create_surface(&client.queue.handle(), ());
        rig.state.backend_data.woken.clear();
        unknown.commit();
        client.sync(&mut rig);
        assert_eq!(rig.state.backend_data.woken, rig.panels.iter().map(|p| p.name()).collect());

        rig.state.plug_display("DSI-2", false).unwrap();
        assert_eq!(rig.state.overview_info().windows[0].output, rig.panels[0].name());
        assert_eq!(damage(&mut rig, &mut client), [rig.panels[0].name()].into());
    });
}

#[test]
fn each_panel_owns_its_touch_switch_and_pointer_gesture() {
    isolated("input_handler::touch_input_tests::each_panel_owns_its_touch_switch_and_pointer_gesture", || {
        let mut rig = Rig::start();
        let left = test_touch_device(1, "left", "DSI-1");
        let right = test_touch_device(2, "right", "DSI-2");
        let mut watcher = rig.request_ok(Request::SubscribeTo { events: vec![EventKind::Outputs] });
        rig.add(&left);
        assert_eq!(rig.reported_touch(&mut watcher), [Some(true), None]);
        rig.add(&right);
        assert_eq!(rig.reported_touch(&mut watcher), [Some(true), Some(true)]);

        rig.down(&left, Some(0), 0.25, 0.25);
        let first = rig.state.pointer.current_location();
        assert_eq!(first.x, f64::from(WIDTH) / 4.0);
        rig.down(&right, Some(0), 0.25, 0.25);
        rig.motion(&right, Some(0), 0.55, 0.25);
        rig.up(&right, Some(0));
        rig.motion(&left, Some(0), 0.50, 0.25);
        assert_eq!(rig.state.pointer.current_location().x, f64::from(WIDTH) / 2.0);
        assert!(rig.state.pointer.is_grabbed(), "the first panel can still drag");
        rig.up(&left, Some(0));
        assert!(!rig.state.pointer.is_grabbed());

        rig.state.settings.display.config_mut("DSI-2", "DSI-2").touch = Some(false);
        let before = rig.state.pointer.current_location();
        rig.down(&right, None, 0.25, 0.25);
        rig.up(&right, None);
        assert_eq!(rig.state.pointer.current_location(), before);
        rig.down(&left, None, 0.25, 0.25);
        rig.up(&left, None);
        assert_eq!(rig.state.pointer.current_location(), first);

        rig.state.settings.display.config_mut("DSI-2", "DSI-2").touch = Some(true);
        let mut pointer = Window::on_panel(&mut rig, 1, false);
        use wl_pointer::ButtonState::{Pressed, Released};
        rig.down(&right, None, 0.25, 0.25);
        assert_eq!(rig.state.pointer.current_location().x, f64::from(WIDTH) * 1.25);
        rig.motion(&right, None, 0.50, 0.25);
        assert!(rig.state.pointer.is_grabbed());
        assert_eq!(pointer.take_buttons(&mut rig), [Pressed]);
        rig.state.touch_screen_removed(right.touch_id());
        assert_eq!(rig.reported_touch(&mut watcher), [Some(true), None]);
        assert!(!rig.state.pointer.is_grabbed(), "removing the panel releases the held drag");
        assert_eq!(pointer.take_buttons(&mut rig), [Released]);
        rig.add(&right);
        assert_eq!(rig.reported_touch(&mut watcher), [Some(true), Some(true)]);
        rig.up(&right, None);
        rig.down(&right, None, 0.25, 0.25);
        rig.state.touch_screen_removed(right.touch_id());
        assert_eq!(rig.reported_touch(&mut watcher), [Some(true), None]);
        assert!(pointer.take_buttons(&mut rig).is_empty(), "unplugging a resting finger cannot make a tap");
        rig.add(&right);
        assert_eq!(rig.reported_touch(&mut watcher), [Some(true), Some(true)]);
        rig.down(&right, None, 0.25, 0.25);
        rig.up(&right, None);
        assert_eq!(pointer.take_buttons(&mut rig), [Pressed, Released]);
        assert_eq!(rig.state.pointer.current_location().x, f64::from(WIDTH) * 1.25);

        rig.down(&right, Some(0), 0.30, 0.25);
        let on_right = rig.state.pointer.current_location();
        rig.state.space.unmap_output(&rig.panels[1]);
        rig.state.refresh_touch_outputs();
        rig.motion(&right, Some(0), 0.50, 0.25);
        rig.up(&right, Some(0));
        assert_eq!(rig.state.pointer.current_location(), on_right, "a held contact never jumps to the fallback display");
    });
}

#[test]
fn native_touch_survives_the_other_panels_pointer_and_cancels_after_a_frame() {
    isolated("input_handler::touch_input_tests::native_touch_survives_the_other_panels_pointer_and_cancels_after_a_frame", || {
        let mut rig = Rig::start();
        let left = test_touch_device(1, "left", "DSI-1");
        let right = test_touch_device(2, "right", "DSI-2");
        rig.add(&left);
        rig.add(&right);
        let mut window = Window::on_panel(&mut rig, 1, true);
        for slot in [Some(0), None] {
            rig.down(&right, slot, 0.5, 0.5);
            let [Touch::Down(id)] = window.take_touch(&mut rig)[..] else { panic!("the right panel did not report a native down") };
            rig.down(&left, slot, 0.25, 0.25);
            rig.motion(&right, slot, 0.6, 0.5);
            rig.up(&right, slot);
            assert_eq!(window.take_touch(&mut rig), [Touch::Motion(id), Touch::Up(id)]);
            rig.up(&left, slot);

            rig.down(&left, slot, 0.25, 0.25);
            rig.down(&right, slot, 0.5, 0.5);
            assert!(matches!(&window.take_touch(&mut rig)[..], [Touch::Down(_)]), "the right panel receives a native down while the left panel owns the pointer");
            rig.state.touch_screen_removed(right.touch_id());
            assert_eq!(window.take_touch(&mut rig), [Touch::Cancel], "a contact in an already delivered frame is cancelled");
            rig.up(&left, slot);
            rig.add(&right);
        }
    });
}

#[test]
fn native_contacts_on_two_panels_get_distinct_ids_even_without_slots() {
    isolated("input_handler::touch_input_tests::native_contacts_on_two_panels_get_distinct_ids_even_without_slots", || {
        let mut rig = Rig::start();
        let left = test_touch_device(1, "left", "DSI-1");
        let right = test_touch_device(2, "right", "DSI-2");
        rig.add(&left);
        rig.add(&right);
        let mut a = Window::on_panel(&mut rig, 0, true);
        let mut b = Window::on_panel(&mut rig, 1, true);
        for (first, second) in [(None, None), (Some(64), Some(0))] {
            rig.down(&left, first, 0.5, 0.5);
            rig.down(&right, second, 0.5, 0.5);
            let [Touch::Down(one)] = a.take_touch(&mut rig)[..] else { panic!("the left client has one contact") };
            let [Touch::Down(two)] = b.take_touch(&mut rig)[..] else { panic!("the right client has one contact") };
            assert_ne!(one, two);
            let frames = [a.client.touch_frames, b.client.touch_frames];
            rig.up(&left, first);
            rig.up(&right, second);
            assert_eq!(a.take_touch(&mut rig), [Touch::Up(one)]);
            assert_eq!(b.take_touch(&mut rig), [Touch::Up(two)]);
            assert_eq!([a.client.touch_frames, b.client.touch_frames], frames.map(|n| n + 1));
        }
    });
}

#[path = "lid_tests.rs"]
mod lid_tests;

#[path = "icon_tests.rs"]
mod icon_tests;
