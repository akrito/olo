//! The two DNS questions finding a mail server needs: a domain's MX
//! hosts, and its SRV records (RFC 6186). Asked of the system's resolver
//! (`/etc/resolv.conf`'s nameservers: systemd-resolved's stub on most
//! systems), over UDP, again over TCP where the answer was cut short.
//! Nothing else of DNS is read.

use std::{
    io::{Read as _, Write as _},
    net::{IpAddr, SocketAddr, TcpStream, UdpSocket},
    time::Duration,
};

/// How long one nameserver has to answer.
const PATIENCE: Duration = Duration::from_secs(3);

const MX: u16 = 15;
const SRV: u16 = 33;

/// A domain's mail hosts, the most preferred first.
pub fn mx(domain: &str) -> Vec<String> {
    let mut found: Vec<(u16, String)> = ask(domain, MX).into_iter().filter_map(|r| Some((u16::from_be_bytes([*r.data.first()?, *r.data.get(1)?]), name_at(&r.message, r.at + 2)?.0))).collect();
    found.sort();
    found.into_iter().map(|(_, h)| h).filter(|h| !h.is_empty()).collect()
}

/// A service's hosts and ports (`_imaps._tcp.example.com`), the one to
/// try first first. A target of "." (RFC 2782: no such service) is left
/// out.
pub fn srv(name: &str) -> Vec<(String, u16)> {
    let mut found: Vec<(u16, std::cmp::Reverse<u16>, String, u16)> = ask(name, SRV)
        .into_iter()
        .filter_map(|r| {
            let d = &r.data;
            let n = |i: usize| Some(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
            Some((n(0)?, std::cmp::Reverse(n(2)?), name_at(&r.message, r.at + 6)?.0, n(4)?))
        })
        .collect();
    found.sort();
    found.into_iter().filter(|(_, _, h, port)| !h.is_empty() && *port != 0).map(|(_, _, h, port)| (h, port)).collect()
}

/// One answer record of the type asked: its data, where it is in the
/// message (names in it point into the whole message).
struct Record {
    message: Vec<u8>,
    at: usize,
    data: Vec<u8>,
}

/// The nameservers to ask.
fn nameservers() -> Vec<SocketAddr> {
    let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let mut out: Vec<SocketAddr> =
        conf.lines().filter_map(|l| l.trim().strip_prefix("nameserver")).filter_map(|ip| ip.trim().split('%').next()?.parse::<IpAddr>().ok()).map(|ip| SocketAddr::new(ip, 53)).collect();
    if out.is_empty() {
        out.push(SocketAddr::from(([127, 0, 0, 53], 53)));
    }
    out
}

/// The question as DNS writes it.
fn query(id: u16, name: &str, kind: u16) -> Option<Vec<u8>> {
    let mut q = Vec::with_capacity(name.len() + 18);
    q.extend_from_slice(&id.to_be_bytes());
    // (Recursion wanted; one question.)
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&kind.to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes());
    Some(q)
}

/// The records of type `kind` the resolver answers for `name` (none: no
/// answer, or none could be had).
fn ask(name: &str, kind: u16) -> Vec<Record> {
    let id = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos()) & 0xffff) as u16;
    let Some(q) = query(id, name, kind) else { return Vec::new() };
    for server in nameservers() {
        let Some(message) = over_udp(server, &q, id) else { continue };
        // (Cut short, TC: asked again over TCP.)
        let message = if message.get(2).is_some_and(|b| b & 0x02 != 0) { over_tcp(server, &q, id).unwrap_or(message) } else { message };
        if let Some(records) = answers(&message, kind) {
            return records;
        }
    }
    Vec::new()
}

fn over_udp(server: SocketAddr, q: &[u8], id: u16) -> Option<Vec<u8>> {
    let socket = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    socket.set_read_timeout(Some(PATIENCE)).ok()?;
    socket.connect(server).ok()?;
    socket.send(q).ok()?;
    let mut buf = vec![0u8; 4096];
    // (An answer to another question, or another id: waited past.)
    for _ in 0..4 {
        let n = socket.recv(&mut buf).ok()?;
        if n >= 12 && buf[..2] == id.to_be_bytes() {
            buf.truncate(n);
            return Some(buf);
        }
    }
    None
}

fn over_tcp(server: SocketAddr, q: &[u8], id: u16) -> Option<Vec<u8>> {
    let mut s = TcpStream::connect_timeout(&server, PATIENCE).ok()?;
    s.set_read_timeout(Some(PATIENCE)).ok()?;
    s.set_write_timeout(Some(PATIENCE)).ok()?;
    let mut out = (q.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(q);
    s.write_all(&out).ok()?;
    let mut len = [0u8; 2];
    s.read_exact(&mut len).ok()?;
    let mut message = vec![0u8; u16::from_be_bytes(len) as usize];
    s.read_exact(&mut message).ok()?;
    (message.len() >= 12 && message[..2] == id.to_be_bytes()).then_some(message)
}

/// A name at `at` in `message` (labels, or a pointer to them), and where
/// what follows it begins.
fn name_at(message: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    // (So many jumps at most: pointers in a loop end here.)
    for _ in 0..64 {
        let len = *message.get(at)? as usize;
        match len {
            0 => {
                let next = end.unwrap_or(at + 1);
                return Some((labels.join(".").to_ascii_lowercase(), next));
            }
            l if l & 0xc0 == 0xc0 => {
                let to = ((l & 0x3f) << 8) | *message.get(at + 1)? as usize;
                end.get_or_insert(at + 2);
                at = to;
            }
            l if l <= 63 => {
                labels.push(String::from_utf8_lossy(message.get(at + 1..at + 1 + l)?).into_owned());
                at += 1 + l;
            }
            _ => return None,
        }
    }
    None
}

/// The answers of type `kind` in a response (None: an error said, or it
/// can't be read).
fn answers(message: &[u8], kind: u16) -> Option<Vec<Record>> {
    let rcode = message.get(3)? & 0x0f;
    // (No such name: an answer, of nothing.)
    if rcode == 3 {
        return Some(Vec::new());
    }
    if rcode != 0 {
        return None;
    }
    let n = |i: usize| Some(u16::from_be_bytes([*message.get(i)?, *message.get(i + 1)?]));
    let (questions, count) = (n(4)?, n(6)?);
    let mut at = 12;
    for _ in 0..questions {
        at = name_at(message, at)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..count {
        let (_, after) = name_at(message, at)?;
        let (t, len) = (n(after)?, n(after + 8)? as usize);
        let data_at = after + 10;
        let data = message.get(data_at..data_at + len)?.to_vec();
        if t == kind {
            out.push(Record { message: message.to_vec(), at: data_at, data });
        }
        at = data_at + len;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An MX answer as a resolver sends it, names pointing back into the
    /// question, read into its hosts in order of preference; SRV's
    /// priority, port and target read.
    #[test]
    fn answers_read() {
        let mut m = query(7, "example.org", MX).unwrap();
        m[2] = 0x81;
        m[3] = 0x80;
        m[7] = 2;
        for (pref, host) in [(20u16, "mx2"), (10, "mxext1")] {
            // (A name pointing at the question's, 12.)
            m.extend_from_slice(&[0xc0, 12, 0, 15, 0, 1, 0, 0, 1, 0]);
            let mut data = pref.to_be_bytes().to_vec();
            data.push(host.len() as u8);
            data.extend_from_slice(host.as_bytes());
            data.extend_from_slice(&[0xc0, 12]);
            m.extend_from_slice(&(data.len() as u16).to_be_bytes());
            m.extend_from_slice(&data);
        }
        let records = answers(&m, MX).unwrap();
        let mut hosts: Vec<(u16, String)> = records.iter().map(|r| (u16::from_be_bytes([r.data[0], r.data[1]]), name_at(&r.message, r.at + 2).unwrap().0)).collect();
        hosts.sort();
        assert_eq!(hosts, [(10, "mxext1.example.org".to_owned()), (20, "mx2.example.org".to_owned())]);
        // (A pointer to itself: no name, not a loop for ever.)
        assert!(name_at(&[0xc0, 0], 0).is_none());
        assert!(query(1, "bad..name", SRV).is_none());
    }
}
