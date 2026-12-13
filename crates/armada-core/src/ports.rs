//! A project keeps a forward until someone stops it. A connected app owns one
//! listener for it and can open streams only for that revision of the forward.

use super::{ArmadaEngine, access::Who};
use olo_armada_proto::{
    CallerContext, EventKind, ResponseData, ServerPush, new_id,
    ports::{Change, Forward, FromApp, Listed, Open, READY, Support, UPDATE, VERSION},
    presence::PresenceVia,
};
use std::{
    collections::HashMap,
    io::{BufReader, Write},
    net::{Ipv4Addr, Ipv6Addr, Shutdown, TcpStream},
    os::unix::net::UnixStream,
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};

type Error = (String, String);
type Reply = Result<ResponseData, Error>;
fn refuse(why: impl Into<String>) -> Error {
    ("port_forward".into(), why.into())
}

#[derive(Default)]
pub(super) struct Ports(Mutex<HashMap<u64, App>>);

struct App {
    person: String,
    ticket: String,
    support: Support,
    local: bool,
    listeners: HashMap<String, Listener>,
}

#[derive(Default)]
struct Listener {
    local: Option<u16>,
    answer: Option<mpsc::Sender<Option<u16>>>,
    streams: HashMap<String, (UnixStream, TcpStream)>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        for (app, host) in self.streams.values() {
            let _ = app.shutdown(Shutdown::Both);
            let _ = host.shutdown(Shutdown::Both);
        }
    }
}

impl App {
    fn snapshot(&self, forwards: &[Forward]) -> ServerPush {
        ServerPush::Ports { ticket: self.ticket.clone(), forwards: forwards.iter().filter(|f| f.person == self.person).cloned().collect() }
    }
}

fn guarded(port: u16, apps: &HashMap<u64, App>) -> bool {
    port < 1024
        || matches!(port, 17891 | 17892)
        || ["OLO_POOL_PORT", "OLO_POOL_PROXY_PORT"].iter().any(|var| std::env::var(var).ok().and_then(|s| s.parse().ok()) == Some(port))
        || apps.values().any(|a| a.support.ssh == Some(port) || a.support.bridge == Some(port) || (a.local && a.listeners.values().any(|l| l.local == Some(port))))
}

impl ArmadaEngine {
    pub(super) fn ports_join(&self, conn: u64, person: String, support: Support, via: PresenceVia) {
        let mut apps = self.ports.0.lock().unwrap();
        let app = App { person, support, ticket: new_id(), local: via == PresenceVia::Local, listeners: HashMap::new() };
        if app.support.version == VERSION {
            let Ok(rows) = self.db.forwards() else {
                self.people.evict(&[conn]);
                return;
            };
            self.people.send_to(conn, app.snapshot(&rows));
        }
        apps.insert(conn, app);
    }

    // The ticket belongs to a connected app. It expires with presence.
    pub(super) fn login_person(&self, open: &olo_armada_proto::account_login::Open) -> bool {
        use olo_armada_proto::AuthLevel;
        self.ports.0.lock().unwrap().iter().any(|(&conn, app)| {
            app.ticket == open.ticket && app.person == open.user.handle
                && self.people.user_of(conn).as_ref() == Some(&app.person)
                && match &open.user.auth_level {
                    // SAFETY: getuid has no preconditions.
                    AuthLevel::LocalPeer { uid } => app.local && *uid == unsafe { libc::getuid() },
                    AuthLevel::VerifiedKey { fingerprint } => !app.local && !fingerprint.is_empty(),
                    AuthLevel::ClaimedHandle { .. } => false,
                }
        })
    }

    pub(super) fn ports_left(&self, conn: u64) {
        self.ports.0.lock().unwrap().remove(&conn);
    }

    pub(super) fn port_command(&self, caller: &CallerContext, tree: String, change: Change) -> Reply {
        // access::authorize also checks the lead and its project. The app has
        // separate verbs so it cannot choose another recipient.
        let Who::Agent(agent) = self.who(caller)? else { return Err(refuse("Only the project’s lead can run oa port.")) };
        self.change_port(tree, self.actor_of(caller, Some(&agent)), change)
    }

    pub(super) fn app_port(&self, caller: &CallerContext, ticket: String, change: FromApp) -> Reply {
        let user = caller.user.as_ref().ok_or_else(|| refuse("Connect to the host first."))?;
        let mut apps = self.ports.0.lock().unwrap();
        let (&conn, app) = apps.iter_mut().find(|(_, a)| a.ticket == ticket && a.person == user.handle && a.support.version == VERSION).ok_or_else(|| refuse("The app has disconnected."))?;
        if self.people.user_of(conn).as_ref() != Some(&app.person) {
            return Err(refuse("The app has disconnected."));
        }
        let person = app.person.clone();
        let (tree, change) = match change {
            FromApp::Add { tree_id, port } => (tree_id, Change::Forward { port, to: person.clone() }),
            FromApp::Stop { tree_id, id } => (tree_id, Change::Remove { id }),
            FromApp::Bound { id, revision, local } => {
                if self.db.forward_port(&id, &person, revision).map_err(|e| e.refusal())?.is_some() {
                    let listener = app.listeners.entry(id).or_default();
                    listener.local = local;
                    if let Some(reply) = listener.answer.take() {
                        let _ = reply.send(local);
                    }
                }
                return Ok(ResponseData::Ok);
            }
        };
        drop(apps);
        self.change_port(tree, self.actor_of(caller, None), change)
    }

    fn change_port(&self, tree: String, by: super::activity::Actor, change: Change) -> Reply {
        let Some(actor) = by.handle.as_ref().or(by.person.as_ref()) else { return Err(refuse("Connect to the host first.")) };
        // Serialize the snapshot with both admission to a stream and presence
        // changes. Never wait for an app while holding this or the database.
        let mut apps = self.ports.0.lock().unwrap();
        let mut rows = self.db.forwards().map_err(|e| e.refusal())?;
        let find =
            |id: &str| rows.iter().find(|f| f.id == id && f.tree_id == tree && by.person.as_ref().is_none_or(|p| p == &f.person)).cloned().ok_or_else(|| refuse("No such forward in this project."));
        let (f, verb, remove) = match change {
            Change::List => {
                let list = rows
                    .into_iter()
                    .filter(|f| f.tree_id == tree)
                    .map(|forward| {
                        let local_ports = apps.values().filter_map(|a| a.listeners.get(&forward.id)?.local).collect();
                        Listed { forward, local_ports }
                    })
                    .collect();
                return Ok(ResponseData::Ports(list));
            }
            Change::Forward { port, to } => {
                let creator = if by.person.is_some() { format!("@{actor}") } else { actor.clone() };
                (Forward { id: new_id(), tree_id: tree.clone(), person: to, creator, port, revision: 1 }, "forwarded", false)
            }
            Change::Edit { id, port } => {
                let mut f = find(&id)?;
                f.revision += 1;
                f.port = port;
                (f, "changed the forward to", false)
            }
            Change::Remove { id } => (find(&id)?, "stopped forwarding", true),
        };
        if !remove {
            if guarded(f.port, &apps) {
                return Err(refuse("Choose a port from 1024 to 65535 that SSH, Armada and the Token Pool do not use."));
            }
            if rows.iter().any(|r| r.tree_id == tree && r.port == f.port && r.person == f.person && r.id != f.id) {
                return Err(refuse("This project already forwards that port to that person."));
            }
            if !apps.values().any(|a| a.person == f.person) {
                return Err(refuse(format!("{} isn’t connected. Ask them to connect Armada first.", f.person)));
            }
            if !apps.values().any(|a| a.person == f.person && a.support.version == VERSION) {
                return Err(refuse(UPDATE));
            }
        }
        self.db.save_forward(&f, remove).map_err(|e| e.refusal())?;
        rows.retain(|old| old.id != f.id);
        if !remove {
            rows.push(f.clone());
        }
        let (send, replies) = mpsc::channel();
        let mut expected = 0;
        for (&conn, app) in apps.iter_mut().filter(|(_, a)| a.person == f.person && a.support.version == VERSION) {
            app.listeners.remove(&f.id);
            if !remove {
                expected += 1;
                app.listeners.entry(f.id.clone()).or_default().answer = Some(send.clone());
            }
            self.people.send_to(conn, app.snapshot(&rows));
        }
        drop(send);
        let line = format!("{verb} port {} for {}.", f.port, f.person);
        let what = serde_json::json!({"port_change":new_id(), "for":f.person, "port":f.port, "id":f.id, "action":verb});
        if by.person.is_some() {
            self.person_acted_on_project(&tree, &by, &line, what);
        } else {
            self.emit(&tree, by.agent_id.as_deref(), by.handle.as_deref(), EventKind::DaemonNotice, format!("{actor} {line}"), what, None).map_err(|e| e.refusal())?;
        }
        drop(apps);
        if remove {
            return Ok(ResponseData::Ok);
        }
        let mut local_ports = vec![];
        let until = Instant::now() + Duration::from_secs(10);
        for _ in 0..expected {
            match replies.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Some(local)) => local_ports.push(local),
                Ok(None) => (),
                Err(_) => break,
            }
        }
        if local_ports.len() != expected {
            return Err(refuse(format!("Forward {} was saved. {} of {expected} apps opened a local port ({local_ports:?}). Check Ports in Armada.", f.id, local_ports.len())));
        }
        Ok(ResponseData::Ports(vec![Listed { forward: f, local_ports }]))
    }

    fn target(&self, apps: &HashMap<u64, App>, ask: &Open) -> Option<(u64, u16)> {
        let (&conn, app) = apps.iter().find(|(_, a)| a.ticket == ask.ticket && a.person == ask.user.handle && a.support.version == VERSION)?;
        if self.people.user_of(conn)? != app.person {
            return None;
        }
        app.listeners.get(&ask.id)?.local?;
        let port = self.db.forward_port(&ask.id, &app.person, ask.revision).ok()??;
        (!guarded(port, apps)).then_some((conn, port))
    }

    pub(crate) fn serve_port(&self, header: &str, mut input: BufReader<UnixStream>, mut out: UnixStream) {
        let Ok(ask) = serde_json::from_str::<Open>(header) else { return };
        if ask.version != VERSION {
            let _ = writeln!(out, "ERR {UPDATE}");
            return;
        }
        let Some((conn, port)) = self.target(&self.ports.0.lock().unwrap(), &ask) else { return };
        // Some development servers bind localhost only on IPv6.
        let connect = |addr| TcpStream::connect_timeout(&addr, Duration::from_secs(10));
        let mut host = match connect((Ipv4Addr::LOCALHOST, port).into()) {
            Ok(host) => host,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                let Ok(host) = connect((Ipv6Addr::LOCALHOST, port).into()) else { return };
                host
            }
            Err(_) => return,
        };
        let Ok(mut send) = host.try_clone() else { return };
        let id = new_id();
        {
            // A Stop or edit may have arrived during connect.
            let mut apps = self.ports.0.lock().unwrap();
            if self.target(&apps, &ask) != Some((conn, port)) {
                return;
            }
            let (Ok(a), Ok(b)) = (out.try_clone(), host.try_clone()) else { return };
            apps.get_mut(&conn).unwrap().listeners.entry(ask.id.clone()).or_default().streams.insert(id.clone(), (a, b));
        }
        if out.write_all(READY).is_ok() {
            std::thread::scope(|s| {
                s.spawn(move || {
                    let _ = std::io::copy(&mut input, &mut send);
                    let _ = send.shutdown(Shutdown::Write);
                });
                let _ = std::io::copy(&mut host, &mut out);
                let _ = out.shutdown(Shutdown::Write);
            });
        }
        if let Some(l) = self.ports.0.lock().unwrap().get_mut(&conn).and_then(|a| a.listeners.get_mut(&ask.id)) {
            l.streams.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{agent_caller, ask, person, test_engine, with_fake_claude};
    use super::*;
    use olo_armada_proto::{Principal, Request, presence::Presenting};
    use std::{
        io::{BufRead, Read},
        net::TcpListener,
        sync::Arc,
    };

    const HANG_GUARD: Duration = Duration::from_secs(75);

    fn connect(engine: &Arc<ArmadaEngine>, header: String) -> UnixStream {
        let (mut app, daemon) = UnixStream::pair().unwrap();
        app.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let eng = engine.clone();
        std::thread::spawn(move || crate::endpoints::serve_rpc(&eng, daemon, Principal::Operator, true));
        writeln!(app, "{header}").unwrap();
        app
    }

    fn snapshot(app: &mut BufReader<UnixStream>) -> (String, Vec<Forward>) {
        loop {
            let mut line = String::new();
            assert_ne!(app.read_line(&mut line).unwrap(), 0);
            if let ServerPush::Ports { ticket, forwards } = serde_json::from_str(&line).unwrap() {
                return (ticket, forwards);
            }
        }
    }

    #[test]
    fn port_forward_follows_the_person_and_closes_old_streams() {
        let (eng, dir) = test_engine();
        with_fake_claude(&eng, &dir, "exec cat", Default::default(), vec![]);
        let lead = agent_caller(&eng, "site", "lead");
        let sam = CallerContext { wire: Some(olo_armada_proto::WIRE_LEVEL), ..person("sam") };
        let cmd = |change| Request::Port { tree_id: "site".into(), change };
        let create = |port| cmd(Change::Forward { port, to: "sam".into() });
        let host = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        // A server on localhost can listen on ::1 alone. Reserve the same
        // port on IPv4 without listening so the first attempt is refused
        // and cannot reach a different server on this computer.
        let (other, _reserved) = loop {
            let server = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
            let port = server.local_addr().unwrap().port();
            let reservation = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            match reservation.bind(&std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port)).into()) {
                Ok(()) => break (server, reservation),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => panic!("cannot reserve IPv4 port {port}: {e}"),
            }
        };
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let first = host.local_addr().unwrap().port();
        let second = other.local_addr().unwrap().port();
        assert!(!ask(&eng, &lead, create(first)).ok, "offline");
        let join = |version| {
            let p = Presenting { user: sam.user.clone(), ports: Support { version, ssh: Some(2222), bridge: Some(3000) }, ..Default::default() };
            BufReader::new(connect(&eng, format!("PRESENT {}", serde_json::to_string(&p).unwrap())))
        };
        let mut older = join(0);
        let mut line = String::new();
        older.read_line(&mut line).unwrap();
        assert!(ask(&eng, &lead, create(first)).error.unwrap().contains("Update"));
        drop(older);
        let mut app = join(VERSION);
        let (ticket, rows) = snapshot(&mut app);
        assert!(rows.is_empty());
        let not_lead = agent_caller(&eng, "site", "b-1");
        assert!(!ask(&eng, &not_lead, cmd(Change::List)).ok);
        assert!(!ask(&eng, &not_lead, create(first)).ok);
        assert!(!ask(&eng, &sam, create(first)).ok);
        for n in [0, 22, 1023, 2222, 3000, 17891, 17892] {
            assert!(!ask(&eng, &lead, create(n)).ok, "guarded port {n}");
        }
        let change = |app: &mut BufReader<UnixStream>, caller: &CallerContext, request, local: Option<u16>| {
            std::thread::scope(|scope| {
                let answer = scope.spawn(|| ask(&eng, caller, request));
                let (ticket, mut rows) = snapshot(app);
                assert_eq!(rows.len(), 1);
                let f = rows.pop().unwrap();
                let bound = FromApp::Bound { id: f.id.clone(), revision: f.revision, local };
                assert!(ask(&eng, &sam, Request::AppPort { ticket, change: bound }).ok);
                let result = answer.join().unwrap();
                assert_eq!(result.ok, local.is_some(), "{result:?}");
                f
            })
        };
        let f = change(&mut app, &lead, create(first), Some(local.local_addr().unwrap().port()));
        let open = |ticket: &str, f: &Forward, version| {
            let header = Open { version, user: sam.user.clone().unwrap(), ticket: ticket.into(), id: f.id.clone(), revision: f.revision };
            connect(&eng, format!("PORT {}", serde_json::to_string(&header).unwrap()))
        };
        let mut why = String::new();
        let registered = local.local_addr().unwrap().port();
        assert!(!ask(&eng, &lead, create(registered)).ok);
        let Some(ResponseData::Ports(list)) = ask(&eng, &lead, cmd(Change::List)).data else { panic!("no list") };
        assert_eq!(list[0].local_ports, [registered]);
        open(&ticket, &f, 0).read_to_string(&mut why).unwrap();
        assert!(why.contains("Update"));
        let exchange = |ticket: &str, f: &Forward, server: &TcpListener| {
            let mut stream = open(ticket, f, VERSION);
            let mut ready = [0; READY.len()];
            stream.read_exact(&mut ready).unwrap_or_else(|e| panic!("cannot forward to {}: {e}", server.local_addr().unwrap()));
            assert_eq!(ready, READY);
            let (mut peer, _) = server.accept().unwrap();
            peer.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let bytes = b"Cookie: x\r\n\0\xff\x01";
            stream.write_all(bytes).unwrap();
            let mut got = [0; 14];
            peer.read_exact(&mut got).unwrap();
            assert_eq!(&got, bytes);
            peer.write_all(&got).unwrap();
            stream.read_exact(&mut got).unwrap();
            assert_eq!(&got, bytes);
            (stream, peer)
        };
        assert_eq!(open("an unrelated app", &f, VERSION).read(&mut [0]).unwrap(), 0);
        let (mut stream, mut peer) = exchange(&ticket, &f, &host);
        let edited = change(&mut app, &lead, cmd(Change::Edit { id: f.id.clone(), port: second }), None);
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert_eq!(open(&ticket, &f, VERSION).read(&mut [0]).unwrap(), 0);
        drop(app);
        let mut app = join(VERSION);
        let (new_ticket, rows) = snapshot(&mut app);
        assert_eq!(rows, std::slice::from_ref(&edited));
        let bound = FromApp::Bound { id: edited.id.clone(), revision: edited.revision, local: Some(registered) };
        assert!(ask(&eng, &sam, Request::AppPort { ticket: new_ticket.clone(), change: bound }).ok);
        let (mut stream, mut peer) = exchange(&new_ticket, &edited, &other);
        assert!(ask(&eng, &lead, cmd(Change::Remove { id: f.id })).ok);
        assert!(snapshot(&mut app).1.is_empty());
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        let app_cmd = |change| Request::AppPort { ticket: new_ticket.clone(), change };
        let add = || app_cmd(FromApp::Add { tree_id: "site".into(), port: first });
        assert!(!ask(&eng, &person("ana"), add()).ok);
        let own = change(&mut app, &sam, add(), Some(local.local_addr().unwrap().port()));
        assert_eq!(own.creator, "@sam");
        assert!(ask(&eng, &sam, app_cmd(FromApp::Stop { tree_id: "site".into(), id: own.id })).ok);
        assert!(snapshot(&mut app).1.is_empty());
        let activity = Request::ActivityList { tree_id: "site".into(), kinds: vec![], archived: false, before_seq: None, limit: 0, news_after: None, sort: None, skip: 0 };
        let Some(ResponseData::Activity(page)) = ask(&eng, &sam, activity).data else { panic!("no Activity") };
        let rows: Vec<_> = page.items.iter().filter(|i| i.line.ends_with(" for sam.")).collect();
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|i| i.wording.is_some()), "the app needs each action in the reader’s language");
        for (i, port) in rows.iter().zip([first, first, second, second, first]) {
            assert!(i.line.contains(&format!("port {port} for sam.")), "{}", i.line);
        }
        assert!(rows[..2].iter().all(|i| i.person.as_deref() == Some("sam")), "Activity must name the person who used Ports");
        assert!(rows[2..].iter().all(|i| i.by.as_deref() == Some("lead")), "Activity must name the lead who used oa port");
    }
}
