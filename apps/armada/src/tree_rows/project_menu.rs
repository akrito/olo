use super::*;
use crate::projects::test_host::project;
use std::time::Instant;

#[test]
fn only_this_projects_agents_can_enable_start_and_resume() {
    let _lint = olo_kit::lint::Lint::new();
    let (window, _asked, _dir) = app_on_a_host(1060.0, 680.0);
    ask(&window, |app, cx| {
        app.trees = vec![project("t", "Orchard", 4)];
        let mut elsewhere = agent("lee", AgentState::Paused { acked: true });
        elsewhere.tree_id = "other".into();
        let mut shell = agent("shell", AgentState::Exited { code: 1 });
        shell.role = Some(TERMINAL_ROLE.into());
        app.agents = vec![elsewhere, shell, agent("sam", AgentState::Unknown { reason: "connecting".into() })];
        for (state, start, resume) in [
            (AgentState::Working, false, false),
            (AgentState::Paused { acked: false }, false, true),
            (AgentState::Draining { requested_at: 1, acked: true }, false, true),
            (AgentState::Stopped, true, false),
        ] {
            app.agents.push(agent("ada", state));
            let menus = app.menus(cx);
            let item = |id| menus.iter().find_map(|m| m.find_action(id)).unwrap();
            assert_eq!(item("tree.up").enabled, start);
            assert_eq!(item("tree.restore").enabled, resume);
            assert_eq!(item("tree.restore").english.as_str(), "Resume Project");
            app.agents.pop();
        }
    });
    window.close();
}

#[test]
fn start_waits_for_the_confirmed_set_of_stopped_agents() {
    let _lint = olo_kit::lint::Lint::new();
    let (window, asked, _dir) = app_on_a_host(1060.0, 680.0);
    ask(&window, |app, cx| {
        app.trees = vec![project("t", "Orchard", 4)];
        app.agents = vec![agent("ada", AgentState::Stopped), agent("sam", AgentState::Done), agent("lee", AgentState::Exited { code: 7 }), agent("zoe", AgentState::Paused { acked: true })];
        assert!(app.command("tree.up", cx));
        assert_eq!(app.actions_out, 0, "Start went to the host before confirmation");
    });
    let text = |app: &mut ArmadaApp, cx: &mut Cx<ArmadaApp>| {
        let alert = app.starting_project.as_ref().expect("Start opens a question").1;
        alert.with(cx, |cx| cx.agent_nodes().into_iter().filter_map(|n| n.name).collect::<Vec<_>>().join(" ")).unwrap()
    };
    let words = ask(&window, text);
    assert!(words.contains("Orchard") && words.contains("3 stopped agents") && words.contains("Resume Project"), "{words}");
    // The display queues the key, then the alert sends its answer to the owner.
    let answered = || {
        let guard = Instant::now() + WAIT;
        while ask(&window, |app, _| app.starting_project.is_some()) {
            assert!(Instant::now() < guard, "the app never received the answer");
        }
    };
    for key in ["enter", "escape"] {
        ask(&window, move |app, cx| app.starting_project.as_ref().unwrap().1.with(cx, |cx| cx.headless_key(key)).unwrap()).recv_timeout(WAIT).unwrap();
        answered();
        ask(&window, |app, cx| {
            assert_eq!(app.actions_out, 0);
            app.command("tree.up", cx);
        });
    }
    let confirm = |replace| {
        ask(&window, move |app, cx| {
            if replace {
                app.agents[0] = agent("bea", AgentState::Stopped);
            }
            let alert = app.starting_project.as_ref().unwrap().1;
            alert.update(cx, |alert, cx| alert.message(olo_kit::widgets::alert::AlertMessage::Choose(0), cx)).unwrap();
        })
    };
    confirm(true);
    answered();
    ask(&window, |app, cx| {
        assert_eq!(app.actions_out, 0);
        app.agents.truncate(1);
        app.command("tree.up", cx);
    });
    assert!(ask(&window, text).contains("1 stopped agent."));
    assert!(!asked.try_iter().any(|r| matches!(r, Request::TreeUp { .. })));
    confirm(false);
    let guard = Instant::now() + WAIT;
    loop {
        if let Request::TreeUp { tree_id, tag, .. } = asked.recv_timeout(guard.saturating_duration_since(Instant::now())).unwrap() {
            assert_eq!(tree_id, "t");
            assert_eq!(tag, None);
            break;
        }
    }
    window.close();
}

#[test]
fn resume_never_sends_an_empty_selector_or_a_stopped_neighbour() {
    let _lint = olo_kit::lint::Lint::new();
    let (window, asked, _dir) = app_on_a_host(1060.0, 680.0);
    ask(&window, |app, cx| {
        app.trees = vec![project("t", "Orchard", 3)];
        app.agents = vec![agent("ada", AgentState::Stopped)];
        app.command("tree.restore", cx);
        assert_eq!(app.actions_out, 0);
        app.agents.extend([agent("sam", AgentState::Paused { acked: true }), agent("zoe", AgentState::Draining { requested_at: 1, acked: false })]);
        app.command("tree.restore", cx);
    });
    let guard = Instant::now() + WAIT;
    loop {
        if let Request::TreeRestore { selector, .. } = asked.recv_timeout(guard.saturating_duration_since(Instant::now())).unwrap() {
            assert_eq!(selector.tree_id, "t");
            assert_eq!(selector.handles, ["sam", "zoe"]);
            break;
        }
    }
    window.close();
}
