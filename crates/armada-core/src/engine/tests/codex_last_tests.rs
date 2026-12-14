//! The watcher's record, screen and saved turn must agree even when
//! Codex writes the answer long after it redraws the prompt.
use super::*;
use olo_armada_proto::Happening;
use serde_json::json;
use std::io::Write as _;

fn message(phase: Option<&str>, text: &str) -> serde_json::Value {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":phase,"content":[{"type":"output_text","text":text}]}})
}

fn working(screen: &str) -> (CodexWaitPty, std::fs::File, usize) {
    let rig = CodexWaitPty::new(CliKind::Codex, false, screen, false);
    until("Codex at its first prompt", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle));
    let path = rig.dir.join("codex/orchard.jsonl");
    let file = std::fs::File::create(&path).unwrap();
    rig.install_record(&path, Some("lead"));
    rig.eng.hold_clock();
    rig.draw("working");
    until("Codex working", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Working));
    let before = events_of(&rig.eng, EventKind::AgentIdle).len();
    (rig, file, before)
}

fn checked(rig: &CodexWaitPty) {
    until("the reader consumed every line", HANG_GUARD_SECS, &|| {
        let reader = rig.eng.with_run(&("site".into(), "builder".into()), |run| run.turn_record.as_ref().map(|(_, r)| Arc::clone(r)));
        reader.is_some_and(|r| r.lock().unwrap().question_read_complete())
    });
    // The next pass cannot start until the one that read the line published its events.
    drop(rig.hold_watcher());
}

fn prompt(rig: &CodexWaitPty) {
    rig.draw("quote");
    until("the prompt below the reply", HANG_GUARD_SECS, &|| rig.visible(|s| s.contains("blue cards") && s.contains("Ask Codex to do anything")));
    rig.wait_for_redraw_check();
}

fn published(rig: &CodexWaitPty, before: usize, corrects: Option<u64>) -> Happening {
    let eng = &rig.eng;
    until("the saved turn and its correction link", HANG_GUARD_SECS, &|| events_of(eng, EventKind::AgentIdle).get(before).is_some_and(|e| e.payload["corrects"].as_u64() == corrects));
    let lead = agent_caller(eng, "site", "lead");
    let Some(ResponseData::Last(last)) = ask(eng, &lead, Request::Last { tree_id: "site".into(), handle: "builder".into() }).data else { panic!("no last reply") };
    let wait = Request::Wait { tree_id: "site".into(), handles: vec!["builder".into()], waits_for: vec![olo_armada_proto::WaitFor::Turn], timeout_secs: 1, peek: true };
    let Some(ResponseData::Waited(waited)) = ask(eng, &lead, wait).data else { panic!("no wait reply") };
    let [turn] = waited.happenings.as_slice() else { panic!("unexpected turns {waited:?}") };
    assert_eq!(turn.seq, events_of(eng, EventKind::AgentIdle)[before].seq);
    assert_eq!((&turn.words, &turn.words_from, turn.seq), (&last.words, &last.words_from, last.seq));
    assert_eq!(last.corrects, corrects);
    last
}

#[test]
fn commentary_on_the_screen_never_becomes_the_answer() {
    let (rig, mut file, before) = working("• Counting the blue cards.");
    writeln!(file, "{}", message(Some("commentary"), "Counting the blue cards.")).unwrap();
    writeln!(file, "{}", message(Some("commentary"), "Checking the total.")).unwrap();
    prompt(&rig);
    checked(&rig);
    rig.eng.turn_clock(2_999);
    rig.wait_for_redraw_check();
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before);
    rig.eng.turn_clock(1);
    let screen = published(&rig, before, None);
    assert_eq!(screen.words, None);
    rig.eng.turn_clock(193_000);
    rig.wait_for_redraw_check();
    let answer = "Four blue cards.".repeat(400);
    writeln!(file, "{}", message(Some("final_answer"), &answer)).unwrap();
    let correction = published(&rig, before + 1, Some(screen.seq));
    assert_eq!(correction.words.as_ref(), Some(&answer));
    assert_eq!(correction.words_from.as_deref(), Some("record"));
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":answer}})).unwrap();
    checked(&rig);
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + 2);
}

#[test]
fn the_same_screen_text_still_needs_its_source_corrected_after_a_minute() {
    let (rig, mut file, before) = working("• Four blue cards.");
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    let screen = published(&rig, before, None);
    assert_eq!(screen.words_from.as_deref(), Some("screen"));
    rig.eng.turn_clock(211_000);
    rig.wait_for_redraw_check();
    writeln!(file, "{}", message(None, screen.words.as_deref().unwrap())).unwrap();
    let answer = published(&rig, before + 1, Some(screen.seq));
    assert_eq!(answer.words_from.as_deref(), Some("record"));
    assert_eq!(answer.words, screen.words);
}

#[test]
fn a_return_to_work_cancels_the_hold_and_a_new_question_gets_its_own_answer() {
    let (rig, mut file, before) = working("• Counting the blue cards.");
    prompt(&rig);
    rig.draw("working");
    until("Codex working again", HANG_GUARD_SECS, &|| rig.visible(|s| s.contains("Working (1s")));
    rig.wait_for_redraw_check();
    rig.eng.turn_clock(193_000);
    rig.wait_for_redraw_check();
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before);
    writeln!(file, "{}", message(Some("final_answer"), "Earlier answer.")).unwrap();
    writeln!(file, "{}", json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Count again."}]}})).unwrap();
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    let first = published(&rig, before, None);
    assert!(!first.words.as_deref().unwrap_or_default().contains("Earlier answer."));
    let answer = "Four blue cards.";
    for (n, id) in ["blue", "again"].into_iter().enumerate() {
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id}})).unwrap();
        writeln!(file, "{}", message(Some("final_answer"), answer)).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id,"last_agent_message":answer}})).unwrap();
        let end = published(&rig, before + n + 1, None);
        assert_eq!(end.words.as_deref(), Some(answer));
    }
    checked(&rig);
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + 3);
}

#[test]
fn an_empty_completion_cannot_borrow_the_previous_answer() {
    let (rig, mut file, before) = working("• Earlier blue cards.");
    writeln!(file, "{}", message(Some("final_answer"), "Earlier blue cards.")).unwrap();
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}})).unwrap();
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"new","last_agent_message":null}})).unwrap();
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    let end = published(&rig, before, None);
    assert_eq!(end.words, None);
}

#[test]
fn typing_before_the_user_row_fences_a_late_completion() {
    let (rig, mut file, before) = working("• Four blue cards.");
    writeln!(file, "{}", message(Some("commentary"), "Counting the blue cards.")).unwrap();
    prompt(&rig);
    checked(&rig);
    rig.eng.turn_clock(3_000);
    let screen = published(&rig, before, None);
    assert_eq!(screen.words.as_deref(), Some("Four blue cards."));
    assert_eq!(screen.words_from.as_deref(), Some("screen"));

    let typed = rig.type_choice(Some("test-writer"), 1, b"2");
    assert!(typed.ok, "{:?}", typed.error);
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"old","last_agent_message":"Too late."}})).unwrap();
    checked(&rig);
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + 1);
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}})).unwrap();
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"old","last_agent_message":"Still too late."}})).unwrap();
    checked(&rig);
    assert_eq!(rig.state(), AgentState::Working);
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + 1);
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"new"}})).unwrap();
    let cancelled = published(&rig, before + 1, None);
    assert_eq!(cancelled.words, None);
    writeln!(file, "{}", message(Some("final_answer"), "From the cancelled turn.")).unwrap();
    checked(&rig);
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + 2);
}

#[test]
fn a_missing_or_replaced_rollout_cannot_correct_a_screen_end() {
    for replace in ["same", "equal", "longer"] {
        let (rig, mut file, before) = working("• Four blue cards.");
        let path = rig.dir.join("codex/orchard.jsonl");
        writeln!(file, "{}", message(Some("commentary"), "Counting.")).unwrap();
        prompt(&rig);
        checked(&rig);
        rig.eng.turn_clock(3_000);
        published(&rig, before, None);
        let old = path.with_extension("old");
        if replace == "equal" {
            std::fs::copy(&path, &old).unwrap();
            std::fs::rename(&old, &path).unwrap();
            file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        } else {
            std::fs::rename(&path, &old).unwrap();
            rig.wait_for_redraw_check();
            let _held = rig.hold_watcher();
            if replace == "same" {
                std::fs::rename(&old, &path).unwrap();
            } else {
                std::fs::copy(&old, &path).unwrap();
                file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
                writeln!(file, "{}", json!({"type":"response_item","payload":{"type":"message","role":"user","content":[]}})).unwrap();
                writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Old history."}})).unwrap();
            }
        }
        rig.wait_for_redraw_check();
        writeln!(file, "{}", message(Some("final_answer"), "Unrelated answer.")).unwrap();
        checked(&rig);
        assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + 1, "replace={replace}");
    }
}

#[test]
fn the_next_screen_answer_survives_a_silent_rollout_after_cancellation() {
    let (rig, mut file, before) = working("• Six blue cards.");
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"cancelled"}})).unwrap();
    rig.draw("prompt");
    published(&rig, before, None);
    rig.draw("working");
    until("Codex working without a record", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Working));
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    let next = published(&rig, before + 1, None);
    assert_eq!(next.words.as_deref(), Some("Six blue cards."));
    assert_eq!(next.words_from.as_deref(), Some("screen"));
}

#[test]
fn an_oversized_progress_row_cannot_reveal_a_previous_answer() {
    let (rig, mut file, before) = working("• Earlier blue cards.");
    checked(&rig);
    let reader = rig.eng.with_run(&("site".into(), "builder".into()), |run| Arc::clone(&run.turn_record.as_ref().unwrap().1));
    reader.lock().unwrap().look_bytes = 512;
    writeln!(file, "{}", message(Some("final_answer"), "Earlier blue cards.")).unwrap();
    writeln!(file, r#"{{"type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"{}"}}],"phase":"commentary"}}}}"#, "blue ".repeat(400))
        .unwrap();
    checked(&rig);
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    assert_eq!(published(&rig, before, None).words, None);
}

#[test]
fn the_exit_reader_stops_at_codex_inputs_and_accepts_a_completion_without_a_response_item() {
    let dir = short_test_dir("last");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    let read = || crate::harness::extract_last_assistant_message(Some(&path), "• Earlier blue cards.");
    let old = message(None, "Earlier blue cards.");
    for fence in [
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[]}}),
        message(Some("commentary"), "Still counting."),
    ] {
        writeln!(file, "{old}\n{fence}").unwrap();
        assert_eq!(read(), None, "{fence}");
    }
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"new","last_agent_message":"Six."}})).unwrap();
    assert_eq!(read().as_deref(), Some("Six."));
}

#[test]
fn an_empty_completion_keeps_the_current_answer_at_the_prompt_and_on_exit() {
    for started in [false, true] {
        let (rig, mut file, before) = working("• Four blue cards.");
        if started {
            writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"blue"}})).unwrap();
        } else {
            writeln!(file, "{}", json!({"type":"response_item","payload":{"type":"message","role":"user","content":[]}})).unwrap();
        }
        writeln!(file, "{}", message(Some("final_answer"), "Four.")).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":null}})).unwrap();
        checked(&rig);
        prompt(&rig);
        assert_eq!(published(&rig, before, None).words.as_deref(), Some("Four."));
        rig.draw("quit");
        until("the terminal exit", HANG_GUARD_SECS, &|| !events_of(&rig.eng, EventKind::AgentExited).is_empty());
        assert_eq!(events_of(&rig.eng, EventKind::AgentExited)[0].last_message.as_deref(), Some("Four."));
        assert_eq!(crate::harness::extract_last_assistant_message(Some(&rig.dir.join("codex/orchard.jsonl")), ""), Some("Four.".to_owned()));
    }
}

#[test]
fn exiting_during_a_new_turn_cannot_repeat_the_saved_answer() {
    let (rig, mut file, before) = working("• Four blue cards.");
    writeln!(file, "{}", message(Some("final_answer"), "Four.")).unwrap();
    prompt(&rig);
    assert_eq!(published(&rig, before, None).words.as_deref(), Some("Four."));
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"next"}})).unwrap();
    writeln!(file, "{}", message(Some("commentary"), "Counting again.")).unwrap();
    checked(&rig);
    rig.draw("quit");
    until("the terminal exit", HANG_GUARD_SECS, &|| !events_of(&rig.eng, EventKind::AgentExited).is_empty());
    assert_eq!(events_of(&rig.eng, EventKind::AgentExited)[0].last_message, None);
}

#[test]
fn a_large_tool_result_cannot_end_a_running_turn_by_quoting_event_names() {
    let (rig, mut file, before) = working("• Four blue cards.");
    checked(&rig);
    let reader = rig.eng.with_run(&("site".into(), "builder".into()), |run| Arc::clone(&run.turn_record.as_ref().unwrap().1));
    reader.lock().unwrap().look_bytes = 512;
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"blue"}})).unwrap();
    writeln!(file, r#"{{"type":"response_item","payload":{{"type":"function_call_output","output":["event_msg","assistant","user","task_complete","{}"]}}}}"#, "red ".repeat(400)).unwrap();
    writeln!(file, r#"{{"type":"event_msg","payload":{{"type":"task_complete","turn_id":"red","last_agent_message":"{}"}}}}"#, "赤".repeat(800)).unwrap();
    checked(&rig);
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    rig.wait_for_redraw_check();
    assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before);
    assert_eq!(rig.state(), AgentState::Working);
}

#[test]
fn the_exit_reader_never_crosses_a_user_row_an_abort_or_an_unknown_phase() {
    let dir = short_test_dir("null");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("answers.jsonl");
    let read = || crate::harness::extract_last_assistant_message(Some(&path), "• Four.");
    let answer = message(Some("final_answer"), "Four.");
    let empty = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"new","last_agent_message":null}});
    for fence in [
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[]}}),
        json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"old"}}),
        message(Some("new_phase"), "Four."),
        json!({"type":"event_msg","payload":{"type":"agent_message","phase":"unknown","message":"Four."}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"old","last_agent_message":"Four."}}),
    ] {
        std::fs::write(&path, format!("{answer}\n{fence}\n{empty}\n")).unwrap();
        assert_eq!(read(), None, "{fence}");
    }
}

#[test]
fn each_idless_turn_keeps_its_own_identical_answer() {
    let (rig, mut file, before) = working("• Four blue cards.");
    for count in 1..=2 {
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started"}})).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Four."}})).unwrap();
        if count == 1 {
            prompt(&rig);
        }
        checked(&rig);
        assert_eq!(events_of(&rig.eng, EventKind::AgentIdle).len(), before + count);
        assert_eq!(published(&rig, before + count - 1, None).words.as_deref(), Some("Four."));
    }
}

#[test]
fn typing_during_the_hold_cannot_pass_the_old_answer_to_the_new_prompt() {
    let (rig, mut file, before) = working("• Counting the blue cards.");
    writeln!(file, "{}", message(Some("commentary"), "Counting the blue cards.")).unwrap();
    prompt(&rig);
    checked(&rig);
    rig.eng.turn_clock(2_999);
    let typed = rig.type_choice(Some("test-writer"), 1, b"2\r");
    assert!(typed.ok, "{:?}", typed.error);
    until("the submitted prompt", HANG_GUARD_SECS, &|| rig.visible(|s| s.contains("Working (1s")));
    writeln!(file, "{}", message(Some("final_answer"), "Four blue cards.")).unwrap();
    checked(&rig);
    std::fs::write(rig.dir.join("work/menu"), "• Four blue cards.").unwrap();
    prompt(&rig);
    rig.eng.turn_clock(3_000);
    assert_eq!(published(&rig, before, None).words, None);
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}})).unwrap();
    writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"new","last_agent_message":"Six."}})).unwrap();
    assert_eq!(published(&rig, before + 1, None).words.as_deref(), Some("Six."));
}

mod joined_reader {
    use super::*;
    use crate::harness::{TurnRecord, codex_last::Decision, quick_record::Stamp};
    use std::fs;

    const START: &str = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"blue"}}"#;
    const END: &str = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":"Six."}}"#;

    fn rollout(rows: &str) -> (TestDir, TurnRecord) {
        let dir = short_test_dir("row");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cards.jsonl");
        fs::write(&path, format!("{rows}\n")).unwrap();
        let mut r = TurnRecord::of(CliKind::Codex, path).unwrap();
        r.first_is_news = true;
        r.read_on();
        (dir, r)
    }

    fn append(r: &TurnRecord, row: &str) {
        writeln!(fs::OpenOptions::new().append(true).open(&r.path).unwrap(), "{row}").unwrap();
    }

    // An append can change the stamp before the length. Show that
    // intermediate state without racing the writer.
    fn restamp(r: &TurnRecord) {
        let bytes = fs::read_to_string(&r.path).unwrap().replace("Counting.", "Replaced.");
        let stamp = || Stamp::of(&fs::metadata(&r.path).unwrap());
        let before = stamp();
        until("a different file stamp", HANG_GUARD_SECS, &|| {
            fs::OpenOptions::new().write(true).open(&r.path).unwrap().write_all(bytes.as_bytes()).unwrap();
            stamp() != before
        });
    }

    #[test]
    fn the_file_opened_must_own_the_cursor() {
        let (_dir, mut r) = rollout(START);
        let steer = r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"blue","item":{"type":"UserMessage","content":[{"type":"text","text":"Again"}]}}}"#;
        append(&r, steer);
        append(&r, END);
        let observed = fs::metadata(&r.path);
        let other = r.path.with_extension("new");
        fs::write(&other, format!("{START}\n{steer}\n{END}\n")).unwrap();
        fs::rename(other, &r.path).unwrap();
        r.read_observed(observed);
        assert_eq!((r.untold_end(), r.accepted.len()), (None, 0), "the replacement contains history");
    }

    #[test]
    fn a_foreign_steer_cannot_erase_this_turns_answer() {
        let (_dir, mut r) = rollout(START);
        append(&r, &message(Some("final_answer"), "Six.").to_string());
        append(&r, r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"red","item":{"type":"UserMessage","content":[{"type":"text","text":"Again"}]}}}"#);
        append(&r, r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":null}}"#);
        let forward = r.codex_exit((0, 0)).map(|answer| answer.text);
        let reverse = crate::harness::extract_last_assistant_message(Some(&r.path), "");
        assert_eq!((forward, reverse), (Some("Six.".into()), Some("Six.".into())));
    }

    #[test]
    fn an_interrupted_record_forgets_the_cached_words_but_keeps_the_open_task() {
        let cached = [false, true].map(|gap| {
            let (_dir, mut r) = rollout(&format!("{START}\n{}", message(Some("final_answer"), "Old.")));
            if gap {
                fs::remove_file(&r.path).unwrap();
            } else {
                restamp(&r);
            }
            let answer = r.codex_exit((0, 0));
            assert!(r.under_way_now());
            answer.map(|a| a.text)
        });
        assert_eq!(cached, [None, None], "after rewrite and after unlink");
    }

    #[test]
    fn an_append_in_two_steps_can_still_complete_the_open_task() {
        for separate in [false, true] {
            let (_dir, mut r) = rollout(START);
            restamp(&r);
            r.read_on();
            if separate {
                append(&r, &message(Some("final_answer"), "Six.").to_string());
                append(&r, &END.replace(r#""Six.""#, "null"));
            } else {
                append(&r, END);
            }
            assert_eq!(r.codex_exit((0, 0)).unwrap().text, "Six.");
        }
    }

    #[test]
    fn a_rewrite_cannot_pass_a_late_answer_to_a_screen_end() {
        let (_dir, mut r) = rollout(&message(Some("commentary"), "Counting.").to_string());
        let now = Instant::now();
        let end = |r: &mut TurnRecord, prev| r.codex_end(&prev, &AgentState::Idle, PROMPT, None, now, Duration::ZERO);
        assert!(matches!(end(&mut r, AgentState::Working), Decision::Wait));
        assert!(matches!(end(&mut r, AgentState::Working), Decision::End(_)));
        restamp(&r);
        r.read_on();
        append(&r, &message(Some("final_answer"), "Old.").to_string());
        r.read_on();
        assert!(matches!(end(&mut r, AgentState::Idle), Decision::None));
    }

    #[test]
    fn a_foreign_end_leaves_the_pending_answer_alone() {
        use crate::harness::quick_record::Status;
        let questions = json!([{"title":"When?", "options":["Now"]}]);
        let call = json!({"type":"response_item","payload":{"type":"function_call","namespace":"functions","name":"request_user_input_async",
            "call_id":"a","arguments":json!({"questions":questions}).to_string(),"status":"completed","internal_chat_message_metadata_passthrough":{"turn_id":"blue"}}});
        let offered = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"blue","item":{"type":"AgentMessage","delivery":"async","id":"a","questions":questions}}});
        let (_dir, mut r) = rollout(&format!("{START}\n{call}\n{offered}"));
        let answer = r.asked.sent("Now").unwrap();
        r.look_bytes = 512;
        for kind in ["task_complete", "turn_aborted"] {
            append(&r, &format!(r#"{{"type":"event_msg","payload":{{"type":"{kind}","turn_id":"red","tail":"{}"}}}}"#, "x".repeat(600)));
            assert_eq!(r.read_on(), 512);
            r.read_on();
            assert_eq!(answer.status(), Status::Pending, "{kind}");
            assert!(r.under_way_now());
        }
        append(&r, &format!(r#"{{"unknown":"{}"}}"#, "x".repeat(600)));
        r.read_on();
        assert_eq!(answer.status(), Status::Uncertain);
    }

    #[test]
    fn an_incomplete_item_cannot_supply_a_choice_or_a_steer() {
        let seen =
            [r#"{"type":"AgentMessage","delivery":"async","questions":[{"title":"When?","options":["Now"]}]}"#, r#"{"type":"UserMessage","content":[{"type":"text","text":"Later"}]}"#].map(|item| {
                let (_dir, mut r) = rollout(START);
                r.look_bytes = 512;
                append(&r, &format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","turn_id":"blue","item":{item},"tail":"{}"}}}}"#, "z".repeat(600)));
                assert_eq!(r.read_on(), 512);
                let steers = r.accepted.len();
                r.read_on();
                (r.current_questions().len(), steers + r.accepted.len())
            });
        assert_eq!(seen, [(0, 0), (0, 0)], "questions and steers from each prefix");
    }

    const FRUIT: &str = "Counting fruit.";

    fn commentary() -> String {
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"blue","item":{"type":"AgentMessage",
            "phase":"commentary","id":"msg_2_0","content":[{"type":"Text","text":FRUIT}]}}})
        .to_string()
    }

    fn response(id: &str, phase: Option<&str>) -> String {
        let mut row = message(phase, FRUIT);
        if !id.is_empty() {
            row["payload"]["id"] = json!(id);
        }
        if phase == Some("omitted") {
            row["payload"].as_object_mut().unwrap().remove("phase");
        }
        row.to_string()
    }

    #[test]
    fn the_phase_belongs_to_the_message_even_when_its_two_rows_arrive_apart() {
        let screen = PROMPT.replace("B done", FRUIT);
        for (id, phase, completion, expected) in [
            ("msg_2_0", Some("omitted"), None, None),
            ("msg_2_0", None, None, None),
            ("", None, None, None),
            ("msg_2_0", Some("commentary"), Some(FRUIT), None),
            ("msg_2_0", Some("commentary"), Some("Five pears."), Some("Five pears.")),
            ("msg_3_0", None, None, Some(FRUIT)),
            ("msg_3_0", Some("final_answer"), Some(FRUIT), Some(FRUIT)),
        ] {
            for split in [false, true] {
                let (_dir, mut r) = rollout(START);
                append(&r, &commentary());
                if split {
                    r.read_on();
                }
                append(&r, &response(id, phase));
                append(&r, &json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":completion}}).to_string());
                r.read_on();
                let forward = r.clone().codex_exit((0, 0)).map(|a| a.text);
                let reverse = crate::harness::extract_last_assistant_message(Some(&r.path), &screen);
                let Decision::End(answer) = r.codex_end(&AgentState::Working, &AgentState::Idle, &screen, None, Instant::now(), Duration::ZERO) else { panic!("missing completion") };
                let end = answer.map(|a| {
                    assert!(a.from_record);
                    a.text
                });
                assert_eq!([end.as_deref(), forward.as_deref(), reverse.as_deref()], [expected; 3], "{id} {phase:?} {completion:?}, split={split}");
            }
        }
    }

    #[test]
    fn only_an_independent_screen_answer_or_late_final_can_supply_the_words() {
        let now = Instant::now();
        for previous in [None, Some("B done")] {
            let (_dir, mut r) = rollout(&commentary());
            let end = |r: &mut TurnRecord, prev, sec| r.codex_end(&prev, &AgentState::Idle, PROMPT, previous, now + Duration::from_secs(sec), Duration::from_secs(3));
            assert!(matches!(end(&mut r, AgentState::Working, 0), Decision::Wait));
            let Decision::End(first) = end(&mut r, AgentState::Working, 3) else { panic!("no screen end") };
            assert_eq!(first.as_ref().map(|a| (a.text.as_str(), a.from_record)), previous.is_none().then_some(("B done", false)));
            if previous.is_none() {
                append(&r, &response("msg_2_0", None));
            } else {
                append(&r, &response("msg_2_0", Some("commentary")));
                append(&r, &json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":FRUIT}}).to_string());
            }
            r.read_on();
            assert!(matches!(end(&mut r, AgentState::Idle, 196), Decision::None));
            append(&r, &response("msg_3_0", Some("final_answer")));
            r.read_on();
            assert!(matches!(end(&mut r, AgentState::Idle, 214), Decision::Correct(s) if s == FRUIT));
            assert!(matches!(end(&mut r, AgentState::Idle, 215), Decision::None));
        }
    }

    #[test]
    fn a_new_input_can_get_the_same_words_as_earlier_progress() {
        let (_dir, mut r) = rollout(&commentary());
        append(&r, START);
        append(&r, &response("", None));
        let exit = r.codex_exit((0, 0)).unwrap();
        assert_eq!(exit.text, FRUIT);
        assert_eq!(crate::harness::extract_last_assistant_message(Some(&r.path), "").as_deref(), Some(FRUIT));
    }

    #[test]
    fn a_final_phase_can_confirm_a_reply_but_cannot_supply_one() {
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Count."}]}}"#;
        let progress = response("", Some("commentary"));
        let item = json!({"type":"AgentMessage","id":"msg_3_0","phase":"final_answer","content":[{"type":"Text","text":FRUIT}]});
        let completed = |turn: &str, item: &serde_json::Value| json!({"type":"event_msg","payload":{"turn_id":turn,"type":"item_completed","item":item}}).to_string();
        let final_item = completed("blue", &item);
        let event = json!({"type":"event_msg","payload":{"type":"agent_message","turn_id":"blue","phase":"final_answer","message":FRUIT}}).to_string();
        let echo = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"blue","last_agent_message":FRUIT}}).to_string();
        let mut other = item.clone();
        other["content"][0]["text"] = json!("Bananas.");
        let mut ask = item.clone();
        ask["delivery"] = json!("async");
        let mut invalid = item.clone();
        invalid["role"] = json!("unknown");
        let clipped = format!(r#"{{"type":"event_msg","payload":{{"type":"item_completed","turn_id":"blue","item":{item},"extra":"{}"#, "x".repeat(600));
        let no_id = response("", Some("omitted"));
        let same = response("msg_3_0", None);
        let wrong = response("msg_4_0", None);
        let fresh = response("", Some("final_answer"));
        let cases: &[(&str, &[&str], Option<&str>)] = &[
            ("item", &[&final_item, &echo], Some(FRUIT)),
            ("event", &[&event, &echo], Some(FRUIT)),
            ("no ID", &[&final_item, &no_id, &echo], Some(FRUIT)),
            ("same ID", &[&final_item, &same, &echo], Some(FRUIT)),
            ("response before completion", &[&final_item, &same], Some(FRUIT)),
            ("no ID before completion", &[&final_item, &no_id], Some(FRUIT)),
            ("input after final", &[&final_item, &same, user], None),
            ("input then echo", &[&final_item, &same, user, &progress, &echo], None),
            ("foreign phase before completion", &[&completed("old", &item), &same], None),
            ("different ID", &[&final_item, &wrong, &echo], None),
            ("different words", &[&completed("blue", &other), &echo], None),
            ("other turn", &[&completed("old", &item), &echo], None),
            ("async", &[&completed("blue", &ask), &echo], None),
            ("unknown role", &[&completed("blue", &invalid), &echo], None),
            ("more progress", &[&final_item, &progress, &echo], None),
            ("earlier task", &[&final_item, START, &progress, &echo], None),
            ("clipped", &[&clipped, &echo], None),
            ("fresh completion", &[&final_item, END], Some("Six.")),
            ("explicit response", &[&final_item, &progress, &fresh, &echo], Some(FRUIT)),
        ];
        let mut differences = Vec::new();
        for &(label, rows, expected) in cases {
            let (_dir, mut r) = rollout(&format!("{START}\n{user}\n{}\n{progress}", commentary()));
            r.look_bytes = 512;
            for row in rows {
                append(&r, row);
                if r.read_on() == 512 {
                    r.read_on();
                }
            }
            let forward = r.clone().codex_exit((0, 0)).map(|a| a.text);
            let reverse = crate::harness::extract_last_assistant_message(Some(&r.path), "");
            if [forward.as_deref(), reverse.as_deref()] != [expected; 2] {
                differences.push((label, forward, reverse, expected));
            }
        }
        assert!(differences.is_empty(), "(case, forward, reverse, expected) {differences:?}");
        for row in [final_item, event] {
            let (_dir, mut r) = rollout(&format!("{START}\n{row}"));
            assert!(r.under_way_now());
            assert!(r.codex_exit((0, 0)).is_none());
            assert!(crate::harness::extract_last_assistant_message(Some(&r.path), "").is_none());
        }
    }
}
