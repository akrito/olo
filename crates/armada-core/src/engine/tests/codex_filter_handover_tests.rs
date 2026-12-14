use super::*;
use crate::engine::codex_filter_handover::{Episode, Phase};
use olo_armada_proto::activity::{ActivityKind, ActivityState};
use olo_armada_proto::{AllowRule, ConversationChange, DeliveryStatus, TargetSelector};
use std::path::PathBuf;

const HANG_GUARD_SECS: u64 = 75;

const DAYBREAK_BANNER: &str = "\
ⓘ This content can't be shown
  We take extra care with some cybersecurity requests. If you're doing authorized security work, apply for Daybreak to get broader access.
  Learn more: https://help.openai.com/en/articles/20001326
  Apply for Daybreak: https://chatgpt.com/admin/status-and-access";

const RULED_PROMPT: &str = "\
────────────────────────────────────────────────────────────────────────────────
› Ask Codex to do anything
────────────────────────────────────────────────────────────────────────────────
  GPT-5.5 default · /made-up/work
  ← for agents · ? for shortcuts";

const FAKE_CODEX_FILTER: &str = r#"#!/usr/bin/python3
import json, os, select, sys, tty
from pathlib import Path

if "--version" in sys.argv:
    print("codex-cli 0.177.1")
    sys.exit(0)

work = Path.cwd()
run_file = work / "run-count"
run_num = int(run_file.read_text()) + 1 if run_file.exists() else 1
run_file.write_text(str(run_num))
(work / f"argv-{run_num}.json").write_text(json.dumps({
    "argv": sys.argv[1:],
    "custom_var": os.environ.get("CUSTOM_BUILD_VAR"),
    "codex_home": os.environ.get("CODEX_HOME"),
}))

rollout_fd = None
if "resume" not in sys.argv and os.environ.get("CODEX_HOME"):
    sdir = Path(os.environ["CODEX_HOME"]) / "sessions" / "2026" / "12" / "14"
    sdir.mkdir(parents=True, exist_ok=True)
    cid = f"019b0000-0000-7000-8000-000000000{run_num:03d}"
    rpath = sdir / f"rollout-2026-12-14T18-00-00-{cid}.jsonl"
    if not rpath.exists():
        rpath.write_text(json.dumps({"type": "session_meta", "payload": {"id": cid, "cwd": str(work)}}) + "\n")
    rollout_fd = open(rpath, "a", buffering=1)

tty.setraw(0)
os.write(1, b"\x1b[?2004h")
banner = (work / "banner.txt").read_text()
prompt_box = (work / "prompt.txt").read_text()
turn_seq = 0
open_turn = None

def write_rollout(obj):
    if rollout_fd is not None:
        rollout_fd.write(json.dumps(obj) + "\n")
        rollout_fd.flush()

def draw(screen):
    os.write(1, ("\x1b[2J\x1b[H" + "\r\n".join(screen.splitlines())).encode())

def read_cmd():
    cmd_path = work / f"cmd-{run_num}"
    if cmd_path.exists():
        cmd = cmd_path.read_text().strip()
        cmd_path.unlink()
        return cmd
    any_cmd = work / "cmd"
    if any_cmd.exists():
        cmd = any_cmd.read_text().strip()
        any_cmd.unlink()
        return cmd
    return None

def show(mode):
    global turn_seq, open_turn
    if mode == "prompt":
        draw("• Ready.\n\n" + prompt_box)
    elif mode == "banner":
        if open_turn is not None:
            write_rollout({"type": "event_msg", "payload": {"type": "turn_aborted", "turn_id": open_turn}})
            open_turn = None
        draw("› implement the parser fix\n\n" + banner + "\n\n" + prompt_box)
    elif mode == "banner-redraw":
        draw("› implement the parser fix (redrawn)\n\n" + banner + "\n\n" + prompt_box)
    elif mode == "banner-with-draft":
        draft_box = prompt_box.replace("› Ask Codex to do anything", "› unsent operator draft")
        draw("› implement the parser fix\n\n" + banner + "\n\n" + draft_box)
    elif mode == "banner-under-approval":
        draw(banner + "\n\nWould you like to run the following command?\n$ git status\n› 1. Yes, proceed (y)\n  2. No\n  Press enter to confirm or esc to cancel")
    elif mode == "banner-under-rate-menu":
        draw(banner + "\n\nApproaching rate limits\nSwitch to gpt-6-luna for lower credit usage?\n› 1. Switch to gpt-6-luna\n  2. Keep current model\n  3. Keep current model (never show again)\n  enter select · esc back")
    elif mode == "working":
        draw("› continuing\n\n• Working (2s • esc to interrupt)\n\n" + prompt_box)
    elif mode == "working-tool":
        draw("› reading transcript\n\n  ▸ Ran cat handover.txt\n\n• Working (3s • esc to interrupt)\n\n" + prompt_box)
    elif mode == "clean-done":
        tid = open_turn
        if tid is None:
            turn_seq += 1
            tid = f"t-{run_num}-{turn_seq}"
        open_turn = None
        write_rollout({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": tid, "last_agent_message": "Completed the requested step cleanly."}})
        draw("› continuing\n\n• Completed the requested step cleanly.\n  Worked for 2s • 12:30\n\n" + prompt_box)
    elif mode == "superseded":
        draw(banner + "\n\n› please continue\n\n• I'll continue.\n\n  ▸ Ran git status -sb\n\n• Working (14s • esc to interrupt)\n\n" + prompt_box)

init_path = work / f"init-{run_num}"
mode = init_path.read_text().strip() if init_path.exists() else "prompt"
show(mode)

buf = bytearray()
sub_count = 0
while True:
    cmd = read_cmd()
    if cmd is not None:
        if cmd == "quit":
            sys.exit(0)
        mode = cmd
        show(mode)
    if not select.select([0], [], [], 0.01)[0]:
        continue
    chunk = os.read(0, 4096)
    if not chunk:
        sys.exit(0)
    buf.extend(chunk)
    # Wait for Enter (\r); bracketed paste bodies contain \n before \x1b[201~ and \r.
    if b"\r" not in buf:
        if b"\x1b[201~" in buf:
            preview = bytes(buf).replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"").decode("utf-8", "replace").splitlines()[0]
            draw(prompt_box.replace("› Ask Codex to do anything", "› " + preview))
        continue
    raw = bytes(buf)
    buf.clear()
    cleaned = raw.replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"").decode("utf-8", "replace").strip()
    if not cleaned:
        continue
    sub_count += 1
    (work / f"submitted-{run_num}-{sub_count}.txt").write_text(cleaned)
    reply_mode_path = work / f"on-submit-{run_num}-{sub_count}"
    next_mode = reply_mode_path.read_text().strip() if reply_mode_path.exists() else "working"
    mode = next_mode
    if mode in ("working", "working-tool-then-banner"):
        turn_seq += 1
        open_turn = f"t-{run_num}-{turn_seq}"
        write_rollout({"type": "event_msg", "payload": {"type": "user_message", "message": cleaned}})
        write_rollout({"type": "event_msg", "payload": {"type": "task_started", "turn_id": open_turn}})
    if mode == "working":
        draw("› " + cleaned.splitlines()[0] + "\n\n• Working (1s • esc to interrupt)\n\n" + prompt_box)
    elif mode == "working-tool-then-banner":
        draw("› " + cleaned.splitlines()[0] + "\n\n  ▸ Ran cat transcript.txt\n\n• Working (1s • esc to interrupt)\n\n" + prompt_box)
    else:
        show(mode)
"#;

struct FilterRig {
    eng: Arc<ArmadaEngine>,
    dir: TestDir,
    work: PathBuf,
    codex_home: PathBuf,
    home: PathBuf,
    run: PathBuf,
    fake: PathBuf,
}

impl FilterRig {
    fn new() -> Self {
        let dir = short_test_dir("cfh");
        let work = dir.join("work");
        let home = dir.join("home");
        let run = dir.join("run");
        let codex_home = dir.join("codex");
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::write(work.join("banner.txt"), DAYBREAK_BANNER).unwrap();
        std::fs::write(work.join("prompt.txt"), RULED_PROMPT).unwrap();
        let fake = write_fake_script(&work, "fake-codex", FAKE_CODEX_FILTER);
        let eng = ArmadaEngine::open_in(dir.join("state"), dir.join("daemon"), home.clone(), "dana".into(), run.clone()).unwrap();
        eng.agy_auth.override_cli(CliKind::Codex, fake.clone());
        eng.db
            .upsert_tree(&serde_json::from_value(serde_json::json!({
                "tree_id": "site",
                "name": "Site",
                "root_cwd": work,
                "owner_role_handle": "lead"
            }))
            .unwrap())
            .unwrap();
        let mut lead = AgentManifest::minimal("site", "lead", CliKind::Codex, work.to_string_lossy());
        lead.role = Some("lead".into());
        eng.db.upsert_agent(&lead).unwrap();
        Self { eng, dir, work, codex_home, home, run, fake }
    }

    fn reopen_engine(&mut self) {
        // Stop live PTYs first so the recreated engine simulates a daemon restart
        // reading the persisted SQLite state cleanly without orphaned processes.
        let _ = ask(&self.eng, &CallerContext::operator(), Request::AgentStop { tree_id: "site".into(), handle: "builder".into(), tree_subtree: false });
        let eng = ArmadaEngine::open_in(self.dir.join("state"), self.dir.join("daemon"), self.home.clone(), "dana".into(), self.run.clone()).unwrap();
        eng.agy_auth.override_cli(CliKind::Codex, self.fake.clone());
        self.eng = eng;
    }

    fn seed_rollout(&self, conv_id: &str, lines: &[serde_json::Value]) -> PathBuf {
        let dir = self.codex_home.join("sessions/2026/12/14");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-2026-12-14T18-00-00-{conv_id}.jsonl"));
        let mut body = String::new();
        for line in lines {
            body.push_str(&serde_json::to_string(line).unwrap());
            body.push('\n');
        }
        std::fs::write(&path, body).unwrap();
        path
    }

    fn builder_manifest(&self) -> AgentManifest {
        let mut manifest = AgentManifest::minimal("site", "builder", CliKind::Codex, self.work.to_string_lossy());
        manifest.parent_handle = Some("lead".into());
        manifest.model = Some("gpt-6.3-astra".into());
        manifest.effort = Some(Effort::XHigh);
        manifest.flags = vec!["--search".into()];
        manifest.provider_account = Some("acct-primary".into());
        manifest.env.insert("CODEX_HOME".into(), self.codex_home.to_string_lossy().into_owned());
        manifest.env.insert("CUSTOM_BUILD_VAR".into(), "keep-me".into());
        manifest.policy.auto_approve = true;
        manifest.policy.auto_approve_after_secs = 2;
        manifest.policy.auto_allow = vec![AllowRule { command_prefix: Some("cargo check".into()), ..Default::default() }];
        manifest.policy.allow_token_pool = false;
        manifest.policy.account_mcp = true;
        manifest.policy.keep_going = true;
        manifest.policy.keep_going_after_minutes = 5;
        manifest.policy.keep_going_in_a_row = 3;
        manifest.policy.keep_going_message = Some("Keep working on tests.".into());
        manifest
    }

    fn start_builder(&self, manifest: AgentManifest) {
        let reply = ask(&self.eng, &CallerContext::operator(), Request::AgentUpsert { manifest, start_now: true });
        assert!(reply.ok, "start_builder failed: {:?}", reply.error);
        until("builder PTY alive", HANG_GUARD_SECS, &|| self.eng.ptys.get("site", "builder").is_some_and(|s| s.is_alive()));
    }

    fn send_cmd(&self, run: usize, cmd: &str) {
        // Atomic write+rename so FAKE_CODEX_FILTER's 10ms poll can never read a
        // 0-byte truncated file between open() and write() and unlink the command.
        let tmp = self.work.join(format!(".cmd-{run}.tmp"));
        let dst = self.work.join(format!("cmd-{run}"));
        std::fs::write(&tmp, cmd).unwrap();
        std::fs::rename(&tmp, &dst).unwrap();
    }

    fn human_send(&self, text: &str, pin: bool) -> SendReceipt {
        let reply = ask(
            &self.eng,
            &CallerContext::operator(),
            Request::Send {
                selector: TargetSelector { tree_id: "site".into(), handles: vec!["builder".into()], ..Default::default() },
                text: text.into(),
                envelope: MessageEnvelope::Human {
                    user: UserIdentity { handle: "dana".into(), display_name: "Dana".into(), email: String::new(), auth_level: AuthLevel::LocalPeer { uid: 1000 } },
                    place: None,
                },
                pin,
                place: None,
                about: None,
                files: Vec::new(),
            },
        );
        assert!(reply.ok, "human_send failed: {:?}", reply.error);
        match reply.data {
            Some(ResponseData::Receipts(mut rs)) => rs.remove(0),
            other => panic!("unexpected send reply: {other:?}"),
        }
    }

    fn peer_send(&self, text: &str) -> SendReceipt {
        let lead = agent_caller(&self.eng, "site", "lead");
        let reply = ask(
            &self.eng,
            &lead,
            Request::Send {
                selector: TargetSelector { tree_id: "site".into(), handles: vec!["builder".into()], ..Default::default() },
                text: text.into(),
                envelope: MessageEnvelope::Peer {
                    sender_agent: "lead".into(),
                    sender_tree: "site".into(),
                    sender_session_id: String::new(),
                    msg_id: new_id(),
                    reply_to: None,
                },
                pin: false,
                place: None,
                about: None,
                files: Vec::new(),
            },
        );
        assert!(reply.ok, "peer_send failed: {:?}", reply.error);
        match reply.data {
            Some(ResponseData::Receipts(mut rs)) => rs.remove(0),
            other => panic!("unexpected peer send reply: {other:?}"),
        }
    }

    fn filter_notices(&self) -> Vec<ArmadaEvent> {
        events_of(&self.eng, EventKind::DaemonNotice).into_iter().filter(|e| e.payload.get("codex_filter_handover").is_some()).collect()
    }

    fn episode(&self) -> Option<Episode> {
        let ag = self.eng.db.get_agent("site", "builder").ok()?;
        self.eng.codex_filter_episode("site", "builder", &ag.agent_id)
    }
}

#[test]
fn first_trigger_starts_fresh_codex_session_preserving_settings_inbox_and_reminders() {
    let rig = FilterRig::new();
    let conv1 = "019b0000-0000-7000-8000-000000000001";
    let native = rig.seed_rollout(
        conv1,
        &[
            serde_json::json!({"type": "session_meta", "payload": {"id": conv1, "cwd": rig.work.to_string_lossy()}}),
            serde_json::json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": "t1"}}),
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Fix parser edge case"}]}}),
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "phase": "final_answer", "content": [{"type": "output_text", "text": "Investigating parser module."}]}}),
            serde_json::json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": "t1", "last_agent_message": "Investigating parser module."}}),
        ],
    );
    let mut manifest = rig.builder_manifest();
    manifest.conversation_id = Some(conv1.into());
    std::fs::write(rig.work.join("init-1"), "prompt").unwrap();
    rig.start_builder(manifest);
    let old_pty = rig.eng.ptys.get("site", "builder").unwrap().pty_id.clone();

    // Seed a standing reminder (pinned) and a queued inbox message before triggering the filter banner.
    let reminder_item = rig
        .eng
        .db
        .add_entry_of(
            "site",
            "builder",
            "Always run unit tests before replying.",
            &MessageEnvelope::Human {
                user: UserIdentity { handle: "dana".into(), display_name: "Dana".into(), email: String::new(), auth_level: AuthLevel::LocalPeer { uid: 1000 } },
                place: None,
            },
            true,
            InboxKind::Reminder,
            None,
            &crate::db::EntryOf::default(),
        )
        .unwrap();
    // Mark reminder already delivered once in run 1 so it stays pinned as a standing reminder.
    rig.eng.db.confirm_given(std::slice::from_ref(&reminder_item.id)).unwrap();

    // Hold run 1 behind a draft while queueing an ordinary message so the message stays
    // queued in SQLite right up to the moment the live Daybreak banner triggers handover.
    rig.send_cmd(1, "banner-with-draft");
    until("run 1 shows draft holding inbox", HANG_GUARD_SECS, &|| {
        rig.eng.ptys.get("site", "builder").is_some_and(|s| s.active_bottom_text(u16::MAX).contains("unsent operator draft"))
    });
    let queued_msg = rig
        .eng
        .db
        .add_entry_of(
            "site",
            "builder",
            "Queued follow-up task after handover.",
            &MessageEnvelope::Peer {
                sender_agent: "lead".into(),
                sender_tree: "site".into(),
                sender_session_id: String::new(),
                msg_id: new_id(),
                reply_to: None,
            },
            false,
            InboxKind::Message,
            None,
            &crate::db::EntryOf::default(),
        )
        .unwrap();
    assert!(rig.eng.db.list_undelivered_inbox("site", "builder").unwrap().iter().any(|i| i.id == queued_msg.id));

    // Clear the draft so the live Daybreak cybersecurity banner triggers handover on run 1.
    std::fs::write(rig.work.join("init-2"), "prompt").unwrap();
    std::fs::write(rig.work.join("on-submit-2-1"), "working").unwrap();
    rig.send_cmd(1, "banner");

    // Verify a fresh Codex run starts (run 2, different PTY, no `resume` argument).
    until("fresh Codex run 2 started", HANG_GUARD_SECS, &|| {
        rig.work.join("argv-2.json").exists() && rig.eng.ptys.get("site", "builder").is_some_and(|s| s.pty_id != old_pty && s.is_alive())
    });
    let argv2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(rig.work.join("argv-2.json")).unwrap()).unwrap();
    let args: Vec<String> = serde_json::from_value(argv2["argv"].clone()).unwrap();
    assert!(!args.iter().any(|a| a == "resume"), "fresh session must not pass resume: {args:?}");
    assert_eq!(argv2["custom_var"], "keep-me", "custom env must be preserved");

    // Verify all Codex settings preserved identically on stored manifest, with fresh lineage.
    let stored = rig.eng.db.get_agent("site", "builder").unwrap();
    assert_eq!(stored.manifest.cli, CliKind::Codex);
    assert_eq!(stored.manifest.model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(stored.manifest.effort, Some(Effort::XHigh));
    assert_eq!(stored.manifest.flags, vec!["--search".to_owned()]);
    assert_eq!(stored.manifest.provider_account.as_deref(), Some("acct-primary"));
    assert_eq!(stored.manifest.env.get("CUSTOM_BUILD_VAR").map(String::as_str), Some("keep-me"));
    assert!(stored.manifest.policy.auto_approve);
    assert_eq!(stored.manifest.policy.auto_allow.len(), 1);
    assert!(!stored.manifest.policy.allow_token_pool);
    assert!(stored.manifest.policy.account_mcp);
    assert!(stored.manifest.policy.keep_going);
    assert_eq!(stored.manifest.policy.keep_going_after_minutes, 5);
    assert_eq!(stored.manifest.policy.keep_going_in_a_row, 3);
    assert_eq!(stored.manifest.policy.keep_going_message.as_deref(), Some("Keep working on tests."));
    assert_eq!(stored.manifest.conversation_id, None);
    let left = stored.lineage.left.last().expect("previous conversation recorded in lineage.left");
    assert_eq!(left.id, conv1);
    assert_eq!(left.via, ConversationChange::New);
    let plain_copy = left.plain_copy.as_deref().expect("plain-text transcript copy path recorded");
    assert!(std::path::Path::new(plain_copy).is_file(), "plain-text copy must exist on disk: {plain_copy}");
    assert!(std::fs::read_to_string(plain_copy).unwrap().contains("Fix parser edge case"));

    // Wait for the handover prompt to be delivered FIRST to run 2.
    until("handover prompt delivered to run 2", HANG_GUARD_SECS, &|| rig.work.join("submitted-2-1.txt").exists());
    let handover_text = std::fs::read_to_string(rig.work.join("submitted-2-1.txt")).unwrap();
    assert!(handover_text.contains("[Olo Agent Armada: session handover; id "), "neutral daemon handover header expected: {handover_text}");
    assert!(handover_text.contains(&native.display().to_string()), "must include native transcript path: {handover_text}");
    assert!(handover_text.contains(plain_copy), "must include plain-text copy path: {handover_text}");
    assert!(handover_text.contains("Always run unit tests before replying."), "must preserve standing reminders: {handover_text}");
    let lower = handover_text.to_ascii_lowercase();
    for forbidden in ["filter", "safety", "cybersecurity", "daybreak", "content can't be shown", "blocked"] {
        assert!(!lower.contains(forbidden), "handover prompt must never mention {forbidden:?}: {handover_text}");
    }

    // Complete handover turn cleanly, then verify the queued inbox message is preserved and delivered second.
    rig.send_cmd(2, "clean-done");
    until("queued follow-up message delivered after handover", HANG_GUARD_SECS, &|| rig.work.join("submitted-2-2.txt").exists());
    let second_text = std::fs::read_to_string(rig.work.join("submitted-2-2.txt")).unwrap();
    assert!(second_text.contains("Queued follow-up task after handover."), "queued message must be preserved: {second_text}");
    assert!(second_text.contains(&queued_msg.id), "queued message id must match: {second_text}");

    // Verify DaemonNotice and Activity timeline recorded the automatic handover.
    let notices = rig.filter_notices();
    assert!(notices.iter().any(|e| e.payload["codex_filter_handover"] == "handover"), "expected handover notice: {notices:?}");
    let activity = activity_of_tree(&rig.eng, "site");
    assert!(
        activity.iter().any(|(kind, line, _)| *kind == ActivityKind::Agent && line.contains("fresh Codex session")),
        "expected Agent Activity item for handover: {activity:?}"
    );
}

#[test]
fn second_trigger_before_rearm_stops_for_human_never_loops_and_allows_human_intervention() {
    let rig = FilterRig::new();
    std::fs::write(rig.work.join("init-1"), "banner").unwrap();
    std::fs::write(rig.work.join("init-2"), "prompt").unwrap();
    // Simulate run 2 running a tool on the handover turn, then stopping on the banner again.
    std::fs::write(rig.work.join("on-submit-2-1"), "working-tool-then-banner").unwrap();
    rig.start_builder(rig.builder_manifest());

    // Wait for run 2 to start and receive the handover prompt.
    until("run 2 received handover", HANG_GUARD_SECS, &|| rig.work.join("submitted-2-1.txt").exists());
    let run2_pty = rig.eng.ptys.get("site", "builder").unwrap().pty_id.clone();
    until("run 2 working on handover turn", HANG_GUARD_SECS, &|| matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working));

    // Trigger the Daybreak banner again DURING the handover turn (even after tool work).
    rig.send_cmd(2, "banner");
    until("builder stopped in ContentFiltered", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::ContentFiltered { .. })
    });

    let stopped_ag = rig.eng.db.get_agent("site", "builder").unwrap();
    assert!(stopped_ag.state.needs_attention(), "ContentFiltered must raise needs_attention()");
    assert_eq!(rig.eng.ptys.get("site", "builder").unwrap().pty_id, run2_pty, "must never restart a second time");
    assert!(!rig.work.join("argv-3.json").exists(), "must never spawn run 3");
    assert_eq!(rig.episode().map(|e| e.phase), Some(Phase::StoppedForHuman));

    let stopped_notices = || rig.filter_notices().into_iter().filter(|e| e.payload["codex_filter_handover"] == "stopped").count();
    assert_eq!(stopped_notices(), 1, "expected exactly one stopped DaemonNotice");
    let activity_open = || {
        activity_of_tree(&rig.eng, "site")
            .into_iter()
            .any(|(kind, line, st)| kind == ActivityKind::WantsYou && st == ActivityState::Open && line.contains("capped at 1"))
    };
    assert!(activity_open(), "expected open WantsYou Activity item on repeat stop: {:?}", activity_of_tree(&rig.eng, "site"));

    // Redrawing the banner must not emit duplicate notices or spawn another retry.
    rig.send_cmd(2, "banner-redraw");
    until("banner redraw visible on PTY", HANG_GUARD_SECS, &|| {
        rig.eng.ptys.get("site", "builder").is_some_and(|s| s.active_bottom_text(u16::MAX).contains("(redrawn)"))
    });
    assert_eq!(stopped_notices(), 1, "redraws must not duplicate stopped notices");
    assert!(!rig.work.join("argv-3.json").exists(), "redraws must never spawn run 3");

    // While in StoppedForHuman, typing or holding a draft over the standing banner
    // must keep ContentFiltered steady (no flicker back to Idle that drops peer holds).
    rig.send_cmd(2, "banner-with-draft");
    until("draft over standing banner visible", HANG_GUARD_SECS, &|| {
        rig.eng.ptys.get("site", "builder").is_some_and(|s| s.active_bottom_text(u16::MAX).contains("unsent operator draft"))
    });
    let sess2 = rig.eng.ptys.get("site", "builder").unwrap();
    let ag_draft = rig.eng.db.get_agent("site", "builder").unwrap();
    let mut next_draft = AgentState::Idle;
    assert_eq!(
        rig.eng.watch_codex_filter(&ag_draft, &sess2, &sess2.active_bottom_text(u16::MAX), &mut next_draft, false),
        codex_filter_handover::WatchOutcome::Continue
    );
    assert!(matches!(next_draft, AgentState::ContentFiltered { .. }), "StoppedForHuman must stay ContentFiltered while drafting: {next_draft:?}");
    assert!(matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::ContentFiltered { .. }));

    // Clear the draft back to the live banner before testing peer hold and human intervention.
    rig.send_cmd(2, "banner");
    until("banner restored without draft", HANG_GUARD_SECS, &|| {
        rig.eng.ptys.get("site", "builder").is_some_and(|s| !s.active_bottom_text(u16::MAX).contains("unsent operator draft"))
    });

    // Peer messages must stay queued in inbox while StoppedForHuman.
    let peer_receipt = rig.peer_send("Peer message should wait for human.");
    assert_eq!(peer_receipt.status, DeliveryStatus::StoredInInbox, "peer message must stay queued while ContentFiltered");
    assert!(!rig.work.join("submitted-2-2.txt").exists(), "peer message must not be typed into ContentFiltered PTY");

    // Direct human messages MUST NOT be held back while StoppedForHuman.
    std::fs::write(rig.work.join("on-submit-2-2"), "working").unwrap();
    let human_receipt = rig.human_send("Human intervention: continue with step 2.", false);
    assert_ne!(human_receipt.status, DeliveryStatus::HeldWaitingApproval);
    until("human intervention message delivered to run 2", HANG_GUARD_SECS, &|| rig.work.join("submitted-2-2.txt").exists());
    let human_typed = std::fs::read_to_string(rig.work.join("submitted-2-2.txt")).unwrap();
    assert!(human_typed.contains("Human intervention: continue with step 2."), "human message must reach PTY: {human_typed}");

    // Completing the human intervention turn cleanly clears the episode, allows the
    // previously-held peer message to deliver, and flips Activity to Answered.
    until("builder working after human intervention confirmed", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working)
            && rig.episode().is_some_and(|e| e.saw_human_intervention)
    });
    std::fs::write(rig.work.join("on-submit-2-3"), "working").unwrap();
    rig.send_cmd(2, "clean-done");
    until("episode cleared and held peer message delivered after human recovery", HANG_GUARD_SECS, &|| {
        rig.episode().is_none() && rig.work.join("submitted-2-3.txt").exists()
    });
    let peer_delivered = std::fs::read_to_string(rig.work.join("submitted-2-3.txt")).unwrap();
    assert!(peer_delivered.contains("Peer message should wait for human."), "held peer message must deliver after recovery: {peer_delivered}");
    rig.send_cmd(2, "clean-done");
    until("builder returns Idle after held peer message", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Idle)
    });
    let activity = activity_of_tree(&rig.eng, "site");
    assert!(
        activity.iter().any(|(kind, line, st)| *kind == ActivityKind::WantsYou && *st == ActivityState::Answered && line.contains("capped at 1")),
        "WantsYou item should flip to Answered after clean recovery: {activity:?}"
    );
}

#[test]
fn persisted_claim_survives_daemon_restart_and_prevents_second_retry() {
    let mut rig = FilterRig::new();
    std::fs::write(rig.work.join("init-1"), "banner").unwrap();
    std::fs::write(rig.work.join("init-2"), "prompt").unwrap();
    rig.start_builder(rig.builder_manifest());

    // Wait for first handover to complete and persist HandoverPending/AwaitingSubstantiveWork.
    until("first handover persisted", HANG_GUARD_SECS, &|| {
        rig.work.join("submitted-2-1.txt").exists() && rig.episode().is_some()
    });
    let ep_before = rig.episode().expect("episode persisted before restart");
    assert!(matches!(ep_before.phase, Phase::HandoverPending | Phase::AwaitingSubstantiveWork));

    // Simulate full daemon restart by opening a fresh ArmadaEngine against the same SQLite DB.
    rig.reopen_engine();
    assert!(rig.episode().is_some(), "persisted claim must survive daemon restart");

    // Start builder in the restarted daemon and immediately show the Daybreak banner again.
    std::fs::write(rig.work.join("init-3"), "banner").unwrap();
    let started = ask(&rig.eng, &CallerContext::operator(), Request::AgentStart { tree_id: "site".into(), handle: "builder".into() });
    assert!(started.ok, "{:?}", started.error);
    until("restarted daemon stops in ContentFiltered instead of retrying", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::ContentFiltered { .. })
    });
    assert!(!rig.work.join("argv-4.json").exists(), "restarted daemon must never retry a second time");
    assert_eq!(rig.episode().map(|e| e.phase), Some(Phase::StoppedForHuman));
}

#[test]
fn keep_going_is_suppressed_without_altering_settings_or_counters() {
    let rig = FilterRig::new();
    let mut manifest = rig.builder_manifest();
    manifest.policy.keep_going = true;
    manifest.policy.keep_going_after_minutes = 1;
    manifest.policy.keep_going_in_a_row = 3;
    manifest.policy.keep_going_message = Some("Keep going custom text.".into());
    std::fs::write(rig.work.join("init-1"), "banner").unwrap();
    std::fs::write(rig.work.join("init-2"), "prompt").unwrap();
    std::fs::write(rig.work.join("on-submit-2-1"), "working").unwrap();
    // Seed an existing non-zero Keep It Going counter in daemon_meta BEFORE starting
    // builder so view_of's cache loads the seeded counter and Run 1 opens straight on
    // the filter banner without an unfiltered Idle tick first.
    let seeded_meta = serde_json::json!({
        "session": "prev-session",
        "row": 2,
        "said_at": 1_700_000_000_000_i64,
        "worked_at": 1_699_999_900_000_i64,
        "heard_at": 1_699_999_800_000_i64,
        "rested": false
    })
    .to_string();
    rig.eng.db.set_meta("keep_going/site/builder", Some(&seeded_meta)).unwrap();

    // Hold clock before starting Run 1 on the Daybreak banner.
    rig.eng.hold_clock();
    rig.start_builder(manifest);
    until("run 2 received handover prompt and confirmed delivered", HANG_GUARD_SECS, &|| {
        rig.work.join("submitted-2-1.txt").exists()
            && rig.episode().is_some_and(|e| e.phase == Phase::AwaitingSubstantiveWork)
            && matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working)
    });

    // Finish handover turn cleanly (still NOT rearmed!) and advance clock well past keep_going_after_minutes.
    rig.send_cmd(2, "clean-done");
    until("run 2 idle with handover_turn_completed", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Idle)
            && rig.episode().is_some_and(|e| e.handover_turn_completed)
    });
    rig.eng.turn_clock(600_000);
    // Trigger a redraw tick so watcher runs Keep It Going evaluation with the advanced clock.
    rig.send_cmd(2, "prompt");
    until("watcher processed prompt redraw", HANG_GUARD_SECS, &|| {
        rig.eng.ptys.get("site", "builder").is_some_and(|s| s.active_bottom_text(u16::MAX).contains("• Ready."))
    });

    // Verify zero KeepGoing nudges were queued and counters/settings are untouched.
    let kg_items: Vec<_> = rig.eng.db.list_inbox("site", "builder", false).unwrap().into_iter().filter(|i| i.kind == InboxKind::KeepGoing).collect();
    assert!(kg_items.is_empty(), "Keep It Going must be suppressed during active episode: {kg_items:?}");
    assert_eq!(rig.eng.db.get_meta("keep_going/site/builder").unwrap().as_deref(), Some(seeded_meta.as_str()), "keep_going counter in daemon_meta must remain unchanged");

    // Now hit a second filter banner -> StoppedForHuman, advance clock again, verify still untouched.
    rig.send_cmd(2, "banner");
    until("builder stopped for human", HANG_GUARD_SECS, &|| matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::ContentFiltered { .. }));
    rig.eng.turn_clock(600_000);
    rig.send_cmd(2, "banner-redraw");
    until("redrawn after repeat stop", HANG_GUARD_SECS, &|| {
        rig.eng.ptys.get("site", "builder").is_some_and(|s| s.active_bottom_text(u16::MAX).contains("(redrawn)"))
    });

    let kg_items: Vec<_> = rig.eng.db.list_inbox("site", "builder", false).unwrap().into_iter().filter(|i| i.kind == InboxKind::KeepGoing).collect();
    assert!(kg_items.is_empty(), "Keep It Going must stay suppressed after repeat stop: {kg_items:?}");
    assert_eq!(rig.eng.db.get_meta("keep_going/site/builder").unwrap().as_deref(), Some(seeded_meta.as_str()), "keep_going counter must stay untouched after repeat stop");
    let ag = rig.eng.db.get_agent("site", "builder").unwrap();
    assert!(ag.manifest.policy.keep_going && ag.manifest.policy.keep_going_after_minutes == 1 && ag.manifest.policy.keep_going_in_a_row == 3);
    assert_eq!(ag.manifest.policy.keep_going_message.as_deref(), Some("Keep going custom text."));
}

#[test]
fn rearm_requires_independent_work_after_handover_and_manual_session_reset_clears_episode() {
    let rig = FilterRig::new();
    std::fs::write(rig.work.join("init-1"), "banner").unwrap();
    std::fs::write(rig.work.join("init-2"), "prompt").unwrap();
    std::fs::write(rig.work.join("on-submit-2-1"), "working").unwrap();
    rig.start_builder(rig.builder_manifest());

    until("run 2 received handover and confirmed delivered", HANG_GUARD_SECS, &|| {
        rig.work.join("submitted-2-1.txt").exists()
            && rig.episode().is_some_and(|e| e.phase == Phase::AwaitingSubstantiveWork)
            && matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working)
    });

    // Completing the handover prompt itself must NOT rearm the episode.
    rig.send_cmd(2, "clean-done");
    until("handover turn marked completed while episode stays armed", HANG_GUARD_SECS, &|| {
        rig.episode().is_some_and(|e| e.phase == Phase::AwaitingSubstantiveWork && e.handover_turn_completed)
    });

    // Deliver an independent message and finish its turn cleanly -> episode rearms!
    std::fs::write(rig.work.join("on-submit-2-2"), "working").unwrap();
    let _ = rig.peer_send("Independent task: run formatter.");
    until("independent message delivered to run 2", HANG_GUARD_SECS, &|| rig.work.join("submitted-2-2.txt").exists());
    until("run 2 working on confirmed independent task", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working)
            && rig.episode().is_some_and(|e| e.independent_msg_id.is_some())
    });
    rig.send_cmd(2, "clean-done");
    until("episode rearmed after independent work completed", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Idle) && rig.episode().is_none()
    });

    // Because the episode rearmed, a later unrelated filter banner gets one clean fresh-session retry (run 3).
    std::fs::write(rig.work.join("init-3"), "prompt").unwrap();
    rig.send_cmd(2, "banner");
    until("rearmed agent starts fresh run 3 and delivers handover", HANG_GUARD_SECS, &|| {
        rig.work.join("argv-3.json").exists() && rig.work.join("submitted-3-1.txt").exists()
    });
    until("run 3 handover confirmed delivered", HANG_GUARD_SECS, &|| !rig.eng.db.handover_pending("site", "builder").unwrap());
    assert!(rig.episode().is_some());

    // A manual SessionUse by a person clears the open episode cleanly.
    let _ = ask(&rig.eng, &CallerContext::operator(), Request::AgentStop { tree_id: "site".into(), handle: "builder".into(), tree_subtree: false });
    let reset = ask(&rig.eng, &CallerContext::operator(), Request::SessionUse { tree_id: "site".into(), handle: "builder".into(), conversation_id: None, conversation_cli: None });
    assert!(reset.ok, "{:?}", reset.error);
    assert!(rig.episode().is_none(), "manual SessionUse must clear open episode");

    // Direct human terminal input (PtyWrite) while in StoppedForHuman followed by a clean turn
    // also clears the episode cleanly.
    std::fs::write(rig.work.join("init-4"), "banner").unwrap();
    std::fs::write(rig.work.join("init-5"), "prompt").unwrap();
    std::fs::write(rig.work.join("on-submit-5-1"), "working").unwrap();
    assert!(ask(&rig.eng, &CallerContext::operator(), Request::AgentStart { tree_id: "site".into(), handle: "builder".into() }).ok);
    until("run 5 started and received handover", HANG_GUARD_SECS, &|| rig.work.join("submitted-5-1.txt").exists());
    until("run 5 working", HANG_GUARD_SECS, &|| matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working));
    rig.send_cmd(5, "banner");
    until("run 5 stopped in ContentFiltered", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::ContentFiltered { .. })
    });
    std::fs::write(rig.work.join("on-submit-5-2"), "working").unwrap();
    let pty_write = ask(
        &rig.eng,
        &CallerContext::operator(),
        Request::PtyInput {
            tree_id: "site".into(),
            handle: "builder".into(),
            bytes: b"continue from terminal\r".to_vec(),
            writer: None,
            seq: 0,
            typed: true,
            pty_id: None,
            keys: Vec::new(),
        },
    );
    assert!(pty_write.ok, "human terminal input must not be blocked in ContentFiltered: {:?}", pty_write.error);
    until("run 5 received terminal input and started working", HANG_GUARD_SECS, &|| {
        rig.work.join("submitted-5-2.txt").exists() && matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working)
    });
    rig.send_cmd(5, "clean-done");
    until("terminal intervention clean turn clears episode", HANG_GUARD_SECS, &|| {
        matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Idle) && rig.episode().is_none()
    });

    // A manual harness change by a person while StoppedForHuman also clears the episode cleanly.
    let conv5 = "019b0000-0000-7000-8000-000000000005";
    let path5 = rig.seed_rollout(conv5, &[serde_json::json!({"type": "session_meta", "payload": {"id": conv5, "cwd": rig.work.to_string_lossy()}})]);
    rig.eng
        .db
        .update_agent("site", "builder", |a| {
            a.lineage.conversation_id = Some(conv5.into());
            a.lineage.transcript_path = Some(path5.to_string_lossy().into_owned());
        })
        .unwrap();
    let ag = rig.eng.db.get_agent("site", "builder").unwrap();
    rig.eng
        .db
        .set_meta(
            "codex_filter_handover/site/builder",
            Some(
                &serde_json::to_string(&Episode {
                    agent_id: ag.agent_id.clone(),
                    phase: Phase::StoppedForHuman,
                    claimed_at_ms: 1,
                    source_conversation_id: None,
                    handover_msg_id: None,
                    handover_turn_completed: false,
                    independent_msg_id: None,
                    saw_human_intervention: false,
                    detail: Some("test".into()),
                    stop_notice_emitted: true,
                })
                .unwrap(),
            ),
        )
        .unwrap();
    assert!(rig.episode().is_some());
    let fake_pi = write_fake_script(&rig.work, "fake-pi", "#!/bin/sh\nsleep 30\n");
    rig.eng.agy_auth.override_cli(CliKind::Pi, fake_pi);
    let choice = olo_armada_proto::harness_change::HarnessChoice {
        cli: CliKind::Pi,
        model: None,
        effort: olo_armada_proto::harness_change::HarnessEffort::Default,
    };
    let prev_reply = ask(&rig.eng, &CallerContext::operator(), Request::AgentHarnessPreview { tree_id: "site".into(), handle: "builder".into(), choice: choice.clone() });
    assert!(prev_reply.ok, "{:?}", prev_reply.error);
    let Some(ResponseData::HarnessPreview(preview)) = prev_reply.data else { panic!("expected preview") };
    let change_reply = ask(
        &rig.eng,
        &CallerContext::operator(),
        Request::AgentHarnessChange { tree_id: "site".into(), handle: "builder".into(), choice, confirmed: preview, restart_now: false },
    );
    assert!(change_reply.ok, "manual harness change failed: {:?}", change_reply.error);
    assert!(rig.episode().is_none(), "manual harness change must clear open episode");
}

#[test]
fn exclusions_prevent_automatic_handover() {
    // 1. Read-only fork: no handover, surfaces ContentFiltered without restarting.
    {
        let rig = FilterRig::new();
        std::fs::write(rig.work.join("init-1"), "banner").unwrap();
        let manifest = rig.builder_manifest();
        let reply = ask(&rig.eng, &CallerContext::operator(), Request::AgentUpsert { manifest, start_now: false });
        assert!(reply.ok);
        rig.eng.db.update_agent("site", "builder", |a| a.lineage.read_only_fork = true).unwrap();
        assert!(ask(&rig.eng, &CallerContext::operator(), Request::AgentStart { tree_id: "site".into(), handle: "builder".into() }).ok);
        until("read-only fork lands in ContentFiltered without handover", HANG_GUARD_SECS, &|| {
            matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::ContentFiltered { .. })
        });
        assert!(!rig.work.join("argv-2.json").exists(), "read-only fork must never restart");
        assert!(rig.episode().is_none(), "read-only fork must never claim an episode");
    }

    // 2. Personal terminal: watcher ignores screen completely, no handover.
    {
        let rig = FilterRig::new();
        std::fs::write(rig.work.join("init-1"), "banner").unwrap();
        let manifest = rig.builder_manifest();
        assert!(ask(&rig.eng, &CallerContext::operator(), Request::AgentUpsert { manifest, start_now: false }).ok);
        rig.eng.db.update_agent("site", "builder", |a| a.lineage.opened_by_person = true).unwrap();
        assert!(ask(&rig.eng, &CallerContext::operator(), Request::AgentStart { tree_id: "site".into(), handle: "builder".into() }).ok);
        until("personal terminal started", HANG_GUARD_SECS, &|| {
            rig.eng.ptys.get("site", "builder").is_some_and(|s| s.active_bottom_text(u16::MAX).contains("Daybreak"))
        });
        assert!(!rig.work.join("argv-2.json").exists(), "personal terminal must never trigger handover");
        assert!(rig.episode().is_none());
    }

    // 3. Active draft, active typing, standing approval, standing rate-limit menu, superseded banner,
    //    paused/draining, already-pending handover, and open rollout turn.
    {
        let rig = FilterRig::new();
        let conv = "019b0000-0000-7000-8000-000000000099";
        let rollout = rig.seed_rollout(
            conv,
            &[serde_json::json!({"type": "session_meta", "payload": {"id": conv, "cwd": rig.work.to_string_lossy()}})],
        );
        let mut manifest = rig.builder_manifest();
        manifest.conversation_id = Some(conv.into());
        std::fs::write(rig.work.join("init-1"), "prompt").unwrap();
        rig.start_builder(manifest);
        let sess = rig.eng.ptys.get("site", "builder").unwrap();
        until("builder settled at prompt", HANG_GUARD_SECS, &|| {
            matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Idle)
        });

        // Append a live task_started to the rollout so TurnRecord observes an open turn
        // (under_way_now() == true), then show the banner: must treat as working, never handover.
        {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new().append(true).open(&rollout).unwrap();
            writeln!(f, "{}", serde_json::json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": "open-turn-1"}})).unwrap();
        }
        rig.send_cmd(1, "banner");
        until("open-turn banner visible and treated as Working", HANG_GUARD_SECS, &|| {
            sess.active_bottom_text(u16::MAX).contains("Daybreak")
                && matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Working)
        });
        assert!(rig.episode().is_none(), "open rollout turn must not claim an episode");
        assert!(!rig.work.join("argv-2.json").exists(), "open rollout turn must not spawn run 2");

        // Switch off the banner first, then close the open rollout turn cleanly.
        rig.send_cmd(1, "prompt");
        until("prompt restored", HANG_GUARD_SECS, &|| sess.active_bottom_text(u16::MAX).contains("• Ready."));
        {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new().append(true).open(&rollout).unwrap();
            writeln!(f, "{}", serde_json::json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": "open-turn-1", "last_agent_message": "Done."}})).unwrap();
        }
        until("builder idle after open turn completed", HANG_GUARD_SECS, &|| {
            matches!(rig.eng.db.get_agent("site", "builder").unwrap().state, AgentState::Idle)
        });

        // Standing approval box, rate-limit menu, unsent draft, and Ben's superseded banner:
        // live watcher sees each screen and never claims an episode or restarts.
        for (mode, marker) in [
            ("banner-under-approval", "Would you like to run"),
            ("banner-under-rate-menu", "Approaching rate limits"),
            ("banner-with-draft", "unsent operator draft"),
            ("superseded", "please continue"),
        ] {
            rig.send_cmd(1, mode);
            until("screen shows excluded mode", HANG_GUARD_SECS, &|| sess.active_bottom_text(u16::MAX).contains(marker));
            let ag = rig.eng.db.get_agent("site", "builder").unwrap();
            let screen = sess.active_bottom_text(u16::MAX);
            let mut next = AgentState::Idle;
            assert_eq!(rig.eng.watch_codex_filter(&ag, &sess, &screen, &mut next, false), codex_filter_handover::WatchOutcome::Continue);
            assert!(rig.episode().is_none(), "{mode} must not trigger handover");
        }

        // Return to prompt and wait until the live watcher clears prior approval/menu state.
        rig.send_cmd(1, "prompt");
        until("back at Idle with no codex_wait hold", HANG_GUARD_SECS, &|| {
            let screen = sess.active_bottom_text(u16::MAX);
            let ag = rig.eng.db.get_agent("site", "builder").unwrap();
            screen.contains("• Ready.") && matches!(ag.state, AgentState::Idle) && !rig.eng.codex_wait_holds(&ag, &screen)
        });
        let ag = rig.eng.db.get_agent("site", "builder").unwrap();
        for state in [AgentState::Paused { acked: true }, AgentState::Draining { acked: false, requested_at: 1 }] {
            let mut held = ag.clone();
            held.state = state;
            let mut next = AgentState::Idle;
            assert_eq!(rig.eng.watch_codex_filter(&held, &sess, &format!("{DAYBREAK_BANNER}\n\n{RULED_PROMPT}"), &mut next, false), codex_filter_handover::WatchOutcome::Continue);
            assert!(rig.episode().is_none(), "paused/draining must not trigger handover");
        }

        // Active human typing within PERSON_TYPING (with held clock) must block handover.
        rig.eng.hold_clock();
        rig.eng.persons_key(&sess);
        rig.send_cmd(1, "banner");
        until("banner visible during active typing window", HANG_GUARD_SECS, &|| {
            olo_agent_screen::codex_cybersecurity_filter(&sess.active_bottom_text(u16::MAX)).is_some()
        });
        let ag = rig.eng.db.get_agent("site", "builder").unwrap();
        let screen = sess.active_bottom_text(u16::MAX);
        assert!(matches!(ag.state, AgentState::Idle), "precondition: Idle, got {:?}", ag.state);
        assert!(!rig.eng.codex_wait_holds(&ag, &screen), "precondition: no codex_wait hold");
        let mut next = AgentState::Idle;
        assert_eq!(rig.eng.watch_codex_filter(&ag, &sess, &screen, &mut next, false), codex_filter_handover::WatchOutcome::Continue);
        assert!(rig.episode().is_none(), "active human typing must not trigger handover");

        // Arm a pending Codex Return BEFORE advancing the clock so the live watcher
        // cannot race ahead, and confirm a pre-Return banner does not trigger handover.
        let pending_return: deliver::FirstReturn = serde_json::from_value(serde_json::json!({
            "ids": ["pending-return-id"],
            "input": vec![1u8; 32],
            "after": 1_700_000_000_000_i64,
            "tail": vec![2u8; 32],
            "old_tool": false,
            "completed": 0,
            "rate_limit_keeps": ag.codex_rate_limit_keeps,
            "banner_before": true
        }))
        .unwrap();
        rig.eng.with_run(&("site".into(), "builder".into()), |m| m.codex_return = Some(pending_return));
        rig.eng.turn_clock(10_000);
        assert!(!rig.eng.person_typing(rig.eng.with_run(&("site".into(), "builder".into()), |m| m.person_typed_at)));
        let mut next = AgentState::Idle;
        assert_eq!(rig.eng.watch_codex_filter(&ag, &sess, &screen, &mut next, false), codex_filter_handover::WatchOutcome::Continue);
        assert!(rig.episode().is_none(), "pending Codex Return on pre-Return banner must not trigger handover");

        // Already-pending handover in inbox must also block automatic handover once
        // the pending Codex Return clears.
        rig.eng
            .db
            .add_entry_of(
                "site",
                "builder",
                "Already pending handover",
                &MessageEnvelope::Human {
                    user: UserIdentity { handle: "dana".into(), display_name: "Dana".into(), email: String::new(), auth_level: AuthLevel::LocalPeer { uid: 1000 } },
                    place: None,
                },
                false,
                InboxKind::HarnessHandover,
                None,
                &crate::db::EntryOf::default(),
            )
            .unwrap();
        rig.eng.with_run(&("site".into(), "builder".into()), |m| m.codex_return = None);
        let mut next = AgentState::Idle;
        assert_eq!(rig.eng.watch_codex_filter(&ag, &sess, &screen, &mut next, false), codex_filter_handover::WatchOutcome::Continue);
        assert!(rig.episode().is_none(), "already-pending handover must not claim a new episode");
        assert!(!rig.work.join("argv-2.json").exists(), "excluded checks must never spawn run 2");

        // A failed handover notice on a Stopped agent with persisted StoppedForHuman
        // stays Open in Activity (including scroll-back full lookup) until it runs again.
        let _ = ask(&rig.eng, &CallerContext::operator(), Request::AgentStop { tree_id: "site".into(), handle: "builder".into(), tree_subtree: false });
        let stopped_ag = rig.eng.db.get_agent("site", "builder").unwrap();
        let ep_failed = Episode {
            agent_id: stopped_ag.agent_id.clone(),
            phase: Phase::StoppedForHuman,
            claimed_at_ms: 1,
            source_conversation_id: None,
            handover_msg_id: None,
            handover_turn_completed: false,
            independent_msg_id: None,
            saw_human_intervention: false,
            detail: Some("test failure".into()),
            stop_notice_emitted: true,
        };
        rig.eng.db.set_meta("codex_filter_handover/site/builder", Some(&serde_json::to_string(&ep_failed).unwrap())).unwrap();
        rig.eng
            .emit(
                "site",
                Some(&stopped_ag.agent_id),
                Some("builder"),
                EventKind::DaemonNotice,
                "builder: automatic fresh-session handover failed; waiting for a person.".into(),
                serde_json::json!({ "codex_filter_handover": "failed", "detail": "test failure" }),
                None,
            )
            .unwrap();
        assert!(
            activity_of_tree(&rig.eng, "site")
                .iter()
                .any(|(kind, line, st)| *kind == ActivityKind::WantsYou && *st == ActivityState::Open && line.contains("handover failed")),
            "failed handover on Stopped agent must show as Open WantsYou in Activity"
        );
        let agents_now: std::collections::HashMap<String, crate::db::AgentNow> =
            rig.eng.db.agents_now("site").unwrap().into_iter().map(|a| (a.handle.clone(), a)).collect();
        let choosing = rig.eng.activity_choosing_keys("site", &agents_now);
        assert!(
            choosing.iter().any(|k| k == "codex_filter_handover:builder"),
            "scroll-back full lookup must include Stopped agent with persisted StoppedForHuman: {choosing:?}"
        );
    }
}
