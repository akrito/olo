use super::*;
use crate::message_row::MessageFrom;
use olo_armada_proto::{
    presence::PresenceSays,
    quick::{self, Choice, Notice, Offer, Showing, Status},
};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};

type Reply = mpsc::Sender<crate::projects::test_host::Answer>;
type Window = WindowHandle<ArmadaApp>;

struct Desktop {
    window: Window,
    name: &'static str,
    source: std::sync::Weak<ArmadaConn>,
    host: UnixStream,
    said: std::cell::RefCell<std::io::Lines<BufReader<UnixStream>>>,
    heard: mpsc::Receiver<ServerPush>,
    asked: mpsc::Receiver<Request>,
    attached: mpsc::Receiver<(u64, mpsc::Sender<Option<u64>>)>,
    replies: mpsc::Receiver<(quick::Answer, Reply)>,
    dir: crate::test_dir::TestDir,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.window.close();
    }
}

fn show() -> Desktop {
    show_version(quick::VERSION)
}

fn show_version(version: u8) -> Desktop {
    let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, 680.0), |cx| {
        ArmadaApp::with_config(None, ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() }, cx)
    });
    connect(window, version, "sam")
}

fn connect(window: Window, version: u8, name: &'static str) -> Desktop {
    let dir = crate::test_dir::TestDir::new("qa");
    let sock = dir.join("a");
    let listener = UnixListener::bind(&sock).unwrap();
    let user = UserIdentity { handle: "dana".into(), email: String::new(), display_name: String::new(), auth_level: AuthLevel::LocalPeer { uid: 1000 } };
    let conn = Arc::new(ArmadaConn::LocalUnix { sock_path: sock, user, next_id: Default::default(), wait: crate::transport::ANSWER_WAIT });
    let source = Arc::downgrade(&conn);
    let (tx, heard) = mpsc::channel();
    let out = conn
        .spawn_presence_version(
            None,
            version,
            move |push| {
                let _ = tx.send(push);
            },
            || {},
        )
        .unwrap();
    let (host, _) = listener.accept().unwrap();
    host.set_read_timeout(Some(WAIT)).unwrap();
    host.set_write_timeout(Some(WAIT)).unwrap();
    let mut said = BufReader::new(host.try_clone().unwrap()).lines();
    let first = said.next().unwrap().unwrap();
    let header = first.strip_prefix("PRESENT ").unwrap();
    assert_eq!(serde_json::from_str::<olo_armada_proto::presence::Presenting>(header).unwrap().quick, version);
    let (attach, attached) = mpsc::channel();
    let (answer, replies) = mpsc::channel();
    let asked = crate::projects::test_host::serve_on(listener, move |request| {
        Ok(match request {
            Request::PtyAttach { present: Some(17), view_seq: Some(seq), cols, rows, .. } => {
                let (tx, rx) = mpsc::channel();
                attach.send((*seq, tx)).unwrap();
                ResponseData::PtyAttached {
                    pty_id: "one".into(),
                    snapshot: b"Which day?\r\nMonday\r\nOther".to_vec(),
                    cols: *cols,
                    rows: *rows,
                    seq: rx.recv_timeout(WAIT).expect("release the snapshot"),
                }
            }
            Request::AnswerCurrent(a) => {
                let (tx, rx) = mpsc::channel();
                answer.send((a.clone(), tx)).unwrap();
                return rx.recv_timeout(WAIT).expect("release the answer");
            }
            Request::DaemonStatus => ResponseData::DaemonStatus(DaemonStatus { presence_channel: true, ..ordered_status() }),
            Request::JobList { .. } => ResponseData::Jobs(Vec::new()),
            _ => ResponseData::Ok,
        })
    });
    ask(&window, move |app, _| {
        app.conn = Some(conn);
        app.status = Some(DaemonStatus { presence_channel: true, ..ordered_status() });
        app.connecting = false;
        app.presence_out = Some(out);
        app.active_tree = Some("t".into());
        app.tab = MainTab::Agent;
        let mut shown = agent(
            name,
            AgentState::QueuedQuestion(olo_armada_proto::QuestionBox {
                question_id: "week".into(),
                prompt: "Which day?".into(),
                options: vec!["Monday".into(), "Other".into()],
                queued: true,
                raised_at: 1,
                dialog: None,
            }),
        );
        shown.cli = CliKind::Codex;
        shown.has_pty = true;
        shown.pty_id = Some("one".into());
        app.agents = vec![shown];
        app.choose_agent(name.into());
    });
    let d = Desktop { window, name, source, host, said: said.into(), heard, asked, attached, replies, dir };
    d.send(ServerPush::Present { conn: 17 });
    assert_eq!(ask(&d.window, |app, _| app.people.channel()), Some(17));
    d
}

impl Desktop {
    fn push(&self, notice: Notice) {
        self.send(ServerPush::Quick(notice));
    }

    fn send(&self, push: ServerPush) {
        writeln!(&self.host, "{}", serde_json::to_string(&push).unwrap()).unwrap();
        let pushed = self.heard.recv_timeout(WAIT).expect("the window heard the private push");
        let source = self.source.clone();
        ask(&self.window, move |app, cx| app.message(Msg::Heard(source, Box::new(pushed)), cx));
    }

    fn ready(&self) {
        self.push(Notice::Ready { version: quick::VERSION, conn: 17, ticket: [7; 32] });
    }

    fn snapshot(&self, seq: Option<u64>) -> u64 {
        let (view, reply) = self.attached.recv_timeout(WAIT).expect("the app asked for its terminal");
        reply.send(seq).unwrap();
        let until = std::time::Instant::now() + WAIT;
        while !ask(&self.window, |app, _| app.term_sync.attached_to("one") && !app.term_sync.asking(app.term_sync.attachment())) {
            assert!(std::time::Instant::now() < until, "the snapshot never reached the terminal");
        }
        view
    }

    fn visits(&self) -> Vec<(u64, Option<Showing>)> {
        // This marker follows all visits sent before the window flushed.
        // The writer can merge typing updates but never a visit.
        ask(&self.window, |app, _| app.presence_out.as_ref().unwrap().finish_places());
        self.said
            .borrow_mut()
            .by_ref()
            .map(|line| serde_json::from_str::<PresenceSays>(&line.unwrap()).unwrap())
            .take_while(|line| *line != PresenceSays::Unknown)
            .filter_map(|line| match line {
                PresenceSays::Viewing { visit, showing, .. } => Some((visit, showing)),
                _ => None,
            })
            .collect()
    }

    fn attached_here(&self) {
        let name = self.name;
        ask(&self.window, move |app, cx| {
            assert_eq!(app.people.channel(), Some(17));
            assert_eq!(app.agent_in_front(), Some(name));
            assert!(app.terminal.read(cx).is_locked());
            assert!(app.term_sync.attached_to("one"));
        });
    }

    fn visible(&self, view_seq: u64) -> u64 {
        self.attached_here();
        let visits = self.visits();
        let active: Vec<_> = visits.into_iter().filter_map(|(n, s)| Some((n, s?))).collect();
        assert_eq!(active.len(), 1, "the app never asked for this question, or asked twice");
        let (visit, showing) = &active[0];
        assert_eq!(*showing, Showing { view_seq, pty_id: "one".into(), question_id: "week".into() });
        *visit
    }

    fn offer(&self, visit: u64, view_seq: u64, token: &str) {
        self.push(Notice::Current {
            visit,
            showing: Showing { view_seq, pty_id: "one".into(), question_id: "week".into() },
            offer: Some(Offer { token: token.into(), title: "Which day?".into(), write_cells: None, choices: vec![([1; 32], "Monday".into()), ([2; 32], "Other".into())] }),
        });
    }

    fn draft(&self) {
        let file = self.dir.join("garden.txt");
        std::fs::write(&file, b"Mint").unwrap();
        ask(&self.window, move |app, cx| {
            let (key, _) = app.draft_owner_of(MessageFrom::Agent).unwrap();
            app.message_attach(MessageFrom::Agent, &key, vec![crate::attachments::Attached::file(file)]);
            app.agent_message.field.update(cx, |field, cx| {
                field.set_text("Keep this draft.", cx);
                field.set_selection(5..9, cx);
            });
            app.agent_message.field.focus(cx);
            cx.invalidate();
        });
    }

    fn check_draft(&self) -> (u16, u16) {
        ask(&self.window, |app, cx| {
            assert!(app.terminal.read(cx).is_locked());
            assert!(app.agent_message.field.is_focused(cx));
            let field = app.agent_message.field.read(cx);
            assert_eq!(field.text(), "Keep this draft.");
            assert_eq!(field.selection(), 5..9);
            let files = app.message_attached(MessageFrom::Agent).files();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].name, "garden.txt");
            assert_eq!(files[0].size, Ok(4));
            let grid = app.terminal.read(cx).attach_grid();
            assert!(grid.0 > 0 && grid.1 > 0);
            grid
        })
    }
}

#[test]
fn quick_visit_needs_both_the_numbered_snapshot_and_the_private_ticket() {
    let _lint = olo_kit::lint::Lint::new();
    for ready_first in [true, false] {
        let d = show();
        if ready_first {
            d.ready();
        }
        assert!(d.visits().iter().all(|(_, s)| s.is_none()));
        let seq = d.snapshot(Some(82));
        if !ready_first {
            assert!(d.visits().iter().all(|(_, s)| s.is_none()));
            d.ready();
        }
        let visit = d.visible(seq);
        d.draft();
        let grid = d.check_draft();
        d.offer(visit, seq, "week-a");
        assert!(ask(&d.window, |app, _| app.quick.action(1).is_some()));
        ask(&d.window, |app, cx| {
            let mut update = app.current_agent().unwrap();
            update.updated_at += 1;
            app.message(Msg::Push(Box::new(ServerPush::AgentUpdated(update))), cx);
            assert!(app.agent_message.field.is_focused(cx));
        });
        assert_eq!(d.check_draft(), grid);
        assert!(d.visits().is_empty(), "an unchanged question started a new visit");
        assert!(!d.asked.try_iter().any(|r| matches!(r, Request::AnswerCurrent(_) | Request::PtyInput { .. } | Request::AnswerQuestion { .. })));
    }
    let old = show_version(0);
    old.snapshot(Some(82));
    old.attached_here();
    old.ready();
    old.attached_here();
    assert!(old.visits().is_empty(), "a channel that never opted in accepted a ticket");
    assert!(!old.asked.try_iter().any(|r| matches!(r, Request::AnswerCurrent(_))));
    for (version, conn, snapshot) in [(quick::VERSION, 17, None), (2, 17, Some(82)), (quick::VERSION, 18, Some(82))] {
        let d = show();
        d.push(Notice::Ready { version, conn, ticket: [7; 32] });
        d.snapshot(snapshot);
        assert!(d.visits().iter().all(|(_, s)| s.is_none()), "an unverified channel enabled answers");
        assert!(!d.asked.try_iter().any(|r| matches!(r, Request::AnswerCurrent(_))));
    }
}

#[test]
fn quick_visit_changes_on_a_tab_round_trip_cancel_relock_and_reattach() {
    let _lint = olo_kit::lint::Lint::new();
    let d = show();
    d.ready();
    let seq = d.snapshot(Some(82));
    let first = d.visible(seq);
    let tab = |tab: MainTab| ask(&d.window, move |app, cx| app.message(Msg::SelectTab(tab.index()), cx));
    tab(MainTab::Board);
    let out = d.visits();
    assert!(matches!(out.as_slice(), [(n, None)] if *n > first));
    tab(MainTab::Agent);
    let back = d.visible(seq);
    assert!(back > out[0].0);

    let toggle = || {
        ask(&d.window, |app, cx| assert!(app.command("agent.toggle_lock", cx)));
        ask(&d.window, |_, _| ());
    };
    let choose = |index| {
        ask(&d.window, move |app, cx| {
            let alert = app.asking.as_ref().unwrap().alert.unwrap();
            alert.update(cx, move |a, cx| a.message(olo_kit::widgets::alert::AlertMessage::Choose(index), cx)).unwrap();
        });
        ask(&d.window, |_, _| ());
    };
    toggle();
    assert!(matches!(d.visits().as_slice(), [(n, None)] if *n > back));
    choose(1);
    let after_cancel = d.visible(seq);
    assert!(after_cancel > back);
    toggle();
    choose(0);
    assert!(!ask(&d.window, |app, cx| app.terminal.read(cx).is_locked()));
    let unlocked = d.visits();
    assert!(unlocked.iter().any(|(n, _)| *n > after_cancel));
    assert!(unlocked.iter().all(|(_, s)| s.is_none()));
    toggle();
    let locked = d.visible(seq);
    assert!(locked > after_cancel);
    ask(&d.window, |app, cx| app.message(Msg::ShowAgent("sam".into()), cx));
    assert!(matches!(d.visits().as_slice(), [(n, None)] if *n > locked));
    let (stale, reply) = d.attached.recv_timeout(WAIT).expect("the first reattach");
    ask(&d.window, |app, cx| app.message(Msg::ShowAgent("sam".into()), cx));
    reply.send(Some(82)).unwrap();
    let next = d.snapshot(Some(82));
    // visible requires exactly one Showing, even for identical screen bytes.
    assert!(next > stale && stale > seq && d.visible(next) > locked);
}

impl Desktop {
    fn current(&self, visit: u64, view_seq: u64, token: Option<&str>) {
        if let Some(token) = token {
            self.offer(visit, view_seq, token);
        } else {
            self.push(Notice::Current { visit, showing: Showing { view_seq, pty_id: "one".into(), question_id: "week".into() }, offer: None });
        }
    }

    fn result(&self, a: &quick::Answer, status: Status) {
        self.push(Notice::Result { visit: a.visit, token: a.token.clone(), number: a.number, status });
    }

    fn status(&self) -> Option<Status> {
        ask(&self.window, |app, _| app.quick.status())
    }

    fn pick_once(&self, token: &str) -> (quick::Answer, Reply) {
        ask(&self.window, |app, cx| {
            let action = app.quick.action(1).expect("the option named Other");
            app.message(Msg::QuickAction(action.clone()), cx);
            app.message(Msg::QuickAction(action), cx);
            assert!(app.quick.action(1).is_none());
        });
        let (a, reply) = self.replies.recv_timeout(WAIT).expect("one answer");
        assert!(a.version == quick::VERSION && a.conn == 17 && a.ticket == [7; 32]);
        assert!(a.token == token);
        assert_eq!(a.choice, Choice::Pick { option: [2; 32] });
        assert_eq!(self.status(), Some(Status::Sending));
        (a, reply)
    }

    fn finish(&self, reply: Reply, value: Status) {
        self.complete(reply, Ok(ResponseData::CurrentAnswer(value)));
    }

    // Count a callback only once the window has handled it, including
    // a stale result. A final notice can arrive while the RPC is held.
    fn complete(&self, reply: Reply, value: crate::projects::test_host::Answer) {
        reply.send(value).unwrap();
        let until = std::time::Instant::now() + WAIT;
        while ask(&self.window, |app, _| app.quick.in_flight()) {
            assert!(std::time::Instant::now() < until, "the worker reply never reached the window");
        }
    }

    fn check_requests(&self, expected: &[u64]) {
        let numbers: Vec<_> = self
            .asked
            .try_iter()
            .filter_map(|r| match r {
                Request::AnswerCurrent(a) => Some(a.number),
                Request::SendKey { .. } | Request::PtyInput { .. } | Request::AnswerQuestion { .. } | Request::Send { .. } => panic!("another input path was used"),
                _ => None,
            })
            .collect();
        assert_eq!(numbers, expected);
        assert!(self.replies.try_recv().is_err());
    }
}

#[test]
fn quick_a_final_receipt_survives_a_later_rpc_reply() {
    let _lint = olo_kit::lint::Lint::new();
    for final_status in [Status::Confirmed, Status::Uncertain] {
        let d = show();
        d.ready();
        let seq = d.snapshot(Some(82));
        let visit = d.visible(seq);
        d.draft();
        let grid = d.check_draft();
        d.current(visit, seq, Some("first"));
        let (a, reply) = d.pick_once("first");
        assert_eq!((a.visit, a.view_seq), (visit, seq));
        d.current(visit, seq, None);
        assert_eq!(d.status(), Some(Status::Sending));
        for wrong in [quick::Answer { number: a.number + 1, ..a.clone() }, quick::Answer { visit: visit + 1, ..a.clone() }, quick::Answer { token: "other".into(), ..a.clone() }] {
            d.result(&wrong, Status::Confirmed);
            assert_eq!(d.status(), Some(Status::Sending));
        }
        d.result(&a, final_status);
        assert_eq!(d.status(), Some(final_status));
        d.finish(reply, Status::Pending);
        assert_eq!(d.status(), Some(final_status));
        let contrary = if final_status == Status::Confirmed { Status::Uncertain } else { Status::Confirmed };
        d.result(&a, contrary);
        assert_eq!(d.status(), Some(final_status));
        d.current(visit, seq, Some("first"));
        assert!(!ask(&d.window, |app, _| app.quick.action(1).is_some()));
        assert_eq!(d.status(), Some(final_status));
        d.check_requests(&[a.number]);
        assert_eq!(d.check_draft(), grid);
    }
}

#[test]
fn quick_a_late_success_cannot_answer_an_identical_successor() {
    let _lint = olo_kit::lint::Lint::new();
    let d = show();
    let seq = d.snapshot(Some(82));
    d.ready();
    let visit = d.visible(seq);
    d.draft();
    let grid = d.check_draft();
    d.current(visit, seq, Some("first"));
    let old = ask(&d.window, |app, _| app.quick.action(1).unwrap());
    let (a, reply) = d.pick_once("first");
    d.current(visit, seq, None);
    d.current(visit, seq, Some("second"));
    d.finish(reply, Status::Confirmed);
    d.result(&a, Status::Confirmed);
    assert_eq!(d.status(), None);
    ask(&d.window, move |app, cx| {
        assert!(app.quick.action(1).is_none());
        app.message(Msg::QuickAction(app.quick.next().unwrap()), cx);
        app.message(Msg::QuickAction(old), cx);
        assert!(app.quick.action(1).is_some());
    });
    let (b, reply) = d.pick_once("second");
    assert!(b.number > a.number);
    d.result(&a, Status::Confirmed);
    assert_eq!(d.status(), Some(Status::Sending));
    d.finish(reply, Status::Refused);
    d.result(&b, Status::Confirmed);
    assert_eq!(d.status(), Some(Status::Refused));
    d.check_requests(&[a.number, b.number]);
    assert_eq!(d.check_draft(), grid);
}

#[test]
fn quick_pending_needs_a_receipt_from_the_same_connection() {
    let _lint = olo_kit::lint::Lint::new();
    let d = show();
    d.ready();
    let seq = d.snapshot(Some(82));
    let visit = d.visible(seq);
    d.draft();
    let grid = d.check_draft();
    d.current(visit, seq, Some("first"));
    let (a, reply) = d.pick_once("first");
    d.finish(reply, Status::Pending);
    let from = ask(&d.window, |app, cx| {
        let mut next = app.current_agent().unwrap();
        next.updated_at += 1;
        app.message(Msg::Push(Box::new(ServerPush::AgentUpdated(next))), cx);
        Arc::downgrade(app.conn.as_ref().unwrap())
    });
    assert_eq!(d.status(), Some(Status::Pending));
    assert_eq!(d.check_draft(), grid);
    let late = Notice::Result { visit, number: a.number, token: a.token, status: Status::Confirmed };
    ask(&d.window, move |app, cx| {
        app.message(Msg::PushEnded(from.clone()), cx);
        app.message(Msg::Heard(from, Box::new(ServerPush::Quick(late))), cx);
        assert_eq!(app.quick.earlier_unconfirmed().unwrap().handle, "sam");
        assert!(app.quick.action(1).is_none());
    });
    assert_eq!(d.status(), None);
    d.check_requests(&[a.number]);
}

#[test]
fn quick_an_old_visit_cannot_confirm_a_new_choice() {
    let _lint = olo_kit::lint::Lint::new();
    let d = show();
    d.ready();
    let seq = d.snapshot(Some(82));
    let visit = d.visible(seq);
    d.draft();
    let grid = d.check_draft();
    d.current(visit, seq, Some("before"));
    let (a, reply) = d.pick_once("before");
    d.finish(reply, Status::Pending);
    let tab = |t: MainTab| ask(&d.window, move |app, cx| app.message(Msg::SelectTab(t.index()), cx));
    tab(MainTab::Board);
    tab(MainTab::Agent);
    let back = d.visible(seq);
    assert!(back > visit);
    d.current(back, seq, Some("back"));
    d.result(&a, Status::Confirmed);
    assert_eq!(d.status(), None);
    ask(&d.window, |app, cx| {
        assert!(app.unconfirmed_here());
        assert!(app.quick.action(1).is_none());
        app.message(Msg::QuickAction(app.quick.next().unwrap()), cx);
    });
    let (b, reply) = d.pick_once("back");
    assert_eq!(b.visit, back);
    d.finish(reply, Status::Pending);
    // The visit is the only wrong field in this delayed notice.
    d.result(&quick::Answer { visit, ..b.clone() }, Status::Confirmed);
    assert_eq!(d.status(), Some(Status::Pending));
    d.result(&b, Status::Uncertain);
    assert_eq!(d.status(), Some(Status::Uncertain));
    d.check_requests(&[a.number, b.number]);
    assert_eq!(d.check_draft(), grid);
}

#[test]
fn quick_a_stale_rpc_cannot_say_whether_the_writer_ran() {
    let _lint = olo_kit::lint::Lint::new();
    for confirmed in [true, false] {
        let d = show();
        d.ready();
        let seq = d.snapshot(Some(82));
        let visit = d.visible(seq);
        d.offer(visit, seq, "original");
        let action = ask(&d.window, |app, _| app.quick.action(1).unwrap());
        let (a, reply) = d.pick_once("original");
        if confirmed {
            d.result(&a, Status::Confirmed);
            assert_eq!(d.status(), Some(Status::Confirmed));
        }
        d.complete(reply, Err(("stale_answer".into(), "Check the current question in the agent's terminal.".into())));
        d.attached_here();
        assert!(d.visits().is_empty());
        d.offer(visit, seq, "original");
        ask(&d.window, move |app, cx| {
            app.message(Msg::QuickAction(action), cx);
            assert!(app.quick.action(1).is_none());
            assert!(!app.quick.in_flight());
        });
        d.check_requests(&[a.number]);
        assert_eq!(d.status(), Some(if confirmed { Status::Confirmed } else { Status::Uncertain }));
    }
}

#[test]
fn quick_a_disconnected_worker_cannot_confirm_another_agents_visit() {
    let _lint = olo_kit::lint::Lint::new();
    let d = show();
    d.ready();
    let seq = d.snapshot(Some(82));
    let visit = d.visible(seq);
    d.offer(visit, seq, "original");
    let (a, reply) = d.pick_once("original");
    d.host.shutdown(std::net::Shutdown::Both).unwrap();
    assert!(matches!(d.heard.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected)));
    let source = d.source.clone();
    ask(&d.window, move |app, cx| {
        app.message(Msg::PushEnded(source), cx);
        assert!(app.quick.in_flight());
        assert_eq!(app.quick.earlier_unconfirmed().unwrap().handle, "sam");
    });

    // The new host uses the same channel, ticket, PTY and question IDs.
    let next = connect(d.window.clone(), quick::VERSION, "ana");
    next.ready();
    let seq = next.snapshot(Some(82));
    let back = next.visible(seq);
    assert!(back > visit);
    next.offer(back, seq, "second");
    d.finish(reply, Status::Confirmed);
    assert_eq!(next.status(), None);
    ask(&next.window, |app, cx| {
        assert!(app.quick.action(1).is_none());
        app.message(Msg::QuickAction(app.quick.next().unwrap()), cx);
    });
    let (b, reply) = next.pick_once("second");
    next.finish(reply, Status::Pending);
    assert_eq!(next.status(), Some(Status::Pending));
    d.check_requests(&[a.number]);
    next.check_requests(&[b.number]);
    ask(&next.window, |app, _| {
        assert_eq!(app.quick.earlier_unconfirmed().unwrap().handle, "sam");
        assert!(!app.unconfirmed_here(), "Ana inherited Sam's note");
    });
}
