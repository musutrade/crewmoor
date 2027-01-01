//! Pure message protocol, receipt timeline aggregation, Antigravity PreInvocation /
//! reconcile state machine, and feedback halt-storm deduplication decisions.
//!
//! Mirrored 1:1 by `rattle-authority/message_protocol` (`#![total]` + AnTT proofs).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SendOutcome {
    Accepted = 0,
    TicketQueued = 1,
    HookInjected = 2,
    RejectedAgentBlocked = 3,
    RejectedNotStarted = 4,
    RejectedSpawnFailed = 5,
    RejectedCoreNotSubmitted = 6,
    RejectedCoreRejected = 7,
    RejectedJournalCorrupt = 8,
    RejectedSessionChanged = 9,
    RejectedSocketChanged = 10,
    RejectedRoleInvalid = 11,
    RejectedMessageInvalid = 12,
    RejectedProcessOrLocationMismatch = 13,
    RejectedBeforeSubmitOther = 14,
    UnconfirmedTimeout = 15,
    UnconfirmedPostSubmitIdentityChanged = 16,
    UnconfirmedPostSubmitWithdrawn = 17,
    UnconfirmedHookRefused = 18,
    UnconfirmedOther = 19,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ReceiptCategory {
    ChannelAccepted = 0,
    RejectedBeforeSubmit = 1,
    Unconfirmed = 2,
}

const ALL_RECEIPT_CATEGORIES: &[ReceiptCategory] = &[
    ReceiptCategory::ChannelAccepted,
    ReceiptCategory::RejectedBeforeSubmit,
    ReceiptCategory::Unconfirmed,
];

impl ReceiptCategory {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_RECEIPT_CATEGORIES.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CliDisplayKind {
    Accepted = 0,
    TicketQueued = 1,
    HookInjected = 2,
    RejectedBeforeSubmit = 3,
    Unconfirmed = 4,
}

const ALL_CLI_DISPLAY_KINDS: &[CliDisplayKind] = &[
    CliDisplayKind::Accepted,
    CliDisplayKind::TicketQueued,
    CliDisplayKind::HookInjected,
    CliDisplayKind::RejectedBeforeSubmit,
    CliDisplayKind::Unconfirmed,
];

impl CliDisplayKind {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_CLI_DISPLAY_KINDS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutcomeMapping {
    pub receipt_category: ReceiptCategory,
    pub cli_display: CliDisplayKind,
}

const SEND_OUTCOME_MAP: &[OutcomeMapping] = &[
    OutcomeMapping {
        receipt_category: ReceiptCategory::ChannelAccepted,
        cli_display: CliDisplayKind::Accepted,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::ChannelAccepted,
        cli_display: CliDisplayKind::TicketQueued,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::ChannelAccepted,
        cli_display: CliDisplayKind::HookInjected,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::RejectedBeforeSubmit,
        cli_display: CliDisplayKind::RejectedBeforeSubmit,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::Unconfirmed,
        cli_display: CliDisplayKind::Unconfirmed,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::Unconfirmed,
        cli_display: CliDisplayKind::Unconfirmed,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::Unconfirmed,
        cli_display: CliDisplayKind::Unconfirmed,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::Unconfirmed,
        cli_display: CliDisplayKind::Unconfirmed,
    },
    OutcomeMapping {
        receipt_category: ReceiptCategory::Unconfirmed,
        cli_display: CliDisplayKind::Unconfirmed,
    },
];

const CLI_TO_RECEIPT_TABLE: &[ReceiptCategory] = &[
    ReceiptCategory::ChannelAccepted,
    ReceiptCategory::ChannelAccepted,
    ReceiptCategory::ChannelAccepted,
    ReceiptCategory::RejectedBeforeSubmit,
    ReceiptCategory::Unconfirmed,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ReceiptStatus {
    ChannelAccepted = 0,
    RejectedBeforeSubmit = 1,
    Unconfirmed = 2,
    TicketRevoked = 3,
}

const ALL_RECEIPT_STATUSES: &[ReceiptStatus] = &[
    ReceiptStatus::ChannelAccepted,
    ReceiptStatus::RejectedBeforeSubmit,
    ReceiptStatus::Unconfirmed,
    ReceiptStatus::TicketRevoked,
];

impl ReceiptStatus {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_RECEIPT_STATUSES.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BusinessCompletion {
    Unknown = 0,
    InferredForbidden = 1,
}

const ALL_BUSINESS_COMPLETIONS: &[BusinessCompletion] = &[
    BusinessCompletion::Unknown,
    BusinessCompletion::InferredForbidden,
];

impl BusinessCompletion {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_BUSINESS_COMPLETIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimelineState {
    pub has_any: bool,
    pub latest_status: ReceiptStatus,
    pub had_accepted: bool,
    pub had_unconfirmed: bool,
    pub business_completion: BusinessCompletion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum QueryReplyMode {
    NoReplies = 0,
    OrphanSingleDirectionReplies = 1,
    OrphanMultipleDirectionReplies = 2,
    PrimaryDirectionReplies = 3,
    AmbiguousMultiDirectionReplies = 4,
}

const ALL_QUERY_REPLY_MODES: &[QueryReplyMode] = &[
    QueryReplyMode::NoReplies,
    QueryReplyMode::OrphanSingleDirectionReplies,
    QueryReplyMode::OrphanMultipleDirectionReplies,
    QueryReplyMode::PrimaryDirectionReplies,
    QueryReplyMode::AmbiguousMultiDirectionReplies,
];

impl QueryReplyMode {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_QUERY_REPLY_MODES.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TicketBatchPlan {
    HandleUnavailable = 0,
    RefuseAllAndTerminateFirst = 1,
    IsolateRefuseMismatchedAndClaimValid = 2,
    ClaimAllAndInject = 3,
}

const ALL_TICKET_BATCH_PLANS: &[TicketBatchPlan] = &[
    TicketBatchPlan::HandleUnavailable,
    TicketBatchPlan::RefuseAllAndTerminateFirst,
    TicketBatchPlan::IsolateRefuseMismatchedAndClaimValid,
    TicketBatchPlan::ClaimAllAndInject,
];

impl TicketBatchPlan {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_TICKET_BATCH_PLANS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TerminateReason {
    Unavailable = 0,
    Refused = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ReconcileVerdict {
    AllowExpired = 0,
    DenyWaitWindowNotElapsed = 1,
    AllowCoreIdle = 2,
    AllowTuiIdle = 3,
    DenyNotIdleOrActiveInvocation = 4,
}

const ALL_RECONCILE_VERDICTS: &[ReconcileVerdict] = &[
    ReconcileVerdict::AllowExpired,
    ReconcileVerdict::DenyWaitWindowNotElapsed,
    ReconcileVerdict::AllowCoreIdle,
    ReconcileVerdict::AllowTuiIdle,
    ReconcileVerdict::DenyNotIdleOrActiveInvocation,
];

impl ReconcileVerdict {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_RECONCILE_VERDICTS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconcileFacts {
    pub now_ms: u64,
    pub created_ms: u64,
    pub expires_ms: u64,
    pub required_wait_ms: u64,
    pub is_core_runtime: bool,
    pub core_reports_idle_or_done: bool,
    pub tui_reports_idle: bool,
    pub has_active_invocation: bool,
    pub invocation_received_ms: u64,
    pub latest_stop_non_idle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FeedbackForwardAction {
    RecordAndForwardNormal = 0,
    RecordLocalOnly = 1,
    RejectAndForwardHaltOnce = 2,
    RejectLocalOnlySuppressed = 3,
    RefuseUnbound = 4,
}

const ALL_FEEDBACK_ACTIONS: &[FeedbackForwardAction] = &[
    FeedbackForwardAction::RecordAndForwardNormal,
    FeedbackForwardAction::RecordLocalOnly,
    FeedbackForwardAction::RejectAndForwardHaltOnce,
    FeedbackForwardAction::RejectLocalOnlySuppressed,
    FeedbackForwardAction::RefuseUnbound,
];

impl FeedbackForwardAction {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_FEEDBACK_ACTIONS.get(usize::from(tag)).copied()
    }
}

pub fn map_send_outcome(outcome: SendOutcome) -> OutcomeMapping {
    SEND_OUTCOME_MAP[outcome as usize]
}

pub fn cli_display_to_receipt_category(cli: CliDisplayKind) -> ReceiptCategory {
    CLI_TO_RECEIPT_TABLE[cli as usize]
}

pub fn timeline_init() -> TimelineState {
    TimelineState {
        has_any: false,
        latest_status: ReceiptStatus::RejectedBeforeSubmit,
        had_accepted: false,
        had_unconfirmed: false,
        business_completion: BusinessCompletion::Unknown,
    }
}

pub fn timeline_step(state: TimelineState, status: ReceiptStatus) -> TimelineState {
    TimelineState {
        has_any: true,
        latest_status: status,
        had_accepted: state.had_accepted || status == ReceiptStatus::ChannelAccepted,
        had_unconfirmed: state.had_unconfirmed || status == ReceiptStatus::Unconfirmed,
        business_completion: BusinessCompletion::Unknown,
    }
}

pub fn decide_query_reply_mode(
    origin_dirs: u64,
    bound_origin_dirs: u64,
    orphan_replies: u64,
    orphan_reply_dirs: u64,
) -> QueryReplyMode {
    if origin_dirs == 0 {
        return decide_orphan_reply_mode(orphan_replies, orphan_reply_dirs);
    }
    if origin_dirs == 1 || bound_origin_dirs == 1 {
        QueryReplyMode::PrimaryDirectionReplies
    } else {
        QueryReplyMode::AmbiguousMultiDirectionReplies
    }
}

fn decide_orphan_reply_mode(orphan_replies: u64, orphan_reply_dirs: u64) -> QueryReplyMode {
    if orphan_replies == 0 {
        QueryReplyMode::NoReplies
    } else if orphan_reply_dirs == 1 {
        QueryReplyMode::OrphanSingleDirectionReplies
    } else {
        QueryReplyMode::OrphanMultipleDirectionReplies
    }
}

pub fn is_antigravity_subagent_facts(
    has_nonempty_parent: bool,
    has_nonempty_root: bool,
    root_equals_conversation: bool,
) -> bool {
    has_nonempty_parent || (has_nonempty_root && !root_equals_conversation)
}

pub fn decide_pre_invocation_ticket_batch(
    is_subagent: bool,
    live_ticket_count: u64,
    matching_ticket_count: u64,
    mismatched_ticket_count: u64,
    session_already_changed: bool,
    session_differs_from_bound: bool,
) -> TicketBatchPlan {
    if live_ticket_count == 0 {
        return TicketBatchPlan::HandleUnavailable;
    }
    if is_subagent || session_already_changed || session_differs_from_bound {
        return TicketBatchPlan::RefuseAllAndTerminateFirst;
    }
    decide_healthy_batch_plan(matching_ticket_count, mismatched_ticket_count)
}

fn decide_healthy_batch_plan(matching: u64, mismatched: u64) -> TicketBatchPlan {
    if mismatched > 0 && matching > 0 {
        TicketBatchPlan::IsolateRefuseMismatchedAndClaimValid
    } else if mismatched == 0 && matching > 0 {
        TicketBatchPlan::ClaimAllAndInject
    } else {
        TicketBatchPlan::RefuseAllAndTerminateFirst
    }
}

pub fn should_remember_terminated_batch(is_subagent: bool, reason: TerminateReason) -> bool {
    !is_subagent && reason == TerminateReason::Unavailable
}

pub fn allow_stale_ticket_batch(
    is_subagent: bool,
    invocation_num: Option<u64>,
    matches_terminated_batch: bool,
    any_token_refused: bool,
    session_already_changed: bool,
) -> bool {
    if is_subagent || any_token_refused || session_already_changed {
        return false;
    }
    invocation_num.is_some_and(|n| n > 0) || matches_terminated_batch
}

pub fn pre_invocation_must_refuse_before_forward(plan: TicketBatchPlan) -> bool {
    matches!(
        plan,
        TicketBatchPlan::RefuseAllAndTerminateFirst
            | TicketBatchPlan::IsolateRefuseMismatchedAndClaimValid
    )
}

fn elapsed_at_least(now: u64, start: u64, required: u64) -> bool {
    now >= start && (now - start) >= required
}

pub fn decide_reconcile_admissibility(f: ReconcileFacts) -> ReconcileVerdict {
    if f.now_ms >= f.expires_ms {
        return ReconcileVerdict::AllowExpired;
    }
    if !elapsed_at_least(f.now_ms, f.created_ms, f.required_wait_ms) {
        return ReconcileVerdict::DenyWaitWindowNotElapsed;
    }
    if f.latest_stop_non_idle {
        return ReconcileVerdict::DenyNotIdleOrActiveInvocation;
    }
    decide_live_reconcile_runtime(f)
}

fn decide_live_reconcile_runtime(f: ReconcileFacts) -> ReconcileVerdict {
    if f.is_core_runtime {
        return decide_core_reconcile(f);
    }
    if f.tui_reports_idle && !f.has_active_invocation {
        ReconcileVerdict::AllowTuiIdle
    } else {
        ReconcileVerdict::DenyNotIdleOrActiveInvocation
    }
}

fn decide_core_reconcile(f: ReconcileFacts) -> ReconcileVerdict {
    if !f.core_reports_idle_or_done {
        return ReconcileVerdict::DenyNotIdleOrActiveInvocation;
    }
    let inv_cleared = !f.has_active_invocation
        || elapsed_at_least(f.now_ms, f.invocation_received_ms, f.required_wait_ms);
    if inv_cleared {
        ReconcileVerdict::AllowCoreIdle
    } else {
        ReconcileVerdict::DenyNotIdleOrActiveInvocation
    }
}

pub fn decide_feedback_session_event(
    has_bound_session: bool,
    session_matches_bound: bool,
    enroll: bool,
    session_rejected_already_marked: bool,
    is_session_end_event: bool,
) -> FeedbackForwardAction {
    if !has_bound_session {
        return decide_unbound_feedback_event(enroll, is_session_end_event);
    }
    if session_matches_bound {
        return normal_feedback_action(is_session_end_event);
    }
    rejected_feedback_action(session_rejected_already_marked)
}

fn decide_unbound_feedback_event(
    enroll: bool,
    is_session_end_event: bool,
) -> FeedbackForwardAction {
    if enroll {
        normal_feedback_action(is_session_end_event)
    } else {
        FeedbackForwardAction::RefuseUnbound
    }
}

fn normal_feedback_action(is_session_end_event: bool) -> FeedbackForwardAction {
    if is_session_end_event {
        FeedbackForwardAction::RecordAndForwardNormal
    } else {
        FeedbackForwardAction::RecordLocalOnly
    }
}

fn rejected_feedback_action(already_marked: bool) -> FeedbackForwardAction {
    if already_marked {
        FeedbackForwardAction::RejectLocalOnlySuppressed
    } else {
        FeedbackForwardAction::RejectAndForwardHaltOnce
    }
}
