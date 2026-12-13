//! One worker for this app's presence on the host. Dropping its mailbox closes
//! every listener and cancels both directions of each connection.

use crate::transport::ArmadaConn;
use olo_armada_proto::{
    Request,
    ports::{Forward, FromApp, READY},
};
use std::{net::Ipv4Addr, sync::Arc};
use tokio::{
    io::AsyncReadExt,
    net::TcpListener,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
};

pub type Address = (String, u64, Option<u16>);
pub struct Worker(mpsc::UnboundedSender<Vec<Forward>>);

impl Worker {
    pub fn start(conn: Arc<ArmadaConn>, ticket: String, report: impl Fn(Address) + Send + Sync + 'static) -> Result<Self, String> {
        let report = Arc::new(report);
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<Forward>>();
        std::thread::Builder::new()
            .name("armada-ports".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("port relay runtime");
                rt.block_on(async {
                    let mut opened: Vec<(Forward, JoinHandle<()>)> = vec![];
                    while let Some(rows) = rx.recv().await {
                        for i in (0..opened.len()).rev() {
                            if !rows.contains(&opened[i].0) {
                                let (_, task) = opened.swap_remove(i);
                                task.abort();
                                let _ = task.await;
                            }
                        }
                        for row in rows {
                            if opened.iter().any(|(f, _)| f == &row) {
                                continue;
                            }
                            // On This Computer a listener on the destination would feed
                            // its own connections back to the daemon.
                            let prefer = if matches!(*conn, ArmadaConn::LocalUnix { .. }) { 0 } else { row.port };
                            let listener = bind(prefer).await;
                            let local = listener.as_ref().ok().and_then(|l| l.local_addr().ok()).map(|a| a.port());
                            let id = row.id.clone();
                            let revision = row.revision;
                            let (conn, ticket, report) = (conn.clone(), ticket.clone(), report.clone());
                            // Tell the daemon which local ports to guard before accepting traffic.
                            let request = Request::AppPort { ticket: ticket.clone(), change: FromApp::Bound { id: id.clone(), revision, local } };
                            let task = tokio::spawn(async move {
                                let send = conn.clone();
                                let reported = tokio::task::spawn_blocking(move || send.call(request)).await;
                                if !matches!(reported, Ok(Ok(_))) {
                                    report((id, revision, None));
                                    return;
                                }
                                report((id.clone(), revision, local));
                                if let Ok(listener) = listener {
                                    serve(listener, conn, ticket, id, revision).await;
                                }
                            });
                            opened.push((row, task));
                        }
                    }
                });
            })
            .map_err(|e| e.to_string())?;
        Ok(Self(tx))
    }

    pub fn update(&self, rows: Vec<Forward>) {
        let _ = self.0.send(rows);
    }
}

async fn bind(prefer: u16) -> std::io::Result<TcpListener> {
    if prefer != 0
        && let Ok(l) = TcpListener::bind((Ipv4Addr::LOCALHOST, prefer)).await
    {
        return Ok(l);
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await
}

async fn serve(listener: TcpListener, conn: Arc<ArmadaConn>, ticket: String, id: String, revision: u64) {
    let mut streams = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            result = listener.accept() => result,
            _ = streams.join_next(), if !streams.is_empty() => continue,
        };
        let Ok((mut local, _)) = accepted else { break };
        let (conn, ticket, id) = (conn.clone(), ticket.clone(), id.clone());
        streams.spawn(async move {
            let Ok(Ok(host)) = tokio::task::spawn_blocking(move || conn.open_port(ticket, id, revision)).await else { return };
            if host.set_nonblocking(true).is_err() {
                return;
            }
            let Ok(mut stream) = tokio::net::UnixStream::from_std(host) else { return };
            let mut response = [0; READY.len()];
            if stream.read_exact(&mut response).await.is_ok() && response == READY {
                let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_armada_proto::{AuthLevel, ResponseData, RpcEnvelope, RpcReply, UserIdentity, ports::Open};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{Shutdown, TcpStream},
        os::unix::net::UnixListener,
        time::Duration,
    };

    #[test]
    fn port_forward_closes_a_local_connection_on_edit_and_on_disconnect() {
        const HANG_GUARD: Duration = Duration::from_secs(75);
        let dir = crate::test_dir::TestDir::new("ports");
        let sock_path = dir.join("d.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let user = UserIdentity { handle: "sam".into(), email: String::new(), display_name: "Sam".into(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
        let conn = Arc::new(ArmadaConn::LocalUnix { sock_path, user, next_id: Default::default(), wait: HANG_GUARD });
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = Worker::start(conn, "ticket".into(), move |a| tx.send(a).unwrap()).unwrap();
        let host = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let exercise = |revision| {
            let row = Forward { id: "app".into(), tree_id: "site".into(), person: "sam".into(), creator: "kim".into(), port: host.local_addr().unwrap().port(), revision };
            worker.update(vec![row]);
            let mut report = listener.accept().unwrap().0;
            let mut line = String::new();
            BufReader::new(&report).read_line(&mut line).unwrap();
            let env: RpcEnvelope = serde_json::from_str(&line).unwrap();
            writeln!(report, "{}", serde_json::to_string(&RpcReply::ok(env.id, ResponseData::Ok)).unwrap()).unwrap();
            let (_, _, local) = rx.recv_timeout(HANG_GUARD).unwrap();
            assert!(matches!(env.request,Request::AppPort { change:FromApp::Bound {local: some,..},.. } if some == local));

            let mut app = TcpStream::connect((Ipv4Addr::LOCALHOST, local.unwrap())).unwrap();
            app.set_read_timeout(Some(HANG_GUARD)).unwrap();
            let mut request = listener.accept().unwrap().0;
            request.set_read_timeout(Some(HANG_GUARD)).unwrap();
            line.clear();
            BufReader::new(&request).read_line(&mut line).unwrap();
            let ask: Open = serde_json::from_str(line.strip_prefix("PORT ").unwrap()).unwrap();
            assert_eq!(ask.revision, revision);
            request.write_all(READY).unwrap();
            let mut bytes = [0; 5];
            app.write_all(b"ping\0").unwrap();
            app.shutdown(Shutdown::Write).unwrap();
            request.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"ping\0");
            assert_eq!(request.read(&mut bytes).unwrap(), 0);
            request.write_all(b"pong\0").unwrap();
            app.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"pong\0");
            (app, request)
        };
        let (mut first, _hold) = exercise(1);
        let (mut second, _hold2) = exercise(2);
        assert_eq!(first.read(&mut [0]).unwrap(), 0);
        drop(worker);
        assert_eq!(second.read(&mut [0]).unwrap(), 0);
    }
}
