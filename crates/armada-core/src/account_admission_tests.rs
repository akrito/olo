use super::*;
use crate::db::handoff::Decision;
use olo_armada_proto::CliKind;

const OWNER: Account<'static> = Account { program: CliKind::Codex, id: "000000000000000a", generation: 4, sign_in: 2 };
const OLD: u64 = 1 << 60;

fn freeze(paused: &mut Paused<'_>) -> Frozen {
    paused.freeze(paused.transfer().unwrap()).unwrap()
}

fn verified(start: &Start) -> Run {
    Run { tree: start.tree.clone(), agent: start.agent.clone(), spawn: start.spawn, session: "fictional-session".into(), cwd: "/studio".into() }
}

#[test]
fn a_reservation_without_an_endpoint_keeps_its_number_across_adoption() {
    for smaller in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        let live = if smaller { vec![verified(&Start { tree: "studio".into(), agent: "sam-id".into(), spawn: OLD })] } else { vec![] };
        let (start, transfer) = {
            let db = Db::open(&path).unwrap();
            let before = Endpoints::new(&dir.path().join("old"), dir.path());
            before.include_spawn(OLD);
            let mut launches = Launches::new(&db, OWNER, &before);
            let ticket = launches.reserve("studio", "kim-id").unwrap().unwrap();
            for run in &live {
                launches.live.insert(run.agent.clone(), run.clone());
            }
            let mut paused = launches.pause(10).unwrap_or_else(|(error, _)| panic!("{error}"));
            (ticket.start, freeze(&mut paused))
        };
        let db = Db::open(&path).unwrap();
        let after = Endpoints::new(&dir.path().join("new"), dir.path());
        for ep in &live {
            after.include_spawn(ep.spawn);
        }
        let (mut paused, tickets) = Paused::adopt(&db, OWNER, &after, Some(&transfer), &live).unwrap();
        assert!(after.next_spawn() > start.spawn, "a successor can reuse the pending number, smaller endpoint present = {smaller}");
        let ticket = &tickets[0];
        assert_eq!(paused.change.decision(&db, 11).unwrap(), Decision::Wait);
        assert!(paused.report(ticket, &Outcome::NoChild(start.clone())).unwrap());
        assert!(!paused.report(ticket, &Outcome::NoChild(start)).unwrap());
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
    assert!(old.claim());
    let mut prior = launches.pause(10).unwrap_or_else(|(error, _)| panic!("{error}"));
    let start = &old.start;
    let (mut current, tickets) = Paused::adopt(&db, OWNER, &endpoints, Some(&freeze(&mut prior)), &[]).unwrap();
    let ticket = &tickets[0];
    let answer = |ep: &Start, pty| Outcome::Started { endpoint: ep.clone(), pty, verified: verified(start) };
    assert!(prior.report(&old, &answer(start, start.spawn)).is_err());
    let mut sockets = std::collections::HashMap::from([("kim", start.clone())]);
    for replacement in [Start { agent: "new-kim-id".into(), ..start.clone() }, Start { spawn: start.spawn + 1, ..start.clone() }] {
        sockets.insert("kim", replacement);
        assert!(!current.report(ticket, &answer(&sockets["kim"], start.spawn)).unwrap());
    }
    assert!(!current.report(&old, &answer(start, start.spawn)).unwrap());
    assert!(!current.report(ticket, &answer(start, start.spawn + 1)).unwrap());
    let mut unknown = verified(start);
    unknown.session.clear();
    assert!(!current.report(ticket, &Outcome::Started { endpoint: start.clone(), pty: start.spawn, verified: unknown }).unwrap());
    assert!(current.report(ticket, &answer(start, start.spawn)).unwrap());
    assert!(Paused::adopt(&db, OWNER, &endpoints, Some(&freeze(&mut current)), &[verified(start)]).is_ok());
}

#[test]
fn a_missing_receipt_leaves_the_start_pending() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut launches = Launches::new(&db, OWNER, &endpoints);
    let ticket = launches.reserve("studio", "kim-id").unwrap().unwrap();
    let mut paused = launches.pause(10).unwrap_or_else(|(error, _)| panic!("{error}"));
    let previous = Start { spawn: ticket.start.spawn - 1, ..ticket.start.clone() };
    assert!(!paused.report(&ticket, &Outcome::NoChild(previous)).unwrap());
    assert!(!paused.report(&ticket, &Outcome::Unknown).unwrap());
    assert!(Paused::adopt(&db, OWNER, &endpoints, None, &[]).is_err());
    let (current, _) = Paused::adopt(&db, OWNER, &endpoints, Some(&freeze(&mut paused)), &[]).unwrap();
    assert_eq!(current.change.decision(&db, 11).unwrap(), Decision::Wait);
}

fn started(ticket: &Ticket) -> Outcome {
    Outcome::Started { endpoint: ticket.start.clone(), pty: ticket.start.spawn, verified: verified(&ticket.start) }
}

#[test]
fn a_failed_pause_closes_both_dispatches_before_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let sql = rusqlite::Connection::open(db.path()).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut launches = Launches::new(&db, OWNER, &endpoints);
    let kim = launches.reserve("studio", "kim").unwrap().unwrap();
    let sam = launches.reserve("studio", "sam").unwrap().unwrap();
    sql.execute_batch("CREATE TABLE account_handoff_v2(program TEXT)").unwrap();
    let (_, mut closed) = launches.pause(10).err().unwrap();
    assert_eq!((kim.claim(), sam.claim()), (false, false));
    sql.execute_batch("DROP TABLE account_handoff_v2").unwrap();
    assert!(closed.reserve("studio", "sue").unwrap().is_none());
    let original = serde_json::to_string(closed.intent.as_ref().unwrap()).unwrap();
    let mut paused = closed.pause(20).unwrap_or_else(|(error, _)| panic!("{error}"));
    assert_eq!(serde_json::to_string(&paused.change).unwrap(), original);
    sql.execute_batch("CREATE TRIGGER refuse BEFORE UPDATE ON account_handoff_v1 BEGIN SELECT RAISE(ABORT, 'fictional failure'); END").unwrap();
    assert!(paused.report(&kim, &Outcome::NoChild(kim.start.clone())).is_err());
    assert_eq!((kim.claim(), sam.claim()), (false, false));
    assert_eq!(paused.launches.admission.reservations().len(), 2);
    assert!(paused.transfer().is_none());
    sql.execute_batch("DROP TRIGGER refuse").unwrap();
    assert!(paused.report(&kim, &Outcome::NoChild(kim.start.clone())).unwrap());
    assert_eq!(paused.change.decision(&db, 21).unwrap(), Decision::Wait);
}

#[test]
fn the_successor_accounts_for_claims_on_both_sides_of_a_pause() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut launches = Launches::new(&db, OWNER, &endpoints);
    let kim = launches.reserve("studio", "kim").unwrap().unwrap();
    let sam = launches.reserve("studio", "sam").unwrap().unwrap();
    let sue = launches.reserve("studio", "sue").unwrap().unwrap();
    assert!(kim.claim() && sam.claim());
    assert!(!kim.claim());
    assert!(!launches.report(&kim, Outcome::Unknown));
    assert!(launches.report(&kim, started(&kim)));
    assert!(!launches.report(&kim, started(&kim)));
    let mut paused = launches.pause(10).unwrap_or_else(|(error, _)| panic!("{error}"));
    assert!(!sue.claim());
    assert!(!paused.report(&sue, &started(&sue)).unwrap());
    assert!(!paused.manual(&verified(&sue.start)));
    assert!(paused.report(&sue, &Outcome::NoChild(sue.start.clone())).unwrap());
    let live = [verified(&kim.start)];
    let mut transfer = freeze(&mut paused);
    let adopt = |snapshot: Option<&Frozen>, live: &[Run]| Paused::adopt(&db, OWNER, &endpoints, snapshot, live);
    assert!(adopt(None, &live).is_err());
    let pending = std::mem::take(&mut transfer.pending);
    assert!(adopt(Some(&transfer), &live).is_err());
    transfer.pending = pending;
    assert!(adopt(Some(&transfer), &[]).is_err());
    let changed = Account { generation: OWNER.generation + 1, ..OWNER };
    assert!(Paused::adopt(&db, changed, &endpoints, Some(&transfer), &live).is_err());
    let (mut successor, tickets) = adopt(Some(&transfer), &live).unwrap();
    assert!(!sue.claim());
    assert!(tickets.iter().all(|t| !t.claim()));
    assert!(paused.report(&sam, &started(&sam)).is_err());
    assert!(!successor.report(&sam, &started(&sam)).unwrap());
    assert_eq!(successor.change.decision(&db, 120_010).unwrap(), Decision::Offer(2));
    let current = tickets.iter().find(|t| t.start == sam.start).unwrap();
    assert!(successor.report(current, &started(current)).unwrap());
    let live = [verified(&kim.start), verified(&sam.start)];
    assert!(adopt(Some(&freeze(&mut successor)), &live).is_ok());
}

#[test]
fn adoption_cannot_claim_another_workers_identical_roster() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut launches = Launches::new(&db, OWNER, &endpoints);
    let ticket = launches.reserve("studio", "kim").unwrap().unwrap();
    let mut paused = launches.pause(10).unwrap_or_else(|(error, _)| panic!("{error}"));
    let transfer = freeze(&mut paused);
    let adopt = |snapshot| Paused::adopt(&db, OWNER, &endpoints, Some(snapshot), &[]);
    let (mut current, _) = adopt(&transfer).unwrap();
    assert!(adopt(&transfer).is_err(), "the roster matches but the worker has changed");
    let sql = rusqlite::Connection::open(db.path()).unwrap();
    sql.execute_batch("UPDATE account_handoff_v1 SET record=json_set(record,'$.generation',5)").unwrap();
    let replacement = Account { generation: 5, ..OWNER };
    assert!(Paused::adopt(&db, replacement, &endpoints, Some(&freeze(&mut current)), &[]).is_err());
    assert!(!ticket.claim());
}

fn reject_updates(db: &Db) -> rusqlite::Connection {
    let sql = rusqlite::Connection::open(db.path()).unwrap();
    sql.execute_batch("CREATE TRIGGER refuse BEFORE UPDATE ON account_handoff_v1 BEGIN SELECT RAISE(ABORT, 'fictional failure'); END").unwrap();
    sql
}

#[test]
fn a_draft_cannot_overtake_a_refused_settlement() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut starts = Launches::new(&db, OWNER, &endpoints);
    let sam = starts.reserve("studio", "sam").unwrap().unwrap();
    assert!(sam.claim());
    let mut old = starts.pause(10).unwrap_or_else(|(e, _)| panic!("{e}"));
    let draft = old.transfer().unwrap();
    let sql = reject_updates(&db);
    assert!(old.report(&sam, &started(&sam)).is_err());
    sql.execute_batch("DROP TRIGGER refuse").unwrap();
    assert!(old.freeze(draft.clone()).is_none());
    old.retry().unwrap();
    assert!(old.freeze(draft).is_none());
    let frozen = freeze(&mut old);
    let live = [verified(&sam.start)];
    assert!(Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &live).is_ok());
}

#[test]
fn freeze_returns_late_evidence_and_abort_checks_the_original_worker() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut starts = Launches::new(&db, OWNER, &endpoints);
    let sam = starts.reserve("studio", "sam").unwrap().unwrap();
    assert!(sam.claim());
    let mut old = starts.pause(10).unwrap_or_else(|(e, _)| panic!("{e}"));
    let frozen = freeze(&mut old);
    let answer = started(&sam);
    assert!(old.report(&sam, &answer).is_err());
    let wrong = Account { generation: 9, ..OWNER };
    assert!(Paused::adopt(&db, wrong, &endpoints, Some(&frozen), &[]).is_err());
    old.abort(frozen).unwrap();
    let frozen = freeze(&mut old);
    let (mut current, tickets) = Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[]).unwrap();
    assert!(old.abort(frozen).is_err());
    assert!(!current.report(&tickets[0], &Outcome::Unknown).unwrap());
    assert_eq!(current.change.decision(&db, 11).unwrap(), Decision::Wait);
    assert!(current.report(&tickets[0], &answer).unwrap());
    assert!(!current.report(&tickets[0], &answer).unwrap());
    let frozen = freeze(&mut current);
    let sql = rusqlite::Connection::open(db.path()).unwrap();
    sql.execute_batch("UPDATE account_handoff_v1 SET record=json_set(record,'$.worker','replacement')").unwrap();
    assert!(Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[verified(&sam.start)]).is_err());
    assert!(current.abort(frozen).is_err());
    assert!(current.transfer().is_none());
}

#[test]
fn a_success_during_a_failed_pause_follows_the_original_write_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut starts = Launches::new(&db, OWNER, &endpoints);
    let sam = starts.reserve("studio", "sam").unwrap().unwrap();
    assert!(sam.claim());
    let sql = rusqlite::Connection::open(db.path()).unwrap();
    sql.execute_batch("CREATE TABLE account_handoff_v2(program TEXT)").unwrap();
    let (_, mut closed) = starts.pause(10).err().unwrap();
    assert!(closed.report(&sam, started(&sam)));
    assert!(!closed.report(&sam, started(&sam)));
    assert!(!closed.report(&sam, Outcome::NoChild(sam.start.clone())));
    let original = serde_json::to_string(closed.intent.as_ref().unwrap()).unwrap();
    sql.execute_batch("DROP TABLE account_handoff_v2").unwrap();
    let mut paused = closed.pause(20).unwrap_or_else(|(e, _)| panic!("{e}"));
    assert_eq!(serde_json::to_string(&paused.change).unwrap(), original);
    assert!(paused.transfer().is_none());
    paused.retry().unwrap();
    paused.retry().unwrap();
    assert!(!paused.report(&sam, &started(&sam)).unwrap());
    let frozen = freeze(&mut paused);
    assert!(Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[verified(&sam.start)]).is_ok());
}

#[test]
fn manual_exit_and_another_success_survive_a_failed_write_in_either_order() {
    for exit_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("state")).unwrap();
        let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
        let mut starts = Launches::new(&db, OWNER, &endpoints);
        let kim = starts.reserve("studio", "kim").unwrap().unwrap();
        let sam = starts.reserve("studio", "sam").unwrap().unwrap();
        assert!(kim.claim() && sam.claim());
        let mut paused = starts.pause(10).unwrap_or_else(|(e, _)| panic!("{e}"));
        let sql = reject_updates(&db);
        assert!(paused.report(&kim, &started(&kim)).is_err());
        let run = verified(&sam.start);
        if exit_first {
            assert!(paused.manual(&run));
            assert!(!paused.report(&sam, &Outcome::NoChild(sam.start.clone())).unwrap());
        }
        assert!(paused.report(&sam, &started(&sam)).is_err());
        if !exit_first {
            assert!(paused.manual(&run));
        }
        assert!(!paused.manual(&run));
        assert!(paused.transfer().is_none());
        sql.execute_batch("DROP TRIGGER refuse").unwrap();
        paused.retry().unwrap();
        assert!(paused.change.manually_stopped(&run));
        let frozen = freeze(&mut paused);
        let (current, _) = Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[verified(&kim.start)]).unwrap();
        assert!(current.change.manually_stopped(&run));
        assert_eq!(current.change.decision(&db, 120_010).unwrap(), Decision::Offer(1));
    }
}

#[test]
fn a_lost_exit_receipt_cannot_hold_the_following_start() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut starts = Launches::new(&db, OWNER, &endpoints);
    let kim = starts.reserve("studio", "kim").unwrap().unwrap();
    let sam = starts.reserve("studio", "sam").unwrap().unwrap();
    assert!(kim.claim() && sam.claim());
    assert!(starts.report(&kim, started(&kim)));
    let mut paused = starts.pause(10).unwrap_or_else(|(e, _)| panic!("{e}"));
    let run = verified(&kim.start);
    assert!(paused.manual(&run));
    // Commit the exact exit, losing the reply before the worker advances.
    paused.change.clone().manual_stop(&db, &run).unwrap();
    assert!(paused.report(&sam, &started(&sam)).unwrap());
    let frozen = freeze(&mut paused);
    let (current, _) = Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[verified(&sam.start)]).unwrap();
    assert!(current.change.manually_stopped(&run));
}

#[test]
fn a_ticket_taken_before_closure_can_still_lose_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut starts = Launches::new(&db, OWNER, &endpoints);
    let sue = starts.reserve("studio", "sue").unwrap().unwrap();
    let claim = sue.take().unwrap();
    let mut paused = starts.pause(10).unwrap_or_else(|(e, _)| panic!("{e}"));
    assert!(!claim.finish());
    assert!(!paused.manual(&verified(&sue.start)));
    assert!(!paused.report(&sue, &started(&sue)).unwrap());
    let frozen = freeze(&mut paused);
    let (mut next, tickets) = Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[]).unwrap();
    let ticket = &tickets[0];
    assert!(!next.report(ticket, &started(ticket)).unwrap());
    assert!(!next.manual(&verified(&ticket.start)));
    assert!(next.report(ticket, &Outcome::NoChild(ticket.start.clone())).unwrap());
    assert_eq!(next.change.decision(&db, 11).unwrap(), Decision::Stop);
}

#[test]
fn adoption_cannot_invent_a_winner_for_an_unclaimed_start() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("state")).unwrap();
    let endpoints = Endpoints::new(&dir.path().join("run"), dir.path());
    let mut starts = Launches::new(&db, OWNER, &endpoints);
    let sue = starts.reserve("studio", "sue").unwrap().unwrap();
    let mut paused = starts.pause(10).unwrap_or_else(|(e, _)| panic!("{e}"));
    let mut frozen = freeze(&mut paused);
    let wrong = Start { agent: "other".into(), ..sue.start.clone() };
    frozen.winners.push(wrong);
    assert!(Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[]).is_err());
    frozen.winners.clear();
    let (mut next, tickets) = Paused::adopt(&db, OWNER, &endpoints, Some(&frozen), &[]).unwrap();
    let ticket = &tickets[0];
    assert!(!ticket.claim());
    assert!(!next.report(ticket, &started(ticket)).unwrap());
    assert!(!next.manual(&verified(&sue.start)));
    assert!(next.report(ticket, &Outcome::NoChild(sue.start)).unwrap());
    assert_eq!(next.change.decision(&db, 11).unwrap(), Decision::Stop);
}
