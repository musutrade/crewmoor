use super::{
    journal::{self, Event},
    model,
};
use crate::{Result, config::AgentKind};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Identity {
    session_id: String,
    cwd: PathBuf,
    hook_event_name: String,
}
#[derive(Deserialize)]
struct Input {
    #[serde(flatten)]
    identity: Identity,
    turn_id: Option<String>,
    source: Option<String>,
    reason: Option<String>,
    tool_name: Option<String>,
    notification_type: Option<String>,
    error: Option<String>,
    stop_hook_active: Option<bool>,
    agent_id: Option<String>,
    // Present on Claude Stop: count lets the dispatcher know tasks exist without storing content.
    #[serde(default)]
    background_tasks: Vec<serde_json::Value>,
    #[serde(default)]
    session_crons: Vec<serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AntigravityInput {
    conversation_id: String,
    cwd: PathBuf,
    hook_event_name: String,
    fully_idle: Option<bool>,
    continuation_active: Option<bool>,
    parent_conversation_id: Option<String>,
    root_conversation_id: Option<String>,
}
pub fn events(agent: &AgentKind) -> &'static [&'static str] {
    match agent {
        AgentKind::Claude => &[
            "SessionStart",
            "UserPromptSubmit",
            "Stop",
            "SessionEnd",
            "StopFailure",
            "Notification",
            "PermissionRequest",
            "PostToolUseFailure",
        ],
        AgentKind::Codex => &[
            "SessionStart",
            "UserPromptSubmit",
            "Stop",
            "SessionEnd",
            "Interrupt",
            "PermissionRequest",
        ],
        AgentKind::OpenCode => &[],
        AgentKind::Antigravity => &["SessionStart", "Stop"],
    }
}
pub fn ingest(registry: &Path, instance: &str, agent: &AgentKind, bytes: &[u8]) -> Result<()> {
    match hook(registry, instance, agent, bytes)? {
        journal::Appended::Recorded(_) => Ok(()),
        journal::Appended::Rejected(_) => {
            Err("native session differs; feedback not associated; rejection recorded".into())
        }
        journal::Appended::Refused => Err("native Hook refused; rejection recorded".into()),
    }
}
/// One native Hook event, and exactly what its append wrote.
pub fn hook(
    registry: &Path,
    instance: &str,
    agent: &AgentKind,
    bytes: &[u8],
) -> Result<journal::Appended> {
    let context = model::load_for_agent(registry, instance, agent)?;
    hook_with_context(registry, &context, bytes)
}
pub(crate) fn hook_with_context(
    registry: &Path,
    context: &super::Context,
    bytes: &[u8],
) -> Result<journal::Appended> {
    if context.registration.agent == AgentKind::Antigravity {
        return antigravity_hook(registry, context, bytes);
    }
    let input: Input = match serde_json::from_slice(bytes) {
        Ok(input) => input,
        Err(_) => return journal::refuse(registry, &context.instance, "unknown", "invalid-input"),
    };
    let native = metadata(&input);
    record_hook(
        registry,
        context,
        input.identity,
        input.agent_id.is_some(),
        native,
    )
}
fn antigravity_hook(
    registry: &Path,
    context: &super::Context,
    bytes: &[u8],
) -> Result<journal::Appended> {
    let input: AntigravityInput = match serde_json::from_slice(bytes) {
        Ok(input) => input,
        Err(_) => return journal::refuse(registry, &context.instance, "unknown", "invalid-input"),
    };
    let mut native = json!({});
    if input.hook_event_name == "Stop" {
        if let Some(idle) = input.fully_idle {
            native["fully_idle"] = json!(idle);
        }
        if let Some(active) = input.continuation_active {
            native["continuation_active"] = json!(active);
        }
    }
    let subagent = is_antigravity_subagent(
        input.parent_conversation_id.as_deref(),
        input.root_conversation_id.as_deref(),
        &input.conversation_id,
    );
    let identity = Identity {
        session_id: input.conversation_id,
        cwd: input.cwd,
        hook_event_name: input.hook_event_name,
    };
    record_hook(registry, context, identity, subagent, Ok(native))
}
pub(crate) fn is_antigravity_subagent(
    parent: Option<&str>,
    root: Option<&str>,
    conversation: &str,
) -> bool {
    let has_parent = parent.is_some_and(|id| !id.is_empty());
    let differs_from_root = root.is_some_and(|id| !id.is_empty() && id != conversation);
    has_parent || differs_from_root
}
fn record_hook(
    registry: &Path,
    context: &super::Context,
    input: Identity,
    subagent: bool,
    native: Result<Value>,
) -> Result<journal::Appended> {
    let agent = &context.registration.agent;
    if let Err(reason) = checked_input(registry, context, agent, &input, subagent) {
        return refuse_input(registry, &context.instance, &input, reason);
    }
    let native = match native {
        Ok(native) => native,
        Err(_) => return refuse_input(registry, &context.instance, &input, "invalid-metadata"),
    };
    let enroll = input.hook_event_name == "SessionStart";
    journal::record(
        registry,
        context,
        &Event {
            received_ms: journal::now()?,
            source: "native-hook".into(),
            event: input.hook_event_name,
            native_session_id: input.session_id,
            native,
            summary: None,
        },
        enroll,
    )
}
fn checked_input(
    registry: &Path,
    context: &super::Context,
    agent: &AgentKind,
    input: &Identity,
    subagent: bool,
) -> std::result::Result<(), &'static str> {
    if !events(agent).contains(&input.hook_event_name.as_str()) {
        return Err("uncollected-event");
    }
    let enroll = input.hook_event_name == "SessionStart";
    subagent_refusal(agent, enroll, subagent)?;
    model::identifier(&input.session_id).map_err(|_| "invalid-session")?;
    initial_association(registry, context, input, enroll)
}
fn subagent_refusal(
    agent: &AgentKind,
    enroll: bool,
    subagent: bool,
) -> std::result::Result<(), &'static str> {
    if !subagent {
        return Ok(());
    }
    if enroll {
        return Err("subagent-enrollment");
    }
    if *agent == AgentKind::Antigravity {
        return Err("subagent-event");
    }
    Ok(())
}
fn initial_association(
    registry: &Path,
    context: &super::Context,
    input: &Identity,
    enroll: bool,
) -> std::result::Result<(), &'static str> {
    if journal::registered_session(registry, context)
        .map_err(|_| "association-unavailable")?
        .is_some()
    {
        return Ok(());
    }
    if !enroll {
        return Err("session-unbound");
    }
    // cwd can change during a session. It only corroborates its first main SessionStart;
    // journal::record checks the immutable session again under the append lock.
    if input.cwd.canonicalize().ok().as_ref() != Some(&context.registration.cwd) {
        return Err("initial-cwd-mismatch");
    }
    Ok(())
}
fn refuse_input(
    registry: &Path,
    instance: &str,
    input: &Identity,
    reason: &str,
) -> Result<journal::Appended> {
    let event = input.hook_event_name.as_str();
    let event = if events(&AgentKind::Claude).contains(&event)
        || events(&AgentKind::Codex).contains(&event)
    {
        event
    } else {
        "unknown"
    };
    journal::refuse(registry, instance, event, reason)
}
fn metadata(input: &Input) -> Result<Value> {
    let mut result = json!({});
    for (name, value) in [
        ("turn_id", &input.turn_id),
        ("source", &input.source),
        ("reason", &input.reason),
        ("tool_name", &input.tool_name),
        ("notification_type", &input.notification_type),
        ("agent_id", &input.agent_id),
    ] {
        if let Some(value) = value {
            model::identifier(value)?;
            result[name] = json!(value);
        }
    }
    if let Some(value) = input.stop_hook_active {
        result["stop_hook_active"] = json!(value);
    }
    if input.identity.hook_event_name == "Stop" {
        let bt = input.background_tasks.len();
        let sc = input.session_crons.len();
        if bt > 0 {
            result["background_tasks_count"] = json!(bt);
        }
        if sc > 0 {
            result["session_crons_count"] = json!(sc);
        }
    }
    error_metadata(input, &mut result);
    Ok(result)
}
fn error_metadata(input: &Input, result: &mut Value) {
    match input.identity.hook_event_name.as_str() {
        "PostToolUseFailure" => result["error_present"] = json!(input.error.is_some()),
        "StopFailure" => result["error"] = json!(stop_failure_kind(input.error.as_deref())),
        _ => {}
    }
}
fn stop_failure_kind(value: Option<&str>) -> &str {
    const KINDS: &[&str] = &[
        "rate_limit",
        "overloaded",
        "authentication_failed",
        "oauth_org_not_allowed",
        "account_on_hold",
        "billing_error",
        "invalid_request",
        "model_not_found",
        "server_error",
        "max_output_tokens",
        "cloud_credential_error",
        "unknown",
    ];
    value
        .filter(|value| KINDS.contains(value))
        .unwrap_or("unknown")
}
pub fn report(
    registry: &Path,
    instance: &str,
    session: &str,
    source: &str,
    kind: &str,
    summary: &str,
) -> Result<()> {
    let context = model::load(registry, instance)?;
    recorded_report(registry, context, session, source, kind, summary).map(|_| ())
}
pub(super) fn recorded_report(
    registry: &Path,
    context: super::Context,
    session: &str,
    source: &str,
    kind: &str,
    summary: &str,
) -> Result<(super::Context, Event)> {
    if !["agent", "skill"].contains(&source)
        || !["ready", "progress", "complete", "blocked"].contains(&kind)
    {
        return Err("business report needs explicit agent/skill source and report type".into());
    }
    if summary.trim().is_empty() || summary.len() > 2048 {
        return Err("business summary must have 1..2048 bytes".into());
    }
    let event = Event {
        received_ms: journal::now()?,
        source: format!("{source}-report"),
        event: kind.into(),
        native_session_id: session.into(),
        native: json!({}),
        summary: Some(summary.into()),
    };
    journal::append(registry, &context, &event, false)?;
    Ok((context, event))
}
