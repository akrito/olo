use super::*;

// All the builders share a working folder, including the ones put away.
// Even a mistaken start runs only the stand-in in this private project.
struct Project(Arc<ArmadaEngine>, TestDir);

impl Project {
    fn new() -> Self {
        let dir = short_test_dir("et");
        let (state, home, run) = (dir.join("state"), dir.join("home"), dir.join("run"));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&run).unwrap();
        let temp = crate::temp::AccountTemp::find(&home, &state, None);
        let eng = ArmadaEngine::open_with(state, dir.join("daemon.sock"), home, "sam".into(), run.clone(), run.join("olo-armada"), temp, crate::pool::PoolAt::Named(dir.join("pool.sock"))).unwrap();
        project(&eng, "t");
        eng.agy_auth.override_cli(CliKind::Claude, write_fake_script(&dir, "stand-in", "#!/bin/sh\nexec cat\n"));
        Self(eng, dir)
    }

    fn run(&self, request: Request) {
        let reply = ask(&self.0, &CallerContext::operator(), request);
        assert!(reply.ok, "{reply:?}");
    }

    fn resume(&self, swap: bool, handle: &str) {
        let reply = ask(&self.0, &CallerContext::operator(), restore(swap));
        let Some(ResponseData::Agents(views)) = reply.data else { panic!("{reply:?}") };
        assert_eq!(views.iter().find(|a| a.handle == handle).unwrap().state, AgentState::Working);
    }

    fn add(&self, handle: &str, start_now: bool) {
        let mut manifest = AgentManifest::minimal("t", handle, CliKind::Claude, self.1.to_string_lossy());
        manifest.policy.allow_token_pool = false;
        manifest.provider_account = Some("old".into());
        self.run(Request::AgentUpsert { manifest, start_now });
    }

    fn current(&self, handle: &str) -> StoredAgent {
        self.0.db.get_agent("t", handle).unwrap()
    }

    fn run_id(&self, handle: &str) -> String {
        self.0.ptys.get("t", handle).unwrap().pty_id.clone()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.0.look_hold.let_go();
        for run in self.0.ptys.all() {
            run.terminate(Duration::from_millis(300));
        }
    }
}

fn all() -> TargetSelector {
    TargetSelector { tree_id: "t".into(), ..Default::default() }
}

fn drain(pause_only: bool) -> Request {
    Request::TreeDrain { selector: all(), pause_only, timeout_secs: 0, message: None }
}

fn restore(swap: bool) -> Request {
    let swap_account = if swap { BTreeMap::from([("old".into(), "new".into())]) } else { BTreeMap::new() };
    Request::TreeRestore { selector: all(), swap_account, stagger_ms: Some(0), message: None }
}

#[test]
fn only_up_starts_the_builders_left_at_rest() {
    let site = Project::new();
    site.add("active", true);
    let id = site.run_id("active");
    let resting = [("archive", AgentState::Stopped), ("gone", AgentState::Exited { code: 7 }), ("done", AgentState::Done)];
    for (handle, state) in &resting {
        site.add(handle, false);
        site.0.db.update_agent("t", handle, |a| a.state = state.clone()).unwrap();
    }
    for pause in [true, false] {
        site.run(drain(pause));
        site.resume(false, "active");
        site.run(restore(false));
        assert_eq!(site.run_id("active"), id);
        for (handle, state) in &resting {
            assert_eq!(&site.current(handle).state, state, "{handle}");
            assert!(site.0.ptys.get("t", handle).is_none());
        }
    }
    site.run(Request::TreeUp { tree_id: "t".into(), tag: None, stagger_ms: Some(0) });
    assert_eq!(site.run_id("active"), id);
    assert!(site.0.ptys.get("t", "archive").is_some());
}

#[test]
fn a_swap_restarts_only_the_held_run_on_that_account() {
    let site = Project::new();
    for handle in ["swap", "keep", "ask"] {
        site.add(handle, true);
    }
    site.0.db.update_agent("t", "keep", |a| a.manifest.provider_account = Some("other".into())).unwrap();
    site.run(drain(false));
    site.run(Request::AgentAckDrain { tree_id: "t".into(), handle: "swap".into() });
    // The stand-in has no approval screen. Keep the monitor from
    // replacing the approval with its own reading of the blank screen.
    site.0.look_hold.hold(("t".into(), "ask".into()));
    assert!(site.0.look_hold.reached(30));
    let approval = AgentState::WaitingApproval(
        serde_json::from_value(serde_json::json!({
            "approval_id":"check", "summary":"Run tests?", "choices":[], "raw_box":"", "raised_at":1
        }))
        .unwrap(),
    );
    site.0.db.update_agent("t", "ask", |a| a.state = approval.clone()).unwrap();
    site.add("archive", false);
    site.add("busy", true);
    let before = ["swap", "keep", "ask", "busy"].map(|h| site.run_id(h));
    site.resume(true, "keep");
    let restarted = site.run_id("swap");
    assert_ne!(restarted, before[0]);
    assert_eq!(site.current("swap").manifest.provider_account.as_deref(), Some("new"));
    assert_eq!(site.run_id("keep"), before[1]);
    assert_eq!(site.current("ask").state, approval);
    for h in ["ask", "swap"] {
        assert!(site.0.db.list_undelivered_inbox("t", h).unwrap().is_empty());
    }
    site.run(restore(true));
    assert_eq!(site.run_id("swap"), restarted);
    assert_eq!(site.run_id("ask"), before[2]);
    assert_eq!(site.run_id("busy"), before[3]);
    assert!(site.0.ptys.get("t", "archive").is_none());
    for h in ["ask", "busy", "archive"] {
        assert_eq!(site.current(h).manifest.provider_account.as_deref(), Some("old"), "{h}");
    }
}

#[test]
fn a_refused_swap_keeps_the_account_and_run() {
    let site = Project::new();
    site.add("sam", true);
    site.run(drain(true));
    let id = site.run_id("sam");
    site.0
        .db
        .update_agent("t", "sam", |a| a.lineage.unsure = Some(olo_armada_proto::ConversationUnsure { reported: None, at_ms: now_ms(), why: "choose a conversation".into(), passed_over: false }))
        .unwrap();
    site.run(restore(true));
    assert_eq!(site.current("sam").manifest.provider_account.as_deref(), Some("old"));
    site.0.db.update_agent("t", "sam", |a| a.lineage.unsure = None).unwrap();
    std::fs::write(site.1.join("pool-clients.json"), r#"{"accounts_required":true}"#).unwrap();
    let refused = ask(&site.0, &CallerContext::operator(), restore(true));
    assert_eq!(refused.error_code.as_deref(), Some("account_hold"));
    assert_eq!(site.current("sam").manifest.provider_account.as_deref(), Some("old"));
    assert_eq!(site.run_id("sam"), id);
    assert!(matches!(site.current("sam").state, AgentState::Paused { .. }));
}

#[test]
fn a_swap_queued_behind_stop_cannot_undo_it() {
    let site = Project::new();
    site.add("sam", true);
    site.run(drain(true));
    let key = ("t".to_owned(), "sam".to_owned());
    let waiting = |n| site.0.runs_held.lock().unwrap().get(&key).is_some_and(|q| q.waiting.len() == n);
    std::thread::scope(|scope| {
        let held = site.0.hold_run_queued("t", "sam", RunWork::Drain);
        scope.spawn(|| site.run(Request::AgentStop { tree_id: "t".into(), handle: "sam".into(), tree_subtree: false }));
        until("Stop queued", 10, &|| waiting(1));
        scope.spawn(|| site.run(restore(true)));
        until("Restore queued second", 10, &|| waiting(2));
        drop(held);
    });
    assert_eq!(site.current("sam").state, AgentState::Stopped);
    assert_eq!(site.current("sam").manifest.provider_account.as_deref(), Some("old"));
    assert!(site.0.ptys.get("t", "sam").is_none());
}

#[test]
fn a_tag_removed_while_restore_waits_excludes_the_run() {
    let site = Project::new();
    site.add("sam", true);
    site.run(drain(false));
    let id = site.run_id("sam");
    site.0.db.update_agent("t", "sam", |a| a.manifest.tags.push("build".into())).unwrap();
    let mut request = restore(true);
    let Request::TreeRestore { selector, .. } = &mut request else { unreachable!() };
    selector.tag = Some("build".into());
    std::thread::scope(|scope| {
        let _held = site.0.hold_run_queued("t", "sam", RunWork::ChangeHarness);
        scope.spawn(|| site.run(request));
        let key = ("t".to_owned(), "sam".to_owned());
        until("Restore queued", 10, &|| site.0.runs_held.lock().unwrap().get(&key).is_some_and(|q| !q.waiting.is_empty()));
        site.0.db.update_agent("t", "sam", |a| a.manifest.tags.clear()).unwrap();
    });
    assert_eq!(site.run_id("sam"), id);
    assert_eq!(site.current("sam").manifest.provider_account.as_deref(), Some("old"));
    assert!(matches!(site.current("sam").state, AgentState::Draining { .. }));
}
