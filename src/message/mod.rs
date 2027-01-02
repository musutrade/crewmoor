pub mod antigravity;
pub(crate) mod binding;
mod cli;
mod constraint;
pub(crate) mod core;
mod format;
pub mod handoff;
pub mod receipt;
#[cfg(target_os = "linux")]
mod size;
mod transport;
pub(crate) mod tui;
pub mod verify_handoff;

pub use antigravity::{ReconcileReport, format_reconcile_compact, reconcile};
pub use binding::{Binding, Config, Launch, Member, Peer};
pub use cli::cli;
pub(crate) use constraint::validate as validate_constraint;
pub use format::{format_receipt, format_send_error};
pub use handoff::{EvidenceFileClaim, GateCheckClaim, HandoffClaim, HandoffKind, HandoffVerdict};
pub use receipt::{
    DeliveryFact, DeliveryStatus, DirectionGroup, QueryReport, ReceiptEntry, ReceiptRecord,
    ReplyFact, format_query_compact, log_path as receipt_log_path, query, record_outcome,
};
#[cfg(test)]
pub(crate) use transport::resolve_core_send_timeout;
pub use transport::{
    Bounded, CORE_SEND_TIMEOUT_ENV, CoreTimeoutConfigError, Native, NotStarted, Transport,
    core_send_timeout,
};
pub use verify_handoff::{
    FactCheck, HandoffVerification, VerificationStatus, format_verification_compact,
    verify_handoff, verify_handoff_for_role, verify_message_handoff,
    verify_message_handoff_with_binding,
};
/// Prefix of every send error raised after the native prompt call was made.
pub const SUBMISSION_UNCONFIRMED: &str = "message submission unconfirmed";

use crate::{Result, feedback::model::identifier};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
pub(crate) fn linux_argument_size(text: &str) -> Result<()> {
    size::linux_argument(text)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffClaim>,
}
#[derive(Debug, Serialize)]
pub struct Envelope<'a> {
    pub team: &'a str,
    /// Current running-team configuration for the bound receiving role (omitted on system notices).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub recipient_constraints: String,
    /// Explicit feedback presentation; ordinary text is never inspected or decoded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback_view: Option<FeedbackView>,
    pub message: &'a Message,
}
impl Envelope<'_> {
    /// Render the envelope into the unified human-readable text delivered to the Agent.
    pub fn render(&self) -> Result<String> {
        format::render(self)
    }
}
#[derive(Debug, Serialize)]
pub struct FeedbackView {
    pub version: u8,
    pub fact: serde_json::Value,
}
#[derive(Debug, Serialize)]
pub struct Receipt<'a> {
    pub envelope: Envelope<'a>,
    pub transport: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_turn: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_prompt: Option<crate::opencode::api::PromptReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_verification: Option<HandoffVerification>,
}
impl Message {
    pub fn validate(&self) -> Result<()> {
        identifier(&self.id)?;
        crate::config::name(&self.from)?;
        crate::config::name(&self.to)?;
        self.validate_reply_and_content()?;
        if let Some(claim) = &self.handoff {
            claim.validate()?;
        }
        Ok(())
    }

    fn validate_reply_and_content(&self) -> Result<()> {
        if let Some(reply) = &self.reply_to {
            identifier(reply)?;
            if reply == &self.id {
                return Err("reply_to must differ from message id".into());
            }
        }
        if self.content.trim().is_empty() || self.content.len() > 16_384 {
            return Err("message content must have 1..16384 UTF-8 bytes".into());
        }
        Ok(())
    }
}
/// Submit one envelope with the unchanged business message and current recipient constraints.
/// Callers needing automatic per-binding receipt persistence should use [`send_with_receipts`].
pub fn send<'a>(
    binding: &'a Binding,
    message: &'a Message,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let recipient = route(binding, message, transport)?;
    do_send(binding, recipient, message, None, false, transport)
}
/// Submit one message through [`send`] and best-effort persist its minimal receipt fact beside
/// `binding_path`. Receipt write failures (such as read-only binding directories) never override
/// the underlying send outcome.
pub fn send_with_receipts<'a>(
    binding_path: &std::path::Path,
    binding: &'a Binding,
    message: &'a Message,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    crate::authority::runtime::resolve_env()?;
    let result = send(binding, message, transport);
    if let Err(error) = receipt::record_outcome(binding_path, binding, message, &result) {
        if error.is::<crate::authority::RattleAuthorityError>() {
            return Err(error);
        }
        eprintln!(
            "crewmoor warning: failed to persist message receipt for id={} ({}): {error}",
            message.id,
            binding_path.display()
        );
    }
    result
}
/// Send a halt notification to the dispatcher only.
/// Skips the sender session check because the worker has a rejected session after `/clear`.
pub fn send_halt_to_dispatcher<'a>(
    binding: &'a Binding,
    message: &'a Message,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let recipient = route_halt(binding, message, transport)?;
    do_send(binding, recipient, message, None, true, transport)
}
/// Add a readable notice only for the feedback producer's explicitly supplied fact.
/// System notices omit `recipient_constraints` and carry one compact structured fact line.
pub(crate) fn send_feedback<'a>(
    binding: &'a Binding,
    message: &'a Message,
    fact: &impl Serialize,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let recipient = if is_halt {
        route_halt(binding, message, transport)?
    } else {
        route(binding, message, transport)?
    };
    let view = FeedbackView {
        version: 1,
        fact: serde_json::to_value(fact)?,
    };
    do_send(binding, recipient, message, Some(view), is_halt, transport)
}
fn route<'a>(
    binding: &'a Binding,
    message: &Message,
    transport: &impl Transport,
) -> Result<&'a Member> {
    message.validate()?;
    let sender = binding.member(&message.from)?;
    let recipient = binding.member(&message.to)?;
    if sender.context.instance == recipient.context.instance {
        return Err("message must address the other bound role".into());
    }
    binding.adapter().guard_binding(binding, transport)?;
    binding.check(sender, transport)?;
    binding.check(recipient, transport)?;
    binding.guard()?;
    Ok(recipient)
}
/// Halt route: the fixed worker→dispatcher direction still holds; only the sender's own
/// session check is skipped, because that session has just been rejected.
fn route_halt<'a>(
    binding: &'a Binding,
    message: &Message,
    transport: &impl Transport,
) -> Result<&'a Member> {
    message.validate()?;
    let worker = &binding.worker.context.registration.role;
    let dispatcher = &binding.dispatcher.context.registration.role;
    if &message.from != worker || &message.to != dispatcher || worker == dispatcher {
        return Err("halt notification must go from the bound worker to its dispatcher".into());
    }
    dispatcher_only(binding, transport)
}
/// Container instance and the dispatcher's own Hook session and location; sender not checked.
fn dispatcher_only<'a>(binding: &'a Binding, transport: &impl Transport) -> Result<&'a Member> {
    let recipient = &binding.dispatcher;
    binding.adapter().guard_binding(binding, transport)?;
    binding.check(recipient, transport)?;
    binding.guard()?;
    Ok(recipient)
}
fn do_send<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    message: &'a Message,
    feedback_view: Option<FeedbackView>,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let recipient_constraints =
        resolve_recipient_constraints(binding, &message.to, feedback_view.is_some() || is_halt)?;
    let handoff_verification = verify_business_handoff(binding, message, feedback_view.is_none());
    let envelope = Envelope {
        team: &binding.team,
        recipient_constraints,
        feedback_view,
        message,
    };
    let text = envelope.render()?;
    let mut receipt = dispatch_agent_send(binding, recipient, envelope, &text, is_halt, transport)?;
    receipt.handoff_verification = handoff_verification;
    Ok(receipt)
}

fn resolve_recipient_constraints(binding: &Binding, to: &str, skip: bool) -> Result<String> {
    if skip {
        return Ok(String::new());
    }
    constraint::recipient(binding, to)
}

fn verify_business_handoff(
    binding: &Binding,
    message: &Message,
    is_business: bool,
) -> Option<HandoffVerification> {
    if !is_business {
        return None;
    }
    let claim = message.handoff.as_ref()?;
    match verify_handoff::resolve_sender_workspace_mode(binding, &message.from) {
        Ok(mode) => Some(verify_handoff_for_role(claim, mode)),
        Err(err) => Some(verify_handoff::config_error_verification(
            claim,
            &err.to_string(),
        )),
    }
}

fn dispatch_agent_send<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    envelope: Envelope<'a>,
    text: &str,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    match recipient.context.registration.agent {
        crate::config::AgentKind::OpenCode => {
            send_opencode(binding, recipient, envelope, text, is_halt, transport)
        }
        crate::config::AgentKind::Antigravity => {
            let outcome =
                antigravity::send(binding, recipient, &envelope.message.id, text, transport)?;
            Ok(Receipt {
                envelope,
                transport: outcome.transport(),
                native_turn: None,
                native_prompt: None,
                handoff_verification: None,
            })
        }
        _ => send_terminal(binding, recipient, envelope, text, is_halt, transport),
    }
}
#[derive(Debug)]
pub(crate) struct SubmissionError {
    display: String,
    pre_write_refusal: Option<String>,
    pre_submit_kind: Option<&'static str>,
}
impl SubmissionError {
    pub(crate) fn pre_write_refusal(&self) -> Option<&str> {
        self.pre_write_refusal.as_deref()
    }
    pub(crate) fn pre_submit_kind(&self) -> Option<&'static str> {
        self.pre_submit_kind
    }
}
impl std::fmt::Display for SubmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.display)
    }
}
impl std::error::Error for SubmissionError {}

/// Transparent wrapper marking errors raised after a native trigger/prompt was already submitted
/// (such as Antigravity post-submit recheck withdrawal or Hook refusal) so receipts never classify
/// them as `rejected_before_submit`.
#[derive(Debug)]
pub(crate) struct PostSubmitError(Box<dyn std::error::Error>);
impl PostSubmitError {
    pub(crate) fn wrap(error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
        Box::new(Self(error))
    }
}
impl std::fmt::Display for PostSubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for PostSubmitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

fn validate_terminal_text(text: &str) -> Result<()> {
    if text.contains('\0') {
        return Err(
            "terminal delivery cannot preserve embedded NUL byte; nothing submitted".into(),
        );
    }
    if text.contains("\x1b[201~") {
        return Err(
            "terminal delivery cannot preserve raw bracketed-paste end sequence (ESC[201~); nothing submitted"
                .into(),
        );
    }
    Ok(())
}

fn send_terminal<'a>(
    binding: &'a Binding,
    recipient: &Member,
    envelope: Envelope<'a>,
    text: &str,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    validate_terminal_text(text)?;
    let args = binding.adapter().prepare_deliver_args(recipient, text)?;
    let result = binding.adapter().deliver(binding, &args, transport);
    let native_turn = submission(binding, recipient, result, is_halt, transport)?;
    Ok(Receipt {
        envelope,
        transport: "accepted",
        native_turn,
        native_prompt: None,
        handoff_verification: None,
    })
}
fn send_opencode<'a>(
    binding: &'a Binding,
    recipient: &'a Member,
    envelope: Envelope<'a>,
    text: &str,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Receipt<'a>> {
    let submitted = transport.session_prompt(&binding.config, recipient, text);
    if submitted
        .as_ref()
        .is_err_and(|error| error.is::<NotStarted>())
    {
        return Err(NotStarted.into());
    }
    let verified = submitted
        .and_then(|receipt| {
            recheck_bound(binding, is_halt, transport)?;
            Ok(receipt)
        })
        .map_err(|error| {
            format!("{SUBMISSION_UNCONFIRMED}: {error}; do not automatically resend")
        })?;
    Ok(Receipt {
        envelope,
        transport: "accepted",
        native_turn: None,
        native_prompt: Some(verified),
        handoff_verification: None,
    })
}
pub(crate) fn recheck_bound(
    binding: &Binding,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<()> {
    binding.guard()?;
    binding.check(&binding.dispatcher, transport)?;
    if !is_halt {
        binding.check(&binding.worker, transport)?;
    }
    binding.guard()
}
fn pre_write_refusal(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let native = error.downcast_ref::<crate::failure::NativeFailure>()?;
    if matches!(
        native.code.as_str(),
        "agent_blocked" | "blocked" | "agent_prompt_blocked"
    ) {
        Some(native.message.clone())
    } else {
        None
    }
}
fn pre_submit_kind(
    adapter: crate::host::HostAdapter,
    error: &(dyn std::error::Error + 'static),
    has_pre_write_refusal: bool,
) -> Option<&'static str> {
    if has_pre_write_refusal {
        return Some("agent_blocked");
    }
    if error.is::<crate::transport::SpawnError>() {
        return Some("spawn_failed");
    }
    adapter.pre_submit_error_kind(error)
}
pub(crate) fn core_pre_submit_kind(
    error: &(dyn std::error::Error + 'static),
) -> Option<&'static str> {
    if error.is::<crate::app::PostWriteError>() {
        return None;
    }
    if let Some(native) = error.downcast_ref::<crate::failure::NativeFailure>() {
        return core_native_pre_submit_kind(&native.code);
    }
    if error.is::<std::io::Error>() || error.is::<CoreTimeoutConfigError>() {
        return Some("core_not_submitted");
    }
    None
}
/// Only core RPC codes proven to fail before writing terminal input (`blocked`, `agent_blocked`,
/// `status_mismatch`) map to pre-submit refusal; codes such as `unavailable` (which herdr-core can
/// return after writing input) stay unconfirmed/ambiguous across both plain and Antigravity sends.
fn core_native_pre_submit_kind(code: &str) -> Option<&'static str> {
    match code {
        "blocked" | "agent_blocked" => Some("agent_blocked"),
        "status_mismatch" => Some("core_rejected"),
        _ => None,
    }
}
fn submission(
    binding: &Binding,
    recipient: &Member,
    result: Result<serde_json::Value>,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Option<u64>> {
    // A prompt that was never started was not submitted; only a started one is unknown.
    let value = match result {
        Err(error) if is_not_started(error.as_ref()) => return Err(error),
        Err(error) => {
            let refusal = pre_write_refusal(error.as_ref());
            let kind = pre_submit_kind(binding.adapter(), error.as_ref(), refusal.is_some());
            return Err(unconfirmed_error(error.as_ref(), refusal, kind));
        }
        Ok(value) => value,
    };
    binding
        .adapter()
        .verify_prompt_submission(binding, recipient, &value, is_halt, transport)
        .map_err(|error| unconfirmed_error(error.as_ref(), None, None))
}
fn is_not_started(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<NotStarted>() || error.is::<CoreTimeoutConfigError>()
}
fn unconfirmed_error(
    error: &(dyn std::error::Error + 'static),
    pre_write_refusal: Option<String>,
    pre_submit_kind: Option<&'static str>,
) -> Box<dyn std::error::Error> {
    Box::new(SubmissionError {
        display: format!(
            "{SUBMISSION_UNCONFIRMED}: {error}; outcome may be unknown; do not automatically resend"
        ),
        pre_write_refusal,
        pre_submit_kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{AgentKind, CURRENT_SCHEMA_VERSION, Runtime},
        feedback,
        host::spec::{HostBindingState, HostMemberState, HostMessageConfig},
    };
    use serde_json::{Value, json};
    use std::{
        cell::Cell,
        fs,
        os::unix::{fs::MetadataExt, net::UnixListener},
    };

    struct CountPromptTransport(Cell<usize>);
    impl Transport for CountPromptTransport {
        fn call(&self, _config: &Config, args: &[String]) -> Result<Value> {
            if args.first().map(String::as_str) == Some("agent")
                && args.get(1).map(String::as_str) == Some("prompt")
            {
                self.0.set(self.0.get() + 1);
                return Err("oversized TUI message must never reach prompt transport".into());
            }
            let pane = args.get(2).map(String::as_str).unwrap_or("");
            let (session, term) = if pane == "w9:p-lead" {
                ("s-lead", "term-lead")
            } else {
                ("s-worker", "term-worker")
            };
            Ok(json!({
                "agent": {
                    "agent": "codex",
                    "pane_id": pane,
                    "terminal_id": term,
                    "workspace_id": "w9",
                    "agent_session": {"kind": "id", "value": session}
                }
            }))
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_tui_send_fails_pre_submit_without_submission_error() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let sock = base.join("host.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        let meta = fs::metadata(&sock).unwrap();
        let reg = base.join("reg");
        let disp = register_peer(&reg, &base, "lead", "s-lead");
        let work = register_peer(&reg, &base, "worker", "s-worker");
        let binding = build_tui_binding(&base, &sock, &reg, &meta, disp, work);
        let msg = Message {
            id: "m-oversize".into(),
            from: "lead".into(),
            to: "worker".into(),
            reply_to: None,
            content: "notice".into(),
            handoff: None,
        };
        let huge_fact = json!({"payload": "x".repeat(132_000)});
        let transport = CountPromptTransport(Cell::new(0));
        let err = send_feedback(&binding, &msg, &huge_fact, false, &transport).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("nothing submitted"), "{text}");
        assert!(!text.contains(SUBMISSION_UNCONFIRMED), "{text}");
        assert!(!err.is::<SubmissionError>());
        assert_eq!(transport.0.get(), 0);
    }

    fn register_peer(
        reg: &std::path::Path,
        cwd: &std::path::Path,
        role: &str,
        sess: &str,
    ) -> feedback::Context {
        feedback::register(
            reg,
            feedback::Registration {
                team: "alpha".into(),
                role: role.into(),
                task: "issue-153".into(),
                cwd: cwd.to_path_buf(),
                agent: AgentKind::Codex,
                agent_version: None,
                evidence: feedback::Evidence::Synthetic,
                native_session_id: Some(sess.into()),
            },
        )
        .unwrap()
    }

    fn build_tui_binding(
        base: &std::path::Path,
        sock: &std::path::Path,
        reg: &std::path::Path,
        meta: &fs::Metadata,
        disp: feedback::Context,
        work: feedback::Context,
    ) -> Binding {
        let disp_inst = disp.instance.clone();
        let work_inst = work.instance.clone();
        Binding {
            schema_version: Some(CURRENT_SCHEMA_VERSION),
            team: "alpha".into(),
            host_binding: HostBindingState::HerdrTui {
                socket_device: meta.dev(),
                socket_inode: meta.ino(),
            },
            config: Config {
                runtime: Runtime::Tui,
                runtime_binary: base.join("herdr"),
                socket: sock.to_path_buf(),
                feedback_registry: reg.to_path_buf(),
                team_config: None,
                worker_constraint: None,
                host_spec: Some(HostMessageConfig::HerdrTui {}),
                dispatcher: Peer {
                    instance: disp_inst,
                    handle: "w9:p-lead".into(),
                    agent_executable: None,
                    launch: None,
                },
                worker: Peer {
                    instance: work_inst,
                    handle: "w9:p-worker".into(),
                    agent_executable: None,
                    launch: None,
                },
            },
            dispatcher: Member {
                context: disp,
                handle: "w9:p-lead".into(),
                native_session: Some("s-lead".into()),
                opencode: None,
                host_member: HostMemberState::HerdrTui {
                    terminal_id: Some("term-lead".into()),
                    workspace_id: Some("w9".into()),
                    process: None,
                },
            },
            worker: Member {
                context: work,
                handle: "w9:p-worker".into(),
                native_session: Some("s-worker".into()),
                opencode: None,
                host_member: HostMemberState::HerdrTui {
                    terminal_id: Some("term-worker".into()),
                    workspace_id: Some("w9".into()),
                    process: None,
                },
            },
        }
    }
}
