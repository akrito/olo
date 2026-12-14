use super::*;
use crate::db::handoff::Decision;
use olo_armada_proto::CliKind;

const OWNER: Account<'static> = Account { program: CliKind::Codex, id: "000000000000000a", generation: 4, sign_in: 2 };
const OLD: u64 = 1 << 60;

fn verified(start: &Start) -> Run {
    Run { tree: start.tree.clone(), agent: start.agent.clone(), spawn: start.spawn, session: "fictional-session".into(), cwd: "/studio".into() }
}

#[test]
fn a_reservation_without_an_endpoint_keeps_its_number_across_adoption() {
    for smaller in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        let live = if smaller { vec![verified(&Start { tree: "studio".into(), agent: "sam-id".into(), spawn: OLD })] } else { vec![] };
        let (start, pending) = {
            let db = Db::open(&path).unwrap();
            let before = Endpoints::new(&dir.path().join("old"), dir.path());
            before.include_spawn(OLD);
            let mut launches = Launches::new(&db, OWNER, &before);
            let ticket = launches.reserve("studio", "kim-id").unwrap().unwrap();
            let paused = launches.pause(live.clone(), 10).unwrap_or_else(|(error, _)| panic!("{error}"));
            (ticket.start, paused.launches.admission.reservations())
        };
        let db = Db::open(&path).unwrap();
        let after = Endpoints::new(&dir.path().join("new"), dir.path());
        for ep in &live {
            after.include_spawn(ep.spawn);
        }
        let (mut paused, tickets) = Paused::adopt(&db, OWNER, &after, pending, &live).unwrap();
        assert!(after.next_spawn() > start.spawn, "a successor can reuse the pending number, smaller endpoint present = {smaller}");
        let ticket = &tickets[0];
        assert_eq!(paused.change.decision(&db, 11).unwrap(), Decision::Wait);
        assert!(paused.report(ticket, Outcome::NoChild(start.clone())).unwrap());
        assert!(!paused.report(ticket, Outcome::NoChild(start)).unwrap());
        assert_eq!(paused.change.decision(&db, 11).unwrap(), if smaller { Decision::Wait } else { Decision::Stop });
    }
}

#[test]
fn a_late_receipt_cannot_follow_a_reused_handle() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut launches = Launches::new(&db, OWNER, &endpoints);
    let old = launches.reserve("studio", "kim-id").unwrap().unwrap();
    let mut prior = launches.pause(vec![], 10).unwrap_or_else(|(error, _)| panic!("{error}"));
    let start = &old.start;
    let (mut current, tickets) = Paused::adopt(&db, OWNER, &endpoints, vec![start.clone()], &[]).unwrap();
    let ticket = &tickets[0];
    let answer = |ep: &Start, pty| Outcome::Started { endpoint: ep.clone(), pty, verified: verified(start) };
    assert!(prior.report(&old, answer(start, start.spawn)).is_err());
    let mut sockets = std::collections::HashMap::from([("kim", start.clone())]);
    for replacement in [Start { agent: "new-kim-id".into(), ..start.clone() }, Start { spawn: start.spawn + 1, ..start.clone() }] {
        sockets.insert("kim", replacement);
        assert!(!current.report(ticket, answer(&sockets["kim"], start.spawn)).unwrap());
    }
    assert!(!current.report(&old, answer(start, start.spawn)).unwrap());
    assert!(!current.report(ticket, answer(start, start.spawn + 1)).unwrap());
    let mut unknown = verified(start);
    unknown.session.clear();
    assert!(!current.report(ticket, Outcome::Started { endpoint: start.clone(), pty: start.spawn, verified: unknown }).unwrap());
    assert!(current.report(ticket, answer(start, start.spawn)).unwrap());
    assert!(Paused::adopt(&db, OWNER, &endpoints, vec![], &[verified(start)]).is_ok());
}

#[test]
fn a_missing_receipt_leaves_the_start_pending() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut launches = Launches::new(&db, OWNER, &endpoints);
    let ticket = launches.reserve("studio", "kim-id").unwrap().unwrap();
    let mut paused = launches.pause(vec![], 10).unwrap_or_else(|(error, _)| panic!("{error}"));
    let previous = Start { spawn: ticket.start.spawn - 1, ..ticket.start.clone() };
    assert!(!paused.report(&ticket, Outcome::NoChild(previous)).unwrap());
    assert!(!paused.report(&ticket, Outcome::Unknown).unwrap());
    assert!(Paused::adopt(&db, OWNER, &endpoints, vec![], &[]).is_err());
    let pending = paused.launches.admission.reservations();
    let (current, _) = Paused::adopt(&db, OWNER, &endpoints, pending, &[]).unwrap();
    assert_eq!(current.change.decision(&db, 11).unwrap(), Decision::Wait);
}
