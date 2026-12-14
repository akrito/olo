//! Rich typed agent states, structured approval/question boxes, usage, and telemetry.

use serde::{Deserialize, Serialize};

use crate::types::{CliKind, Effort, LaneSpec, SessionLineage};

/// One selectable option inside a structured approval box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalChoice {
    pub index: usize,
    pub label: String,
    /// True for choices like "Yes, and don't ask again" / permission-mode escalations.
    /// Requires explicit `--allow-mode-change` to select.
    pub changes_mode: bool,
    /// True for single-action "Yes / Allow once" choices.
    pub safe_once: bool,
    /// True for rejection / cancel choices.
    pub is_reject: bool,
}

/// The `tool` of an [`ApprovalBox`] that asks to trust a folder (a harness's first start
/// in it), rather than leave for a tool call.
pub const FOLDER_TRUST_TOOL: &str = "folder_trust";

/// The `dialog` of a [`QuestionBox`] that is a harness's warning before it runs with no
/// permission checks (Claude Code's "Bypass Permissions mode", an agent with Full
/// Permissions): a person's to answer, in the agent's terminal, never an agent's.
pub const FULL_PERMISSIONS_DIALOG: &str = "full_permissions_warning";
/// Codex's screen over a conversation its shared background server still holds ("This
/// conversation is open in another app … press R to continue here"): a person's to
/// answer, when the other app has let go. Seen, 0.174.
pub const CODEX_OPEN_ELSEWHERE_DIALOG: &str = "codex_open_elsewhere";
/// Codex's review of hooks new or changed since it was last told to trust them ("Hooks
/// need review … Trust all and continue"): a person's, whose yes Codex keeps in the
/// account's settings. Seen, 0.174.
pub const CODEX_HOOKS_REVIEW_DIALOG: &str = "codex_hooks_review";
/// Codex's Command Center, its list of tasks holding the keyboard ("? help · ↑/↓ move ·
/// enter open"), where it stands after a person's no to its folder's trust or their ← at
/// its prompt: a person's screen, never typed into. Seen, 0.174.
pub const CODEX_COMMAND_CENTER_DIALOG: &str = "codex_command_center";
/// Codex offers to update the shared CLI. A person can skip it with Escape.
pub const CODEX_UPDATE_OFFER_DIALOG: &str = "codex_update_offer";
/// Codex can update or restart the background server shared by all projects.
pub const CODEX_DAEMON_MENU_DIALOG: &str = "codex_daemon_menu";
/// The question's `dialog` when Armada leaves Codex's rate-limit menu for a person.
pub const CODEX_RATE_LIMIT_SWITCH_DIALOG: &str = "codex_rate_limit_switch";
/// The `dialog` of [`AgentState::QuotaExhausted`] while Claude Code's menu at its account's
/// usage limit stands (`/rate-limit-options`: stop and wait, wait here and go on, switch to
/// usage credits, which spends the account's money): a person's to answer, in the agent's
/// terminal, never an agent's. Seen, 2.1.339.
pub const CLAUDE_LIMIT_MENU_DIALOG: &str = "claude_limit_menu";
/// The `dialog` of [`AgentState::QuotaExhausted`] where a chooser of Antigravity's stands
/// under its line at the limit ("⚠ Individual quota reached. Please upgrade your
/// subscription …") in place of its chat field. Never seen (1.5.26 draws the line alone,
/// over its empty prompt): an offer with choices, were a version to draw one, is a person's
/// to answer, in the agent's terminal, never an agent's.
pub const AGY_QUOTA_CHOOSER_DIALOG: &str = "agy_quota_chooser";

/// Structured approval dialog extracted by `olo-armadad` (never an empty generic question).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalBox {
    pub approval_id: String,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    pub summary: String,
    pub choices: Vec<ApprovalChoice>,
    pub raw_box: String,
    pub raised_at: i64,
    #[serde(default)]
    pub reraise_count: u32,
    /// Which box this is, as the screen shows it: the same while it stands (a spinner, a
    /// countdown or the mark moving under it change nothing), another for the next box,
    /// even one asking the same again after an answer. Empty for a box from before
    /// 2026-12-07.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub screen_key: String,
    /// Where its words come from: `"hook"` (the harness's own, the call exactly as it is
    /// to run) or `"screen"` (read off the box; `hook_silent` where the harness's hooks
    /// are alive for this run and said nothing of it).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub words_from: String,
    /// Whether the box shows its call whole, in its reader's own word: not cut with an
    /// ellipsis, no lines folded or hidden ("⋯ 28 lines hidden"), not hanging on an
    /// operator. Nothing is allowed by what is read of a box that isn't. A box from a
    /// daemon before 2026-12-08 has no word: false, not whole, the safe way round.
    #[serde(default)]
    pub shown_whole: bool,
    /// A box Claude Code draws taller than its terminal shows, its call scrolled away and
    /// its rows read as no request, a question or nothing: known from its hook's report of
    /// the request alone (`words_from` "hook", the call whole in `command`). It has no
    /// choices, and nothing is typed into it, by the daemon, Auto Approve or anyone's answer:
    /// a person answers it in its terminal (ARMADA-HOST-4 B4). And Pi's box whose numbers,
    /// as its reader reads them, don't run 1, 2, 3 … from 1 (its top above the rows read, a
    /// numbered list over it taken in): its words as read (`words_from` "screen"), no
    /// choices, answered there the same (box-mends). False on every box a daemon before it
    /// raised.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

/// Structured non-approval question (either blocking or Codex mid-turn queued).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionBox {
    pub question_id: String,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// True when the harness queued this question while a turn is still running (e.g. Codex).
    #[serde(default)]
    pub queued: bool,
    pub raised_at: i64,
    /// What the question is, where it is a harness's own dialog that is a person's to
    /// answer ([`FULL_PERMISSIONS_DIALOG`]); none for what an agent asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
}

/// First-class typed agent state persisted in `olo-armadad`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentState {
    Starting,
    Working,
    Idle,
    Done,
    Draining {
        requested_at: i64,
        acked: bool,
    },
    Paused {
        acked: bool,
    },
    #[default]
    Stopped,
    Exited {
        code: i32,
    },
    /// Unknown liveness is ALWAYS treated conservatively as running (never auto-respawned on top).
    Unknown {
        reason: String,
    },
    WaitingApproval(ApprovalBox),
    WaitingQuestion(QuestionBox),
    /// Codex question queued while a turn is still running.
    QueuedQuestion(QuestionBox),
    /// Codex slow-response model-switch menu (never auto-picks faster model unless policy allows).
    SlowResponseMenu {
        options: Vec<String>,
        raised_at: i64,
    },
    /// Transient capacity error (e.g. Antigravity HTTP 503): retryable per job, NOT a quota pause.
    ProviderCapacity {
        provider: String,
        retry_after_secs: Option<u64>,
        detail: String,
    },
    /// True provider account quota exhaustion (triggers tree-wide quota pause policy). An
    /// agent's message, a reminder and Keep It Going's nudge wait while it stands, till its
    /// reset passes; a person's message is given (Ben's rule: "if an actual agent runs out of
    /// quota then pause and await instructions").
    QuotaExhausted {
        provider: String,
        account: Option<String>,
        reset_at: Option<i64>,
        /// Its harness's own words for it (its limit's line).
        detail: String,
        /// A dialog of its harness's at the limit, standing on its terminal: a person's to
        /// answer ([`CLAUDE_LIMIT_MENU_DIALOG`]). None from an older daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dialog: Option<String>,
    },
    /// Expired provider authentication (hard rule: daemon NEVER auto-types login commands).
    AuthExpired {
        provider: String,
        account: Option<String>,
        detail: String,
    },
    ContentFiltered {
        detail: String,
    },
    /// Two-stage verified resume detected the harness opened a different conversation.
    ResumeMismatch {
        expected: String,
        actual: String,
    },
}

impl AgentState {
    /// When its harness says its usage limit resets, in its own words ("Dec 14, 12am (UTC)",
    /// "3:05 PM"), where it is out of quota and says so. None for a count from when its
    /// line was drawn (Antigravity's "Resets in 148h13m48s."): said again later, it would be
    /// wrong; its moment is `reset_at`.
    pub fn resets_said(&self) -> Option<&str> {
        let Self::QuotaExhausted { detail, .. } = self else { return None };
        let lower = detail.to_ascii_lowercase();
        let at = ["resets ", "try again at "].iter().find_map(|w| lower.find(w).map(|i| i + w.len()))?;
        if lower[at..].starts_with("in ") {
            return None;
        }
        let rest = detail.get(at..)?;
        // (Up to its zone's bracket, where it names one; else up to the sentence's end.)
        let end = rest.find(')').map(|i| i + 1).or_else(|| rest.find(". ")).unwrap_or(rest.len());
        Some(rest[..end].trim().trim_end_matches('.')).filter(|w| !w.is_empty())
    }

    /// Whether its harness's dialog at the usage limit stands ([`CLAUDE_LIMIT_MENU_DIALOG`],
    /// [`AGY_QUOTA_CHOOSER_DIALOG`]): a person's to answer.
    pub fn limit_menu_stands(&self) -> bool {
        matches!(self, Self::QuotaExhausted { dialog: Some(d), .. } if d == CLAUDE_LIMIT_MENU_DIALOG || d == AGY_QUOTA_CHOOSER_DIALOG)
    }

    /// Conservative liveness check: `Unknown` counts as live/running so `up` never duplicates it.
    pub fn is_live(&self) -> bool {
        !matches!(self, Self::Stopped | Self::Exited { .. } | Self::Done)
    }

    /// True when an approval, question, slow-response menu, auth prompt, quota stop, content filter stop, or resume mismatch needs attention.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self,
            Self::WaitingApproval(_)
                | Self::WaitingQuestion(_)
                | Self::QueuedQuestion(_)
                | Self::SlowResponseMenu { .. }
                | Self::AuthExpired { .. }
                | Self::QuotaExhausted { .. }
                | Self::ContentFiltered { .. }
                | Self::ResumeMismatch { .. }
        )
    }

    /// True when a standing interactive dialog box is on screen (blocks unsafe verbs like compact).
    pub fn on_box(&self) -> bool {
        matches!(self, Self::WaitingApproval(_) | Self::WaitingQuestion(_) | Self::QueuedQuestion(_) | Self::SlowResponseMenu { .. })
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Draining { acked: true, .. } => "drained",
            Self::Draining { acked: false, .. } => "draining",
            Self::Paused { acked: true } => "paused",
            Self::Paused { acked: false } => "pausing",
            Self::Stopped => "stopped",
            Self::Exited { .. } => "exited",
            Self::Unknown { .. } => "unknown",
            Self::WaitingApproval(_) => "approval",
            Self::WaitingQuestion(_) => "question",
            Self::QueuedQuestion(_) => "queued-q",
            Self::SlowResponseMenu { .. } => "slow-menu",
            Self::ProviderCapacity { .. } => "capacity",
            Self::QuotaExhausted { .. } => "quota",
            Self::AuthExpired { .. } => "auth-expired",
            Self::ContentFiltered { .. } => "filtered",
            Self::ResumeMismatch { .. } => "resume-mismatch",
        }
    }
}

/// Self-declared wait state set by an agent via `oa wait-state` so leads/sweeps
/// distinguish "waiting for lead" from "waiting on own build/checks".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum WaitState {
    #[default]
    Working,
    WaitingForLead,
    WaitingForChecks,
    WaitingForLane(String),
    Custom(String),
}

impl WaitState {
    pub fn display(&self) -> String {
        match self {
            Self::Working => "working".into(),
            Self::WaitingForLead => "waiting for lead".into(),
            Self::WaitingForChecks => "waiting for checks".into(),
            Self::WaitingForLane(lane) => format!("waiting for {lane}"),
            Self::Custom(s) => s.clone(),
        }
    }
}

/// Token, context, cache, and provider-account quota usage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageStats {
    #[serde(default)]
    pub context_used_tokens: u64,
    #[serde(default)]
    pub context_limit_tokens: u64,
    #[serde(default)]
    pub context_pct: f32,
    #[serde(default)]
    pub cache_hit_pct: f32,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub quota_remaining_pct: Option<f32>,
    #[serde(default)]
    pub quota_reset_at: Option<i64>,
}

/// Live OS resource telemetry for an agent's process tree / cgroup.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceStats {
    #[serde(default)]
    pub cpu_pct: f32,
    #[serde(default)]
    pub rss_bytes: u64,
    #[serde(default)]
    pub proc_count: u32,
}

/// The screen details included in a project tree listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentScreenSummary {
    pub screen_id: String,
    pub name: String,
    pub state: AgentScreenState,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentScreenState {
    Running,
    Stopped,
}

/// Full live snapshot of one agent node for `oa list --json` and the desktop UI sidebar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hold: Option<crate::AccountHold>,
    pub agent_id: String,
    pub handle: String,
    pub tree_id: String,
    #[serde(default)]
    pub parent_handle: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    /// Present when requested, including when this agent or terminal has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screens: Option<Vec<AgentScreenSummary>>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// The names of the variables its entry sets for its runs, never their values (a
    /// provider's key may be one). None from a daemon from before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    /// The tools its harness is denied (`policy.deny_tools`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,
    /// Its harness's own flags from its entry, given after the daemon's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
    pub cli: CliKind,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    pub cwd: String,
    #[serde(default)]
    pub provider_account: Option<String>,
    pub state: AgentState,
    #[serde(default)]
    pub wait_state: WaitState,
    #[serde(default)]
    pub status_note: Option<String>,
    #[serde(default)]
    pub lineage: SessionLineage,
    #[serde(default)]
    pub usage: UsageStats,
    #[serde(default)]
    pub resources: ResourceStats,
    #[serde(default)]
    pub lane: LaneSpec,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub has_pty: bool,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub codex_wait_menu_dismissals: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub codex_rate_limit_keeps: u64,
    #[serde(default)]
    pub pty_id: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub screen_id: Option<String>,
    #[serde(default)]
    pub last_message: Option<String>,
    #[serde(default)]
    pub pinned_inbox_count: usize,
    /// Auto Approve as it acts: never a command's nor Pi's ([`Self::kept_off`] says why where
    /// its record keeps it on; `CliKind::auto_approve_answers`).
    #[serde(default)]
    pub auto_approve: bool,
    /// What its record keeps switched on that does nothing for it, and why, in words: Auto
    /// Approve or allow rules a command has from before (an earlier build's, its kind's
    /// template's), read as off, as a command shows no box of a harness's to answer; Pi's
    /// Auto Approve or allow rules, as no hook of Pi's reports a box. None for all else, and
    /// from a daemon from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_off: Option<String>,
    #[serde(default)]
    pub keep_going: bool,
    #[serde(default)]
    pub full_permissions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevation: Option<crate::ElevationView>,
    /// Its harness's sandbox, where a person chose one (Codex's: its policy's or its own
    /// flags', `harness::codex_sandbox_of`); none where it has none (codex-no-sandbox) or Full
    /// Permissions or Codex's bypass flag sets it aside, and from a daemon from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    /// Whether it starts in its harness's auto mode (`harness::auto_mode`); none from a
    /// daemon from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_mode: Option<bool>,
    /// Keep It Going's words where they aren't the default, and who set them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_going_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_going_by: Option<crate::SetBy>,
    /// Keep It Going's wait in minutes and its most in a row (`AgentPolicy`): none from a
    /// daemon from before, which waits 20 seconds and has no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_going_after_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_going_in_a_row: Option<u32>,
    /// Keep It Going nudged it this many times in a row and it did no work for them, the next
    /// due and not said: it says nothing more until the agent works or is told something.
    /// (Never while the wait after the last runs: the agent may yet work for it.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_going_rested: Option<u32>,
    /// Auto Approve's countdown in seconds and its answer to a box its harness keeps
    /// (`AgentPolicy`): none from a daemon from before, which answers 2.5 seconds after it
    /// sees a box, with no countdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_approve_after_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_prompt: Option<crate::KeptPrompt>,
    /// Auto Approve counting down over the box standing, or over a request its hook holds
    /// that no box is read as: the daemon's count, which every app shows alike. While it
    /// shows, the box isn't raised (no `approval_needed`, no notification, not in `oa
    /// watch`'s standing boxes), and needs no one: it is raised once it stops, or ends with
    /// no answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_answer: Option<AutoAnswer>,
    /// Whether its next start may use the Token Pool (`AgentPolicy::allow_token_pool`).
    #[serde(default)]
    pub allow_token_pool: bool,
    /// Running, with settings for its next start (its model, the Token Pool) other than
    /// those it started with: they take effect when it starts again.
    #[serde(default)]
    pub restart_pending: bool,
    /// Whether messages reach it by its harness's own roads at every moment (a tool's end,
    /// its turn's end, idle at its prompt), as it was started: none is typed into its
    /// terminal. Where false, the bar shows and the typed road stands (ARMADA-HOST-1 D).
    #[serde(default)]
    pub delivers_natively: bool,
    /// Whether it was given the account's own MCP connectors (Slack, Calendar, the
    /// account's servers) at its start: a person's switch alone, off by default
    /// ([`crate::types::AgentPolicy::account_mcp`]).
    #[serde(default)]
    pub account_mcp: bool,
    /// Whether its harness runs the account's own MCP servers whatever `account_mcp` says,
    /// no switch of a start's keeping them off (Antigravity: its servers are its own
    /// configuration's, `~/.gemini/config/mcp_config.json`). Words for it in the app and
    /// `oa`: "the account's MCP servers: always, its harness has no switch for them".
    #[serde(default)]
    pub account_mcp_always: bool,
    /// A start of it waiting by the clock before its harness is run (Codex's shared
    /// background server still holding its conversation from its last run): when it runs,
    /// and why. Its state is `starting` meanwhile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_waits: Option<StartWait>,
    /// What auto mode's check refused it since its turn began (until its next turn begins
    /// or its run ends).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<crate::AutoModeRefused>,
    /// The agents it waits for now, by handle, while a wait of its is held (`oa wait`):
    /// none where it waits for nothing, and never for a wait answered at once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<String>,
    /// Why it can't reach the daemon, where its sockets were removed and couldn't be made
    /// again where it looks for them: it must be started again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_off: Option<String>,
    /// When its agent was saved: from a daemon whose status says `ordered_views`, each save
    /// later than every one before, so the later of two views of one agent is the newer.
    pub updated_at: i64,
    /// When the daemon made this view, in its own order: each later than every view it made
    /// before, a list's and a push's alike, and past every one the build before it made
    /// (`ArmadaEngine::view_order`). Two views of one save (a countdown's start pushed, a
    /// list read before it) are told apart by it. Stamped by the daemon alone, never read
    /// from a request; 0 from a daemon before 2026-12-08, compared as before.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub view_order: u64,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

/// A start waiting by the clock ([`AgentView::start_waits`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartWait {
    /// When its harness is run, in ms since the epoch.
    pub at_ms: i64,
    /// Why, in words: "Codex’s shared background server holds its conversation from its
    /// last run".
    pub why: String,
}

/// Auto Approve counting down to its answer: of the box standing, or of a request its
/// harness's hook made (held for it) whose box isn't read as that request's (yet).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoAnswer {
    /// The box it answers; empty where it counts over a request no box is read as.
    pub approval_id: String,
    /// The hook's request it answers, where it has one (Claude Code's): what Stop names
    /// where no box is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// What that request asks, in its hook's words ("Bash: cargo test"): what it answers
    /// where no box shows it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub words: String,
    /// Yes, or No to a box its harness keeps for a person (`KeptPrompt::No`).
    pub yes: bool,
    /// Milliseconds left when the view was made, by the daemon's clock: an app counts on
    /// from when it had the view, whatever its own clock says.
    pub left_ms: u64,
}

impl AgentView {
    pub fn live_codex_footer(&self) -> Option<&(String, String)> {
        self.lineage.codex_footer.as_deref().filter(|_| self.cli == CliKind::Codex && self.has_pty && self.state.is_live())
    }

    pub fn shown_effort(&self) -> Option<Effort> {
        if let Some((_, effort)) = self.live_codex_footer() {
            return Effort::parse(effort);
        }
        if self.cli == CliKind::Codex && self.has_pty && self.state.is_live() && self.restart_pending {
            return self.lineage.started_with.as_ref().and_then(|s| s.effort);
        }
        self.effort
    }

    /// Whether this view is older than `shown`, one of the same agent: news already passed,
    /// to be let go where views are ordered (a push that waited behind a list read after
    /// it, or one the daemon sent late, put a working terminal back to "Starting").
    pub fn older_than(&self, shown: &AgentView) -> bool {
        self.agent_id == shown.agent_id
            && (self.updated_at < shown.updated_at || (self.updated_at == shown.updated_at && self.view_order != 0 && self.view_order < shown.view_order))
    }

    /// Whether it needs a person now (`AgentState::needs_attention`): not while Auto
    /// Approve counts down over its box, which the daemon doesn't raise until the count
    /// stops, or ends with no answer; and while it is cut off from the daemon.
    pub fn needs_someone(&self) -> bool {
        (self.state.needs_attention() && self.auto_answer.is_none()) || self.cut_off.is_some()
    }
}

/// The agents `listed`, each as `shown` has it where that is newer: a view pushed after the
/// list was read, and before its answer came, is kept. (Replaced by the list, a person's
/// terminal said "starting" for as long as it ran: the push that it was running came first,
/// and nothing changed after.) For views that are ordered (`DaemonStatus::ordered_views`).
pub fn newest_views(listed: Vec<AgentView>, shown: &[AgentView]) -> Vec<AgentView> {
    // (Each found by its id once: looked for along the list, a refresh of thousands of
    // agents compared each with each on the window's thread.)
    let by_id: std::collections::HashMap<&str, &AgentView> = shown.iter().map(|s| (s.agent_id.as_str(), s)).collect();
    listed
        .into_iter()
        .map(|a| match by_id.get(a.agent_id.as_str()) {
            Some(newer) if a.older_than(newer) => (*newer).clone(),
            _ => a,
        })
        .collect()
}
