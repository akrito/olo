//! An idle sound client should close quietly when its last handle goes
//! away. A server that cuts the connection should still cause an error.

use std::{
    io::{BufReader, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{OnceLock, mpsc},
    thread,
    time::Duration,
};

use pulseaudio::{
    Client,
    protocol::{self, Command, MAX_VERSION},
};

const HANG_GUARD: Duration = Duration::from_secs(75);

#[derive(Debug, PartialEq)]
enum Event {
    Idle,
    Error,
    Hung,
}

struct Events(OnceLock<mpsc::Sender<Event>>);
static EVENTS: Events = Events(OnceLock::new());

impl log::Log for Events {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() == log::Level::Error || metadata.target() == "pulseaudio::olo_idle"
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let event = if record.level() == log::Level::Error { Event::Error } else { Event::Idle };
            let _ = self.0.get().unwrap().send(event);
        }
    }

    fn flush(&self) {}
}

/// Answer the two requests that open a connection, then leave it quiet.
fn connect(socket: UnixStream, peer: &UnixStream) -> Client {
    thread::scope(|scope| {
        let client = scope.spawn(move || Client::new_unix(c"closing", socket, None::<Vec<u8>>).unwrap());
        let mut peer = BufReader::new(peer);
        let (seq, cmd) = protocol::read_command_message(&mut peer, MAX_VERSION).unwrap();
        assert!(matches!(cmd, Command::Auth(_)));
        let auth = protocol::AuthReply { version: MAX_VERSION, ..Default::default() };
        protocol::write_reply_message(peer.get_mut(), seq, &auth, MAX_VERSION).unwrap();
        let (seq, cmd) = protocol::read_command_message(&mut peer, MAX_VERSION).unwrap();
        assert!(matches!(cmd, Command::SetClientName(_)));
        protocol::write_reply_message(peer.get_mut(), seq, &protocol::SetClientNameReply { client_id: 0 }, MAX_VERSION).unwrap();
        client.join().unwrap()
    })
}

#[test]
fn an_idle_client_closes_quietly_but_a_lost_server_is_an_error() {
    let (events, next) = mpsc::channel();
    EVENTS.0.set(events.clone()).unwrap();
    log::set_logger(&EVENTS).unwrap();
    log::set_max_level(log::LevelFilter::Trace);

    let (local, mut peer) = UnixStream::pair().unwrap();
    let (remote, server) = UnixStream::pair().unwrap();
    thread::scope(|scope| {
        // One guard covers both handshakes, the idle notifications and EOF.
        // Dropping the sender disarms it even when an assertion fails.
        let (_done, finished) = mpsc::channel::<()>();
        let sockets = [peer.try_clone().unwrap(), server.try_clone().unwrap()];
        scope.spawn(move || {
            if matches!(finished.recv_timeout(HANG_GUARD), Err(mpsc::RecvTimeoutError::Timeout)) {
                for s in sockets {
                    let _ = s.shutdown(Shutdown::Both);
                }
                let _ = events.send(Event::Hung);
                panic!("sound client hang guard");
            }
        });

        let client = connect(local, &peer);
        // The initial writable event has been handled. Only dropping the
        // client can wake the reactor now.
        assert_eq!(next.recv().unwrap(), Event::Idle);
        drop(client);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        // The reactor reports any error before its socket closes.
        assert!(next.try_recv().is_err());

        let _client = connect(remote, &server);
        assert_eq!(next.recv().unwrap(), Event::Idle);
        server.shutdown(Shutdown::Both).unwrap();
        assert_eq!(next.recv().unwrap(), Event::Error);
    });
}
