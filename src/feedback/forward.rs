//! Forward slim native system notices (SessionEnd, session-rejected halt, OpenCode
//! permission/form events) to the fixed dispatcher without repeating constraints or JSON payloads.
use super::journal::Event;
use crate::{
    Result,
    message::{self, Binding, Message, Transport},
};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
struct HookFact<'a> {
    feedback_instance: &'a str,
    agent: &'a crate::config::AgentKind,
    record: &'a Event,
    #[serde(skip_serializing_if = "crate::config::is_false")]
    system_halt_notification: bool,
}

/// Forward a native system notice (SessionEnd, session-rejected halt, or OpenCode intervention)
/// to the dispatcher. `is_halt` skips the sender session check and marks the halt flag.
pub(super) fn forward_hook_event(
    binding: &Binding,
    record: &Event,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<Value> {
    let context = &binding.worker.context;
    let fact = HookFact {
        feedback_instance: &context.instance,
        agent: &context.registration.agent,
        record,
        system_halt_notification: is_halt,
    };
    let content = if is_halt {
        format!("halt: {}", record.event)
    } else {
        record.event.clone()
    };
    let message = Message {
        id: uuid::Uuid::new_v4().simple().to_string(),
        from: context.registration.role.clone(),
        to: binding.dispatcher.context.registration.role.clone(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content,
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let delivery = message::send_feedback(binding, &message, &fact, is_halt, transport)?;
    Ok(json!({"forwarded":true,"halt":is_halt,"delivery":delivery}))
}
