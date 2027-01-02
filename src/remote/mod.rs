//! Non-shared-filesystem remote endpoint transport, logical addressing, and `crewmoor receive` (Issue #156).
//!
//! Zero background daemons, zero listening sockets, zero polling loops, zero automatic retries.

pub mod address;
pub mod auth;
pub mod cli;
pub mod receive;
pub mod transport;
pub mod uri;

pub use address::{LogicalAddress, format_endpoint, validate_host_id};
pub use auth::{
    AuthorizedPeer, ReceivePolicy, compute_intake_mac, ct_eq, hmac_sha256_hex, load_receive_policy,
    resolve_secret, verify_intake_authorization,
};
pub use receive::{
    ReceiveReceipt, ReceiveStatus, RemoteIntakeRequest, handle_intake, handle_intake_path,
};
pub use transport::{
    CREWMOOR_SSH_BIN_ENV, DEFAULT_REMOTE_TIMEOUT_MS, MAX_REMOTE_TIMEOUT_MS, MIN_REMOTE_TIMEOUT_MS,
    NativeRemoteTransport, RemoteTransport,
};
pub use uri::{EndpointUri, posix_quote};

use crate::{
    Result,
    config::CURRENT_SCHEMA_VERSION,
    decisions::capability_matrix::{
        CapabilityMatrix, ContextMeter, EndpointIdentity, IdleGate, IntakeIdempotency,
        SessionIntegrity, ToolPolicyHost,
    },
    feedback::model,
    message::{
        self, Binding, Envelope, Member, Message, Receipt, SUBMISSION_UNCONFIRMED, Transport, dedup,
    },
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf, time::Duration};

/// Indicates which member slot in `message::Binding` represents this machine's local role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteLocalSide {
    Dispatcher,
    Worker,
}

/// Static remote peer endpoint descriptor nested inside Schema v2 `message::Binding::remote`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePeerBinding {
    pub binding_id: String,
    pub local_side: RemoteLocalSide,
    pub endpoint: EndpointUri,
    pub local_address: LogicalAddress,
    pub remote_address: LogicalAddress,
    #[serde(default = "default_remote_idempotency")]
    pub intake_idempotency: IntakeIdempotency,
    #[serde(default = "default_remote_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret_file: Option<PathBuf>,
}

fn default_remote_idempotency() -> IntakeIdempotency {
    IntakeIdempotency::ReceiverDedup
}

fn default_remote_timeout_ms() -> u64 {
    DEFAULT_REMOTE_TIMEOUT_MS
}

impl RemotePeerBinding {
    pub fn validate(&self) -> Result<()> {
        self.validate_addresses()?;
        self.validate_transport_limits()?;
        auth::validate_secret_source(
            self.auth_secret.as_deref(),
            self.auth_secret_file.as_deref(),
        )
    }

    fn validate_addresses(&self) -> Result<()> {
        model::identifier(&self.binding_id)?;
        self.endpoint.validate()?;
        self.local_address.validate()?;
        self.remote_address.validate()
    }

    fn validate_transport_limits(&self) -> Result<()> {
        if self.local_address.same_role_endpoint(&self.remote_address) {
            return Err(
                "remote binding local_address and remote_address must not name the same (host_id, role)"
                    .into(),
            );
        }
        if !(MIN_REMOTE_TIMEOUT_MS..=MAX_REMOTE_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(format!(
                "remote binding timeout_ms must be in {MIN_REMOTE_TIMEOUT_MS}..={MAX_REMOTE_TIMEOUT_MS}"
            )
            .into());
        }
        Ok(())
    }

    pub fn load_secret(&self) -> Result<Option<Vec<u8>>> {
        auth::resolve_secret(
            self.auth_secret.as_deref(),
            self.auth_secret_file.as_deref(),
        )
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    pub fn capabilities(&self) -> CapabilityMatrix {
        remote_capabilities(self.intake_idempotency)
    }
}

/// Capability matrix declared for remote endpoints (`EndpointIdentity::RemoteEndpoint = 2`).
pub fn remote_capabilities(intake_idempotency: IntakeIdempotency) -> CapabilityMatrix {
    CapabilityMatrix {
        session_integrity: SessionIntegrity::PreSubmitCheck,
        idle_gate: IdleGate::None,
        tool_policy_host: ToolPolicyHost::None,
        context_meter: ContextMeter::Unknown,
        intake_idempotency,
        endpoint_identity: EndpointIdentity::RemoteEndpoint,
        has_delivery_hold_window: false,
        supports_native_working_report: false,
        supports_interactive_compact: false,
    }
}

/// Structured pre-submit refusal returned by a remote endpoint (classified as `RejectedBeforeSubmit`).
#[derive(Debug)]
pub struct RemoteRefusalError {
    pub kind: &'static str,
    pub detail: String,
}

impl fmt::Display for RemoteRefusalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format!(
            "remote receive refused ({}): {}",
            self.kind, self.detail
        ))
    }
}

impl std::error::Error for RemoteRefusalError {}

/// Structured post-submit or transport-loss ambiguity (classified as `Unconfirmed`).
#[derive(Debug)]
pub struct RemoteUnconfirmedError {
    pub kind: &'static str,
    pub detail: String,
}

impl fmt::Display for RemoteUnconfirmedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format!(
            "{SUBMISSION_UNCONFIRMED}: {} ({}); do not automatically resend",
            self.detail, self.kind
        ))
    }
}

impl std::error::Error for RemoteUnconfirmedError {}

/// Send one message across a remote-peer binding using [`NativeRemoteTransport`].
pub fn send_remote<'a>(
    binding: &'a Binding,
    message: &'a Message,
    local_transport: &impl Transport,
) -> Result<Receipt<'a>> {
    send_remote_with(binding, message, local_transport, &NativeRemoteTransport)
}

/// Send one message across a remote-peer binding with an injectable [`RemoteTransport`].
pub fn send_remote_with<'a>(
    binding: &'a Binding,
    message: &'a Message,
    local_transport: &impl Transport,
    remote_transport: &impl RemoteTransport,
) -> Result<Receipt<'a>> {
    let remote = binding
        .remote
        .as_ref()
        .ok_or("binding does not configure a remote endpoint")?;
    let local_sender = route_remote_sender(binding, remote, message, local_transport)?;
    let req = build_intake_request(binding, remote, local_sender, message)?;
    let handoff_verification = message::verify_business_handoff(binding, message, true);
    let recv = remote_transport.deliver(&remote.endpoint, &req, remote.timeout())?;
    map_receive_receipt(binding, message, recv, handoff_verification)
}

/// Verify local sender binding/session and validate outgoing message addressing.
pub(crate) fn route_remote_sender<'a>(
    binding: &'a Binding,
    remote: &RemotePeerBinding,
    message: &Message,
    local_transport: &impl Transport,
) -> Result<&'a Member> {
    validate_remote_send_inputs(remote, message)?;
    let local_sender = binding.local_member();
    verify_local_sender(binding, local_sender, local_transport)?;
    Ok(local_sender)
}

fn validate_remote_send_inputs(remote: &RemotePeerBinding, message: &Message) -> Result<()> {
    message.validate()?;
    remote.validate()?;
    validate_remote_message_direction(remote, message)
}

fn verify_local_sender(
    binding: &Binding,
    local_sender: &Member,
    local_transport: &impl Transport,
) -> Result<()> {
    binding.adapter().guard_binding(binding, local_transport)?;
    binding.check(local_sender, local_transport)?;
    binding.guard()
}

fn validate_remote_message_direction(remote: &RemotePeerBinding, message: &Message) -> Result<()> {
    check_same_role_host_disambiguation(remote, message)?;
    check_role_match(remote, message)?;
    check_host_match(remote, message)
}

fn check_same_role_host_disambiguation(
    remote: &RemotePeerBinding,
    message: &Message,
) -> Result<()> {
    let same_role = remote.local_address.role == remote.remote_address.role;
    if same_role && (message.from_host.is_none() || message.to_host.is_none()) {
        return Err(
            "ambiguous role name across distinct hosts; specify from_host and to_host".into(),
        );
    }
    Ok(())
}

fn check_role_match(remote: &RemotePeerBinding, message: &Message) -> Result<()> {
    if message.from != remote.local_address.role || message.to != remote.remote_address.role {
        return Err("message role direction does not match this remote binding".into());
    }
    Ok(())
}

fn check_host_match(remote: &RemotePeerBinding, message: &Message) -> Result<()> {
    if message
        .from_host
        .as_deref()
        .is_some_and(|h| h != remote.local_address.host_id)
        || message
            .to_host
            .as_deref()
            .is_some_and(|h| h != remote.remote_address.host_id)
    {
        return Err("message from_host/to_host does not match remote binding hosts".into());
    }
    Ok(())
}

/// Construct a signed [`RemoteIntakeRequest`] for one outbound cross-host message.
pub fn build_intake_request(
    binding: &Binding,
    remote: &RemotePeerBinding,
    local_sender: &Member,
    message: &Message,
) -> Result<RemoteIntakeRequest> {
    let payload_hash = dedup::payload_sha256(message)?;
    let mut req = assemble_unsigned_request(binding, remote, local_sender, message, payload_hash);
    attach_optional_mac(remote, &mut req)?;
    Ok(req)
}

fn assemble_unsigned_request(
    binding: &Binding,
    remote: &RemotePeerBinding,
    local_sender: &Member,
    message: &Message,
    payload_hash: String,
) -> RemoteIntakeRequest {
    let sender = LogicalAddress {
        host_id: remote.local_address.host_id.clone(),
        role: remote.local_address.role.clone(),
        session_ref: local_sender
            .native_session
            .clone()
            .or_else(|| remote.local_address.session_ref.clone()),
    };
    let target = remote.remote_address.clone();
    let expected_session_ref = message
        .to_session_ref
        .clone()
        .or_else(|| remote.remote_address.session_ref.clone());
    let mut outbound_msg = message.clone();
    outbound_msg.from_host = Some(sender.host_id.clone());
    outbound_msg.to_host = Some(target.host_id.clone());
    outbound_msg.from_session_ref = sender.session_ref.clone();
    outbound_msg.to_session_ref = expected_session_ref.clone();
    RemoteIntakeRequest {
        schema_version: CURRENT_SCHEMA_VERSION,
        binding_id: remote.binding_id.clone(),
        team: binding.team.clone(),
        sender,
        target,
        expected_session_ref,
        payload_sha256: payload_hash,
        auth_mac: None,
        message: outbound_msg,
    }
}

fn attach_optional_mac(remote: &RemotePeerBinding, req: &mut RemoteIntakeRequest) -> Result<()> {
    if let Some(secret) = remote.load_secret()? {
        req.auth_mac = Some(auth::compute_intake_mac(&secret, req)?);
    }
    Ok(())
}

fn map_receive_receipt<'a>(
    binding: &'a Binding,
    message: &'a Message,
    recv: ReceiveReceipt,
    handoff_verification: Option<message::HandoffVerification>,
) -> Result<Receipt<'a>> {
    match recv.status {
        ReceiveStatus::Accepted => Ok(build_remote_receipt(
            binding,
            message,
            "remote-accepted",
            handoff_verification,
        )),
        ReceiveStatus::AlreadyAccepted => Ok(build_remote_receipt(
            binding,
            message,
            "remote-dedup",
            handoff_verification,
        )),
        ReceiveStatus::RejectedBeforeSubmit => Err(Box::new(RemoteRefusalError {
            kind: static_refusal_kind(recv.failure_kind.as_deref()),
            detail: recv
                .detail
                .unwrap_or_else(|| "remote endpoint rejected message before submit".into()),
        })),
        ReceiveStatus::Unconfirmed => Err(Box::new(RemoteUnconfirmedError {
            kind: static_unconfirmed_kind(recv.failure_kind.as_deref()),
            detail: recv
                .detail
                .unwrap_or_else(|| "remote endpoint delivery outcome unconfirmed".into()),
        })),
    }
}

fn build_remote_receipt<'a>(
    binding: &'a Binding,
    message: &'a Message,
    transport: &'static str,
    handoff_verification: Option<message::HandoffVerification>,
) -> Receipt<'a> {
    Receipt {
        envelope: Envelope {
            team: &binding.team,
            recipient_constraints: String::new(),
            feedback_view: None,
            message,
        },
        transport,
        native_turn: None,
        native_prompt: None,
        handoff_verification,
        orca_request_id: None,
        orca_old_host: false,
    }
}

pub(crate) const REMOTE_REFUSAL_KINDS: &[&str] = &[
    "unauthorized_sender",
    "binding_mismatch",
    "auth_failed",
    "payload_tampered",
    "payload_conflict",
    "receive_lock_busy",
    "endpoint_invalid",
    "session_changed",
    "agent_blocked",
    "not_started",
    "spawn_failed",
    "core_not_submitted",
    "core_rejected",
    "journal_corrupt",
    "socket_changed",
    "role_invalid",
    "message_invalid",
    "process_or_location_mismatch",
    "rejected_before_submit",
];

fn static_refusal_kind(raw: Option<&str>) -> &'static str {
    let Some(name) = raw else {
        return "remote_rejected";
    };
    REMOTE_REFUSAL_KINDS
        .iter()
        .copied()
        .find(|&known| known == name)
        .unwrap_or("remote_rejected")
}

pub(crate) const REMOTE_UNCONFIRMED_KINDS: &[&str] = &[
    "timeout",
    "post_submit_identity_changed",
    "post_submit_withdrawn",
    "hook_refused",
    "remote_receipt_lost",
    "remote_unconfirmed",
    "submission_unconfirmed",
    "payload_conflict_after_submit",
];

fn static_unconfirmed_kind(raw: Option<&str>) -> &'static str {
    let Some(name) = raw else {
        return "remote_unconfirmed";
    };
    REMOTE_UNCONFIRMED_KINDS
        .iter()
        .copied()
        .find(|&known| known == name)
        .unwrap_or("remote_unconfirmed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::receipt::{ALLOWED_REFUSAL_KINDS, ALLOWED_UNCONFIRMED_KINDS};

    #[test]
    fn remote_failure_kind_allowlists_are_subsets_of_receipt_allowlists() {
        for kind in REMOTE_REFUSAL_KINDS {
            assert!(
                ALLOWED_REFUSAL_KINDS.contains(kind),
                "missing remote refusal kind in receipt allowlist: {kind}"
            );
        }
        for kind in REMOTE_UNCONFIRMED_KINDS {
            assert!(
                ALLOWED_UNCONFIRMED_KINDS.contains(kind),
                "missing remote unconfirmed kind in receipt allowlist: {kind}"
            );
        }
    }
}
