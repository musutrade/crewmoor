//! User-level native hooks and explicitly authored business reports.
mod cli;
pub(crate) mod event;
mod forward;
pub mod install;
pub(crate) mod journal;
pub(crate) mod model;
mod repair;
pub(crate) mod summary;
pub(crate) use cli::antigravity_forward_budget;
pub use cli::cli;
pub use event::{ingest, report};
pub use journal::{
    Appended, Event, HOOK_REJECTED, REJECTED, record_with_writer, registered_session,
    require_unchanged, show,
};
pub use model::{
    BindingRef, Context, Evidence, Registration, load_binding_ref, register, write_binding_ref,
};
pub use repair::repair;
pub use summary::{FeedbackSummary, NativeEventBrief, show_summary};
pub const INSTANCE_ENV: &str = "CREWMOOR_FEEDBACK_INSTANCE";

use crate::{Result, message::Transport};
use std::path::Path;

/// Journal source of a note that forwarding a recorded Hook event was not confirmed.
pub const UNCONFIRMED: &str = "native-hook-unconfirmed";

/// A resumed Antigravity conversation may invoke the model without a new SessionStart.
pub(crate) fn note_antigravity_invocation(
    registry: &Path,
    context: &Context,
    conversation: &str,
    transport: &impl Transport,
) -> Result<()> {
    if !session_differs(registry, context, conversation)? {
        return Ok(());
    }
    model::identifier(conversation)?;
    let (written, already_marked) = record_antigravity_mismatch(registry, context, conversation)?;
    if let Some(error) = forward_written_checked(
        registry,
        &context.instance,
        &written,
        already_marked,
        transport,
    )? {
        eprintln!("CrewMoor forward unconfirmed; not resent: {error}");
    }
    Ok(())
}

pub(crate) fn session_differs_readonly(
    registry: &Path,
    context: &Context,
    conversation: &str,
) -> bool {
    session_differs(registry, context, conversation).unwrap_or(false)
}

fn session_differs(registry: &Path, context: &Context, conversation: &str) -> Result<bool> {
    let bound = journal::registered_session(registry, context)?;
    Ok(bound
        .as_deref()
        .is_some_and(|session| session != conversation))
}

fn record_antigravity_mismatch(
    registry: &Path,
    context: &Context,
    conversation: &str,
) -> Result<(Appended, bool)> {
    // Capture prior halt-marker presence before setting it so repeat mismatches
    // still log locally but never trigger a halt-forward storm.
    let already_marked = journal::has_rejected_marker(registry, context);
    // Persist the halt marker before acquiring the journal lock so lock contention cannot
    // leave a confirmed root session switch able to dispatch on the old binding.
    let marked = journal::mark_rejected(registry, context);
    let event = Event {
        received_ms: journal::now()?,
        source: "native-hook".into(),
        event: "PreInvocation".into(),
        native_session_id: conversation.into(),
        native: serde_json::json!({}),
        summary: None,
    };
    match journal::record(registry, context, &event, false) {
        Ok(written) => Ok((written, already_marked)),
        Err(error) => {
            marked?;
            Err(error)
        }
    }
}

pub(crate) fn forward_native_record(
    registry: &Path,
    instance: &str,
    record: &Event,
    transport: &impl Transport,
) -> Result<()> {
    if let Err(error) = try_forward(registry, instance, record, false, transport) {
        note_unconfirmed(registry, instance, record, false, &error.to_string())?;
    }
    Ok(())
}

pub(crate) fn note_forward_dropped(
    registry: &Path,
    instance: &str,
    record: &Event,
    reason: &str,
) -> Result<()> {
    note_unconfirmed(registry, instance, record, false, reason)
}

/// What one Hook callback recorded or forwarded. Its native response remains neutral.
pub struct HookOutcome {
    /// The Hook event itself was recorded (neither refused nor rejected).
    pub recorded: bool,
    /// A forward was attempted and failed or timed out; it is never resent.
    pub forward_error: Option<String>,
}

/// Record one Hook event, then forward exactly what that append wrote when this is a bound
/// worker: `SessionEnd` or this call's own session rejection as a halt. `Stop` stays local-only.
pub fn process_hook_event(
    agent: &str,
    registry: &Path,
    instance: &str,
    bytes: &[u8],
    transport: &impl Transport,
) -> HookOutcome {
    match associated_context(agent, registry, instance) {
        Ok(context) => process_hook_context(&context, registry, bytes, transport),
        Err(error) => {
            eprintln!(
                "CrewMoor Hook ingest failed; feedback not recorded; task is not replayed: {error}"
            );
            HookOutcome {
                recorded: false,
                forward_error: None,
            }
        }
    }
}
pub(crate) fn process_hook_context(
    context: &Context,
    registry: &Path,
    bytes: &[u8],
    transport: &impl Transport,
) -> HookOutcome {
    let already_marked = journal::has_rejected_marker(registry, context);
    let written = match event::hook_with_context(registry, context, bytes) {
        Ok(written) => Some(written),
        Err(error) => {
            eprintln!(
                "CrewMoor Hook ingest failed; feedback not recorded; task is not replayed: {error}"
            );
            None
        }
    };
    let recorded = matches!(written, Some(Appended::Recorded(_)));
    let forward_error = written.as_ref().and_then(|written| {
        forward_written_with_dedup(
            registry,
            &context.instance,
            written,
            already_marked,
            transport,
        )
    });
    HookOutcome {
        recorded,
        forward_error,
    }
}

/// The registered context when this callback's Agent matches.
pub(crate) fn associated_context(agent: &str, registry: &Path, instance: &str) -> Result<Context> {
    let agent_kind: crate::config::AgentKind = serde_json::from_value(agent.into())?;
    model::load_for_agent(registry, instance, &agent_kind)
}
fn forward_written_with_dedup(
    registry: &Path,
    instance: &str,
    written: &Appended,
    already_marked: bool,
    transport: &impl Transport,
) -> Option<String> {
    match forward_written_checked(registry, instance, written, already_marked, transport) {
        Ok(err) => err,
        Err(err) => Some(err.to_string()),
    }
}
fn forward_written_checked(
    registry: &Path,
    instance: &str,
    written: &Appended,
    already_marked: bool,
    transport: &impl Transport,
) -> Result<Option<String>> {
    let Some((record, is_halt)) = classify_forward_target(written, already_marked)? else {
        return Ok(None);
    };
    if is_halt {
        emit_session_rejected_escalation(registry, instance, record);
    }
    let Some(err) = try_forward(registry, instance, record, is_halt, transport).err() else {
        return Ok(None);
    };
    let mut error = err.to_string();
    if note_unconfirmed(registry, instance, record, is_halt, &error).is_err() {
        error.push_str("; unconfirmed note not written");
    }
    Ok(Some(error))
}

fn emit_session_rejected_escalation(registry: &Path, instance: &str, record: &Event) {
    let Ok(context) = model::load(registry, instance) else {
        return;
    };
    let role = context.registration.role;
    let team = context.registration.team;
    let input = crate::escalation::RaiseInput {
        team,
        kind: crate::escalation::EscalationKind::SessionRejected,
        dedup_key: format!(
            "session_rejected:{role}:{instance}:{}",
            record.native_session_id
        ),
        role: role.clone(),
        instance: Some(instance.to_owned()),
        message_id: None,
        summary: format!(
            "session-rejected halt on role {role} (new session {})",
            record.native_session_id
        ),
        detail: serde_json::json!({
            "event": record.event,
            "source": record.source,
            "native_session_id": record.native_session_id,
            "native": record.native,
        }),
    };
    crate::escalation::emit_for_worker_instance(registry, instance, input);
}
fn classify_forward_target(
    written: &Appended,
    already_marked: bool,
) -> Result<Option<(&Event, bool)>> {
    use crate::decisions::message_protocol::FeedbackForwardAction;
    let (event, matched_bound) = match written {
        Appended::Recorded(event) => (event, true),
        Appended::Rejected(event) => (event, false),
        Appended::Refused => return Ok(None),
    };
    let is_end = should_forward_recorded(event);
    let action = crate::authority::runtime::decide_feedback_session_event(
        true,
        matched_bound,
        false,
        already_marked,
        is_end,
    )?;
    Ok(match action {
        FeedbackForwardAction::RecordAndForwardNormal => Some((event, false)),
        FeedbackForwardAction::RejectAndForwardHaltOnce => Some((event, true)),
        _ => None,
    })
}
fn should_forward_recorded(event: &Event) -> bool {
    event.event == "SessionEnd"
}
/// Only an explicit `fully_idle: false` proves work continues after a native Stop.
/// `continuation_active` records that this turn was triggered by an earlier Stop Hook.
pub(super) fn is_non_idle_stop(event: &Event) -> bool {
    event
        .native
        .get("fully_idle")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
}
fn try_forward(
    registry: &Path,
    instance: &str,
    record: &Event,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<()> {
    let Some(binding) = bound_worker(registry, instance)? else {
        return Ok(());
    };
    forward::forward_hook_event(&binding, record, is_halt, transport).map(|_| ())
}
/// The binding written by `team bind`, only when this instance is its worker side.
fn bound_worker(registry: &Path, instance: &str) -> Result<Option<crate::message::Binding>> {
    let Some(binding_ref) = model::load_binding_ref(registry, instance)? else {
        return Ok(None);
    };
    let binding = read_binding(&binding_ref.binding)?;
    Ok((binding.worker.context.instance == instance).then_some(binding))
}
fn read_binding(path: &Path) -> Result<crate::message::Binding> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}
/// Free-form errors never reach disk; only whether the prompt was submitted is recorded.
fn note_unconfirmed(
    registry: &Path,
    instance: &str,
    record: &Event,
    is_halt: bool,
    error: &str,
) -> Result<()> {
    let kind = if error.starts_with(crate::message::SUBMISSION_UNCONFIRMED) {
        "submission-unconfirmed"
    } else {
        "not-submitted"
    };
    journal::note(
        registry,
        instance,
        &Event {
            received_ms: journal::now()?,
            source: UNCONFIRMED.into(),
            event: record.event.clone(),
            native_session_id: record.native_session_id.clone(),
            native: serde_json::json!({"forwarded_source":record.source,
                "forwarded_received_ms":record.received_ms,"halt":is_halt,"error":kind}),
            summary: None,
        },
    )
}
