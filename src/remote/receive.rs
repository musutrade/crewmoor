//! Zero-daemon remote intake engine (`crewmoor receive`, Issue #156).
//!
//! Enforces fail-closed static peer/binding authorization, payload integrity, optional HMAC-SHA256,
//! Phase 3 `(binding_id, message_id)` idempotency ledger, and strict live target session verification
//! BEFORE touching or injecting into the local HostAdapter.

use super::{
    address::LogicalAddress,
    auth::{AuthorizedPeer, ReceivePolicy, load_receive_policy, verify_intake_authorization},
};
use crate::{
    Result,
    config::CURRENT_SCHEMA_VERSION,
    decisions::message_protocol::ReceiptCategory,
    escalation::{self, EscalationKind, RaiseInput},
    feedback::model,
    fs_util,
    message::{
        self, Binding, CommitOutcome, DeliveryStatus, IntakeLedgerEntry, Member, Message, Receipt,
        Transport, antigravity, dedup, receipt,
    },
};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

const RECEIVE_LOCK_FILENAME: &str = "intake-receive.lock";
const RECEIVE_LOCK_WAIT: Duration = Duration::from_secs(15);

/// Structured intake request read on stdin by `crewmoor receive` (or passed in-process via `file://`).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteIntakeRequest {
    pub schema_version: u32,
    pub binding_id: String,
    pub team: String,
    pub sender: LogicalAddress,
    pub target: LogicalAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_session_ref: Option<String>,
    pub payload_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mac: Option<String>,
    pub message: Message,
}

impl RemoteIntakeRequest {
    pub fn validate_structure(&self) -> Result<()> {
        self.validate_header()?;
        self.validate_endpoints()?;
        validate_digest_hex(&self.payload_sha256)?;
        self.message.validate()
    }

    fn validate_header(&self) -> Result<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err("unsupported remote intake schema_version".into());
        }
        model::identifier(&self.binding_id)?;
        crate::config::name(&self.team)
    }

    fn validate_endpoints(&self) -> Result<()> {
        self.sender.validate()?;
        self.target.validate()?;
        if let Some(ref exp) = self.expected_session_ref {
            model::identifier(exp)?;
        }
        Ok(())
    }
}

fn validate_digest_hex(hex: &str) -> Result<()> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("payload_sha256 must be a 64-char hex digest".into());
    }
    Ok(())
}

/// Honest outcome category returned synchronously by `crewmoor receive`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiveStatus {
    Accepted,
    AlreadyAccepted,
    RejectedBeforeSubmit,
    Unconfirmed,
}

/// Structured receipt emitted on stdout by `crewmoor receive`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiveReceipt {
    pub schema_version: u32,
    pub recorded_ms: u64,
    pub binding_id: String,
    pub message_id: String,
    pub sender: LogicalAddress,
    pub target: LogicalAddress,
    pub status: ReceiveStatus,
    #[serde(default, skip_serializing_if = "crate::config::is_false")]
    pub deduplicated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub business_completion: String,
}

impl ReceiveReceipt {
    pub fn is_accepted(&self) -> bool {
        matches!(
            self.status,
            ReceiveStatus::Accepted | ReceiveStatus::AlreadyAccepted
        )
    }
}

/// Load `ReceivePolicy` from `policy_path` and process one remote intake request.
pub fn handle_intake_path(
    policy_path: &Path,
    req: &RemoteIntakeRequest,
    local_transport: &impl Transport,
) -> Result<ReceiveReceipt> {
    let policy = load_receive_policy(policy_path)?;
    handle_intake(&policy, req, local_transport)
}

/// Process one remote intake request against an already-loaded `ReceivePolicy`.
pub fn handle_intake(
    policy: &ReceivePolicy,
    req: &RemoteIntakeRequest,
    local_transport: &impl Transport,
) -> Result<ReceiveReceipt> {
    crate::authority::runtime::resolve_env()?;
    let peer = match verify_intake_authorization(policy, req) {
        Ok(peer) => peer,
        Err((kind, detail)) => return Ok(refused_receipt(req, None, kind, detail)),
    };
    process_authorized_intake(peer, req, local_transport)
}

fn process_authorized_intake(
    peer: &AuthorizedPeer,
    req: &RemoteIntakeRequest,
    local_transport: &impl Transport,
) -> Result<ReceiveReceipt> {
    let binding = match receipt::load_binding_readonly(&peer.target_binding) {
        Ok(b) => b,
        Err(err) => {
            return Ok(refused_receipt(
                req,
                None,
                "binding_mismatch",
                format!("failed loading target binding: {err}"),
            ));
        }
    };
    if binding.team != req.team {
        return Ok(refused_receipt(
            req,
            None,
            "binding_mismatch",
            format!(
                "intake team {} disagrees with target binding team {}",
                req.team, binding.team
            ),
        ));
    }
    let target = match binding.local_member_for_receive(&peer.target_host_id, &peer.target_role) {
        Ok(member) => member,
        Err(err) => {
            return Ok(refused_receipt(
                req,
                None,
                "binding_mismatch",
                err.to_string(),
            ));
        }
    };
    handle_target_intake(peer, &binding, target, req, local_transport)
}

fn handle_target_intake(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    local_transport: &impl Transport,
) -> Result<ReceiveReceipt> {
    let lock_path =
        model::instance_dir(&binding.config.feedback_registry, &target.context.instance)?
            .join(RECEIVE_LOCK_FILENAME);
    let _receive_lock = match fs_util::acquire_advisory_lock(
        &lock_path,
        RECEIVE_LOCK_WAIT,
        "remote receive lock",
    ) {
        Ok(lock) => lock,
        Err(err) => {
            return Ok(refused_receipt(
                req,
                target.native_session.as_deref(),
                "receive_lock_busy",
                format!("could not acquire remote receive lock before submit: {err}"),
            ));
        }
    };
    handle_locked_target_intake(peer, binding, target, req, local_transport)
}

fn handle_locked_target_intake(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    local_transport: &impl Transport,
) -> Result<ReceiveReceipt> {
    if let Some(pending_reply) = check_existing_pending_ticket(binding, target, req)? {
        return Ok(pending_reply);
    }
    if let Some(dedup_reply) = check_existing_ledger(binding, target, req)? {
        return Ok(dedup_reply);
    }
    if let Some(pin_err) = check_pinned_target_session(peer, target, req) {
        record_and_escalate_pre_submit(peer, binding, target, req, "session_changed", &pin_err);
        return Ok(refused_receipt(
            req,
            target.native_session.as_deref(),
            "session_changed",
            pin_err,
        ));
    }
    deliver_verified_local(peer, binding, target, req, local_transport)
}

fn check_existing_pending_ticket(
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
) -> Result<Option<ReceiveReceipt>> {
    let Some((session_id, pending_hash)) = antigravity::find_pending_intake(
        &binding.config.feedback_registry,
        &target.context.instance,
        &req.binding_id,
        &req.message.id,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(evaluate_existing_intake(
        req,
        &session_id,
        pending_hash.as_deref().unwrap_or(""),
    )))
}

fn check_existing_ledger(
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
) -> Result<Option<ReceiveReceipt>> {
    let existing = dedup::is_accepted(
        &binding.config.feedback_registry,
        &target.context.instance,
        &req.binding_id,
        &req.message.id,
    )?;
    let Some(entry) = existing else {
        return Ok(None);
    };
    Ok(Some(evaluate_existing_intake(
        req,
        &entry.session_id,
        &entry.payload_sha256,
    )))
}

fn evaluate_existing_intake(
    req: &RemoteIntakeRequest,
    existing_session: &str,
    existing_hash: &str,
) -> ReceiveReceipt {
    if !super::auth::ct_eq(existing_hash.as_bytes(), req.payload_sha256.as_bytes()) {
        return refused_receipt(
            req,
            Some(existing_session),
            "payload_conflict",
            "duplicate (binding_id, message_id) has conflicting payload_sha256".into(),
        );
    }
    if let Some(expected) = req.expected_session_ref.as_deref()
        && existing_session != expected
    {
        return refused_receipt(
            req,
            Some(existing_session),
            "session_changed",
            format!(
                "already accepted by session {existing_session} which differs from expected_session_ref {expected}"
            ),
        );
    }
    already_accepted_receipt(req, existing_session)
}

fn check_pinned_target_session(
    peer: &AuthorizedPeer,
    target: &Member,
    req: &RemoteIntakeRequest,
) -> Option<String> {
    let bound = target.native_session.as_deref();
    check_session_pin(
        "policy expected_target_session_ref",
        bound,
        peer.expected_target_session_ref.as_deref(),
    )
    .or_else(|| {
        check_session_pin(
            "request expected_session_ref",
            bound,
            req.expected_session_ref.as_deref(),
        )
    })
}

fn check_session_pin(label: &str, bound: Option<&str>, expected: Option<&str>) -> Option<String> {
    let exp = expected?;
    (bound != Some(exp))
        .then(|| format!("target bound session {bound:?} does not match {label} {exp}"))
}

fn deliver_verified_local(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    local_transport: &impl Transport,
) -> Result<ReceiveReceipt> {
    if let Err(err) = verify_live_target(binding, target, local_transport) {
        return Ok(handle_live_check_failure(peer, binding, target, req, err));
    }
    let enriched = enrich_message_addresses(req, target);
    let result = message::deliver_local_target(binding, target, &enriched, local_transport);
    finalize_local_delivery(peer, binding, target, req, &enriched, result)
}

fn verify_live_target(
    binding: &Binding,
    target: &Member,
    local_transport: &impl Transport,
) -> Result<()> {
    binding.adapter().guard_binding(binding, local_transport)?;
    binding.check(target, local_transport)?;
    binding.guard()
}

fn handle_live_check_failure(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    err: Box<dyn std::error::Error>,
) -> ReceiveReceipt {
    let (_, kind) = receipt::classify_send_error(err.as_ref());
    let detail = err.to_string();
    record_and_escalate_pre_submit(peer, binding, target, req, kind, &detail);
    refused_receipt(req, target.native_session.as_deref(), kind, detail)
}

fn finalize_local_delivery(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    enriched: &Message,
    result: Result<Receipt<'_>>,
) -> Result<ReceiveReceipt> {
    match result {
        Ok(local_receipt) => {
            commit_and_record_accepted(peer, binding, target, req, enriched, local_receipt)
        }
        Err(err) => Ok(handle_delivery_error(
            peer, binding, target, req, enriched, err,
        )),
    }
}

fn commit_and_record_accepted(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    enriched: &Message,
    local_receipt: Receipt<'_>,
) -> Result<ReceiveReceipt> {
    let session_id = target_session_label(target);
    if local_receipt.transport == "ticket-queued" {
        // Antigravity PreInvocation hook performs the sole atomic ledger commit when it claims
        // the queued .pending ticket; duplicate remote receives while queued are caught by
        // check_existing_pending_ticket under intake-receive.lock.
        record_accepted_incoming(peer, binding, enriched, req, local_receipt.transport);
        return Ok(accepted_receipt(req, &session_id, local_receipt.transport));
    }
    let entry = IntakeLedgerEntry {
        recorded_ms: dedup::now_ms()?,
        binding_id: req.binding_id.clone(),
        message_id: req.message.id.clone(),
        channel: "remote_receive".into(),
        session_id: session_id.clone(),
        payload_sha256: req.payload_sha256.clone(),
        native_id: local_receipt.orca_request_id.clone(),
    };
    let outcome = dedup::commit_accepted(
        &binding.config.feedback_registry,
        &target.context.instance,
        entry,
    )?;
    if let CommitOutcome::AlreadyAccepted(existing) = outcome {
        return Ok(handle_post_delivery_existing(
            peer,
            binding,
            enriched,
            req,
            &existing,
            local_receipt.transport,
        ));
    }
    record_accepted_incoming(peer, binding, enriched, req, local_receipt.transport);
    Ok(accepted_receipt(req, &session_id, local_receipt.transport))
}

fn record_accepted_incoming(
    peer: &AuthorizedPeer,
    binding: &Binding,
    enriched: &Message,
    req: &RemoteIntakeRequest,
    transport: &'static str,
) {
    let _ = receipt::record_incoming_outcome(
        &peer.target_binding,
        binding,
        enriched,
        DeliveryStatus::ChannelAccepted,
        Some(transport),
        None,
        Some(&req.binding_id),
    );
}

fn handle_post_delivery_existing(
    peer: &AuthorizedPeer,
    binding: &Binding,
    enriched: &Message,
    req: &RemoteIntakeRequest,
    existing: &IntakeLedgerEntry,
    transport: &'static str,
) -> ReceiveReceipt {
    let receipt = resolve_post_delivery_existing(req, existing, transport);
    if receipt.status == ReceiveStatus::Accepted {
        record_accepted_incoming(peer, binding, enriched, req, transport);
    } else if receipt.status == ReceiveStatus::Unconfirmed {
        let _ = receipt::record_incoming_outcome(
            &peer.target_binding,
            binding,
            enriched,
            DeliveryStatus::Unconfirmed,
            None,
            receipt.failure_kind.as_deref(),
            Some(&req.binding_id),
        );
    }
    receipt
}

fn resolve_post_delivery_existing(
    req: &RemoteIntakeRequest,
    existing: &IntakeLedgerEntry,
    transport: &'static str,
) -> ReceiveReceipt {
    if super::auth::ct_eq(
        existing.payload_sha256.as_bytes(),
        req.payload_sha256.as_bytes(),
    ) {
        if is_local_channel_commit(&existing.channel) {
            return accepted_receipt(req, &existing.session_id, transport);
        }
        return already_accepted_receipt(req, &existing.session_id);
    }
    build_receipt(
        req,
        Some(&existing.session_id),
        ReceiveStatus::Unconfirmed,
        false,
        None,
        Some("payload_conflict_after_submit".into()),
        Some("concurrent conflicting payload observed after local delivery submit".into()),
    )
}

fn is_local_channel_commit(channel: &str) -> bool {
    matches!(channel, "antigravity_hook" | "opencode_api" | "orca_retry")
}

fn handle_delivery_error(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    enriched: &Message,
    err: Box<dyn std::error::Error>,
) -> ReceiveReceipt {
    let (outcome, kind) = receipt::classify_send_error(err.as_ref());
    let category = crate::authority::runtime::map_send_outcome(outcome)
        .map_or(ReceiptCategory::Unconfirmed, |m| m.receipt_category);
    let detail = err.to_string();
    let (status, delivery) = match category {
        ReceiptCategory::RejectedBeforeSubmit => (
            ReceiveStatus::RejectedBeforeSubmit,
            DeliveryStatus::RejectedBeforeSubmit,
        ),
        _ => (ReceiveStatus::Unconfirmed, DeliveryStatus::Unconfirmed),
    };
    let _ = receipt::record_incoming_outcome(
        &peer.target_binding,
        binding,
        enriched,
        delivery,
        None,
        Some(kind),
        Some(&req.binding_id),
    );
    emit_receive_escalation(peer, binding, target, req, status, kind, &detail);
    build_receipt(
        req,
        target.native_session.as_deref(),
        status,
        false,
        None,
        Some(kind.to_owned()),
        Some(detail),
    )
}

fn record_and_escalate_pre_submit(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    kind: &str,
    detail: &str,
) {
    let enriched = enrich_message_addresses(req, target);
    let _ = receipt::record_incoming_outcome(
        &peer.target_binding,
        binding,
        &enriched,
        DeliveryStatus::RejectedBeforeSubmit,
        None,
        Some(kind),
        Some(&req.binding_id),
    );
    emit_receive_escalation(
        peer,
        binding,
        target,
        req,
        ReceiveStatus::RejectedBeforeSubmit,
        kind,
        detail,
    );
}

fn emit_receive_escalation(
    peer: &AuthorizedPeer,
    binding: &Binding,
    target: &Member,
    req: &RemoteIntakeRequest,
    status: ReceiveStatus,
    kind: &str,
    detail: &str,
) {
    let esc_kind = match (status, kind) {
        (ReceiveStatus::Unconfirmed, _) => Some(EscalationKind::UnconfirmedDelivery),
        (ReceiveStatus::RejectedBeforeSubmit, "session_changed") => {
            Some(EscalationKind::SessionRejected)
        }
        (ReceiveStatus::RejectedBeforeSubmit, "agent_blocked") => {
            Some(EscalationKind::OrcaPromptBlocked)
        }
        _ => None,
    };
    let Some(esc_kind) = esc_kind else {
        return;
    };
    let input = RaiseInput {
        team: binding.team.clone(),
        kind: esc_kind,
        dedup_key: format!("receive:{}:{}:{}", esc_kind, req.binding_id, req.message.id),
        role: target.context.registration.role.clone(),
        instance: Some(target.context.instance.clone()),
        message_id: Some(req.message.id.clone()),
        summary: format!(
            "remote receive {} -> {} ({kind})",
            req.sender.display_short(),
            req.target.display_short()
        ),
        detail: serde_json::json!({
            "binding_id": req.binding_id,
            "sender": req.sender,
            "target": req.target,
            "message_id": req.message.id,
            "failure_kind": kind,
            "error": detail,
        }),
    };
    escalation::emit_for_binding(&peer.target_binding, binding, input);
}

fn enrich_message_addresses(req: &RemoteIntakeRequest, target: &Member) -> Message {
    let mut msg = req.message.clone();
    msg.from_host = Some(req.sender.host_id.clone());
    msg.to_host = Some(req.target.host_id.clone());
    msg.from_session_ref = req.sender.session_ref.clone();
    msg.to_session_ref = target
        .native_session
        .clone()
        .or_else(|| req.target.session_ref.clone());
    msg
}

fn target_session_label(target: &Member) -> String {
    target
        .native_session
        .clone()
        .or_else(|| target.orca_incarnation_id().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn accepted_receipt(
    req: &RemoteIntakeRequest,
    session_ref: &str,
    transport: &str,
) -> ReceiveReceipt {
    build_receipt(
        req,
        Some(session_ref),
        ReceiveStatus::Accepted,
        false,
        Some(transport.to_owned()),
        None,
        None,
    )
}

fn already_accepted_receipt(req: &RemoteIntakeRequest, session_ref: &str) -> ReceiveReceipt {
    build_receipt(
        req,
        Some(session_ref),
        ReceiveStatus::AlreadyAccepted,
        true,
        Some("remote-dedup".to_owned()),
        None,
        None,
    )
}

fn refused_receipt(
    req: &RemoteIntakeRequest,
    session_ref: Option<&str>,
    kind: &str,
    detail: String,
) -> ReceiveReceipt {
    build_receipt(
        req,
        session_ref,
        ReceiveStatus::RejectedBeforeSubmit,
        false,
        None,
        Some(kind.to_owned()),
        Some(detail),
    )
}

fn build_receipt(
    req: &RemoteIntakeRequest,
    session_ref: Option<&str>,
    status: ReceiveStatus,
    deduplicated: bool,
    transport: Option<String>,
    failure_kind: Option<String>,
    detail: Option<String>,
) -> ReceiveReceipt {
    let mut target = req.target.clone();
    if let Some(sess) = session_ref {
        target.session_ref = Some(sess.to_owned());
    }
    ReceiveReceipt {
        schema_version: CURRENT_SCHEMA_VERSION,
        recorded_ms: dedup::now_ms().unwrap_or(0),
        binding_id: req.binding_id.clone(),
        message_id: req.message.id.clone(),
        sender: req.sender.clone(),
        target,
        status,
        deduplicated,
        transport,
        failure_kind,
        detail,
        business_completion: "unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(hash: &str) -> RemoteIntakeRequest {
        let msg = Message {
            id: "m-race".into(),
            from: "lead".into(),
            to: "worker".into(),
            from_host: Some("host-a".into()),
            to_host: Some("host-b".into()),
            from_session_ref: Some("s-a".into()),
            to_session_ref: Some("s-b".into()),
            reply_to: None,
            content: "hello".into(),
            handoff: None,
            reply_by: None,
            sla_hint: None,
        };
        RemoteIntakeRequest {
            schema_version: CURRENT_SCHEMA_VERSION,
            binding_id: "b-race".into(),
            team: "alpha".into(),
            sender: LogicalAddress {
                host_id: "host-a".into(),
                role: "lead".into(),
                session_ref: Some("s-a".into()),
            },
            target: LogicalAddress {
                host_id: "host-b".into(),
                role: "worker".into(),
                session_ref: Some("s-b".into()),
            },
            expected_session_ref: Some("s-b".into()),
            payload_sha256: hash.into(),
            auth_mac: None,
            message: msg,
        }
    }

    #[test]
    fn commit_race_and_session_pin_helpers_distinguish_match_and_conflict() {
        let hash = "a".repeat(64);
        let req = sample_req(&hash);
        let same = IntakeLedgerEntry {
            recorded_ms: 1,
            binding_id: "b-race".into(),
            message_id: "m-race".into(),
            channel: "remote_receive".into(),
            session_id: "s-b".into(),
            payload_sha256: hash,
            native_id: None,
        };
        let dup = resolve_post_delivery_existing(&req, &same, "agent-prompt");
        assert_eq!(dup.status, ReceiveStatus::AlreadyAccepted);
        assert!(dup.deduplicated);

        let mut local_sync = same.clone();
        local_sync.channel = "antigravity_hook".into();
        let accepted = resolve_post_delivery_existing(&req, &local_sync, "hook-injected");
        assert_eq!(accepted.status, ReceiveStatus::Accepted);
        assert!(!accepted.deduplicated);
        assert_eq!(accepted.transport.as_deref(), Some("hook-injected"));

        let mut conflict = same;
        conflict.payload_sha256 = "b".repeat(64);
        let unc = resolve_post_delivery_existing(&req, &conflict, "agent-prompt");
        assert_eq!(unc.status, ReceiveStatus::Unconfirmed);
        assert_eq!(
            unc.failure_kind.as_deref(),
            Some("payload_conflict_after_submit")
        );

        assert!(check_session_pin("req", Some("s-1"), Some("s-1")).is_none());
        assert!(check_session_pin("req", Some("s-1"), Some("s-2")).is_some());
        assert!(validate_digest_hex(&"z".repeat(64)).is_err());
    }
}
