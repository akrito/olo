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
