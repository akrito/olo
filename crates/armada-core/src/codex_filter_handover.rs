//! One-shot fresh-session handover when Codex stops on OpenAI's cybersecurity/Daybreak
//! content notice (`This content can't be shown`).
//!
//! This module does not attempt to bypass legitimate security triggers. OpenAI's
//! cybersecurity filter triggers false alarms often on ordinary, safe coding work,
//! leaving managed Codex agents stuck mid-task. Armada gives the task at most one
//! clean retry in an unmodified fresh Codex session using the existing neutral
//! transcript handover flow (`change_harness::fresh_same_harness_handover`). Any
//! prompt that legitimately triggers the filter is flagged again in the fresh
//! session, and Armada stops in `AgentState::ContentFiltered` to wait for a person.

use std::collections::HashSet;

use olo_armada_proto::{AgentState, CallerContext, CliKind, EventKind, InboxItem, InboxKind, MessageEnvelope};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ArmadaEngine, PersonsDialog, RunWork, persons_terminal, take_conversation};
use crate::conversations::Finding;
use crate::db::StoredAgent;

/// Prefix for persisted per-agent episode records in SQLite `daemon_meta`.
const META_PREFIX: &str = "codex_filter_handover/";

/// Place marker placed on `ArmadaEngine::own_person()` for daemon-initiated
/// same-harness session handovers so `deliver::sender_line` labels them
/// neutrally as `[Olo Agent Armada: session handover; id ...]` without adding a
/// new wire type.
pub(super) const DAEMON_HANDOVER_PLACE: &str = "Olo Agent Armada";

/// Lifecycle phase of a Codex cybersecurity filter episode for one agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    /// Claim written to SQLite before stopping the old run so crashes, restarts,
    /// adoption, and watcher races can never trigger a second automatic retry.
    Claimed,
    /// Fresh Codex session committed and started (or queued to start); waiting
    /// for `handover_msg_id` to be delivered.
    HandoverPending,
    /// The automatic handover message has been delivered; waiting for genuine
    /// substantive independent work in the new session before rearming. Any
    /// filter banner while in this phase stops for a person instead of retrying.
    AwaitingSubstantiveWork,
    /// A repeat filter banner (or handover failure) occurred during the episode.
    /// The agent waits in `AgentState::ContentFiltered` for a person to intervene.
    StoppedForHuman,
}

/// Durable episode record kept in SQLite `daemon_meta` under
/// `codex_filter_handover/{tree}/{handle}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Episode {
    pub agent_id: String,
    pub phase: Phase,
    pub claimed_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_msg_id: Option<String>,
    /// True once the handover prompt's own turn has finished cleanly without
    /// hitting the filter banner. Finishing the handover prompt alone never
    /// rearms the episode.
    #[serde(default)]
    pub handover_turn_completed: bool,
    /// ID of an independent substantive message delivered after the handover
    /// turn completed (or a human intervention message during `StoppedForHuman`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub independent_msg_id: Option<String>,
    /// True once a person typed into the terminal or sent a direct human message
    /// while the episode stood in `StoppedForHuman`.
    #[serde(default)]
    pub saw_human_intervention: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub stop_notice_emitted: bool,
}

/// Action the PTY watch loop should take after inspecting a Codex screen for
/// the cybersecurity filter banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WatchOutcome {
    /// Continue normal watch-loop handling (`next_state` may have been updated
    /// to `AgentState::ContentFiltered` on a repeat stop or read-only fork).
    Continue,
    /// An automatic fresh-session handover has been claimed and is running in
    /// the background; skip delivery, Keep It Going, and state writes for this
    /// tick while the worker stops and restarts the agent.
    HoldInFlight,
}

/// True when `item` is an automatic daemon-initiated session handover entry.
pub(super) fn is_daemon_session_handover(item: &InboxItem) -> bool {
    item.kind == InboxKind::HarnessHandover
        && matches!(&item.envelope, MessageEnvelope::Human { place: Some(p), .. } if p == DAEMON_HANDOVER_PLACE)
}

fn meta_key(tree: &str, handle: &str) -> String {
    format!("{META_PREFIX}{tree}/{handle}")
}

/// Ensures `codex_filter_in_flight` always releases its key when the handover
/// worker exits or unwinds.
struct InFlightGuard {
    in_flight: std::sync::Arc<olo_sync::Mutex<HashSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

impl ArmadaEngine {
    pub(super) fn codex_filter_episode(&self, tree: &str, handle: &str, agent_id: &str) -> Option<Episode> {
        let raw = self.db.get_meta(&meta_key(tree, handle)).ok().flatten()?;
        let ep: Episode = serde_json::from_str(&raw).ok()?;
        (ep.agent_id == agent_id).then_some(ep)
    }

    fn save_codex_filter_episode(&self, tree: &str, handle: &str, ep: &Episode) -> Result<(), crate::db::DbError> {
        let json = serde_json::to_string(ep)?;
        self.db.set_meta(&meta_key(tree, handle), Some(&json))
    }

    pub(super) fn clear_codex_filter_episode(&self, tree: &str, handle: &str) {
        let _ = self.db.set_meta(&meta_key(tree, handle), None);
    }

    pub(super) fn codex_filter_in_flight(&self, key: &(String, String)) -> bool {
        self.codex_filter_in_flight.lock().unwrap_or_else(|e| e.into_inner()).contains(key)
    }

    /// Suppress Keep It Going during an active Codex filter episode and after a
    /// repeat stop, without modifying the agent's stored Keep It Going settings
    /// or `keep_going/*` counters.
    pub(super) fn codex_filter_suppresses_keep_going(&self, stored: &StoredAgent) -> bool {
        if stored.manifest.cli != CliKind::Codex {
            return false;
        }
        let key = (stored.manifest.tree_id.clone(), stored.manifest.handle.clone());
        self.codex_filter_in_flight(&key)
            || matches!(stored.state, AgentState::ContentFiltered { .. })
            || self.codex_filter_episode(&stored.manifest.tree_id, &stored.manifest.handle, &stored.agent_id).is_some()
    }

    fn daemon_handover_envelope(&self) -> MessageEnvelope {
        match self.own_person() {
            MessageEnvelope::Human { user, .. } => MessageEnvelope::Human { user, place: Some(DAEMON_HANDOVER_PLACE.to_owned()) },
            other => other,
        }
    }

    /// Called by `deliver::given` when `items` are confirmed delivered to `stored`.
    /// Returns `true` when `keep_going_heard` must be skipped so the automatic
    /// handover prompt and suppressed episode do not alter Keep It Going counters.
    pub(super) fn on_codex_filter_delivery(&self, stored: &StoredAgent, items: &[InboxItem]) -> bool {
        if stored.manifest.cli != CliKind::Codex {
            return false;
        }
        let (tree, handle) = (&stored.manifest.tree_id, &stored.manifest.handle);
        let Some(mut ep) = self.codex_filter_episode(tree, handle, &stored.agent_id) else {
            return matches!(stored.state, AgentState::ContentFiltered { .. });
        };
        let mut changed = false;
        if let Some(hid) = ep.handover_msg_id.as_deref()
            && items.iter().any(|item| item.id == hid)
            && ep.phase == Phase::HandoverPending
        {
            ep.phase = Phase::AwaitingSubstantiveWork;
            ep.handover_turn_completed = false;
            changed = true;
        }
        let independent = items.iter().find(|item| {
            item.kind == InboxKind::Message
                && ep.handover_msg_id.as_deref() != Some(item.id.as_str())
                && !super::deliver::given_as_command(item, CliKind::Codex)
        });
        if let Some(msg) = independent {
            if ep.phase == Phase::AwaitingSubstantiveWork && ep.handover_turn_completed {
                ep.independent_msg_id = Some(msg.id.clone());
                changed = true;
            } else if ep.phase == Phase::StoppedForHuman && matches!(msg.envelope, MessageEnvelope::Human { .. }) {
                ep.saw_human_intervention = true;
                ep.independent_msg_id = Some(msg.id.clone());
                changed = true;
            }
        }
        if changed {
            let _ = self.save_codex_filter_episode(tree, handle, &ep);
        }
        // Keep stored Keep It Going counters untouched while the episode is active.
        true
    }

    /// Record direct human terminal input while an agent waits in `StoppedForHuman`
    /// so a subsequent clean completed turn can rearm the episode.
    pub(super) fn on_codex_human_terminal_input(&self, tree: &str, handle: &str) {
        let Ok(stored) = self.db.get_agent(tree, handle) else { return };
        if stored.manifest.cli != CliKind::Codex {
            return;
        }
        let Some(mut ep) = self.codex_filter_episode(tree, handle, &stored.agent_id) else { return };
        if ep.phase == Phase::StoppedForHuman && !ep.saw_human_intervention {
            ep.saw_human_intervention = true;
            let _ = self.save_codex_filter_episode(tree, handle, &ep);
        }
    }

    /// Called from the PTY watch loop when a Codex turn completes cleanly
    /// (`Working -> Idle` or rollout `task_complete`) with no cybersecurity
    /// filter banner on screen.
    ///
    /// Rearm rules:
    /// - Never rearm before `handover_msg_id` is delivered (`Claimed` / `HandoverPending`).
    /// - Never rearm on the handover prompt's own turn completing; that only flips
    ///   `handover_turn_completed = true`.
    /// - Rearm (clear the SQLite episode) only when a later independent turn or
    ///   independent delivered message finishes cleanly in the new session, or
    ///   when a person intervenes in `StoppedForHuman` and a clean turn finishes.
    pub(super) fn on_codex_clean_turn_end(&self, stored: &StoredAgent, rollout_busy: bool, bottom: &str) {
        if stored.manifest.cli != CliKind::Codex || persons_terminal(stored) || rollout_busy {
            return;
        }
        if olo_agent_screen::codex_cybersecurity_filter(bottom).is_some() {
            return;
        }
        let (tree, handle) = (&stored.manifest.tree_id, &stored.manifest.handle);
        let Some(mut ep) = self.codex_filter_episode(tree, handle, &stored.agent_id) else { return };
        match ep.phase {
            Phase::Claimed | Phase::HandoverPending => {}
            Phase::AwaitingSubstantiveWork => {
                if !ep.handover_turn_completed {
                    ep.handover_turn_completed = true;
                    let _ = self.save_codex_filter_episode(tree, handle, &ep);
                } else {
                    // A genuine independent turn (or independent delivered message)
                    // completed cleanly after the handover turn in the new session.
                    self.clear_codex_filter_episode(tree, handle);
                }
            }
            Phase::StoppedForHuman => {
                if ep.saw_human_intervention {
                    self.clear_codex_filter_episode(tree, handle);
                }
            }
        }
    }

    /// Inspect a Codex agent's live screen for OpenAI's cybersecurity/Daybreak
    /// content notice and enforce the one-shot fresh-session handover cap.
    pub(super) fn watch_codex_filter(
        self: &std::sync::Arc<Self>,
        stored: &StoredAgent,
        sess: &std::sync::Arc<olo_armada_pty::PtySession>,
        bottom: &str,
        next_state: &mut AgentState,
        rollout_busy: bool,
    ) -> WatchOutcome {
        if stored.manifest.cli != CliKind::Codex {
            return WatchOutcome::Continue;
        }
        let (tree, handle) = (&stored.manifest.tree_id, &stored.manifest.handle);
        let key = (tree.clone(), handle.clone());
        if self.codex_filter_in_flight(&key) {
            return WatchOutcome::HoldInFlight;
        }
        // Exclusions: personal terminals, paused/draining/stopped/exited agents,
        // open turns or rollout catch-up, standing dialogs/boxes, and in-flight
        // prompt delivery.
        if sess.personal
            || persons_terminal(stored)
            || matches!(stored.state, AgentState::Paused { .. } | AgentState::Draining { .. } | AgentState::Stopped | AgentState::Exited { .. })
            || rollout_busy
            || stored.state.on_box()
            || next_state.on_box()
            || PersonsDialog::on_screen(CliKind::Codex, bottom).is_some()
            || PersonsDialog::in_record(&stored.state).is_some()
            || self.codex_wait_holds(stored, bottom)
        {
            return WatchOutcome::Continue;
        }
        let Some(detail) = olo_agent_screen::codex_cybersecurity_filter(bottom) else {
            return WatchOutcome::Continue;
        };

        // Read-only forks never perform automatic handovers. Keep ContentFiltered
        // steady while the banner stands above the field (even if a person types
        // or holds a draft) so automated/peer holds do not flicker open.
        if stored.lineage.read_only_fork {
            *next_state = AgentState::ContentFiltered { detail };
            return WatchOutcome::Continue;
        }

        // If the episode is already StoppedForHuman and the banner still stands
        // anchored above the field, keep ContentFiltered steady even while a
        // person types or holds a draft so automated/peer holds stay closed until
        // the person's turn actually runs and replaces the banner.
        let existing_ep = self.codex_filter_episode(tree, handle, &stored.agent_id);
        if let Some(mut ep) = existing_ep.clone().filter(|ep| ep.phase == Phase::StoppedForHuman) {
            let emit_notice = !ep.stop_notice_emitted;
            ep.detail = Some(detail.clone());
            ep.stop_notice_emitted = true;
            if emit_notice {
                let _ = self.save_codex_filter_episode(tree, handle, &ep);
                let _ = self.emit(
                    tree,
                    Some(&stored.agent_id),
                    Some(handle),
                    EventKind::DaemonNotice,
                    format!(
                        "{handle}: Codex stopped on the content notice again before completing new work. Automatic fresh-session retry is capped at 1; waiting for a person to intervene."
                    ),
                    json!({
                        "codex_filter_handover": "stopped",
                        "detail": detail,
                        "source_conversation_id": ep.source_conversation_id,
                    }),
                    None,
                );
            }
            *next_state = AgentState::ContentFiltered { detail };
            return WatchOutcome::Continue;
        }

        // Do not trigger handover or repeat-stop while a prompt paste is in
        // flight or a just-submitted Codex Return is still waiting for acceptance
        // on a pre-Return banner.
        let (typing_active, return_waiting, person_at, recorded_human_input) = self.with_run(&key, |m| {
            let waiting = m.codex_return.as_ref().is_some_and(|first| first.waiting_for_acceptance(bottom, stored));
            (m.typed.is_some(), waiting, m.person_typed_at, m.person_input)
        });
        if typing_active || return_waiting {
            return WatchOutcome::Continue;
        }

        // Check active typing or an unsent draft in the composer before acting.
        let (screen, unfaint) = sess.active_bottom_text_unfaint(u16::MAX);
        let observed_human_input = sess.human_input();
        if self.person_typing(person_at)
            || observed_human_input != recorded_human_input
            || !olo_agent_screen::field_empty_drawn(olo_agent_screen::Agent::Codex, &screen, &unfaint)
        {
            return WatchOutcome::Continue;
        }

        // Hard cap of ONE automatic fresh-session handover per episode.
        // If any episode phase is already persisted in SQLite, this is a repeat
        // trigger (or a prior incomplete/failed claim): never retry a second time.
        if let Some(mut ep) = existing_ep {
            let emit_notice = !ep.stop_notice_emitted;
            ep.phase = Phase::StoppedForHuman;
            ep.detail = Some(detail.clone());
            ep.stop_notice_emitted = true;
            let _ = self.save_codex_filter_episode(tree, handle, &ep);
            if emit_notice {
                let _ = self.emit(
                    tree,
                    Some(&stored.agent_id),
                    Some(handle),
                    EventKind::DaemonNotice,
                    format!(
                        "{handle}: Codex stopped on the content notice again before completing new work. Automatic fresh-session retry is capped at 1; waiting for a person to intervene."
                    ),
                    json!({
                        "codex_filter_handover": "stopped",
                        "detail": detail,
                        "source_conversation_id": ep.source_conversation_id,
                    }),
                    None,
                );
            }
            *next_state = AgentState::ContentFiltered { detail };
            return WatchOutcome::Continue;
        }

        // Exclude agents with an already-pending handover or an unsure conversation.
        if self.db.handover_pending(tree, handle).unwrap_or(true) || stored.lineage.unsure.is_some() {
            return WatchOutcome::Continue;
        }

        // Persist the claim in SQLite BEFORE stopping or restarting so a crash,
        // daemon restart, adoption, or redraw can never cause a second retry.
        let source_conv = stored.lineage.conversation_id.clone().or_else(|| stored.manifest.conversation_id.clone());
        let claimed = Episode {
            agent_id: stored.agent_id.clone(),
            phase: Phase::Claimed,
            claimed_at_ms: self.clock_ms(),
            source_conversation_id: source_conv,
            handover_msg_id: None,
            handover_turn_completed: false,
            independent_msg_id: None,
            saw_human_intervention: false,
            detail: Some(detail.clone()),
            stop_notice_emitted: false,
        };
        if self.save_codex_filter_episode(tree, handle, &claimed).is_err() {
            *next_state = AgentState::ContentFiltered { detail };
            return WatchOutcome::Continue;
        }

        {
            let mut in_flight = self.codex_filter_in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if !in_flight.insert(key.clone()) {
                return WatchOutcome::HoldInFlight;
            }
        }
        let guard = InFlightGuard { in_flight: std::sync::Arc::clone(&self.codex_filter_in_flight), key: key.clone() };
        let eng = std::sync::Arc::clone(self);
        let tree_id = tree.clone();
        let handle_name = handle.clone();
        let agent_id = stored.agent_id.clone();
        let pty_id = sess.pty_id.clone();
        let detail_for_worker = detail.clone();
        let spawned = std::thread::Builder::new().name("armada-codex-filter-handover".into()).spawn(move || {
            let _guard = guard;
            eng.run_codex_filter_handover(&tree_id, &handle_name, &agent_id, &pty_id, &detail_for_worker, observed_human_input);
        });
        if let Err(err) = spawned {
            let mut failed = claimed;
            failed.phase = Phase::StoppedForHuman;
            failed.stop_notice_emitted = true;
            let _ = self.save_codex_filter_episode(tree, handle, &failed);
            let _ = self.emit(
                tree,
                Some(&stored.agent_id),
                Some(handle),
                EventKind::DaemonNotice,
                format!("{handle}: Codex stopped on a content notice, and Armada could not start its fresh-session handover thread: {err}. Waiting for a person to intervene."),
                json!({ "codex_filter_handover": "failed", "detail": detail, "error": err.to_string() }),
                None,
            );
            *next_state = AgentState::ContentFiltered { detail };
            return WatchOutcome::Continue;
        }
        WatchOutcome::HoldInFlight
    }

    fn run_codex_filter_handover(&self, tree: &str, handle: &str, expected_agent_id: &str, expected_pty_id: &str, detail: &str, observed_human_input: u64) {
        let mut held = self.hold_run_queued(tree, handle, RunWork::Restart);
        let key = (tree.to_owned(), handle.to_owned());
        let abort_unstarted = || {
            if self.codex_filter_episode(tree, handle, expected_agent_id).is_some_and(|ep| ep.phase == Phase::Claimed) {
                self.clear_codex_filter_episode(tree, handle);
            }
        };

        let Ok(mut stored) = self.db.get_agent(tree, handle) else {
            abort_unstarted();
            return;
        };
        let Some(sess) = self.ptys.get(tree, handle).filter(|s| s.pty_id == expected_pty_id && s.is_alive()) else {
            abort_unstarted();
            return;
        };
        // Re-verify all exclusions under the run hold before stopping the PTY.
        if stored.agent_id != expected_agent_id
            || stored.manifest.cli != CliKind::Codex
            || sess.personal
            || persons_terminal(&stored)
            || stored.lineage.read_only_fork
            || matches!(stored.state, AgentState::Paused { .. } | AgentState::Draining { .. } | AgentState::Stopped | AgentState::Exited { .. })
            || stored.state.on_box()
            || PersonsDialog::in_record(&stored.state).is_some()
            || self.db.handover_pending(tree, handle).unwrap_or(true)
        {
            abort_unstarted();
            return;
        }
        let (screen, unfaint) = sess.active_bottom_text_unfaint(u16::MAX);
        let (typing_active, return_waiting, person_at) = self.with_run(&key, |m| {
            let waiting = m.codex_return.as_ref().is_some_and(|first| first.waiting_for_acceptance(&screen, &stored));
            (m.typed.is_some(), waiting, m.person_typed_at)
        });
        if typing_active
            || return_waiting
            || self.person_typing(person_at)
            || sess.human_input() != observed_human_input
            || PersonsDialog::on_screen(CliKind::Codex, &screen).is_some()
            || self.codex_wait_holds(&stored, &screen)
            || !olo_agent_screen::field_empty_drawn(olo_agent_screen::Agent::Codex, &screen, &unfaint)
            || olo_agent_screen::codex_cybersecurity_filter(&screen).is_none()
        {
            abort_unstarted();
            return;
        }

        // If Codex has not yet recorded its conversation ID (e.g. first turn),
        // probe the live process's open rollout file before stopping the PTY so
        // the neutral handover prompt includes the transcript paths.
        if stored.lineage.conversation_id.is_none() {
            let (snap, _) = sess.sample_resources(&olo_armada_pty::ProcTable::read());
            if let Finding::Known(id) = self.look_for_conversation(&stored, sess.pid, &snap.descendant_pids) {
                let store = self.store_of(&stored.manifest);
                take_conversation(&mut stored, &store, id);
                let lineage = stored.lineage.clone();
                if let Ok(updated) = self.db.update_agent(tree, handle, |ag| ag.lineage = lineage) {
                    stored = updated;
                }
            }
        }

        let initial_conv = stored.lineage.conversation_id.clone();
        let fail_for_human = |why: &str, update_filtered: bool| {
            let mut ep = self.codex_filter_episode(tree, handle, expected_agent_id).unwrap_or(Episode {
                agent_id: expected_agent_id.to_owned(),
                phase: Phase::StoppedForHuman,
                claimed_at_ms: self.clock_ms(),
                source_conversation_id: initial_conv.clone(),
                handover_msg_id: None,
                handover_turn_completed: false,
                independent_msg_id: None,
                saw_human_intervention: false,
                detail: Some(detail.to_owned()),
                stop_notice_emitted: true,
            });
            ep.phase = Phase::StoppedForHuman;
            ep.detail = Some(detail.to_owned());
            ep.stop_notice_emitted = true;
            let _ = self.save_codex_filter_episode(tree, handle, &ep);
            if update_filtered && let Ok(ag) = self.db.update_agent(tree, handle, |ag| ag.state = AgentState::ContentFiltered { detail: detail.to_owned() }) {
                self.told(&ag);
            }
            let _ = self.emit(
                tree,
                Some(expected_agent_id),
                Some(handle),
                EventKind::DaemonNotice,
                format!("{handle}: Codex stopped on a content notice, and automatic fresh-session handover could not complete ({why}). Waiting for a person to intervene."),
                json!({ "codex_filter_handover": "failed", "detail": detail, "reason": why }),
                None,
            );
        };

        if let Some((_, why)) = self.start_asks(&mut stored) {
            fail_for_human(&why, true);
            return;
        }
        if let Err((_, why)) = self.handover_source(&stored) {
            fail_for_human(&why, true);
            return;
        }

        let envelope = self.daemon_handover_envelope();
        let (new_stored, handover_item) = match self.fresh_same_harness_handover(stored.clone(), &envelope, &mut held) {
            Ok(pair) => pair,
            Err((_, why)) => {
                fail_for_human(&why, false);
                return;
            }
        };

        // Persist HandoverPending + handover_msg_id BEFORE starting the fresh
        // Codex run so delivery of `handover_item.id` is always recognized as
        // this episode's handover prompt and never races ahead of SQLite state.
        let from_conv = new_stored.lineage.left.last().map(|left| left.id.clone()).or_else(|| stored.lineage.conversation_id.clone());
        let pending = Episode {
            agent_id: new_stored.agent_id.clone(),
            phase: Phase::HandoverPending,
            claimed_at_ms: self.clock_ms(),
            source_conversation_id: from_conv.clone(),
            handover_msg_id: Some(handover_item.id.clone()),
            handover_turn_completed: false,
            independent_msg_id: None,
            saw_human_intervention: false,
            detail: Some(detail.to_owned()),
            stop_notice_emitted: false,
        };
        let _ = self.save_codex_filter_episode(tree, handle, &pending);

        let _ = self.emit(
            tree,
            Some(&new_stored.agent_id),
            Some(handle),
            EventKind::DaemonNotice,
            format!("{handle}: Codex stopped on a content notice; started a fresh Codex session with a transcript handover (1 automatic retry used)."),
            json!({
                "codex_filter_handover": "handover",
                "handover_msg_id": handover_item.id,
                "from_conversation_id": from_conv,
                "detail": detail,
            }),
            None,
        );

        let caller = CallerContext::operator();
        if let Err((_, why)) = self.start_held(tree, handle, &caller, &held, &super::activity::Actor::default()) {
            fail_for_human(&format!("fresh session saved with handover pending, but failed to start: {why}"), false);
        }
    }
}
