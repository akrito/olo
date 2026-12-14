use super::*;
use crate::pty::record_launch;

fn failed() -> PtyError {
    PtyError::Io(std::io::Error::from_raw_os_error(libc::EIO))
}

#[test]
fn the_same_error_on_opposite_sides_of_fork_has_different_evidence() {
    let before: Checked<()> = record_launch(|_| Err(failed()));
    let negative: Checked<()> = record_launch(|stage| {
        stage.before_syscall();
        let error = io::Error::from_raw_os_error(libc::EIO);
        Err(stage.negative_pid(error))
    });
    let after: Checked<()> = record_launch(|stage| {
        stage.before_syscall();
        Err(failed())
    });
    for result in [before, negative] {
        assert!(matches!(result, Err(LaunchFailure::NoFork(PtyError::Io(e))) if e.raw_os_error() == Some(libc::EIO)));
    }
    assert!(matches!(&after, Err(LaunchFailure::Unknown(_))));
    assert!(matches!(after.map_err(LaunchFailure::into_error), Err(PtyError::Io(e)) if e.raw_os_error() == Some(libc::EIO)));

    // The parent got a terminal. The child's later exec failure is an
    // exit, even if the launcher already knows that exit by registration.
    let exited = checked_launch(
        None,
        || {
            record_launch(|stage| {
                stage.before_syscall();
                Ok((127_u8, ()))
            })
        },
        Ok,
    );
    assert!(matches!(exited, Ok(127)));
}

#[test]
fn a_missing_answer_cannot_be_treated_like_an_unsent_request() {
    let (asks, reader) = mpsc::channel::<mpsc::Sender<Checked<()>>>();
    drop(reader);
    let unsent = checked_ask(|answer| asks.send(answer));
    assert!(matches!(unsent, Err(LaunchFailure::NoFork(_))));
    let lost: Checked<()> = checked_ask(|answer| {
        drop(answer);
        Ok::<_, ()>(())
    });
    assert!(matches!(lost, Err(LaunchFailure::Unknown(_))));
    for rejected in [true, false] {
        let result: Checked<()> = checked_ask(|answer| {
            let failure = if rejected { LaunchFailure::NoFork(failed()) } else { LaunchFailure::Unknown(failed()) };
            answer.send(Err(failure))
        });
        match (rejected, result) {
            (true, Err(LaunchFailure::NoFork(PtyError::Io(_)))) | (false, Err(LaunchFailure::Unknown(PtyError::Io(_)))) => {}
            _ => panic!("the reply must preserve the fork disposition"),
        }
    }
}

#[test]
fn a_late_collision_cannot_rule_out_a_child() {
    let early: Checked<()> = checked_launch(Some(42), || -> Checked<((), ())> { panic!("the slot was already taken") }, Ok);
    assert!(matches!(&early, Err(LaunchFailure::NoFork(PtyError::Running(42)))));
    assert!(matches!(early.map_err(LaunchFailure::into_error), Err(PtyError::Running(42))));

    let manager = PtyManager::new();
    let pending = || *manager.untabled.0.lock().unwrap();
    enum Install {
        Registered,
        SetupFailed,
        Collision,
    }
    for case in [Install::Registered, Install::SetupFailed, Install::Collision] {
        let result = checked_launch(
            None,
            || {
                checked_ask(|answer| {
                    manager.answer_checked(answer, Ok(()));
                    assert_eq!(pending(), 1);
                    Ok::<_, ()>(())
                })
            },
            |()| {
                assert_eq!(pending(), 1);
                match &case {
                    Install::Registered => Ok(()),
                    Install::SetupFailed => Err(failed()),
                    Install::Collision => Err(PtyError::Running(42)),
                }
            },
        );
        assert_eq!(pending(), 0);
        match case {
            Install::Registered => assert!(result.is_ok()),
            Install::SetupFailed => assert!(matches!(result, Err(LaunchFailure::Unknown(PtyError::Io(e))) if e.raw_os_error() == Some(libc::EIO))),
            Install::Collision => {
                assert!(matches!(&result, Err(LaunchFailure::Unknown(PtyError::Running(42)))));
                assert!(matches!(result.map_err(LaunchFailure::into_error), Err(PtyError::Running(42))));
            }
        }
    }
}

#[test]
fn abandoning_a_reply_releases_only_its_own_terminal() {
    let manager = PtyManager::new();
    let pending = || *manager.untabled.0.lock().unwrap();
    let (first, waiting) = mpsc::channel();
    manager.answer_checked(first, Ok(()));
    let held = waiting.try_recv().unwrap().ok().unwrap();
    assert_eq!(pending(), 1);
    let (gone, dropped) = mpsc::channel();
    drop(dropped);
    manager.answer_checked(gone, Ok(()));
    assert_eq!(pending(), 1);
    let (sent, unread) = mpsc::channel();
    manager.answer_checked(sent, Ok(()));
    assert_eq!(pending(), 2);
    drop(unread);
    assert_eq!(pending(), 1);
    let (refused, reply) = mpsc::channel();
    manager.answer_checked(refused, Err::<(), _>(LaunchFailure::NoFork(failed())));
    assert!(matches!(reply.try_recv(), Ok(Err(LaunchFailure::NoFork(_)))));
    assert_eq!(pending(), 1);
    drop(held);
    assert_eq!(pending(), 0);
}

fn request() -> PtySpawnConfig {
    PtySpawnConfig {
        argv: vec![],
        cwd: "studio".into(),
        cols: 80,
        rows: 24,
        env: Default::default(),
        env_strip: vec![],
        allow_token_pool: false,
        init: None,
        supervise: None,
        run: 73,
        personal: false,
        inherit: Default::default(),
        job: None,
        gate: None,
    }
}

#[test]
fn the_reader_and_the_waiter_get_the_same_terminal_on_either_route() {
    let manager = PtyManager::new();
    for queued in [false, true] {
        for end in [TerminalEnd::Exited, TerminalEnd::ReaderLost, TerminalEnd::Replaced] {
            let recorded = std::cell::OnceCell::new();
            let (tell, events) = mpsc::channel();
            let result = manager.launch(
                ("garden".into(), "sam".into()),
                &request(),
                || {
                    if !queued {
                        return Ok(((), None));
                    }
                    let (pty, guard) = checked_ask(|answer| {
                        manager.answer_checked(answer, Ok(()));
                        Ok::<_, ()>(())
                    })?;
                    Ok((pty, Some(guard)))
                },
                |identity| {
                    assert_eq!((identity.tree_id(), identity.handle(), identity.run()), ("garden", "sam", 73));
                    assert_eq!(identity.cwd(), std::path::Path::new("studio"));
                    recorded.set(identity.pty_id().to_owned()).unwrap();
                    move |event| tell.send(event).unwrap()
                },
                |_, (), id, observer| {
                    assert_eq!(*manager.untabled.0.lock().unwrap(), usize::from(queued));
                    assert!(!id.is_empty());
                    assert_eq!(recorded.get(), Some(&id), "the reader can end before the caller knows its terminal");
                    let reader = observer.clone();
                    if end == TerminalEnd::Replaced {
                        observer.finish(TerminalEnd::Replaced);
                    }
                    reader.reader_done(end != TerminalEnd::ReaderLost);
                    observer.finish(TerminalEnd::Replaced);
                    Ok(id)
                },
            );
            assert_eq!(result.unwrap(), recorded.into_inner().unwrap());
            assert_eq!(events.try_iter().collect::<Vec<_>>(), [end]);
            assert_eq!(*manager.untabled.0.lock().unwrap(), 0);
        }
    }
}

#[test]
fn only_an_acquired_terminal_can_leave_an_identity_on_failure() {
    let manager = PtyManager::new();
    for (run, lost, collision) in [(0, false, false), (73, true, false), (73, false, true)] {
        let mut cfg = request();
        cfg.run = run;
        let mut acquired = false;
        let mut recorded = None;
        let result: Checked<()> = manager.launch(
            ("garden".into(), "sam".into()),
            &cfg,
            || {
                acquired = true;
                checked_ask(|answer| {
                    if !lost {
                        manager.answer_checked(answer, Ok(()));
                    }
                    Ok::<_, ()>(())
                })
            },
            |identity| {
                recorded = Some(identity.pty_id().to_owned());
                |_| {}
            },
            |_, (), _, _| Err(PtyError::Running(42)),
        );
        assert_eq!(acquired, run != 0, "a recorded launch needs an endpoint run before submission");
        assert_eq!(recorded.is_some(), collision);
        match (run, lost, result) {
            (0, _, Err(LaunchFailure::NoFork(_))) | (73, true, Err(LaunchFailure::Unknown(PtyError::Io(_)))) | (73, false, Err(LaunchFailure::Unknown(PtyError::Running(42)))) => {}
            _ => panic!("the failure must preserve what the manager knows about the fork"),
        }
        assert_eq!(*manager.untabled.0.lock().unwrap(), 0);
    }
}

#[test]
fn only_removing_the_recorded_terminal_can_preempt_its_exit() {
    let home = tempfile::tempdir().unwrap();
    for remove in [true, false] {
        let manager = Arc::new(PtyManager::new());
        let mut cfg = request();
        cfg.cwd = home.path().into();
        cfg.argv = vec!["/bin/sh".into(), "-c".into(), "read answer".into()];
        let (events, output) = mpsc::channel();
        let (tell, ends) = mpsc::channel();
        let lookup = Arc::downgrade(&manager);
        let mut recorded = String::new();
        let session = manager
            .spawn_recorded("garden".into(), "sam".into(), &cfg, Some(events), |id| {
                recorded = id.pty_id().to_owned();
                move |end| {
                    let removed = end == TerminalEnd::Replaced && lookup.upgrade().unwrap().get("garden", "sam").is_none();
                    tell.send((end, removed)).unwrap();
                }
            })
            .unwrap();
        assert_eq!(session.pty_id, recorded);
        assert!(manager.remove_this("garden", "sam", "earlier").is_none());
        assert!(ends.try_recv().is_err());
        if remove {
            assert!(Arc::ptr_eq(&session, &manager.remove_this("garden", "sam", &recorded).unwrap()));
        }
        session.write_input(b"done\n".to_vec()).unwrap();
        let guard = Instant::now() + Duration::from_secs(75);
        loop {
            if let PtyEvent::Exited { pty_id, code, .. } = output.recv_timeout(guard.saturating_duration_since(Instant::now())).unwrap() {
                assert_eq!(pty_id, recorded);
                assert_eq!(code, 0);
                break;
            }
        }
        if !remove {
            assert!(manager.remove_this("garden", "sam", &recorded).is_some());
        }
        let expected = if remove { TerminalEnd::Replaced } else { TerminalEnd::Exited };
        assert_eq!(ends.try_iter().collect::<Vec<_>>(), [(expected, remove)]);
    }
}
