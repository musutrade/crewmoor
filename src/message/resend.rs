//! Explicit operator-only CMRA-gated safe resend (`crewmoor message resend`, Issue #155).
//!
//! NEVER automatically invoked. Every call checks binding/session/incarnation/payload consistency,
//! queries the receiver accepted-intake ledger, validates admission through CMRA v4 opcode `0x61`
//! (`decide_resend_admission_by_caps`), and only proceeds on verifiable `ReceiverDedup` channels.

use super::{
    Binding, DeliveryStatus, Envelope, Member, Message, Receipt, ReceiptRecord, Transport,
    antigravity, constraint, dedup, receipt,
};
use crate::{
    Result,
    config::AgentKind,
    decisions::capability_matrix::{CapabilityMatrix, ResendAdmission, ResendAdmissionFacts},
    host::{HostAdapter, orca},
};
use std::path::Path;

struct ResendHistory {
    previous_delivery_unconfirmed: bool,
    idempotency_key: Option<String>,
    payload_sha256: Option<String>,
    target_session: Option<String>,
    target_incarnation: Option<String>,
    orca_old_host: bool,
}

/// Explicitly resend one previously unconfirmed message after CMRA v4 `0x61` admission
/// and verifiable receiver-dedup / conflict checks.
pub fn resend<'a>(
    binding_path: &Path,
    binding: &'a Binding,
    message: &'a Message,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    if binding.remote.is_some() {
        return resend_with_remote_transport(
            binding_path,
            binding,
            message,
            transport,
            &crate::remote::NativeRemoteTransport,
        );
    }
    let (recipient, history) = authorize_resend(binding_path, binding, message, transport)?;
    let result = dispatch_dedup_resend(binding, recipient, message, &history, transport);
    persist_resend_side_effects(binding_path, binding, message, &result)?;
    result
}

/// Explicitly resend one previously unconfirmed remote-endpoint message with an injectable
/// [`crate::remote::RemoteTransport`], gated by CMRA v4 `0x61` (`decide_resend_admission_by_caps`).
pub fn resend_with_remote_transport<'a>(
    binding_path: &Path,
    binding: &'a Binding,
    message: &'a Message,
    local_transport: &impl Transport,
    remote_transport: &impl crate::remote::RemoteTransport,
) -> Result<Receipt<'a>> {
    let remote = binding
        .remote
        .as_ref()
        .ok_or("resend_with_remote_transport requires a remote binding")?;
    authorize_remote_resend(binding_path, binding, remote, message, local_transport)?;
    let result =
        crate::remote::send_remote_with(binding, message, local_transport, remote_transport);
    persist_resend_side_effects(binding_path, binding, message, &result)?;
    result
}

fn authorize_remote_resend(
    binding_path: &Path,
    binding: &Binding,
    remote: &crate::remote::RemotePeerBinding,
    message: &Message,
    local_transport: &impl Transport,
) -> Result<()> {
    crate::authority::runtime::resolve_env()?;
    crate::remote::route_remote_sender(binding, remote, message, local_transport)?;
    let history = load_resend_history(binding_path, binding, message)?;
    admit_via_cmra(remote.capabilities(), &history)?;
    verify_payload_hash(message, history.payload_sha256.as_deref())?;
    verify_remote_target_session(remote, message, history.target_session.as_deref())
}

fn verify_remote_target_session(
    remote: &crate::remote::RemotePeerBinding,
    message: &Message,
    recorded: Option<&str>,
) -> Result<()> {
    let Some(expected) = recorded else {
        return Ok(());
    };
    let current = message
        .to_session_ref
        .as_deref()
        .or(remote.remote_address.session_ref.as_deref());
    if current != Some(expected) {
        return Err(
            "resend refused: remote target session_ref conflicts with original unconfirmed receipt"
                .into(),
        );
    }
    Ok(())
}

fn authorize_resend<'a>(
    binding_path: &Path,
    binding: &'a Binding,
    message: &'a Message,
    transport: &impl Transport,
) -> Result<(&'a Member, ResendHistory)> {
    crate::authority::runtime::resolve_env()?;
    let recipient = super::route(binding, message, transport)?;
    let history = load_resend_history(binding_path, binding, message)?;
    check_not_already_accepted(binding, recipient, message)?;
    let caps = effective_resend_caps(binding, recipient, history.orca_old_host, transport)?;
    admit_via_cmra(caps, &history)?;
    verify_no_conflicts(binding, recipient, message, &history)?;
    Ok((recipient, history))
}

fn load_resend_history(
    binding_path: &Path,
    binding: &Binding,
    message: &Message,
) -> Result<ResendHistory> {
    let records = receipt::scan_binding_receipts_for_id(binding_path, binding, &message.id)?;
    Ok(summarize_history(&records, binding, message))
}

fn summarize_history(
    records: &[ReceiptRecord],
    binding: &Binding,
    message: &Message,
) -> ResendHistory {
    let (from_host, to_host) = effective_hosts(binding, message);
    let mut has_accepted = false;
    let mut has_reply = false;
    let mut latest_unconfirmed: Option<&ReceiptRecord> = None;
    let mut saw_old_host = false;
    for rec in records {
        if is_matching_reply(
            rec,
            from_host,
            &message.from,
            to_host,
            &message.to,
            &message.id,
        ) {
            has_reply = true;
        }
        if is_same_direction(
            rec,
            from_host,
            &message.from,
            to_host,
            &message.to,
            &message.id,
        ) {
            if rec.orca_old_host == Some(true) {
                saw_old_host = true;
            }
            if rec.delivery == DeliveryStatus::ChannelAccepted {
                has_accepted = true;
            } else if rec.delivery == DeliveryStatus::Unconfirmed {
                latest_unconfirmed = Some(rec);
            }
        }
    }
    build_history(latest_unconfirmed, has_accepted, has_reply, saw_old_host)
}

fn effective_hosts<'a>(
    binding: &'a Binding,
    message: &'a Message,
) -> (Option<&'a str>, Option<&'a str>) {
    match &binding.remote {
        Some(remote) => (
            message
                .from_host
                .as_deref()
                .or(Some(remote.local_address.host_id.as_str())),
            message
                .to_host
                .as_deref()
                .or(Some(remote.remote_address.host_id.as_str())),
        ),
        None => (message.from_host.as_deref(), message.to_host.as_deref()),
    }
}

fn build_history(
    latest_unconfirmed: Option<&ReceiptRecord>,
    has_accepted: bool,
    has_reply: bool,
    saw_old_host: bool,
) -> ResendHistory {
    let eligible = latest_unconfirmed.is_some() && !has_accepted && !has_reply;
    let rec = latest_unconfirmed;
    ResendHistory {
        previous_delivery_unconfirmed: eligible,
        idempotency_key: rec.and_then(|r| r.idempotency_key.clone()),
        payload_sha256: rec.and_then(|r| r.payload_sha256.clone()),
        target_session: rec.and_then(|r| r.target_session.clone()),
        target_incarnation: rec.and_then(|r| r.target_incarnation.clone()),
        orca_old_host: saw_old_host,
    }
}

fn is_same_direction(
    rec: &ReceiptRecord,
    from_host: Option<&str>,
    from: &str,
    to_host: Option<&str>,
    to: &str,
    id: &str,
) -> bool {
    rec.id == id
        && rec.from == from
        && rec.to == to
        && rec.from_host.as_deref() == from_host
        && rec.to_host.as_deref() == to_host
}

fn is_matching_reply(
    rec: &ReceiptRecord,
    from_host: Option<&str>,
    from: &str,
    to_host: Option<&str>,
    to: &str,
    id: &str,
) -> bool {
    rec.reply_to.as_deref() == Some(id)
        && rec.from == to
        && rec.to == from
        && rec.from_host.as_deref() == to_host
        && rec.to_host.as_deref() == from_host
        && rec.delivery == DeliveryStatus::ChannelAccepted
}

fn check_not_already_accepted(
    binding: &Binding,
    recipient: &Member,
    message: &Message,
) -> Result<()> {
    let bid = dedup::binding_id(binding);
    let existing = dedup::is_accepted(
        &binding.config.feedback_registry,
        &recipient.context.instance,
        &bid,
        &message.id,
    )?;
    if existing.is_some() {
        return Err(format!(
            "resend refused: ({bid}, {}) is already accepted in receiver idempotency ledger",
            message.id
        )
        .into());
    }
    Ok(())
}

fn effective_resend_caps(
    binding: &Binding,
    recipient: &Member,
    recorded_old_host: bool,
    transport: &impl Transport,
) -> Result<CapabilityMatrix> {
    let adapter = binding.adapter();
    let agent = &recipient.context.registration.agent;
    if adapter != HostAdapter::Orca {
        return Ok(adapter.capabilities(agent));
    }
    let live_old_host = orca::is_live_old_host(&binding.config, transport)?;
    if recorded_old_host || live_old_host {
        return Ok(orca::capabilities_for_provider(agent, Some("old-host")));
    }
    Ok(adapter.capabilities(agent))
}

fn admit_via_cmra(caps: CapabilityMatrix, history: &ResendHistory) -> Result<()> {
    let facts = ResendAdmissionFacts {
        caps,
        explicit_operator_request: true,
        has_receipt_idempotency_key: history.idempotency_key.is_some(),
        previous_delivery_unconfirmed: history.previous_delivery_unconfirmed,
    };
    match crate::authority::runtime::decide_resend_admission_by_caps(facts)? {
        ResendAdmission::AllowExplicitDedupResend => Ok(()),
        ResendAdmission::DenyAtMostOnce => Err(
            "resend refused by CMRA (at_most_once channel lacks verifiable receiver deduplication)"
                .into(),
        ),
        ResendAdmission::DenyAutoRetryForbidden => {
            Err("resend refused by CMRA (automatic retry is forbidden)".into())
        }
        ResendAdmission::DenyMissingIdempotencyKey => Err(
            "resend refused by CMRA (missing verifiable receipt idempotency key; never fabricating UUID)"
                .into(),
        ),
        ResendAdmission::DenyNotUnconfirmed => Err(
            "resend refused by CMRA (previous delivery is not unconfirmed or already accepted/replied)"
                .into(),
        ),
    }
}

fn verify_no_conflicts(
    binding: &Binding,
    recipient: &Member,
    message: &Message,
    history: &ResendHistory,
) -> Result<()> {
    verify_payload_hash(message, history.payload_sha256.as_deref())?;
    verify_session_match(recipient, history.target_session.as_deref())?;
    if binding.adapter() == HostAdapter::Orca
        && recipient.context.registration.agent != AgentKind::Antigravity
    {
        verify_orca_incarnation_and_key(recipient, history)?;
    }
    Ok(())
}

fn verify_payload_hash(message: &Message, recorded: Option<&str>) -> Result<()> {
    let expected =
        recorded.ok_or("resend refused: original unconfirmed receipt lacks payload digest")?;
    let actual = dedup::payload_sha256(message)?;
    if actual != expected {
        return Err(
            "resend refused: message payload conflicts with original unconfirmed receipt".into(),
        );
    }
    Ok(())
}

fn verify_session_match(recipient: &Member, recorded: Option<&str>) -> Result<()> {
    let expected =
        recorded.ok_or("resend refused: original unconfirmed receipt lacks target session")?;
    if recipient.native_session.as_deref() != Some(expected) {
        return Err(
            "resend refused: recipient native session conflicts with original unconfirmed receipt"
                .into(),
        );
    }
    Ok(())
}

fn verify_orca_incarnation_and_key(recipient: &Member, history: &ResendHistory) -> Result<()> {
    let expected = history
        .target_incarnation
        .as_deref()
        .ok_or("resend refused: original Orca receipt lacks incarnation_id")?;
    if recipient.orca_incarnation_id() != Some(expected) {
        return Err(
            "resend refused: Orca terminal incarnation_id conflicts with original unconfirmed receipt"
                .into(),
        );
    }
    let key = history
        .idempotency_key
        .as_deref()
        .ok_or("resend refused: missing Orca retry_request_id")?;
    uuid::Uuid::parse_str(key)
        .map_err(|_| "resend refused: recorded Orca retry_request_id is not a valid UUID")?;
    Ok(())
}

fn dispatch_dedup_resend<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    message: &'a Message,
    history: &ResendHistory,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let recipient_constraints = constraint::recipient(binding, &message.to)?;
    let handoff_verification = super::verify_business_handoff(binding, message, true);
    let envelope = Envelope {
        team: &binding.team,
        recipient_constraints,
        feedback_view: None,
        message,
    };
    let text = envelope.render()?;
    let mut out = execute_dedup_channel(binding, recipient, envelope, &text, history, transport)?;
    out.handoff_verification = handoff_verification;
    Ok(out)
}

fn execute_dedup_channel<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    envelope: Envelope<'a>,
    text: &str,
    history: &ResendHistory,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    if recipient.context.registration.agent == AgentKind::Antigravity {
        return resend_antigravity(binding, recipient, envelope, text, transport);
    }
    if binding.adapter() == HostAdapter::Orca {
        return resend_orca(binding, recipient, envelope, text, history, transport);
    }
    Err("resend refused: unsupported non-dedup channel".into())
}

fn resend_antigravity<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    envelope: Envelope<'a>,
    text: &str,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let payload_hash = dedup::payload_sha256(envelope.message).ok();
    let outcome = antigravity::send_with_hash(
        binding,
        recipient,
        &envelope.message.id,
        text,
        payload_hash,
        transport,
    )?;
    Ok(Receipt {
        envelope,
        transport: outcome.transport(),
        native_turn: None,
        native_prompt: None,
        handoff_verification: None,
        orca_request_id: None,
        orca_old_host: false,
    })
}

fn resend_orca<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    envelope: Envelope<'a>,
    text: &str,
    history: &ResendHistory,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    super::validate_terminal_text(text)?;
    let key = history
        .idempotency_key
        .as_deref()
        .ok_or("resend refused: missing Orca retry_request_id")?;
    let args = orca::retry_prompt_args(
        &recipient.handle,
        text,
        binding.config.orca_environment(),
        key,
    )?;
    let result = binding.adapter().deliver(binding, &args, transport);
    let outcome = super::submission_with_meta(binding, recipient, result, false, transport)?;
    record_orca_accepted(binding, recipient, envelope.message, key)?;
    Ok(Receipt {
        envelope,
        transport: "accepted",
        native_turn: outcome.native_turn,
        native_prompt: None,
        handoff_verification: None,
        orca_request_id: outcome.orca_request_id.or_else(|| Some(key.to_owned())),
        orca_old_host: outcome.orca_old_host,
    })
}

fn record_orca_accepted(
    binding: &Binding,
    recipient: &Member,
    message: &Message,
    request_id: &str,
) -> Result<()> {
    let entry = dedup::IntakeLedgerEntry {
        recorded_ms: dedup::now_ms()?,
        binding_id: dedup::binding_id(binding),
        message_id: message.id.clone(),
        channel: "orca_retry".into(),
        session_id: recipient
            .orca_incarnation_id()
            .or(recipient.native_session.as_deref())
            .unwrap_or("unknown")
            .to_owned(),
        payload_sha256: dedup::payload_sha256(message)?,
        native_id: Some(request_id.to_owned()),
    };
    let _ = dedup::commit_accepted(
        &binding.config.feedback_registry,
        &recipient.context.instance,
        entry,
    );
    Ok(())
}

fn persist_resend_side_effects(
    binding_path: &Path,
    binding: &Binding,
    message: &Message,
    result: &Result<Receipt<'_>>,
) -> Result<()> {
    if let Err(error) = receipt::record_outcome(binding_path, binding, message, result) {
        if error.is::<crate::authority::RattleAuthorityError>() {
            return Err(error);
        }
        eprintln!(
            "crewmoor warning: failed to persist resend receipt for id={} ({}): {error}",
            message.id,
            binding_path.display()
        );
    }
    super::emit_send_escalation(binding_path, binding, message, result);
    Ok(())
}
