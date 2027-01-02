//! Minimal per-binding message receipt persistence and read-only ID query (Issue #74).
//!
//! Records only structured delivery facts (never message bodies or raw stderr) in a sibling
//! JSONL log scoped to the binding's exact team and endpoint instances. Queries are strictly
//! read-only: zero writes, zero lock files, zero container/Hook calls, and FIFO-safe.
use super::{
    Binding, HandoffKind, HandoffVerdict, Message, NotStarted, PostSubmitError, Receipt,
    SUBMISSION_UNCONFIRMED, SubmissionError, VerificationStatus,
};
use crate::{
    Result, config,
    feedback::{journal, model},
    transport::SpawnError,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const LOCK_WAIT: Duration = Duration::from_millis(200);
const ALLOWED_TRANSPORTS: &[&str] = &[
    "accepted",
    "ticket-queued",
    "hook-injected",
    "remote-accepted",
    "remote-dedup",
];
pub(crate) const ALLOWED_UNCONFIRMED_KINDS: &[&str] = &[
    "timeout",
    "post_submit_identity_changed",
    "post_submit_withdrawn",
    "hook_refused",
    "remote_receipt_lost",
    "remote_unconfirmed",
    "submission_unconfirmed",
    "payload_conflict_after_submit",
];
const ALLOWED_REVOKED_KINDS: &[&str] = &["orphan_ticket_revoked"];
pub(crate) const ALLOWED_REFUSAL_KINDS: &[&str] = &[
    "agent_blocked",
    "not_started",
    "spawn_failed",
    "core_not_submitted",
    "core_rejected",
    "journal_corrupt",
    "session_changed",
    "socket_changed",
    "role_invalid",
    "message_invalid",
    "process_or_location_mismatch",
    "unauthorized_sender",
    "binding_mismatch",
    "auth_failed",
    "payload_tampered",
    "payload_conflict",
    "receive_lock_busy",
    "endpoint_invalid",
    "remote_rejected",
    "rejected_before_submit",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    ChannelAccepted,
    RejectedBeforeSubmit,
    Unconfirmed,
    TicketRevoked,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptRecord {
    pub recorded_ms: u64,
    pub team: String,
    pub dispatcher_instance: String,
    pub worker_instance: String,
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_binding_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub delivery: DeliveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_kind: Option<HandoffKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_verdict: Option<HandoffVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_verification: Option<VerificationStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_by: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sla_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_incarnation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orca_old_host: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueryReport {
    pub team: String,
    pub binding: BindingRoles,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_session_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_session_ref: Option<String>,
    pub delivery: DeliveryFact,
    pub reply: ReplyFact,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub directions: Vec<DirectionGroup>,
    pub business_completion: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unterminated_trailing_line: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DirectionGroup {
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_session_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_session_ref: Option<String>,
    pub bound_direction: bool,
    pub delivery: DeliveryFact,
    pub reply: ReplyFact,
}

#[derive(Clone, Debug, Serialize)]
pub struct BindingRoles {
    pub dispatcher: String,
    pub dispatcher_instance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatcher_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatcher_session_ref: Option<String>,
    pub worker: String,
    pub worker_instance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_session_ref: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeliveryFact {
    pub status: &'static str,
    pub summary: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub had_accepted: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub had_unconfirmed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_ms: Option<u64>,
    pub receipts: Vec<ReceiptEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReplyFact {
    pub status: &'static str,
    pub summary: &'static str,
    pub count: usize,
    pub replies: Vec<ReceiptEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReceiptEntry {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_session_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_session_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub recorded_ms: u64,
    pub delivery: DeliveryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_kind: Option<HandoffKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_verdict: Option<HandoffVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_verification: Option<VerificationStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_by: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sla_hint: Option<String>,
}

impl From<ReceiptRecord> for ReceiptEntry {
    fn from(record: ReceiptRecord) -> Self {
        Self {
            id: record.id,
            from: record.from,
            to: record.to,
            from_host: record.from_host,
            to_host: record.to_host,
            from_session_ref: record.from_session_ref,
            to_session_ref: record.to_session_ref,
            reply_to: record.reply_to,
            recorded_ms: record.recorded_ms,
            delivery: record.delivery,
            transport: record.transport,
            failure_kind: record.failure_kind,
            handoff_kind: record.handoff_kind,
            handoff_verdict: record.handoff_verdict,
            handoff_verification: record.handoff_verification,
            reply_by: record.reply_by,
            sla_hint: record.sla_hint,
        }
    }
}

/// Path to the sibling receipt JSONL log associated with `binding_path`.
pub fn log_path(binding_path: &Path) -> Result<PathBuf> {
    sibling_path(binding_path, ".receipts.jsonl")
}

fn lock_path(binding_path: &Path) -> Result<PathBuf> {
    sibling_path(binding_path, ".receipts.lock")
}

fn sibling_path(binding_path: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = binding_path.parent().ok_or("binding parent missing")?;
    let name = binding_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid binding filename")?;
    Ok(parent.join(format!("{name}{suffix}")))
}

/// Persist the minimal delivery fact for one `message::send` attempt under the sibling lock.
/// Skips recording if the message lacks a valid identifier or role names.
pub fn record_outcome(
    binding_path: &Path,
    binding: &Binding,
    message: &Message,
    result: &Result<Receipt<'_>>,
) -> Result<()> {
    let Some(record) = build_record(binding, message, result)? else {
        return Ok(());
    };
    append_record(binding_path, &record)
}

/// Persist one inbound receipt recorded by `crewmoor receive` in the target binding's sibling log.
pub(crate) fn record_incoming_outcome(
    binding_path: &Path,
    binding: &Binding,
    message: &Message,
    delivery: DeliveryStatus,
    transport: Option<&str>,
    failure_kind: Option<&str>,
    remote_binding_id: Option<&str>,
) -> Result<()> {
    if !valid_record_message(message) {
        return Ok(());
    }
    let record = ReceiptRecord {
        recorded_ms: now_ms()?,
        team: binding.team.clone(),
        dispatcher_instance: binding.dispatcher.context.instance.clone(),
        worker_instance: binding.worker.context.instance.clone(),
        id: message.id.clone(),
        from: message.from.clone(),
        to: message.to.clone(),
        from_host: message.from_host.clone(),
        to_host: message.to_host.clone(),
        from_session_ref: message.from_session_ref.clone(),
        to_session_ref: message.to_session_ref.clone(),
        remote_binding_id: remote_binding_id.map(str::to_owned),
        reply_to: sanitized_reply_to(message),
        delivery,
        transport: transport.map(str::to_owned),
        failure_kind: failure_kind.map(str::to_owned),
        handoff_kind: message.handoff.as_ref().map(|h| h.kind),
        handoff_verdict: message.handoff.as_ref().map(|h| h.verdict),
        handoff_verification: None,
        reply_by: message.reply_by.filter(|v| *v > 0),
        sla_hint: sanitized_sla_hint(message),
        idempotency_key: remote_binding_id.map(|bid| format!("{bid}:{}", message.id)),
        payload_sha256: super::dedup::payload_sha256(message).ok(),
        target_session: message.to_session_ref.clone(),
        target_incarnation: None,
        orca_old_host: None,
    };
    append_record(binding_path, &record)
}

/// Record that an unclaimed orphan Antigravity `.pending` ticket for `message_id` was
/// safely reconciled and atomically revoked after verification.
pub(crate) fn record_ticket_revoked(
    binding_path: &Path,
    binding: &Binding,
    message_id: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    model::identifier(message_id)?;
    config::name(from)?;
    config::name(to)?;
    let record = ReceiptRecord {
        recorded_ms: now_ms()?,
        team: binding.team.clone(),
        dispatcher_instance: binding.dispatcher.context.instance.clone(),
        worker_instance: binding.worker.context.instance.clone(),
        id: message_id.into(),
        from: from.into(),
        to: to.into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        remote_binding_id: binding.remote.as_ref().map(|r| r.binding_id.clone()),
        reply_to: None,
        delivery: DeliveryStatus::TicketRevoked,
        transport: None,
        failure_kind: Some("orphan_ticket_revoked".into()),
        handoff_kind: None,
        handoff_verdict: None,
        handoff_verification: None,
        reply_by: None,
        sla_hint: None,
        idempotency_key: None,
        payload_sha256: None,
        target_session: None,
        target_incarnation: None,
        orca_old_host: None,
    };
    append_record(binding_path, &record)
}

fn build_record(
    binding: &Binding,
    message: &Message,
    result: &Result<Receipt<'_>>,
) -> Result<Option<ReceiptRecord>> {
    if !valid_record_message(message) {
        return Ok(None);
    }
    let (delivery, transport, failure_kind) = classify_outcome(result)?;
    let handoff_verification = result
        .as_ref()
        .ok()
        .and_then(|r| r.handoff_verification.as_ref())
        .map(|v| v.overall);
    let dedup_meta = extract_dedup_meta(binding, message, result);
    let addr = resolve_record_addresses(binding, message);
    Ok(Some(ReceiptRecord {
        recorded_ms: now_ms()?,
        team: binding.team.clone(),
        dispatcher_instance: binding.dispatcher.context.instance.clone(),
        worker_instance: binding.worker.context.instance.clone(),
        id: message.id.clone(),
        from: message.from.clone(),
        to: message.to.clone(),
        from_host: addr.from_host,
        to_host: addr.to_host,
        from_session_ref: addr.from_session_ref,
        to_session_ref: addr.to_session_ref,
        remote_binding_id: binding.remote.as_ref().map(|r| r.binding_id.clone()),
        reply_to: sanitized_reply_to(message),
        delivery,
        transport,
        failure_kind,
        handoff_kind: message.handoff.as_ref().map(|h| h.kind),
        handoff_verdict: message.handoff.as_ref().map(|h| h.verdict),
        handoff_verification,
        reply_by: message.reply_by.filter(|v| *v > 0),
        sla_hint: sanitized_sla_hint(message),
        idempotency_key: dedup_meta.idempotency_key,
        payload_sha256: dedup_meta.payload_sha256,
        target_session: dedup_meta.target_session,
        target_incarnation: dedup_meta.target_incarnation,
        orca_old_host: dedup_meta.orca_old_host,
    }))
}

struct RecordAddresses {
    from_host: Option<String>,
    to_host: Option<String>,
    from_session_ref: Option<String>,
    to_session_ref: Option<String>,
}

fn resolve_record_addresses(binding: &Binding, message: &Message) -> RecordAddresses {
    let Some(remote) = &binding.remote else {
        return RecordAddresses {
            from_host: sanitized_host(message.from_host.as_deref()),
            to_host: sanitized_host(message.to_host.as_deref()),
            from_session_ref: sanitized_opt_id(message.from_session_ref.as_deref()),
            to_session_ref: sanitized_opt_id(message.to_session_ref.as_deref()),
        };
    };
    let local_session = binding
        .local_member()
        .native_session
        .clone()
        .or_else(|| remote.local_address.session_ref.clone());
    RecordAddresses {
        from_host: sanitized_host(message.from_host.as_deref())
            .or_else(|| Some(remote.local_address.host_id.clone())),
        to_host: sanitized_host(message.to_host.as_deref())
            .or_else(|| Some(remote.remote_address.host_id.clone())),
        from_session_ref: sanitized_opt_id(message.from_session_ref.as_deref()).or(local_session),
        to_session_ref: sanitized_opt_id(message.to_session_ref.as_deref())
            .or_else(|| remote.remote_address.session_ref.clone()),
    }
}

fn sanitized_host(raw: Option<&str>) -> Option<String> {
    let value = raw?;
    crate::remote::validate_host_id(value).ok()?;
    Some(value.to_owned())
}

fn sanitized_opt_id(raw: Option<&str>) -> Option<String> {
    let value = raw?;
    model::identifier(value).ok()?;
    Some(value.to_owned())
}

struct ReceiptDedupMeta {
    idempotency_key: Option<String>,
    payload_sha256: Option<String>,
    target_session: Option<String>,
    target_incarnation: Option<String>,
    orca_old_host: Option<bool>,
}

fn extract_dedup_meta(
    binding: &Binding,
    message: &Message,
    result: &Result<Receipt<'_>>,
) -> ReceiptDedupMeta {
    if let Some(remote) = &binding.remote {
        return extract_remote_dedup_meta(remote, message);
    }
    let recipient = binding.member(&message.to).ok();
    let orca_old_host = extract_orca_old_host(result);
    let idempotency_key =
        extract_idempotency_key(binding, recipient, message, result, orca_old_host);
    ReceiptDedupMeta {
        idempotency_key,
        payload_sha256: super::dedup::payload_sha256(message).ok(),
        target_session: recipient.and_then(|m| m.native_session.clone()),
        target_incarnation: recipient.and_then(|m| m.orca_incarnation_id().map(str::to_owned)),
        orca_old_host: orca_old_host.then_some(true),
    }
}

fn extract_remote_dedup_meta(
    remote: &crate::remote::RemotePeerBinding,
    message: &Message,
) -> ReceiptDedupMeta {
    use crate::decisions::capability_matrix::IntakeIdempotency;
    let idempotency_key = (remote.intake_idempotency == IntakeIdempotency::ReceiverDedup)
        .then(|| format!("{}:{}", remote.binding_id, message.id));
    let target_session = sanitized_opt_id(message.to_session_ref.as_deref())
        .or_else(|| remote.remote_address.session_ref.clone());
    ReceiptDedupMeta {
        idempotency_key,
        payload_sha256: super::dedup::payload_sha256(message).ok(),
        target_session,
        target_incarnation: None,
        orca_old_host: None,
    }
}

fn extract_orca_old_host(result: &Result<Receipt<'_>>) -> bool {
    match result {
        Ok(receipt) => receipt.orca_old_host,
        Err(error) => error
            .downcast_ref::<SubmissionError>()
            .is_some_and(SubmissionError::orca_old_host),
    }
}

fn extract_idempotency_key(
    binding: &Binding,
    recipient: Option<&super::Member>,
    message: &Message,
    result: &Result<Receipt<'_>>,
    orca_old_host: bool,
) -> Option<String> {
    let member = recipient?;
    if member.context.registration.agent == config::AgentKind::Antigravity {
        return antigravity_idempotency_key(binding, message, orca_old_host);
    }
    orca_idempotency_key(binding, result, orca_old_host)
}

fn antigravity_idempotency_key(
    binding: &Binding,
    message: &Message,
    orca_old_host: bool,
) -> Option<String> {
    if binding.adapter() == crate::host::HostAdapter::Orca && orca_old_host {
        return None;
    }
    Some(format!(
        "{}:{}",
        super::dedup::binding_id(binding),
        message.id
    ))
}

fn orca_idempotency_key(
    binding: &Binding,
    result: &Result<Receipt<'_>>,
    orca_old_host: bool,
) -> Option<String> {
    if binding.adapter() != crate::host::HostAdapter::Orca || orca_old_host {
        return None;
    }
    match result {
        Ok(receipt) => receipt.orca_request_id.clone(),
        Err(error) => error
            .downcast_ref::<SubmissionError>()
            .and_then(SubmissionError::orca_request_id)
            .map(str::to_owned),
    }
}

fn sanitized_sla_hint(message: &Message) -> Option<String> {
    let hint = message.sla_hint.as_deref()?;
    super::validate_sla_hint(hint).ok()?;
    Some(hint.to_owned())
}

fn valid_record_message(message: &Message) -> bool {
    model::identifier(&message.id).is_ok()
        && config::name(&message.from).is_ok()
        && config::name(&message.to).is_ok()
}

fn sanitized_reply_to(message: &Message) -> Option<String> {
    let reply = message.reply_to.as_deref()?;
    if model::identifier(reply).is_ok() && reply != message.id {
        Some(reply.to_owned())
    } else {
        None
    }
}

fn classify_outcome(
    result: &Result<Receipt<'_>>,
) -> Result<(DeliveryStatus, Option<String>, Option<String>)> {
    match result {
        Ok(receipt) => classify_accepted_receipt(receipt.transport),
        Err(error) => classify_error(error.as_ref()),
    }
}

fn classify_accepted_receipt(
    transport: &str,
) -> Result<(DeliveryStatus, Option<String>, Option<String>)> {
    use crate::decisions::message_protocol::SendOutcome;
    let outcome = match transport {
        "ticket-queued" => SendOutcome::TicketQueued,
        "hook-injected" => SendOutcome::HookInjected,
        _ => SendOutcome::Accepted,
    };
    let mapped = crate::authority::runtime::map_send_outcome(outcome)?;
    Ok((
        receipt_category_to_delivery(mapped.receipt_category),
        Some(transport.into()),
        None,
    ))
}

fn receipt_category_to_delivery(
    category: crate::decisions::message_protocol::ReceiptCategory,
) -> DeliveryStatus {
    use crate::decisions::message_protocol::ReceiptCategory;
    match category {
        ReceiptCategory::ChannelAccepted => DeliveryStatus::ChannelAccepted,
        ReceiptCategory::RejectedBeforeSubmit => DeliveryStatus::RejectedBeforeSubmit,
        ReceiptCategory::Unconfirmed => DeliveryStatus::Unconfirmed,
    }
}

pub(crate) fn classify_send_error(
    error: &(dyn std::error::Error + 'static),
) -> (
    crate::decisions::message_protocol::SendOutcome,
    &'static str,
) {
    if let Some(remote) = error.downcast_ref::<crate::remote::RemoteRefusalError>() {
        return (refusal_kind_to_outcome(remote.kind), remote.kind);
    }
    if let Some(remote) = error.downcast_ref::<crate::remote::RemoteUnconfirmedError>() {
        return (unconfirmed_kind_to_outcome(remote.kind), remote.kind);
    }
    if let Some(post) = error.downcast_ref::<PostSubmitError>() {
        return classify_post_submit_outcome(&post.to_string());
    }
    if let Some(sub) = error.downcast_ref::<SubmissionError>() {
        return classify_submission_outcome(sub);
    }
    classify_plain_outcome(error)
}

fn classify_error(
    error: &(dyn std::error::Error + 'static),
) -> Result<(DeliveryStatus, Option<String>, Option<String>)> {
    let (outcome, kind) = classify_send_error(error);
    let mapped = crate::authority::runtime::map_send_outcome(outcome)?;
    Ok((
        receipt_category_to_delivery(mapped.receipt_category),
        None,
        Some(kind.into()),
    ))
}

fn classify_submission_outcome(
    sub: &SubmissionError,
) -> (
    crate::decisions::message_protocol::SendOutcome,
    &'static str,
) {
    if let Some(kind) = sub.pre_submit_kind() {
        return (refusal_kind_to_outcome(kind), kind);
    }
    let kind = classify_unconfirmed(&sub.to_string());
    (unconfirmed_kind_to_outcome(kind), kind)
}

fn classify_plain_outcome(
    error: &(dyn std::error::Error + 'static),
) -> (
    crate::decisions::message_protocol::SendOutcome,
    &'static str,
) {
    let text = error.to_string();
    if text.starts_with(SUBMISSION_UNCONFIRMED) || text.contains("do not automatically resend") {
        let kind = classify_unconfirmed(&text);
        return (unconfirmed_kind_to_outcome(kind), kind);
    }
    let kind = classify_refusal(error, &text);
    (refusal_kind_to_outcome(kind), kind)
}

fn classify_post_submit_outcome(
    text: &str,
) -> (
    crate::decisions::message_protocol::SendOutcome,
    &'static str,
) {
    let kind = classify_post_submit(text);
    (unconfirmed_kind_to_outcome(kind), kind)
}

const REFUSAL_OUTCOME_PAIRS: &[(&str, crate::decisions::message_protocol::SendOutcome)] = {
    use crate::decisions::message_protocol::SendOutcome;
    &[
        ("agent_blocked", SendOutcome::RejectedAgentBlocked),
        ("not_started", SendOutcome::RejectedNotStarted),
        ("spawn_failed", SendOutcome::RejectedSpawnFailed),
        ("core_not_submitted", SendOutcome::RejectedCoreNotSubmitted),
        ("core_rejected", SendOutcome::RejectedCoreRejected),
        ("journal_corrupt", SendOutcome::RejectedJournalCorrupt),
        ("session_changed", SendOutcome::RejectedSessionChanged),
        ("socket_changed", SendOutcome::RejectedSocketChanged),
        ("role_invalid", SendOutcome::RejectedRoleInvalid),
        ("message_invalid", SendOutcome::RejectedMessageInvalid),
        (
            "process_or_location_mismatch",
            SendOutcome::RejectedProcessOrLocationMismatch,
        ),
    ]
};

fn refusal_kind_to_outcome(kind: &str) -> crate::decisions::message_protocol::SendOutcome {
    REFUSAL_OUTCOME_PAIRS
        .iter()
        .find(|&&(k, _)| k == kind)
        .map_or(
            crate::decisions::message_protocol::SendOutcome::RejectedBeforeSubmitOther,
            |&(_, o)| o,
        )
}

const UNCONFIRMED_OUTCOME_PAIRS: &[(&str, crate::decisions::message_protocol::SendOutcome)] = {
    use crate::decisions::message_protocol::SendOutcome;
    &[
        ("timeout", SendOutcome::UnconfirmedTimeout),
        (
            "post_submit_identity_changed",
            SendOutcome::UnconfirmedPostSubmitIdentityChanged,
        ),
        (
            "post_submit_withdrawn",
            SendOutcome::UnconfirmedPostSubmitWithdrawn,
        ),
        ("hook_refused", SendOutcome::UnconfirmedHookRefused),
    ]
};

fn unconfirmed_kind_to_outcome(kind: &str) -> crate::decisions::message_protocol::SendOutcome {
    UNCONFIRMED_OUTCOME_PAIRS
        .iter()
        .find(|&&(k, _)| k == kind)
        .map_or(
            crate::decisions::message_protocol::SendOutcome::UnconfirmedOther,
            |&(_, o)| o,
        )
}

fn classify_post_submit(text: &str) -> &'static str {
    if text.contains("different instance or conversation") {
        return "hook_refused";
    }
    if text.starts_with(SUBMISSION_UNCONFIRMED) {
        return classify_unconfirmed(text);
    }
    "post_submit_withdrawn"
}

const UNCONFIRMED_PATTERNS: &[(&str, &str)] = &[
    ("timed out", "timeout"),
    ("session", "post_submit_identity_changed"),
    ("changed", "post_submit_identity_changed"),
];

fn classify_unconfirmed(text: &str) -> &'static str {
    UNCONFIRMED_PATTERNS
        .iter()
        .find(|&&(needle, _)| text.contains(needle))
        .map_or("submission_unconfirmed", |&(_, kind)| kind)
}

const REFUSAL_PATTERNS: &[(&str, &str)] = &[
    ("native agent_prompt_blocked:", "agent_blocked"),
    ("native agent_blocked:", "agent_blocked"),
    ("native blocked:", "agent_blocked"),
    ("corrupt feedback journal", "journal_corrupt"),
    ("herdr-core config", "core_not_submitted"),
    ("session", "session_changed"),
    ("conversation", "session_changed"),
    ("socket", "socket_changed"),
    ("role", "role_invalid"),
    ("message content", "message_invalid"),
    ("reply_to", "message_invalid"),
    ("NUL", "message_invalid"),
    ("ESC[201~", "message_invalid"),
    ("process", "process_or_location_mismatch"),
    ("location", "process_or_location_mismatch"),
    ("core", "process_or_location_mismatch"),
];

fn classify_refusal(error: &(dyn std::error::Error + 'static), text: &str) -> &'static str {
    if error.is::<NotStarted>() {
        return "not_started";
    }
    if error.is::<SpawnError>() {
        return "spawn_failed";
    }
    REFUSAL_PATTERNS
        .iter()
        .find(|&&(needle, _)| text.contains(needle))
        .map_or("rejected_before_submit", |&(_, kind)| kind)
}

/// Acquire the sibling receipt lock if a receipt lock file or log already exists (used by `rotate`).
pub(crate) fn lock_if_present(binding_path: &Path) -> Result<Option<File>> {
    let lock = lock_path(binding_path)?;
    let log = log_path(binding_path)?;
    if !lock.exists() && !log.exists() {
        return Ok(None);
    }
    acquire_lock(&lock).map(Some)
}

fn append_record(binding_path: &Path, record: &ReceiptRecord) -> Result<()> {
    let line = encode_record_line(record)?;
    let path = log_path(binding_path)?;
    let (_lock, mut file) = lock_and_open_log(binding_path, &path)?;
    append_line_with(&path, &mut file, &line, |f, b| f.write_all(b))
}

fn lock_and_open_log(binding_path: &Path, log: &Path) -> Result<(File, File)> {
    let lock = acquire_lock(&lock_path(binding_path)?)?;
    let file = open_log_for_append(log)?;
    Ok((lock, file))
}

fn encode_record_line(record: &ReceiptRecord) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    Ok(line)
}

fn open_log_for_append(path: &Path) -> Result<File> {
    if ensure_regular_if_present(path, "message receipt log")? {
        return Ok(OpenOptions::new().read(true).write(true).open(path)?);
    }
    Ok(OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?)
}

fn acquire_lock(path: &Path) -> Result<File> {
    crate::fs_util::acquire_advisory_lock(path, LOCK_WAIT, "message receipt lock")
}

fn append_line_with(
    path: &Path,
    file: &mut File,
    line: &[u8],
    write_fn: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    let start_len = reconcile_unterminated_tail(path, file)?;
    file.seek(SeekFrom::Start(start_len))?;
    write_or_rollback(file, start_len, line, write_fn)?;
    file.sync_data()?;
    Ok(())
}

fn write_or_rollback(
    file: &mut File,
    start_len: u64,
    line: &[u8],
    write_fn: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    if let Err(error) = write_fn(file, line) {
        return Err(rollback_write(file, start_len, error));
    }
    Ok(())
}

fn reconcile_unterminated_tail(path: &Path, file: &mut File) -> Result<u64> {
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 || read_last_byte(file, len)? == b'\n' {
        return Ok(len);
    }
    quarantine_and_truncate_tail(path, file)
}

fn quarantine_and_truncate_tail(path: &Path, file: &mut File) -> Result<u64> {
    file.seek(SeekFrom::Start(0))?;
    let all = crate::fs_util::read_bounded(&mut *file, 16 * 1024 * 1024, "message receipt log")?;
    let complete = all
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |end| end + 1);
    let fragment = &all[complete..];
    let quarantine = quarantine_tail_path(path)?;
    crate::fs_util::write_new_atomic_synced(&quarantine, fragment)?;
    file.set_len(complete as u64)?;
    file.sync_all()?;
    eprintln!(
        "crewmoor warning: quarantined unterminated receipt tail ({} bytes) from {} to {}",
        fragment.len(),
        path.display(),
        quarantine.display()
    );
    Ok(complete as u64)
}

fn quarantine_tail_path(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or("receipt log parent missing")?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid receipt log filename")?;
    let ms = now_ms()?;
    let id = uuid::Uuid::new_v4().simple();
    Ok(parent.join(format!("{name}.quarantine.{ms}.{id}.frag")))
}

fn read_last_byte(file: &mut File, len: u64) -> Result<u8> {
    file.seek(SeekFrom::Start(len - 1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    file.seek(SeekFrom::End(0))?;
    Ok(last[0])
}

fn rollback_write(
    file: &mut File,
    start_len: u64,
    write_error: std::io::Error,
) -> Box<dyn std::error::Error> {
    if let Err(rollback_error) = file.set_len(start_len) {
        return format!(
            "receipt log write failed: {write_error}; rollback also failed: {rollback_error}"
        )
        .into();
    }
    write_error.into()
}

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

/// Read a binding file strictly read-only after confirming it is a regular file (FIFO-safe)
/// and bounded to 1 MiB.
pub fn load_binding_readonly(binding_path: &Path) -> Result<Binding> {
    ensure_regular_required(binding_path, "binding")?;
    let file =
        File::open(binding_path).map_err(|e| format_io_error("binding", binding_path, &e))?;
    let bytes = crate::fs_util::read_bounded(file, 1_048_576, "binding")?;
    serde_json::from_slice(&bytes)
        .map_err(|e| format_json_error("binding", binding_path, &e).into())
}

/// Read-only query by binding and original message ID: zero writes, zero lock files,
/// zero container or Hook calls.
pub fn query(binding_path: &Path, binding: &Binding, message_id: &str) -> Result<QueryReport> {
    model::identifier(message_id)?;
    let path = log_path(binding_path)?;
    let (records, unterminated) = scan_receipt_log(&path, binding, message_id)?;
    build_report(binding, message_id, records, unterminated)
}

/// Strictly read-only scan of receipts matching `binding` and `message_id` (used by explicit resend).
pub(crate) fn scan_binding_receipts_for_id(
    binding_path: &Path,
    binding: &Binding,
    message_id: &str,
) -> Result<Vec<ReceiptRecord>> {
    model::identifier(message_id)?;
    let path = log_path(binding_path)?;
    let (records, _) = scan_receipt_log(&path, binding, message_id)?;
    Ok(records)
}

fn ensure_regular_required(path: &Path, label: &str) -> Result<()> {
    let meta = fs::metadata(path).map_err(|e| format_io_error(label, path, &e))?;
    require_regular_meta(&meta, path, label)
}

fn ensure_regular_if_present(path: &Path, label: &str) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => require_regular_meta(&meta, path, label).map(|()| true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format_io_error(label, path, &error).into()),
    }
}

fn require_regular_meta(meta: &fs::Metadata, path: &Path, label: &str) -> Result<()> {
    if !meta.is_file() {
        return Err(format!("{label} is not a regular file: {}", path.display()).into());
    }
    Ok(())
}

/// Validate every completed line in `path` while retaining only records for `binding` and `message_id`.
fn scan_receipt_log(
    path: &Path,
    binding: &Binding,
    message_id: &str,
) -> Result<(Vec<ReceiptRecord>, bool)> {
    if !ensure_regular_if_present(path, "message receipt log")? {
        return Ok((Vec::new(), false));
    }
    let mut records = Vec::new();
    let unterminated = journal::scan_completed_lines(path, |line_no, raw| {
        let record = parse_receipt_line(path, line_no, raw)?;
        if matches_query_scope(&record, binding, message_id) {
            records.push(record);
        }
        Ok(())
    })?;
    Ok((records, unterminated))
}

fn matches_query_scope(record: &ReceiptRecord, binding: &Binding, message_id: &str) -> bool {
    matches_binding(record, binding) && is_relevant_message(record, message_id)
}

fn is_relevant_message(record: &ReceiptRecord, message_id: &str) -> bool {
    record.id == message_id || record.reply_to.as_deref() == Some(message_id)
}

fn parse_receipt_line(path: &Path, line_no: usize, raw: &[u8]) -> Result<ReceiptRecord> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        format!(
            "corrupt message receipt log {} at line {line_no}: invalid UTF-8",
            path.display()
        )
    })?;
    let record: ReceiptRecord = serde_json::from_str(text).map_err(|e| {
        format!(
            "corrupt message receipt log {} at line {line_no}: {}",
            path.display(),
            json_error_kind(&e)
        )
    })?;
    validate_receipt_record(&record).map_err(|detail| {
        format!(
            "corrupt message receipt log {} at line {line_no}: {detail}",
            path.display()
        )
    })?;
    Ok(record)
}

fn validate_receipt_record(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    if !has_binding_ids(record) || !has_message_ids(record) {
        return Err("missing or invalid team/binding/message identity");
    }
    validate_receipt_addresses(record)?;
    validate_receipt_reply(record)?;
    validate_receipt_delivery(record)
}

fn validate_receipt_addresses(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    if record
        .from_host
        .as_deref()
        .is_some_and(|h| crate::remote::validate_host_id(h).is_err())
        || record
            .to_host
            .as_deref()
            .is_some_and(|h| crate::remote::validate_host_id(h).is_err())
    {
        return Err("invalid from_host or to_host identifier");
    }
    if record
        .from_session_ref
        .as_deref()
        .is_some_and(|s| model::identifier(s).is_err())
        || record
            .to_session_ref
            .as_deref()
            .is_some_and(|s| model::identifier(s).is_err())
    {
        return Err("invalid from_session_ref or to_session_ref identifier");
    }
    Ok(())
}

fn has_binding_ids(record: &ReceiptRecord) -> bool {
    !record.team.is_empty()
        && !record.dispatcher_instance.is_empty()
        && !record.worker_instance.is_empty()
}

fn has_message_ids(record: &ReceiptRecord) -> bool {
    model::identifier(&record.id).is_ok()
        && config::name(&record.from).is_ok()
        && config::name(&record.to).is_ok()
}

fn validate_receipt_reply(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    let Some(reply) = record.reply_to.as_deref() else {
        return Ok(());
    };
    if model::identifier(reply).is_err() || reply == record.id {
        return Err("invalid reply_to identifier");
    }
    Ok(())
}

fn validate_receipt_delivery(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    match record.delivery {
        DeliveryStatus::ChannelAccepted => validate_accepted_delivery(record),
        DeliveryStatus::RejectedBeforeSubmit => {
            validate_failed_delivery(record, ALLOWED_REFUSAL_KINDS)
        }
        DeliveryStatus::Unconfirmed => validate_failed_delivery(record, ALLOWED_UNCONFIRMED_KINDS),
        DeliveryStatus::TicketRevoked => validate_failed_delivery(record, ALLOWED_REVOKED_KINDS),
    }
}

fn validate_accepted_delivery(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    let valid_transport = record
        .transport
        .as_deref()
        .is_some_and(|t| ALLOWED_TRANSPORTS.contains(&t));
    if !valid_transport || record.failure_kind.is_some() {
        return Err("channel_accepted record has invalid transport or unexpected failure_kind");
    }
    Ok(())
}

fn validate_failed_delivery(
    record: &ReceiptRecord,
    allowed_kinds: &[&str],
) -> std::result::Result<(), &'static str> {
    let valid_kind = record
        .failure_kind
        .as_deref()
        .is_some_and(|k| allowed_kinds.contains(&k));
    if record.transport.is_some() || !valid_kind {
        return Err("failed receipt record has unexpected transport or invalid failure_kind");
    }
    Ok(())
}

fn matches_binding(record: &ReceiptRecord, binding: &Binding) -> bool {
    if record.team != binding.team
        || record.dispatcher_instance != binding.dispatcher.context.instance
        || record.worker_instance != binding.worker.context.instance
    {
        return false;
    }
    if let (Some(remote), Some(rec_bid)) = (&binding.remote, &record.remote_binding_id) {
        return rec_bid == &remote.binding_id;
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirectionKey {
    from_host: Option<String>,
    from: String,
    to_host: Option<String>,
    to: String,
}

impl DirectionKey {
    fn of_record(record: &ReceiptRecord) -> Self {
        Self {
            from_host: record.from_host.clone(),
            from: record.from.clone(),
            to_host: record.to_host.clone(),
            to: record.to.clone(),
        }
    }

    fn matches(&self, record: &ReceiptRecord) -> bool {
        self.from_host == record.from_host
            && self.from == record.from
            && self.to_host == record.to_host
            && self.to == record.to
    }
}

struct DirectionSummary {
    from: Option<String>,
    to: Option<String>,
    from_host: Option<String>,
    to_host: Option<String>,
    from_session_ref: Option<String>,
    to_session_ref: Option<String>,
    delivery: DeliveryFact,
    reply: ReplyFact,
}

fn build_report(
    binding: &Binding,
    message_id: &str,
    records: Vec<ReceiptRecord>,
    unterminated_trailing_line: bool,
) -> Result<QueryReport> {
    let origin: Vec<ReceiptRecord> = records
        .iter()
        .filter(|r| r.id == message_id)
        .cloned()
        .collect();
    let directions = build_direction_groups(binding, message_id, &origin, &records)?;
    let summary = summarize_directions(binding, message_id, &origin, &records, &directions)?;
    Ok(QueryReport {
        team: binding.team.clone(),
        binding: binding_roles(binding),
        message_id: message_id.into(),
        from: summary.from,
        to: summary.to,
        from_host: summary.from_host,
        to_host: summary.to_host,
        from_session_ref: summary.from_session_ref,
        to_session_ref: summary.to_session_ref,
        delivery: summary.delivery,
        reply: summary.reply,
        directions,
        business_completion: "unknown",
        unterminated_trailing_line,
    })
}

fn build_direction_groups(
    binding: &Binding,
    message_id: &str,
    origin: &[ReceiptRecord],
    all_records: &[ReceiptRecord],
) -> Result<Vec<DirectionGroup>> {
    let keys = distinct_directions(origin);
    keys.into_iter()
        .map(|key| build_one_direction(binding, message_id, key, origin, all_records))
        .collect()
}

fn distinct_directions(origin: &[ReceiptRecord]) -> Vec<DirectionKey> {
    let mut keys: Vec<DirectionKey> = Vec::new();
    for record in origin {
        let key = DirectionKey::of_record(record);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

fn build_one_direction(
    binding: &Binding,
    message_id: &str,
    key: DirectionKey,
    origin: &[ReceiptRecord],
    all_records: &[ReceiptRecord],
) -> Result<DirectionGroup> {
    let bound_direction = is_bound_pair(&key, binding);
    let receipts: Vec<ReceiptEntry> = origin
        .iter()
        .filter(|r| key.matches(r))
        .cloned()
        .map(ReceiptEntry::from)
        .collect();
    let from_session_ref = select_origin_session_ref(&receipts, |r| r.from_session_ref.as_deref());
    let to_session_ref = select_origin_session_ref(&receipts, |r| r.to_session_ref.as_deref());
    let replies = collect_direction_replies(
        bound_direction,
        message_id,
        &key,
        to_session_ref.as_deref(),
        all_records,
    );
    Ok(DirectionGroup {
        from: key.from,
        to: key.to,
        from_host: key.from_host,
        to_host: key.to_host,
        from_session_ref,
        to_session_ref,
        bound_direction,
        delivery: build_delivery_fact(receipts)?,
        reply: build_reply_fact(replies),
    })
}

fn collect_direction_replies(
    bound_direction: bool,
    message_id: &str,
    key: &DirectionKey,
    origin_target_session: Option<&str>,
    records: &[ReceiptRecord],
) -> Vec<ReceiptEntry> {
    if !bound_direction {
        return Vec::new();
    }
    records
        .iter()
        .filter(|r| is_correlated_reply(r, message_id, key, origin_target_session))
        .cloned()
        .map(ReceiptEntry::from)
        .collect()
}

fn summarize_directions(
    binding: &Binding,
    message_id: &str,
    origin: &[ReceiptRecord],
    all_records: &[ReceiptRecord],
    directions: &[DirectionGroup],
) -> Result<DirectionSummary> {
    if directions.is_empty() {
        return summarize_orphan_replies(binding, message_id, all_records);
    }
    if let Some(primary) = unique_primary_direction(directions) {
        return Ok(DirectionSummary {
            from: Some(primary.from.clone()),
            to: Some(primary.to.clone()),
            from_host: primary.from_host.clone(),
            to_host: primary.to_host.clone(),
            from_session_ref: primary.from_session_ref.clone(),
            to_session_ref: primary.to_session_ref.clone(),
            delivery: primary.delivery.clone(),
            reply: primary.reply.clone(),
        });
    }
    Ok(summarize_multiple_directions(origin, directions))
}

fn summarize_orphan_replies(
    binding: &Binding,
    message_id: &str,
    all_records: &[ReceiptRecord],
) -> Result<DirectionSummary> {
    use crate::decisions::message_protocol::QueryReplyMode;
    let replies = collect_orphan_replies(binding, message_id, all_records);
    let reply_dirs = distinct_reply_directions(&replies);
    let mode = crate::authority::runtime::decide_query_reply_mode(
        0,
        0,
        replies.len() as u64,
        reply_dirs.len() as u64,
    )?;
    let reply_fact = match mode {
        QueryReplyMode::OrphanSingleDirectionReplies => build_reply_fact(replies),
        QueryReplyMode::OrphanMultipleDirectionReplies => ReplyFact {
            status: "ambiguous",
            summary: "原投递回执缺失且存在多个方向的关联回复（不按时间猜测归属）",
            count: replies.len(),
            replies,
        },
        _ => build_reply_fact(Vec::new()),
    };
    Ok(DirectionSummary {
        from: None,
        to: None,
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        delivery: build_delivery_fact(Vec::new())?,
        reply: reply_fact,
    })
}

fn collect_orphan_replies(
    binding: &Binding,
    message_id: &str,
    records: &[ReceiptRecord],
) -> Vec<ReceiptEntry> {
    records
        .iter()
        .filter(|r| {
            is_reply_id_match(r, message_id) && is_bound_pair(&DirectionKey::of_record(r), binding)
        })
        .cloned()
        .map(ReceiptEntry::from)
        .collect()
}

fn distinct_reply_directions(
    replies: &[ReceiptEntry],
) -> Vec<(Option<&str>, &str, Option<&str>, &str)> {
    let mut keys = Vec::new();
    for entry in replies {
        let key = (
            entry.from_host.as_deref(),
            entry.from.as_str(),
            entry.to_host.as_deref(),
            entry.to.as_str(),
        );
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

fn unique_primary_direction(directions: &[DirectionGroup]) -> Option<&DirectionGroup> {
    if directions.len() == 1 {
        return directions.first();
    }
    let mut bound = directions.iter().filter(|g| g.bound_direction);
    let first = bound.next()?;
    if bound.next().is_some() {
        return None;
    }
    Some(first)
}

fn summarize_multiple_directions(
    origin: &[ReceiptRecord],
    directions: &[DirectionGroup],
) -> DirectionSummary {
    let receipts: Vec<ReceiptEntry> = origin.iter().cloned().map(ReceiptEntry::from).collect();
    let had_accepted = directions.iter().any(|g| g.delivery.had_accepted);
    let had_unconfirmed = directions.iter().any(|g| g.delivery.had_unconfirmed);
    let delivery = DeliveryFact {
        status: "multiple_directions",
        summary: "同 ID 存在多个不同方向尝试，请按 directions 分组核对（切勿猜测或自动重发）",
        had_accepted,
        had_unconfirmed,
        transport: None,
        failure_kind: None,
        recorded_ms: receipts.last().map(|r| r.recorded_ms),
        receipts,
    };
    let reply = aggregate_ambiguous_replies(directions);
    DirectionSummary {
        from: None,
        to: None,
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        delivery,
        reply,
    }
}

fn aggregate_ambiguous_replies(directions: &[DirectionGroup]) -> ReplyFact {
    let replies: Vec<ReceiptEntry> = directions
        .iter()
        .flat_map(|g| g.reply.replies.iter().cloned())
        .collect();
    let count = replies.len();
    let (status, summary) = if count > 0 {
        (
            "ambiguous",
            "同 ID 存在多个方向，关联回复已按各方向分别列出（不按时间猜测归属）",
        )
    } else {
        ("not_found", "未找到关联回复")
    };
    ReplyFact {
        status,
        summary,
        count,
        replies,
    }
}

fn is_bound_pair(key: &DirectionKey, binding: &Binding) -> bool {
    let disp = (
        binding.dispatcher_host(),
        binding.dispatcher.context.registration.role.as_str(),
    );
    let work = (
        binding.worker_host(),
        binding.worker.context.registration.role.as_str(),
    );
    let from = (key.from_host.as_deref(), key.from.as_str());
    let to = (key.to_host.as_deref(), key.to.as_str());
    (from == disp && to == work) || (from == work && to == disp)
}

fn binding_roles(binding: &Binding) -> BindingRoles {
    BindingRoles {
        dispatcher: binding.dispatcher.context.registration.role.clone(),
        dispatcher_instance: binding.dispatcher.context.instance.clone(),
        dispatcher_host: binding.dispatcher_host().map(str::to_owned),
        dispatcher_session_ref: binding.dispatcher_session_ref().map(str::to_owned),
        worker: binding.worker.context.registration.role.clone(),
        worker_instance: binding.worker.context.instance.clone(),
        worker_host: binding.worker_host().map(str::to_owned),
        worker_session_ref: binding.worker_session_ref().map(str::to_owned),
    }
}

fn is_correlated_reply(
    record: &ReceiptRecord,
    message_id: &str,
    key: &DirectionKey,
    origin_target_session: Option<&str>,
) -> bool {
    is_reply_id_match(record, message_id)
        && is_opposite_direction(record, key)
        && reply_session_matches_origin(record, origin_target_session)
}

fn is_opposite_direction(record: &ReceiptRecord, orig: &DirectionKey) -> bool {
    let orig_from = (orig.from_host.as_deref(), orig.from.as_str());
    let orig_to = (orig.to_host.as_deref(), orig.to.as_str());
    let rec_from = (record.from_host.as_deref(), record.from.as_str());
    let rec_to = (record.to_host.as_deref(), record.to.as_str());
    orig_from != orig_to && rec_from == orig_to && rec_to == orig_from
}

fn select_origin_session_ref(
    receipts: &[ReceiptEntry],
    field: impl Fn(&ReceiptEntry) -> Option<&str>,
) -> Option<String> {
    let preferred = receipts
        .iter()
        .rev()
        .filter(|r| {
            matches!(
                r.delivery,
                DeliveryStatus::ChannelAccepted | DeliveryStatus::Unconfirmed
            )
        })
        .find_map(|r| field(r).map(str::to_owned));
    preferred.or_else(|| {
        receipts
            .iter()
            .rev()
            .find_map(|r| field(r).map(str::to_owned))
    })
}

fn reply_session_matches_origin(
    record: &ReceiptRecord,
    origin_target_session: Option<&str>,
) -> bool {
    match origin_target_session {
        None => true,
        Some(expected) => record.from_session_ref.as_deref() == Some(expected),
    }
}

fn is_reply_id_match(record: &ReceiptRecord, message_id: &str) -> bool {
    record.delivery == DeliveryStatus::ChannelAccepted
        && record.id != message_id
        && record.reply_to.as_deref() == Some(message_id)
}

fn delivery_status_to_decision(
    status: DeliveryStatus,
) -> crate::decisions::message_protocol::ReceiptStatus {
    use crate::decisions::message_protocol::ReceiptStatus;
    match status {
        DeliveryStatus::ChannelAccepted => ReceiptStatus::ChannelAccepted,
        DeliveryStatus::RejectedBeforeSubmit => ReceiptStatus::RejectedBeforeSubmit,
        DeliveryStatus::Unconfirmed => ReceiptStatus::Unconfirmed,
        DeliveryStatus::TicketRevoked => ReceiptStatus::TicketRevoked,
    }
}

fn fold_receipt_timeline(
    receipts: &[ReceiptEntry],
) -> Result<crate::decisions::message_protocol::TimelineState> {
    let mut state = crate::authority::runtime::timeline_init()?;
    for entry in receipts {
        let next = delivery_status_to_decision(entry.delivery);
        state = crate::authority::runtime::timeline_step(state, next)?;
    }
    Ok(state)
}

fn build_delivery_fact(receipts: Vec<ReceiptEntry>) -> Result<DeliveryFact> {
    let Some(latest) = receipts.last() else {
        return Ok(DeliveryFact {
            status: "no_record",
            summary: "无可用记录（不推断成功或失败）",
            had_accepted: false,
            had_unconfirmed: false,
            transport: None,
            failure_kind: None,
            recorded_ms: None,
            receipts,
        });
    };
    let timeline = fold_receipt_timeline(&receipts)?;
    let (status, summary) = delivery_labels(
        latest.delivery,
        timeline.had_accepted,
        timeline.had_unconfirmed,
    );
    Ok(DeliveryFact {
        status,
        summary,
        had_accepted: timeline.had_accepted,
        had_unconfirmed: timeline.had_unconfirmed,
        transport: latest.transport.clone(),
        failure_kind: latest.failure_kind.clone(),
        recorded_ms: Some(latest.recorded_ms),
        receipts,
    })
}

fn delivery_labels(
    delivery: DeliveryStatus,
    had_accepted: bool,
    had_unconfirmed: bool,
) -> (&'static str, &'static str) {
    match delivery {
        DeliveryStatus::ChannelAccepted => ("channel_accepted", accepted_summary(had_unconfirmed)),
        DeliveryStatus::RejectedBeforeSubmit => (
            "rejected_before_submit",
            refused_summary(had_accepted, had_unconfirmed),
        ),
        DeliveryStatus::Unconfirmed => ("unconfirmed", unconfirmed_summary(had_accepted)),
        DeliveryStatus::TicketRevoked => (
            "ticket_revoked",
            revoked_summary(had_accepted, had_unconfirmed),
        ),
    }
}

fn unconfirmed_summary(had_accepted: bool) -> &'static str {
    if had_accepted {
        "投递未确认（结果未知，切勿自动重发；同 ID 历史上已有原生通道已接收记录，原回执已保留）"
    } else {
        "投递未确认（结果未知，切勿自动重发）"
    }
}

fn revoked_summary(had_accepted: bool, had_unconfirmed: bool) -> &'static str {
    if had_accepted {
        "未认领 Antigravity 票据已安全对账撤销（任务未释放；同 ID 历史上已有原生通道已接收记录，原回执已保留）"
    } else if had_unconfirmed {
        "未认领 Antigravity 票据已安全对账撤销（任务未释放；同 ID 存在历史投递未确认记录，原回执已保留）"
    } else {
        "未认领 Antigravity 票据已安全对账撤销（任务未释放）"
    }
}

fn accepted_summary(had_unconfirmed: bool) -> &'static str {
    if had_unconfirmed {
        "原生通道已接收（不代表已读、执行或完成；同 ID 存在历史投递未确认记录，原回执已保留）"
    } else {
        "原生通道已接收（不代表已读、执行或完成）"
    }
}

fn refused_summary(had_accepted: bool, had_unconfirmed: bool) -> &'static str {
    if had_accepted {
        "提交前明确拒绝（未提交至原生通道；同 ID 历史上已有原生通道已接收记录，原回执已保留）"
    } else if had_unconfirmed {
        "提交前明确拒绝（未提交至原生通道；同 ID 存在历史投递未确认记录，原回执已保留）"
    } else {
        "提交前明确拒绝（未提交至原生通道）"
    }
}

fn build_reply_fact(replies: Vec<ReceiptEntry>) -> ReplyFact {
    let count = replies.len();
    let (status, summary) = if count > 0 {
        ("found", "已找到关联回复（不代表业务完成或验收通过）")
    } else {
        ("not_found", "未找到关联回复")
    };
    ReplyFact {
        status,
        summary,
        count,
        replies,
    }
}

/// Concise human-readable multi-line rendering for `crewmoor message query --compact`.
pub fn format_query_compact(report: &QueryReport) -> String {
    let mut lines = vec![
        format!(
            "团队 {} · 消息 {} · {}",
            report.team,
            report.message_id,
            format_direction(report)
        ),
        format_delivery_line(&report.delivery),
    ];
    append_unconfirmed_history_line(&mut lines, &report.delivery);
    lines.push(format_reply_line(&report.reply));
    append_extra_directions(&mut lines, report);
    lines.push(format!(
        "业务完成：{}（不从投递或回复推断）",
        report.business_completion
    ));
    if report.unterminated_trailing_line {
        lines.push("提示：回执日志末尾存在未换行写入中片段，未纳入本次查询".into());
    }
    lines.join("\n")
}

fn append_unconfirmed_history_line(lines: &mut Vec<String>, delivery: &DeliveryFact) {
    if !delivery.had_unconfirmed || delivery.status == "unconfirmed" {
        return;
    }
    let count = delivery
        .receipts
        .iter()
        .filter(|r| r.delivery == DeliveryStatus::Unconfirmed)
        .count();
    lines.push(format!(
        "历史未确认：共 {} 次尝试，含 {count} 次投递未确认（原回执已保留）",
        delivery.receipts.len()
    ));
}

fn append_extra_directions(lines: &mut Vec<String>, report: &QueryReport) {
    if report.directions.len() <= 1 {
        return;
    }
    for group in &report.directions {
        if is_top_level_direction(report, group) {
            continue;
        }
        lines.push(format_direction_group(group));
    }
}

fn is_top_level_direction(report: &QueryReport, group: &DirectionGroup) -> bool {
    report.from_host == group.from_host
        && report.from.as_deref() == Some(group.from.as_str())
        && report.to_host == group.to_host
        && report.to.as_deref() == Some(group.to.as_str())
}

fn format_direction_group(group: &DirectionGroup) -> String {
    let label = if group.bound_direction {
        "方向分组"
    } else {
        "其他方向尝试"
    };
    let from = crate::remote::format_endpoint(group.from_host.as_deref(), &group.from);
    let to = crate::remote::format_endpoint(group.to_host.as_deref(), &group.to);
    format!(
        "{label}：{from} → {to} · {} · {}",
        format_delivery_line(&group.delivery),
        format_reply_line(&group.reply)
    )
}

fn format_direction(report: &QueryReport) -> String {
    match (&report.from, &report.to) {
        (Some(from), Some(to)) => format!(
            "{} → {}",
            crate::remote::format_endpoint(report.from_host.as_deref(), from),
            crate::remote::format_endpoint(report.to_host.as_deref(), to)
        ),
        _ => "方向未知".into(),
    }
}

fn format_delivery_line(delivery: &DeliveryFact) -> String {
    if let Some(transport) = &delivery.transport {
        return format!("投递：{} [{transport}]", delivery.summary);
    }
    if let Some(kind) = &delivery.failure_kind {
        return format!("投递：{} [{kind}]", delivery.summary);
    }
    format!("投递：{}", delivery.summary)
}

fn format_reply_line(reply: &ReplyFact) -> String {
    if reply.replies.is_empty() {
        return format!("回复：{}", reply.summary);
    }
    let items: Vec<String> = reply
        .replies
        .iter()
        .map(|entry| {
            format!(
                "{} ({} → {})",
                entry.id,
                crate::remote::format_endpoint(entry.from_host.as_deref(), &entry.from),
                crate::remote::format_endpoint(entry.to_host.as_deref(), &entry.to)
            )
        })
        .collect();
    format!("回复：{} · {}", reply.summary, items.join(", "))
}

fn format_io_error(label: &str, path: &Path, error: &std::io::Error) -> String {
    format!("{label} {} I/O error ({:?})", path.display(), error.kind())
}

fn format_json_error(label: &str, path: &Path, error: &serde_json::Error) -> String {
    format!("{label} {} {}", path.display(), json_error_kind(error))
}

fn json_error_kind(error: &serde_json::Error) -> String {
    format!(
        "invalid JSON ({:?} at line {} column {})",
        error.classify(),
        error.line(),
        error.column()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_line_with_rolls_back_on_partial_write_and_quarantines_unterminated_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.json.receipts.jsonl");
        let mut file = open_log_for_append(&path).unwrap();
        append_line_with(&path, &mut file, b"{\"ok\":1}\n", |f, b| f.write_all(b)).unwrap();
        let err = append_line_with(&path, &mut file, b"{\"ok\":2}\n", |f, b| {
            f.write_all(&b[..4])?;
            Err(std::io::Error::other("simulated ENOSPC"))
        })
        .unwrap_err();
        assert!(err.to_string().contains("simulated ENOSPC"));
        assert_eq!(fs::read(&path).unwrap(), b"{\"ok\":1}\n");

        fs::write(&path, b"{\"ok\":1}\n{\"partial\":true").unwrap();
        let mut reopened = open_log_for_append(&path).unwrap();
        append_line_with(&path, &mut reopened, b"{\"next\":1}\n", |f, b| {
            f.write_all(b)
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"ok\":1}\n{\"next\":1}\n");
        let frags: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".frag"))
            .collect();
        assert_eq!(frags.len(), 1);
        assert_eq!(fs::read(frags[0].path()).unwrap(), b"{\"partial\":true");
    }

    #[test]
    fn classify_helpers_cover_post_submit_not_started_spawn_and_unconfirmed_variants() {
        let not_started: Box<dyn std::error::Error> = NotStarted.into();
        assert_eq!(classify_refusal(not_started.as_ref(), ""), "not_started");
        let spawn = crate::transport::output_piped(
            &mut std::process::Command::new("/nonexistent/crewmoor-missing-bin"),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert_eq!(classify_refusal(spawn.as_ref(), ""), "spawn_failed");
        assert_eq!(classify_unconfirmed("timed out"), "timeout");
        assert_eq!(
            classify_unconfirmed("session changed"),
            "post_submit_identity_changed"
        );
        assert_eq!(classify_unconfirmed("eof"), "submission_unconfirmed");
        let post = PostSubmitError::wrap(
            "Antigravity Hook reported a different instance or conversation; task not released"
                .into(),
        );
        assert_eq!(
            classify_error(post.as_ref()).unwrap(),
            (
                DeliveryStatus::Unconfirmed,
                None,
                Some("hook_refused".into())
            )
        );
        let withdrawn = PostSubmitError::wrap(
            "changed; Antigravity ticket revoked; task not released; do not automatically resend"
                .into(),
        );
        assert_eq!(
            classify_error(withdrawn.as_ref()).unwrap(),
            (
                DeliveryStatus::Unconfirmed,
                None,
                Some("post_submit_withdrawn".into())
            )
        );
    }
}
