//! `CMRA` v1 little-endian framed binary wire codec and validation helpers.

use super::{PROTOCOL_VERSION, REQUIRED_CAPABILITIES, RattleAuthorityError};
use crate::decisions::lifecycle::{
    AgentKind, BindingFacts, BindingVerdict, CompactAdmission, CompactAdmissionFacts,
    CompactErrorKind, CompactFailureClass, ConfigCrossFieldError, ConfigFacts, OperateAction,
    OperateCommand, Phase, PostStopCleanupAction, StopFinishAction, StopPath, TabRenameDecision,
    TeamCrossFieldError, TeamFacts,
};
use crate::decisions::message_protocol::{
    BusinessCompletion, CliDisplayKind, FeedbackForwardAction, OutcomeMapping, QueryReplyMode,
    ReceiptCategory, ReceiptStatus, ReconcileFacts, ReconcileVerdict, SendOutcome, TerminateReason,
    TicketBatchPlan, TimelineState,
};

pub const REQ_MAGIC: &[u8; 4] = b"CMRA";
pub const ACK_MAGIC: &[u8; 4] = b"CMRK";
pub const MAX_FRAME_LEN: usize = 65536;
pub const MAX_NAME_LEN: usize = 256;

/// Validates and lowercases a 64-hex-character SHA-256 digest string.
pub fn normalize_sha256(raw: &str) -> Result<String, RattleAuthorityError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RattleAuthorityError::InvalidExpectedSha256 {
            detail: "expected SHA-256 must be exactly 64 hex characters".into(),
        });
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates the 8-byte `CMRK` handshake acknowledgement header.
pub fn validate_handshake_ack(ack: &[u8; 8]) -> Result<(), RattleAuthorityError> {
    if &ack[0..4] != ACK_MAGIC {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "invalid handshake magic: {:02x?}",
            &ack[0..4]
        )));
    }
    let version = u16::from_le_bytes([ack[4], ack[5]]);
    if version != PROTOCOL_VERSION {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "unsupported handshake version: {version}"
        )));
    }
    validate_capabilities(u16::from_le_bytes([ack[6], ack[7]]))
}

fn validate_capabilities(caps: u16) -> Result<(), RattleAuthorityError> {
    if caps != REQUIRED_CAPABILITIES {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "unexpected authority capabilities: 0x{caps:04x} (expected 0x{REQUIRED_CAPABILITIES:04x})"
        )));
    }
    Ok(())
}

/// Wraps concatenated op payloads into a complete `CMRA` v1 one-shot framed request.
pub fn encode_batch_request(
    ops_payload: &[u8],
    op_count: u16,
) -> Result<Vec<u8>, RattleAuthorityError> {
    let frame_len = ops_payload.len().saturating_add(2);
    if frame_len > MAX_FRAME_LEN {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "batch frame exceeds {MAX_FRAME_LEN} bytes ({frame_len})"
        )));
    }
    let mut out = Vec::with_capacity(12 + frame_len);
    out.extend_from_slice(REQ_MAGIC);
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(frame_len as u32).to_le_bytes());
    out.extend_from_slice(&op_count.to_le_bytes());
    out.extend_from_slice(ops_payload);
    Ok(out)
}

/// Validates a response frame body (`op_count` + op responses) and returns the inner op bytes.
pub fn unwrap_response_body(body: &[u8], expected_ops: u16) -> Result<&[u8], RattleAuthorityError> {
    if body.len() < 2 {
        return Err(RattleAuthorityError::ProtocolViolation(
            "response frame shorter than 2-byte op_count".into(),
        ));
    }
    let count = u16::from_le_bytes([body[0], body[1]]);
    if count != expected_ops {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "response op_count mismatch: expected {expected_ops}, got {count}"
        )));
    }
    Ok(&body[2..])
}

/// Fails closed when shadow mode observes a divergence between Rust and Rattle.
pub fn ensure_parity_eq<T: PartialEq + std::fmt::Debug>(
    remote: &T,
    local: &T,
    op: &str,
) -> Result<(), RattleAuthorityError> {
    if remote != local {
        return Err(RattleAuthorityError::ShadowMismatch {
            op: op.to_owned(),
            detail: format!("rattle={remote:?}, rust={local:?}"),
        });
    }
    Ok(())
}

/// Strict response reader over a `CMRA` v1 response payload slice.
pub struct Decoder<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn take_u8(&mut self) -> Result<u8, RattleAuthorityError> {
        let Some(&v) = self.buf.get(self.pos) else {
            return Err(RattleAuthorityError::ProtocolViolation(
                "truncated response payload".into(),
            ));
        };
        self.pos += 1;
        Ok(v)
    }

    pub fn take_bool(&mut self) -> Result<bool, RattleAuthorityError> {
        match self.take_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(RattleAuthorityError::ProtocolViolation(format!(
                "invalid boolean byte {other}"
            ))),
        }
    }

    pub fn ensure_eof(&self) -> Result<(), RattleAuthorityError> {
        if self.pos != self.buf.len() {
            return Err(RattleAuthorityError::ProtocolViolation(format!(
                "trailing bytes in response frame ({} unconsumed)",
                self.buf.len() - self.pos
            )));
        }
        Ok(())
    }

    pub fn take_enum<T>(
        &mut self,
        decode: fn(u8) -> Option<T>,
        name: &str,
    ) -> Result<T, RattleAuthorityError> {
        let tag = self.take_u8()?;
        decode(tag).ok_or_else(|| {
            RattleAuthorityError::ProtocolViolation(format!("invalid {name} tag {tag}"))
        })
    }
}

pub fn push_bool(out: &mut Vec<u8>, v: bool) {
    out.push(u8::from(v));
}

pub fn push_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub fn push_opt_u64(out: &mut Vec<u8>, v: Option<u64>) {
    match v {
        Some(val) => {
            out.push(1);
            push_u64(out, val);
        }
        None => {
            out.push(0);
            push_u64(out, 0);
        }
    }
}

// ── //lifecycle op encoders (0x10..=0x21) ───────────────────────────────────

pub fn enc_phase_is_stopped(out: &mut Vec<u8>, phase: Phase) {
    out.extend_from_slice(&[0x10, phase as u8]);
}

pub fn enc_phase_is_uncertain(out: &mut Vec<u8>, phase: Phase) {
    out.extend_from_slice(&[0x11, phase as u8]);
}

pub fn enc_can_stop_unstarted(
    out: &mut Vec<u8>,
    phase: Phase,
    request_issued: bool,
    has_server: bool,
    has_handle: bool,
) {
    out.extend_from_slice(&[
        0x12,
        phase as u8,
        u8::from(request_issued),
        u8::from(has_server),
        u8::from(has_handle),
    ]);
}

pub fn enc_decide_stop_path(
    out: &mut Vec<u8>,
    phase: Phase,
    request_issued: bool,
    has_server: bool,
    has_handle: bool,
) {
    out.extend_from_slice(&[
        0x13,
        phase as u8,
        u8::from(request_issued),
        u8::from(has_server),
        u8::from(has_handle),
    ]);
}

pub fn enc_decide_operate_action(out: &mut Vec<u8>, cmd: OperateCommand, phase: Phase) {
    out.extend_from_slice(&[0x14, cmd as u8, phase as u8]);
}

pub fn enc_should_preserve_unknown_outcome(
    out: &mut Vec<u8>,
    cmd: OperateCommand,
    phase_before: Phase,
    mutated: bool,
) {
    out.extend_from_slice(&[0x15, cmd as u8, phase_before as u8, u8::from(mutated)]);
}

pub fn enc_finish_stop_action(out: &mut Vec<u8>, server_owned: bool, empty: bool) {
    out.extend_from_slice(&[0x16, u8::from(server_owned), u8::from(empty)]);
}

pub fn enc_decide_tui_workspace_owned(
    out: &mut Vec<u8>,
    has_ext: bool,
    has_team: bool,
    actual_matches: bool,
) {
    out.extend_from_slice(&[
        0x17,
        u8::from(has_ext),
        u8::from(has_team),
        u8::from(actual_matches),
    ]);
}

pub fn enc_tab_owned_by_team(
    out: &mut Vec<u8>,
    has_root: bool,
    has_target: bool,
    total_terminals: u64,
    owned_terminals: u64,
    non_terminal_nodes: u64,
) {
    out.extend_from_slice(&[0x18, u8::from(has_root), u8::from(has_target)]);
    push_u64(out, total_terminals);
    push_u64(out, owned_terminals);
    push_u64(out, non_terminal_nodes);
}

pub fn enc_decide_tab_rename(
    out: &mut Vec<u8>,
    tab_found: bool,
    tab_owned: bool,
    shared_roles: bool,
    name_matches: bool,
) {
    out.extend_from_slice(&[
        0x19,
        u8::from(tab_found),
        u8::from(tab_owned),
        u8::from(shared_roles),
        u8::from(name_matches),
    ]);
}

pub fn enc_stop_order_priority(out: &mut Vec<u8>, is_dispatcher: bool) {
    out.extend_from_slice(&[0x1A, u8::from(is_dispatcher)]);
}

pub fn enc_plan_role_stop_cleanup(
    out: &mut Vec<u8>,
    stop_ok: bool,
    has_record: bool,
    phase_after: Phase,
    has_context: bool,
    agent: AgentKind,
) {
    out.extend_from_slice(&[
        0x1B,
        u8::from(stop_ok),
        u8::from(has_record),
        phase_after as u8,
        u8::from(has_context),
        agent as u8,
    ]);
}

pub fn enc_is_reserved_core_team_name(
    out: &mut Vec<u8>,
    name: &[u8],
) -> Result<(), RattleAuthorityError> {
    if name.len() > MAX_NAME_LEN {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "team name length exceeds {MAX_NAME_LEN}"
        )));
    }
    out.push(0x1C);
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(name);
    Ok(())
}

pub fn enc_validate_config_cross_fields(out: &mut Vec<u8>, f: ConfigFacts) {
    out.extend_from_slice(&[
        0x1D,
        f.runtime as u8,
        f.agent as u8,
        u8::from(f.has_app),
        u8::from(f.has_app_target),
        u8::from(f.has_host),
        u8::from(f.host_has_workspace_id),
        u8::from(f.has_workspace_label),
        u8::from(f.has_team_workspace),
        u8::from(f.has_team_project),
        u8::from(f.app_has_space_id),
        u8::from(f.has_opencode_options),
        u8::from(f.has_feedback_instance),
        u8::from(f.trust_cwd),
        u8::from(f.has_explicit_settings_arg),
        u8::from(f.has_auto_compact_override),
        u8::from(f.team_name_reserved_for_core),
    ]);
}

pub fn enc_validate_team_cross_fields(out: &mut Vec<u8>, f: TeamFacts) {
    out.extend_from_slice(&[
        0x1E,
        f.runtime as u8,
        u8::from(f.has_host),
        u8::from(f.has_app_target),
    ]);
    push_u64(out, f.total_role_count);
    push_u64(out, f.distinct_role_count);
    out.extend_from_slice(&[
        u8::from(f.dispatcher_in_roles),
        u8::from(f.any_role_has_tab_id),
        u8::from(f.has_workspace_label),
        u8::from(f.team_name_reserved_for_core),
    ]);
}

pub fn enc_decide_binding_status(out: &mut Vec<u8>, f: BindingFacts) {
    out.extend_from_slice(&[
        0x1F,
        u8::from(f.is_dispatcher),
        f.binding_file as u8,
        f.binding_ref as u8,
        u8::from(f.ref_target_matches),
        u8::from(f.team_matches),
        u8::from(f.config_peers_match),
        u8::from(f.dispatcher_context_ok),
        u8::from(f.dispatcher_has_handle),
        u8::from(f.dispatcher_handle_matches),
        u8::from(f.dispatcher_session_ok),
        u8::from(f.dispatcher_opencode_ok),
        u8::from(f.worker_context_ok),
        u8::from(f.worker_has_handle),
        u8::from(f.worker_handle_matches),
        u8::from(f.worker_session_ok),
        u8::from(f.worker_opencode_ok),
    ]);
}

pub fn enc_decide_compact_admission(out: &mut Vec<u8>, f: CompactAdmissionFacts) {
    out.extend_from_slice(&[
        0x20,
        f.runtime as u8,
        f.agent as u8,
        u8::from(f.container_busy),
        u8::from(f.hook_reports_idle),
        u8::from(f.core_reported),
        u8::from(f.core_reports_idle),
        u8::from(f.core_reports_done),
    ]);
}

pub fn enc_classify_compact_failure(out: &mut Vec<u8>, kind: CompactErrorKind) {
    out.extend_from_slice(&[0x21, kind as u8]);
}

// ── //message_protocol op encoders (0x30..=0x3B) ────────────────────────────

pub fn enc_map_send_outcome(out: &mut Vec<u8>, outcome: SendOutcome) {
    out.extend_from_slice(&[0x30, outcome as u8]);
}

pub fn enc_cli_display_to_receipt_category(out: &mut Vec<u8>, cli: CliDisplayKind) {
    out.extend_from_slice(&[0x31, cli as u8]);
}

pub fn enc_timeline_init(out: &mut Vec<u8>) {
    out.push(0x32);
}

pub fn enc_timeline_step(out: &mut Vec<u8>, st: TimelineState, next: ReceiptStatus) {
    out.extend_from_slice(&[
        0x33,
        u8::from(st.has_any),
        st.latest_status as u8,
        u8::from(st.had_accepted),
        u8::from(st.had_unconfirmed),
        st.business_completion as u8,
        next as u8,
    ]);
}

pub fn enc_decide_query_reply_mode(
    out: &mut Vec<u8>,
    origin_dirs: u64,
    bound_origin_dirs: u64,
    orphan_replies: u64,
    orphan_reply_dirs: u64,
) {
    out.push(0x34);
    push_u64(out, origin_dirs);
    push_u64(out, bound_origin_dirs);
    push_u64(out, orphan_replies);
    push_u64(out, orphan_reply_dirs);
}

pub fn enc_is_antigravity_subagent_facts(
    out: &mut Vec<u8>,
    has_parent: bool,
    has_root: bool,
    root_eq_conv: bool,
) {
    out.extend_from_slice(&[
        0x35,
        u8::from(has_parent),
        u8::from(has_root),
        u8::from(root_eq_conv),
    ]);
}

pub fn enc_decide_pre_invocation_ticket_batch(
    out: &mut Vec<u8>,
    is_subagent: bool,
    live: u64,
    matching: u64,
    mismatched: u64,
    session_changed: bool,
    session_differs: bool,
) {
    out.extend_from_slice(&[0x36, u8::from(is_subagent)]);
    push_u64(out, live);
    push_u64(out, matching);
    push_u64(out, mismatched);
    out.extend_from_slice(&[u8::from(session_changed), u8::from(session_differs)]);
}

pub fn enc_should_remember_terminated_batch(
    out: &mut Vec<u8>,
    is_subagent: bool,
    reason: TerminateReason,
) {
    out.extend_from_slice(&[0x37, u8::from(is_subagent), reason as u8]);
}

pub fn enc_allow_stale_ticket_batch(
    out: &mut Vec<u8>,
    is_subagent: bool,
    inv_num: Option<u64>,
    matches_terminated: bool,
    any_refused: bool,
    session_changed: bool,
) {
    out.extend_from_slice(&[0x38, u8::from(is_subagent)]);
    push_opt_u64(out, inv_num);
    out.extend_from_slice(&[
        u8::from(matches_terminated),
        u8::from(any_refused),
        u8::from(session_changed),
    ]);
}

pub fn enc_pre_invocation_must_refuse_before_forward(out: &mut Vec<u8>, plan: TicketBatchPlan) {
    out.extend_from_slice(&[0x39, plan as u8]);
}

pub fn enc_decide_reconcile_admissibility(out: &mut Vec<u8>, f: ReconcileFacts) {
    out.push(0x3A);
    push_u64(out, f.now_ms);
    push_u64(out, f.created_ms);
    push_u64(out, f.expires_ms);
    push_u64(out, f.required_wait_ms);
    push_bool(out, f.is_core_runtime);
    push_bool(out, f.core_reports_idle_or_done);
    push_bool(out, f.tui_reports_idle);
    push_bool(out, f.has_active_invocation);
    push_u64(out, f.invocation_received_ms);
    push_bool(out, f.latest_stop_non_idle);
}

pub fn enc_decide_feedback_session_event(
    out: &mut Vec<u8>,
    has_bound: bool,
    matches_bound: bool,
    enroll: bool,
    rejected_marked: bool,
    is_session_end: bool,
) {
    out.extend_from_slice(&[
        0x3B,
        u8::from(has_bound),
        u8::from(matches_bound),
        u8::from(enroll),
        u8::from(rejected_marked),
        u8::from(is_session_end),
    ]);
}

// ── Decoders for structured responses ───────────────────────────────────────

pub fn dec_u8(d: &mut Decoder<'_>) -> Result<u8, RattleAuthorityError> {
    d.take_u8()
}

pub fn dec_bool(d: &mut Decoder<'_>) -> Result<bool, RattleAuthorityError> {
    d.take_bool()
}

pub fn dec_stop_path(d: &mut Decoder<'_>) -> Result<StopPath, RattleAuthorityError> {
    d.take_enum(StopPath::from_tag, "StopPath")
}

pub fn dec_operate_action(d: &mut Decoder<'_>) -> Result<OperateAction, RattleAuthorityError> {
    d.take_enum(OperateAction::from_tag, "OperateAction")
}

pub fn dec_stop_finish_action(
    d: &mut Decoder<'_>,
) -> Result<StopFinishAction, RattleAuthorityError> {
    d.take_enum(StopFinishAction::from_tag, "StopFinishAction")
}

pub fn dec_tab_rename_decision(
    d: &mut Decoder<'_>,
) -> Result<TabRenameDecision, RattleAuthorityError> {
    d.take_enum(TabRenameDecision::from_tag, "TabRenameDecision")
}

pub fn dec_post_stop_cleanup(
    d: &mut Decoder<'_>,
) -> Result<PostStopCleanupAction, RattleAuthorityError> {
    d.take_enum(PostStopCleanupAction::from_tag, "PostStopCleanupAction")
}

pub fn dec_config_error(
    d: &mut Decoder<'_>,
) -> Result<ConfigCrossFieldError, RattleAuthorityError> {
    d.take_enum(ConfigCrossFieldError::from_tag, "ConfigCrossFieldError")
}

pub fn dec_team_error(d: &mut Decoder<'_>) -> Result<TeamCrossFieldError, RattleAuthorityError> {
    d.take_enum(TeamCrossFieldError::from_tag, "TeamCrossFieldError")
}

pub fn dec_binding_verdict(d: &mut Decoder<'_>) -> Result<BindingVerdict, RattleAuthorityError> {
    d.take_enum(BindingVerdict::from_tag, "BindingVerdict")
}

pub fn dec_compact_admission(
    d: &mut Decoder<'_>,
) -> Result<CompactAdmission, RattleAuthorityError> {
    d.take_enum(CompactAdmission::from_tag, "CompactAdmission")
}

pub fn dec_compact_failure_class(
    d: &mut Decoder<'_>,
) -> Result<CompactFailureClass, RattleAuthorityError> {
    d.take_enum(CompactFailureClass::from_tag, "CompactFailureClass")
}

pub fn dec_outcome_mapping(d: &mut Decoder<'_>) -> Result<OutcomeMapping, RattleAuthorityError> {
    let receipt_category = d.take_enum(ReceiptCategory::from_tag, "ReceiptCategory")?;
    let cli_display = d.take_enum(CliDisplayKind::from_tag, "CliDisplayKind")?;
    Ok(OutcomeMapping {
        receipt_category,
        cli_display,
    })
}

pub fn dec_receipt_category(d: &mut Decoder<'_>) -> Result<ReceiptCategory, RattleAuthorityError> {
    d.take_enum(ReceiptCategory::from_tag, "ReceiptCategory")
}

pub fn dec_timeline_state(d: &mut Decoder<'_>) -> Result<TimelineState, RattleAuthorityError> {
    let has_any = d.take_bool()?;
    let latest_status = d.take_enum(ReceiptStatus::from_tag, "ReceiptStatus")?;
    let had_accepted = d.take_bool()?;
    let had_unconfirmed = d.take_bool()?;
    let business_completion = d.take_enum(BusinessCompletion::from_tag, "BusinessCompletion")?;
    Ok(TimelineState {
        has_any,
        latest_status,
        had_accepted,
        had_unconfirmed,
        business_completion,
    })
}

pub fn dec_query_reply_mode(d: &mut Decoder<'_>) -> Result<QueryReplyMode, RattleAuthorityError> {
    d.take_enum(QueryReplyMode::from_tag, "QueryReplyMode")
}

pub fn dec_ticket_batch_plan(d: &mut Decoder<'_>) -> Result<TicketBatchPlan, RattleAuthorityError> {
    d.take_enum(TicketBatchPlan::from_tag, "TicketBatchPlan")
}

pub fn dec_reconcile_verdict(
    d: &mut Decoder<'_>,
) -> Result<ReconcileVerdict, RattleAuthorityError> {
    d.take_enum(ReconcileVerdict::from_tag, "ReconcileVerdict")
}

pub fn dec_feedback_action(
    d: &mut Decoder<'_>,
) -> Result<FeedbackForwardAction, RattleAuthorityError> {
    d.take_enum(FeedbackForwardAction::from_tag, "FeedbackForwardAction")
}
