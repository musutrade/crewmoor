//! Opt-in runtime dispatcher for `CMRA` v1 decision kernels (`Rust` / `Enforce` / `Shadow`).
//!
//! Default (no `CREWMOOR_RATTLE_AUTHORITY*` env vars): 100% pure Rust with zero I/O.
//! Configured (`enforce` or `shadow`): one-shot sealed-`memfd` Rattle ELF execution,
//! failing closed on orphan env vars, bad mode, SHA-256 mismatch, protocol errors,
//! timeouts, non-zero exits, or shadow-mode Rust ↔ Rattle divergence.

use super::client::RattleAuthorityClient;
use super::codec::{self, Decoder, ensure_parity_eq};
use super::{ENV_AUTHORITY_BIN, ENV_AUTHORITY_MODE, ENV_AUTHORITY_SHA256, RattleAuthorityError};
use crate::decisions::capability_matrix::{
    self, CapsCompactAdmission, CapsCompactAdmissionFacts, CapsReconcileFacts,
    CapsReconcileVerdict, DeliveryGuardFacts, DeliveryGuardVerdict, ResendAdmission,
    ResendAdmissionFacts, UniversalConfigError, UniversalConfigFacts, UniversalTeamError,
    UniversalTeamFacts,
};
use crate::decisions::journal_repair::{
    self, BlockedQuarantineAction, RepairDecisionFacts, RepairVerdict, Span,
};
use crate::decisions::lifecycle::{
    self, AgentKind, BindingFacts, BindingVerdict, CompactAdmission, CompactAdmissionFacts,
    CompactErrorKind, CompactFailureClass, ConfigCrossFieldError, ConfigFacts, OperateAction,
    OperateCommand, Phase, PostStopCleanupAction, StopFinishAction, StopPath, TabRenameDecision,
    TeamCrossFieldError, TeamFacts,
};
use crate::decisions::message_protocol::{
    self, CliDisplayKind, FeedbackForwardAction, OutcomeMapping, QueryReplyMode, ReceiptCategory,
    ReceiptStatus, ReconcileFacts, ReconcileVerdict, SendOutcome, TerminateReason, TicketBatchPlan,
    TimelineState,
};
use crate::decisions::policy_kernel::{
    self, AnsiDecodeError, CargoArgClass, CommandEvalFacts, CommandVerdict, EnvAssignClass,
    ManagedTool, NpmSubcommand, PathNormError, PathSeg, SessionAdmission, SessionAdmissionFacts,
    WrapperOption,
};
use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

/// Runtime authority execution mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorityMode {
    Rust,
    Enforce,
    Shadow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub mode: AuthorityMode,
    pub client: Option<RattleAuthorityClient>,
}

/// Resolves the active [`AuthorityMode`] from process environment variables,
/// failing closed on any orphan, empty, or invalid variable.
pub fn configured_mode() -> Result<AuthorityMode, RattleAuthorityError> {
    Ok(resolve_env()?.mode)
}

/// Returns `true` when Rattle authority (`Enforce` or `Shadow`) is enabled.
pub fn is_active() -> Result<bool, RattleAuthorityError> {
    Ok(configured_mode()? != AuthorityMode::Rust)
}

pub fn resolve_env() -> Result<ResolvedConfig, RattleAuthorityError> {
    resolve_env_values(
        env::var_os(ENV_AUTHORITY_BIN),
        env::var_os(ENV_AUTHORITY_SHA256),
        env::var_os(ENV_AUTHORITY_MODE),
    )
}

pub fn resolve_env_values(
    bin: Option<OsString>,
    sha256: Option<OsString>,
    mode: Option<OsString>,
) -> Result<ResolvedConfig, RattleAuthorityError> {
    let Some(bin_path) = parse_env_bin(bin)? else {
        reject_orphan_env(sha256, mode)?;
        return Ok(ResolvedConfig {
            mode: AuthorityMode::Rust,
            client: None,
        });
    };
    let expected_sha256 = parse_env_sha256(sha256)?;
    let parsed_mode = parse_authority_mode(mode)?;
    let client = RattleAuthorityClient::new(PathBuf::from(bin_path), expected_sha256);
    Ok(ResolvedConfig {
        mode: parsed_mode,
        client: Some(client),
    })
}

fn parse_env_bin(bin: Option<OsString>) -> Result<Option<OsString>, RattleAuthorityError> {
    let Some(raw) = bin else {
        return Ok(None);
    };
    if raw.is_empty() || raw.to_str().is_some_and(|s| s.trim().is_empty()) {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "{ENV_AUTHORITY_BIN} is set but empty or whitespace"
        )));
    }
    Ok(Some(raw))
}

fn parse_env_sha256(sha256: Option<OsString>) -> Result<Option<String>, RattleAuthorityError> {
    let Some(raw) = sha256 else {
        return Ok(None);
    };
    let text = raw
        .into_string()
        .map_err(|_| RattleAuthorityError::InvalidExpectedSha256 {
            detail: format!("{ENV_AUTHORITY_SHA256} is not valid UTF-8"),
        })?;
    if text.trim().is_empty() {
        return Err(RattleAuthorityError::InvalidExpectedSha256 {
            detail: format!("{ENV_AUTHORITY_SHA256} is set but empty or whitespace"),
        });
    }
    Ok(Some(codec::normalize_sha256(&text)?))
}

fn reject_orphan_env(
    sha256: Option<OsString>,
    mode: Option<OsString>,
) -> Result<(), RattleAuthorityError> {
    if sha256.is_some() {
        return Err(RattleAuthorityError::InvalidExpectedSha256 {
            detail: format!("{ENV_AUTHORITY_SHA256} is set while {ENV_AUTHORITY_BIN} is unset"),
        });
    }
    if mode.is_some() {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "{ENV_AUTHORITY_MODE} is set while {ENV_AUTHORITY_BIN} is unset"
        )));
    }
    Ok(())
}

fn parse_authority_mode(mode: Option<OsString>) -> Result<AuthorityMode, RattleAuthorityError> {
    let Some(raw) = mode else {
        return Ok(AuthorityMode::Enforce);
    };
    let text = raw.into_string().map_err(|_| {
        RattleAuthorityError::ProtocolViolation(format!("{ENV_AUTHORITY_MODE} is not valid UTF-8"))
    })?;
    match text.as_str() {
        "enforce" => Ok(AuthorityMode::Enforce),
        "shadow" => Ok(AuthorityMode::Shadow),
        other => Err(RattleAuthorityError::ProtocolViolation(format!(
            "invalid {ENV_AUTHORITY_MODE} value {other:?} (expected \"enforce\" or \"shadow\")"
        ))),
    }
}

/// Self-contained dispatcher for explicit mode/client testing without process env vars.
#[derive(Clone, Debug)]
pub struct AuthorityDispatcher {
    mode: AuthorityMode,
    client: Option<RattleAuthorityClient>,
}

impl AuthorityDispatcher {
    pub fn rust() -> Self {
        Self {
            mode: AuthorityMode::Rust,
            client: None,
        }
    }

    pub fn from_resolved(cfg: ResolvedConfig) -> Self {
        Self {
            mode: cfg.mode,
            client: cfg.client,
        }
    }

    pub fn with_client(
        mode: AuthorityMode,
        client: RattleAuthorityClient,
    ) -> Result<Self, RattleAuthorityError> {
        if mode == AuthorityMode::Rust {
            return Err(RattleAuthorityError::ProtocolViolation(
                "with_client requires Enforce or Shadow mode".into(),
            ));
        }
        Ok(Self {
            mode,
            client: Some(client),
        })
    }

    pub fn mode(&self) -> AuthorityMode {
        self.mode
    }

    pub fn dispatch<T: PartialEq + std::fmt::Debug>(
        &self,
        op_name: &str,
        req: &[u8],
        local: impl FnOnce() -> T,
        decode: impl FnOnce(&mut Decoder<'_>) -> Result<T, RattleAuthorityError>,
    ) -> Result<T, RattleAuthorityError> {
        match self.mode {
            AuthorityMode::Rust => Ok(local()),
            AuthorityMode::Enforce => self.require_client()?.call_single(req, decode),
            AuthorityMode::Shadow => self.dispatch_shadow(op_name, req, local, decode),
        }
    }

    fn dispatch_shadow<T: PartialEq + std::fmt::Debug>(
        &self,
        op_name: &str,
        req: &[u8],
        local: impl FnOnce() -> T,
        decode: impl FnOnce(&mut Decoder<'_>) -> Result<T, RattleAuthorityError>,
    ) -> Result<T, RattleAuthorityError> {
        let remote = self.require_client()?.call_single(req, decode)?;
        verify_shadow_result(remote, local(), op_name)
    }

    fn require_client(&self) -> Result<&RattleAuthorityClient, RattleAuthorityError> {
        self.client.as_ref().ok_or_else(|| {
            RattleAuthorityError::ProtocolViolation("authority client missing".into())
        })
    }
}

fn verify_shadow_result<T: PartialEq + std::fmt::Debug>(
    remote: T,
    expected: T,
    op_name: &str,
) -> Result<T, RattleAuthorityError> {
    ensure_parity_eq(&remote, &expected, op_name)?;
    Ok(remote)
}

fn eval_global<T: PartialEq + std::fmt::Debug>(
    op_name: &str,
    req: &[u8],
    local: impl FnOnce() -> T,
    decode: impl FnOnce(&mut Decoder<'_>) -> Result<T, RattleAuthorityError>,
) -> Result<T, RattleAuthorityError> {
    let dispatcher = AuthorityDispatcher::from_resolved(resolve_env()?);
    dispatcher.dispatch(op_name, req, local, decode)
}

// ── //lifecycle runtime entrypoints ─────────────────────────────────────────

pub fn phase_is_stopped(phase: Phase) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_phase_is_stopped(&mut req, phase);
    eval_global(
        "phase_is_stopped",
        &req,
        || lifecycle::phase_is_stopped(phase),
        codec::dec_bool,
    )
}

pub fn phase_is_uncertain(phase: Phase) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_phase_is_uncertain(&mut req, phase);
    eval_global(
        "phase_is_uncertain",
        &req,
        || lifecycle::phase_is_uncertain(phase),
        codec::dec_bool,
    )
}

pub fn can_stop_unstarted(
    phase: Phase,
    request_issued: bool,
    has_server: bool,
    has_handle: bool,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(5);
    codec::enc_can_stop_unstarted(&mut req, phase, request_issued, has_server, has_handle);
    eval_global(
        "can_stop_unstarted",
        &req,
        || lifecycle::can_stop_unstarted(phase, request_issued, has_server, has_handle),
        codec::dec_bool,
    )
}

pub fn decide_stop_path(
    phase: Phase,
    request_issued: bool,
    has_server: bool,
    has_handle: bool,
) -> Result<StopPath, RattleAuthorityError> {
    let mut req = Vec::with_capacity(5);
    codec::enc_decide_stop_path(&mut req, phase, request_issued, has_server, has_handle);
    eval_global(
        "decide_stop_path",
        &req,
        || lifecycle::decide_stop_path(phase, request_issued, has_server, has_handle),
        codec::dec_stop_path,
    )
}

pub fn decide_operate_action(
    cmd: OperateCommand,
    phase: Phase,
) -> Result<OperateAction, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3);
    codec::enc_decide_operate_action(&mut req, cmd, phase);
    eval_global(
        "decide_operate_action",
        &req,
        || lifecycle::decide_operate_action(cmd, phase),
        codec::dec_operate_action,
    )
}

pub fn should_preserve_unknown_outcome(
    cmd: OperateCommand,
    phase_before: Phase,
    mutated: bool,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(4);
    codec::enc_should_preserve_unknown_outcome(&mut req, cmd, phase_before, mutated);
    eval_global(
        "should_preserve_unknown_outcome",
        &req,
        || lifecycle::should_preserve_unknown_outcome(cmd, phase_before, mutated),
        codec::dec_bool,
    )
}

pub fn finish_stop_action(
    server_owned: bool,
    empty: bool,
) -> Result<StopFinishAction, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3);
    codec::enc_finish_stop_action(&mut req, server_owned, empty);
    eval_global(
        "finish_stop_action",
        &req,
        || lifecycle::finish_stop_action(server_owned, empty),
        codec::dec_stop_finish_action,
    )
}

pub fn decide_tui_workspace_owned(
    has_ext: bool,
    has_team: bool,
    actual_matches: bool,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(4);
    codec::enc_decide_tui_workspace_owned(&mut req, has_ext, has_team, actual_matches);
    eval_global(
        "decide_tui_workspace_owned",
        &req,
        || lifecycle::decide_tui_workspace_owned(has_ext, has_team, actual_matches),
        codec::dec_bool,
    )
}

pub fn tab_owned_by_team(
    has_root: bool,
    has_target: bool,
    total_terminals: u64,
    owned_terminals: u64,
    non_terminal_nodes: u64,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(27);
    codec::enc_tab_owned_by_team(
        &mut req,
        has_root,
        has_target,
        total_terminals,
        owned_terminals,
        non_terminal_nodes,
    );
    eval_global(
        "tab_owned_by_team",
        &req,
        || {
            lifecycle::tab_owned_by_team(
                has_root,
                has_target,
                total_terminals,
                owned_terminals,
                non_terminal_nodes,
            )
        },
        codec::dec_bool,
    )
}

pub fn decide_tab_rename(
    tab_found: bool,
    tab_owned: bool,
    shared_roles: bool,
    name_matches: bool,
) -> Result<TabRenameDecision, RattleAuthorityError> {
    let mut req = Vec::with_capacity(5);
    codec::enc_decide_tab_rename(&mut req, tab_found, tab_owned, shared_roles, name_matches);
    eval_global(
        "decide_tab_rename",
        &req,
        || lifecycle::decide_tab_rename(tab_found, tab_owned, shared_roles, name_matches),
        codec::dec_tab_rename_decision,
    )
}

pub fn stop_order_priority(is_dispatcher: bool) -> Result<u8, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_stop_order_priority(&mut req, is_dispatcher);
    eval_global(
        "stop_order_priority",
        &req,
        || lifecycle::stop_order_priority(is_dispatcher),
        codec::dec_u8,
    )
}

pub fn plan_role_stop_cleanup(
    stop_ok: bool,
    has_record: bool,
    phase_after: Phase,
    has_context: bool,
    agent: AgentKind,
) -> Result<PostStopCleanupAction, RattleAuthorityError> {
    let mut req = Vec::with_capacity(6);
    codec::enc_plan_role_stop_cleanup(
        &mut req,
        stop_ok,
        has_record,
        phase_after,
        has_context,
        agent,
    );
    eval_global(
        "plan_role_stop_cleanup",
        &req,
        || lifecycle::plan_role_stop_cleanup(stop_ok, has_record, phase_after, has_context, agent),
        codec::dec_post_stop_cleanup,
    )
}

pub fn is_reserved_core_team_name(name: &[u8]) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + name.len());
    codec::enc_is_reserved_core_team_name(&mut req, name)?;
    eval_global(
        "is_reserved_core_team_name",
        &req,
        || lifecycle::is_reserved_core_team_name(name),
        codec::dec_bool,
    )
}

pub fn validate_config_cross_fields(
    facts: ConfigFacts,
) -> Result<ConfigCrossFieldError, RattleAuthorityError> {
    let mut req = Vec::with_capacity(17);
    codec::enc_validate_config_cross_fields(&mut req, facts);
    eval_global(
        "validate_config_cross_fields",
        &req,
        || lifecycle::validate_config_cross_fields(facts),
        codec::dec_config_error,
    )
}

pub fn validate_team_cross_fields(
    facts: TeamFacts,
) -> Result<TeamCrossFieldError, RattleAuthorityError> {
    let mut req = Vec::with_capacity(24);
    codec::enc_validate_team_cross_fields(&mut req, facts);
    eval_global(
        "validate_team_cross_fields",
        &req,
        || lifecycle::validate_team_cross_fields(facts),
        codec::dec_team_error,
    )
}

pub fn decide_binding_status(facts: BindingFacts) -> Result<BindingVerdict, RattleAuthorityError> {
    let mut req = Vec::with_capacity(17);
    codec::enc_decide_binding_status(&mut req, facts);
    eval_global(
        "decide_binding_status",
        &req,
        || lifecycle::decide_binding_status(facts),
        codec::dec_binding_verdict,
    )
}

pub fn decide_compact_admission(
    facts: CompactAdmissionFacts,
) -> Result<CompactAdmission, RattleAuthorityError> {
    let mut req = Vec::with_capacity(8);
    codec::enc_decide_compact_admission(&mut req, facts);
    eval_global(
        "decide_compact_admission",
        &req,
        || lifecycle::decide_compact_admission(facts),
        codec::dec_compact_admission,
    )
}

pub fn classify_compact_failure(
    kind: CompactErrorKind,
) -> Result<CompactFailureClass, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_classify_compact_failure(&mut req, kind);
    eval_global(
        "classify_compact_failure",
        &req,
        || lifecycle::classify_compact_failure(kind),
        codec::dec_compact_failure_class,
    )
}

// ── //message_protocol runtime entrypoints ──────────────────────────────────

pub fn map_send_outcome(outcome: SendOutcome) -> Result<OutcomeMapping, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_map_send_outcome(&mut req, outcome);
    eval_global(
        "map_send_outcome",
        &req,
        || message_protocol::map_send_outcome(outcome),
        codec::dec_outcome_mapping,
    )
}

pub fn cli_display_to_receipt_category(
    cli: CliDisplayKind,
) -> Result<ReceiptCategory, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_cli_display_to_receipt_category(&mut req, cli);
    eval_global(
        "cli_display_to_receipt_category",
        &req,
        || message_protocol::cli_display_to_receipt_category(cli),
        codec::dec_receipt_category,
    )
}

pub fn timeline_init() -> Result<TimelineState, RattleAuthorityError> {
    let mut req = Vec::with_capacity(1);
    codec::enc_timeline_init(&mut req);
    eval_global(
        "timeline_init",
        &req,
        message_protocol::timeline_init,
        codec::dec_timeline_state,
    )
}

pub fn timeline_step(
    state: TimelineState,
    status: ReceiptStatus,
) -> Result<TimelineState, RattleAuthorityError> {
    let mut req = Vec::with_capacity(7);
    codec::enc_timeline_step(&mut req, state, status);
    eval_global(
        "timeline_step",
        &req,
        || message_protocol::timeline_step(state, status),
        codec::dec_timeline_state,
    )
}

pub fn decide_query_reply_mode(
    origin_dirs: u64,
    bound_origin_dirs: u64,
    orphan_replies: u64,
    orphan_reply_dirs: u64,
) -> Result<QueryReplyMode, RattleAuthorityError> {
    let mut req = Vec::with_capacity(33);
    codec::enc_decide_query_reply_mode(
        &mut req,
        origin_dirs,
        bound_origin_dirs,
        orphan_replies,
        orphan_reply_dirs,
    );
    eval_global(
        "decide_query_reply_mode",
        &req,
        || {
            message_protocol::decide_query_reply_mode(
                origin_dirs,
                bound_origin_dirs,
                orphan_replies,
                orphan_reply_dirs,
            )
        },
        codec::dec_query_reply_mode,
    )
}

pub fn is_antigravity_subagent_facts(
    has_parent: bool,
    has_root: bool,
    root_eq_conv: bool,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(4);
    codec::enc_is_antigravity_subagent_facts(&mut req, has_parent, has_root, root_eq_conv);
    eval_global(
        "is_antigravity_subagent_facts",
        &req,
        || message_protocol::is_antigravity_subagent_facts(has_parent, has_root, root_eq_conv),
        codec::dec_bool,
    )
}

pub fn decide_pre_invocation_ticket_batch(
    is_subagent: bool,
    live: u64,
    matching: u64,
    mismatched: u64,
    session_changed: bool,
    session_differs: bool,
) -> Result<TicketBatchPlan, RattleAuthorityError> {
    let mut req = Vec::with_capacity(28);
    codec::enc_decide_pre_invocation_ticket_batch(
        &mut req,
        is_subagent,
        live,
        matching,
        mismatched,
        session_changed,
        session_differs,
    );
    eval_global(
        "decide_pre_invocation_ticket_batch",
        &req,
        || {
            message_protocol::decide_pre_invocation_ticket_batch(
                is_subagent,
                live,
                matching,
                mismatched,
                session_changed,
                session_differs,
            )
        },
        codec::dec_ticket_batch_plan,
    )
}

pub fn should_remember_terminated_batch(
    is_subagent: bool,
    reason: TerminateReason,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3);
    codec::enc_should_remember_terminated_batch(&mut req, is_subagent, reason);
    eval_global(
        "should_remember_terminated_batch",
        &req,
        || message_protocol::should_remember_terminated_batch(is_subagent, reason),
        codec::dec_bool,
    )
}

pub fn allow_stale_ticket_batch(
    is_subagent: bool,
    inv_num: Option<u64>,
    matches_terminated: bool,
    any_refused: bool,
    session_changed: bool,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(14);
    codec::enc_allow_stale_ticket_batch(
        &mut req,
        is_subagent,
        inv_num,
        matches_terminated,
        any_refused,
        session_changed,
    );
    eval_global(
        "allow_stale_ticket_batch",
        &req,
        || {
            message_protocol::allow_stale_ticket_batch(
                is_subagent,
                inv_num,
                matches_terminated,
                any_refused,
                session_changed,
            )
        },
        codec::dec_bool,
    )
}

pub fn pre_invocation_must_refuse_before_forward(
    plan: TicketBatchPlan,
) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_pre_invocation_must_refuse_before_forward(&mut req, plan);
    eval_global(
        "pre_invocation_must_refuse_before_forward",
        &req,
        || message_protocol::pre_invocation_must_refuse_before_forward(plan),
        codec::dec_bool,
    )
}

pub fn decide_reconcile_admissibility(
    facts: ReconcileFacts,
) -> Result<ReconcileVerdict, RattleAuthorityError> {
    let mut req = Vec::with_capacity(46);
    codec::enc_decide_reconcile_admissibility(&mut req, facts);
    eval_global(
        "decide_reconcile_admissibility",
        &req,
        || message_protocol::decide_reconcile_admissibility(facts),
        codec::dec_reconcile_verdict,
    )
}

pub fn decide_feedback_session_event(
    has_bound: bool,
    matches_bound: bool,
    enroll: bool,
    rejected_marked: bool,
    is_session_end: bool,
) -> Result<FeedbackForwardAction, RattleAuthorityError> {
    let mut req = Vec::with_capacity(6);
    codec::enc_decide_feedback_session_event(
        &mut req,
        has_bound,
        matches_bound,
        enroll,
        rejected_marked,
        is_session_end,
    );
    eval_global(
        "decide_feedback_session_event",
        &req,
        || {
            message_protocol::decide_feedback_session_event(
                has_bound,
                matches_bound,
                enroll,
                rejected_marked,
                is_session_end,
            )
        },
        codec::dec_feedback_action,
    )
}

// ── //policy_kernel runtime entrypoints (`0x40..=0x49`) ──────────────────────

pub fn decode_ansi_c(
    input: &[u8],
) -> Result<Result<Vec<u8>, AnsiDecodeError>, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + input.len());
    codec::enc_decode_ansi_c(&mut req, input)?;
    eval_global(
        "decode_ansi_c",
        &req,
        || policy_kernel::decode_ansi_c(input),
        codec::dec_ansi_result,
    )
}

pub fn normalize_path_segments(segs: &[PathSeg]) -> Result<Vec<u32>, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + segs.len() * 5);
    codec::enc_normalize_path_segments(&mut req, segs)?;
    eval_global(
        "normalize_path_segments",
        &req,
        || policy_kernel::normalize_path_segments(segs),
        codec::dec_path_segments,
    )
}

pub fn normalize_lexical_path(
    input: &[u8],
) -> Result<Result<Vec<u8>, PathNormError>, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + input.len());
    codec::enc_normalize_lexical_path(&mut req, input)?;
    eval_global(
        "normalize_lexical_path",
        &req,
        || policy_kernel::normalize_lexical_path(input),
        codec::dec_lexical_path_result,
    )
}

pub fn classify_managed_tool(name: &[u8]) -> Result<ManagedTool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + name.len());
    codec::enc_classify_managed_tool(&mut req, name)?;
    eval_global(
        "classify_managed_tool",
        &req,
        || policy_kernel::classify_managed_tool(name),
        codec::dec_managed_tool,
    )
}

pub fn classify_wrapper_option(
    tool: ManagedTool,
    arg: &[u8],
) -> Result<WrapperOption, RattleAuthorityError> {
    let mut req = Vec::with_capacity(4 + arg.len());
    codec::enc_classify_wrapper_option(&mut req, tool, arg)?;
    eval_global(
        "classify_wrapper_option",
        &req,
        || policy_kernel::classify_wrapper_option(tool, arg),
        codec::dec_wrapper_option,
    )
}

pub fn classify_cargo_arg(arg: &[u8]) -> Result<CargoArgClass, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + arg.len());
    codec::enc_classify_cargo_arg(&mut req, arg)?;
    eval_global(
        "classify_cargo_arg",
        &req,
        || policy_kernel::classify_cargo_arg(arg),
        codec::dec_cargo_arg_class,
    )
}

pub fn classify_env_assignment(arg: &[u8]) -> Result<EnvAssignClass, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + arg.len());
    codec::enc_classify_env_assignment(&mut req, arg)?;
    eval_global(
        "classify_env_assignment",
        &req,
        || policy_kernel::classify_env_assignment(arg),
        codec::dec_env_assign_class,
    )
}

pub fn decide_command_verdict(
    facts: CommandEvalFacts,
) -> Result<CommandVerdict, RattleAuthorityError> {
    let mut req = Vec::with_capacity(13);
    codec::enc_decide_command_verdict(&mut req, facts);
    eval_global(
        "decide_command_verdict",
        &req,
        || policy_kernel::decide_command_verdict(facts),
        codec::dec_command_verdict,
    )
}

pub fn decide_session_admission(
    facts: SessionAdmissionFacts,
) -> Result<SessionAdmission, RattleAuthorityError> {
    let mut req = Vec::with_capacity(12);
    codec::enc_decide_session_admission(&mut req, facts);
    eval_global(
        "decide_session_admission",
        &req,
        || policy_kernel::decide_session_admission(facts),
        codec::dec_session_admission,
    )
}

pub fn classify_npm_subcommand(arg: &[u8]) -> Result<NpmSubcommand, RattleAuthorityError> {
    let mut req = Vec::with_capacity(3 + arg.len());
    codec::enc_classify_npm_subcommand(&mut req, arg)?;
    eval_global(
        "classify_npm_subcommand",
        &req,
        || policy_kernel::classify_npm_subcommand(arg),
        codec::dec_npm_subcommand,
    )
}

// ── //journal_repair runtime entrypoints (`0x50..=0x54`) ─────────────────────

pub fn scan_object_spans(buf: &[u8]) -> Result<Vec<Span>, RattleAuthorityError> {
    let mut req = Vec::with_capacity(5 + buf.len());
    codec::enc_scan_object_spans(&mut req, buf)?;
    eval_global(
        "scan_object_spans",
        &req,
        || journal_repair::scan_object_spans(buf),
        codec::dec_spans,
    )
}

pub fn compute_unrecovered_gaps(
    total_len: usize,
    recovered: &[Span],
) -> Result<Vec<Span>, RattleAuthorityError> {
    let mut req = Vec::with_capacity(9 + recovered.len() * 8);
    codec::enc_compute_unrecovered_gaps(&mut req, total_len, recovered)?;
    let local =
        journal_repair::compute_unrecovered_gaps(total_len, recovered).ok_or_else(|| {
            RattleAuthorityError::ProtocolViolation(
                "invalid recovered span sequence for gap computation".into(),
            )
        })?;
    eval_global(
        "compute_unrecovered_gaps",
        &req,
        move || local,
        codec::dec_spans,
    )
}

pub fn has_rejection_fragment(buf: &[u8]) -> Result<bool, RattleAuthorityError> {
    let mut req = Vec::with_capacity(5 + buf.len());
    codec::enc_has_rejection_fragment(&mut req, buf)?;
    eval_global(
        "has_rejection_fragment",
        &req,
        || journal_repair::has_rejection_fragment(buf),
        codec::dec_bool,
    )
}

pub fn decide_repair_verdict(
    facts: RepairDecisionFacts,
) -> Result<RepairVerdict, RattleAuthorityError> {
    let mut req = Vec::with_capacity(5);
    codec::enc_decide_repair_verdict(&mut req, facts);
    eval_global(
        "decide_repair_verdict",
        &req,
        || journal_repair::decide_repair_verdict(facts),
        codec::dec_repair_verdict,
    )
}

pub fn decide_blocked_quarantine_action(
    existing_same_hash_quarantine: bool,
) -> Result<BlockedQuarantineAction, RattleAuthorityError> {
    let mut req = Vec::with_capacity(2);
    codec::enc_decide_blocked_quarantine_action(&mut req, existing_same_hash_quarantine);
    eval_global(
        "decide_blocked_quarantine_action",
        &req,
        || journal_repair::decide_blocked_quarantine_action(existing_same_hash_quarantine),
        codec::dec_blocked_quarantine_action,
    )
}

// ── //capability_matrix runtime entrypoints (`0x60..=0x65`) ──────────────────

pub fn decide_compact_admission_by_caps(
    facts: CapsCompactAdmissionFacts,
) -> Result<CapsCompactAdmission, RattleAuthorityError> {
    let mut req = Vec::with_capacity(15);
    codec::enc_decide_compact_admission_by_caps(&mut req, facts);
    eval_global(
        "decide_compact_admission_by_caps",
        &req,
        || capability_matrix::decide_compact_admission_by_caps(facts),
        codec::dec_caps_compact_admission,
    )
}

pub fn decide_resend_admission_by_caps(
    facts: ResendAdmissionFacts,
) -> Result<ResendAdmission, RattleAuthorityError> {
    let mut req = Vec::with_capacity(13);
    codec::enc_decide_resend_admission_by_caps(&mut req, facts);
    eval_global(
        "decide_resend_admission_by_caps",
        &req,
        || capability_matrix::decide_resend_admission_by_caps(facts),
        codec::dec_resend_admission,
    )
}

pub fn decide_reconcile_by_caps(
    facts: CapsReconcileFacts,
) -> Result<CapsReconcileVerdict, RattleAuthorityError> {
    let mut req = Vec::with_capacity(54);
    codec::enc_decide_reconcile_by_caps(&mut req, facts);
    eval_global(
        "decide_reconcile_by_caps",
        &req,
        || capability_matrix::decide_reconcile_by_caps(facts),
        codec::dec_caps_reconcile_verdict,
    )
}

pub fn decide_delivery_guard_by_caps(
    facts: DeliveryGuardFacts,
) -> Result<DeliveryGuardVerdict, RattleAuthorityError> {
    let mut req = Vec::with_capacity(13);
    codec::enc_decide_delivery_guard_by_caps(&mut req, facts);
    eval_global(
        "decide_delivery_guard_by_caps",
        &req,
        || capability_matrix::decide_delivery_guard_by_caps(facts),
        codec::dec_delivery_guard_verdict,
    )
}

pub fn validate_universal_config_facts(
    facts: UniversalConfigFacts,
) -> Result<UniversalConfigError, RattleAuthorityError> {
    let mut req = Vec::with_capacity(8);
    codec::enc_validate_universal_config_facts(&mut req, facts);
    eval_global(
        "validate_universal_config_facts",
        &req,
        || capability_matrix::validate_universal_config_facts(facts),
        codec::dec_universal_config_error,
    )
}

pub fn validate_universal_team_facts(
    facts: UniversalTeamFacts,
) -> Result<UniversalTeamError, RattleAuthorityError> {
    let mut req = Vec::with_capacity(20);
    codec::enc_validate_universal_team_facts(&mut req, facts);
    eval_global(
        "validate_universal_team_facts",
        &req,
        || capability_matrix::validate_universal_team_facts(facts),
        codec::dec_universal_team_error,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_result_verifier_accepts_match_and_fails_closed_on_mismatch() {
        assert_eq!(verify_shadow_result(true, true, "op").ok(), Some(true));
        assert!(matches!(
            verify_shadow_result(true, false, "op"),
            Err(RattleAuthorityError::ShadowMismatch { .. })
        ));
    }
}
