use super::{
    INPUT_LIMIT, clear_terminated_batch, note_terminated_batch, now_ms, same_terminated_batch,
    ticket::{
        CLAIMED, FAILED, INJECTED, PENDING, PROMPT_PREFIX, Pending, REFUSED, TICKET_DIRECTORY,
        TOKEN_LENGTH, Ticket, private,
    },
    turn_starts,
};
use crate::{
    Result,
    config::AgentKind,
    feedback,
    message::{Bounded, Transport},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreInvocation {
    hook_event_name: String,
    conversation_id: String,
    last_user_input: Option<String>,
    parent_conversation_id: Option<String>,
    root_conversation_id: Option<String>,
    invocation_num: Option<u64>,
}
impl PreInvocation {
    fn is_subagent(&self) -> bool {
        feedback::event::is_antigravity_subagent(
            self.parent_conversation_id.as_deref(),
            self.root_conversation_id.as_deref(),
            &self.conversation_id,
        )
    }
}

pub(crate) fn hook(registry: &Path) -> Result<()> {
    let mut output = io::stdout().lock();
    let Some(instance) = std::env::var_os(feedback::INSTANCE_ENV) else {
        return reply(&mut output, &json!({}));
    };
    let instance = instance.to_string_lossy();
    let Ok(context) = feedback::model::load_for_agent(registry, &instance, &AgentKind::Antigravity)
    else {
        return reply(&mut output, &json!({}));
    };
    let Ok(bytes) = crate::fs_util::read_bounded(io::stdin(), INPUT_LIMIT, "Antigravity hook")
    else {
        return reply(&mut output, &json!({}));
    };
    let Some(input) = invocation(&bytes) else {
        return reply(&mut output, &json!({}));
    };
    let transport = Bounded::new(feedback::antigravity_forward_budget());
    handle_hook(registry, &context, input, &mut output, &transport)
}

fn handle_hook(
    registry: &Path,
    context: &feedback::Context,
    input: PreInvocation,
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    let Some(tokens) = input.last_user_input.as_deref().and_then(ticket_batch) else {
        observe_ordinary(registry, context, &input, transport);
        return reply(output, &json!({}));
    };
    // A pure ticket batch never reaches the model as text.
    handle_ticket_batch(registry, context, &input, &tokens, output, transport)
}

fn handle_ticket_batch(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tokens: &[String],
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    let tickets = open_batch(registry, tokens);
    if tickets.is_empty() {
        return handle_unavailable(registry, context, input, tokens, output, transport);
    }
    observe_root_session(registry, context, input, transport);
    if batch_refused(registry, context, input, &tickets) {
        return refuse_batch(registry, context, input, tokens, &tickets, output);
    }
    claim_and_inject(registry, context, input, tokens, tickets, output)
}

fn batch_refused(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tickets: &[(Ticket, Pending)],
) -> bool {
    tickets
        .iter()
        .any(|(_, pending)| !pending.matches(&context.instance, &input.conversation_id))
        || feedback::require_unchanged(registry, context).is_err()
}

fn refuse_batch(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tokens: &[String],
    tickets: &[(Ticket, Pending)],
    output: &mut impl Write,
) -> Result<()> {
    settle_all(tickets, REFUSED);
    remember_terminated(registry, context, input, tokens);
    reject(
        output,
        "CrewMoor task refused because the Antigravity conversation changed.",
    )
}

fn claim_and_inject(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tokens: &[String],
    tickets: Vec<(Ticket, Pending)>,
    output: &mut impl Write,
) -> Result<()> {
    let claimed: Vec<_> = tickets
        .into_iter()
        .filter(|(ticket, _)| ticket.finish(CLAIMED))
        .collect();
    if claimed.is_empty() {
        remember_terminated(registry, context, input, tokens);
        return reject(
            output,
            "CrewMoor task unavailable. The delivery can no longer be claimed.",
        );
    }
    inject(registry, context, &input.conversation_id, output, &claimed)
}

fn handle_unavailable(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tokens: &[String],
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    if allow_stale_batch(registry, context, input, tokens) {
        return pass_stale_batch(registry, context, input, output, transport);
    }
    observe_root_session(registry, context, input, transport);
    remember_terminated(registry, context, input, tokens);
    reject(
        output,
        "CrewMoor task unavailable. The delivery can no longer be claimed.",
    )
}

fn pass_stale_batch(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    if feedback::require_unchanged(registry, context).is_ok() {
        observe_root_session(registry, context, input, transport);
    }
    if feedback::require_unchanged(registry, context).is_ok() {
        turn_starts(registry, context, &input.conversation_id);
    }
    reply(output, &json!({}))
}

fn allow_stale_batch(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tokens: &[String],
) -> bool {
    if input.is_subagent() {
        return false;
    }
    input.invocation_num.is_some_and(|n| n > 0)
        || same_terminated_batch(registry, &context.instance, &input.conversation_id, tokens)
}

fn remember_terminated(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    tokens: &[String],
) {
    if !input.is_subagent() {
        note_terminated_batch(registry, &context.instance, &input.conversation_id, tokens);
    }
}

fn observe_ordinary(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    transport: &impl Transport,
) {
    if input.is_subagent() {
        return;
    }
    clear_terminated_batch(registry, &context.instance);
    observe_root_session(registry, context, input, transport);
    turn_starts(registry, context, &input.conversation_id);
}

fn observe_root_session(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    transport: &impl Transport,
) {
    if input.is_subagent() {
        return;
    }
    if let Err(error) =
        feedback::note_antigravity_invocation(registry, context, &input.conversation_id, transport)
    {
        eprintln!("CrewMoor could not record the Antigravity session observation: {error}");
    }
}

fn open_batch(registry: &Path, tokens: &[String]) -> Vec<(Ticket, Pending)> {
    let directory = registry.join(TICKET_DIRECTORY);
    if private(&directory).is_err() {
        return Vec::new();
    }
    let now = now_ms().unwrap_or(u64::MAX);
    tokens
        .iter()
        .filter_map(|token| {
            let ticket = Ticket {
                directory: directory.clone(),
                token: token.clone(),
            };
            let pending = ticket.read().ok()?;
            live(ticket, pending, now)
        })
        .collect()
}

fn live(ticket: Ticket, pending: Pending, now: u64) -> Option<(Ticket, Pending)> {
    if pending.expires_ms <= now {
        // Expired: it can never be released, so remove it on the way.
        let _ = fs::remove_file(ticket.path(PENDING));
        return None;
    }
    Some((ticket, pending))
}

fn settle_all(tickets: &[(Ticket, Pending)], kind: &str) {
    for (ticket, _) in tickets {
        if ticket.finish(kind) {
            ticket.wake();
        }
    }
}

/// `Some` only when every non-empty line is exactly one CrewMoor ticket.
pub(super) fn ticket_batch(prompt: &str) -> Option<Vec<String>> {
    let tokens: Option<Vec<String>> = prompt
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ticket_token)
        .collect();
    tokens.filter(|tokens| !tokens.is_empty())
}

fn ticket_token(line: &str) -> Option<String> {
    let token = line.strip_prefix(PROMPT_PREFIX)?;
    let valid = token.len() == TOKEN_LENGTH
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| token.to_owned())
}

fn invocation(bytes: &[u8]) -> Option<PreInvocation> {
    let input: PreInvocation = serde_json::from_slice(bytes).ok()?;
    (input.hook_event_name == "PreInvocation").then_some(input)
}

fn inject(
    registry: &Path,
    context: &feedback::Context,
    conversation: &str,
    output: &mut impl Write,
    claimed: &[(Ticket, Pending)],
) -> Result<()> {
    let steps: Vec<Value> = claimed
        .iter()
        .map(|(_, pending)| json!({"userMessage":pending.envelope}))
        .collect();
    if let Err(error) = reply(output, &json!({"injectSteps":steps})) {
        finalize_claimed(claimed, FAILED);
        return Err(error);
    }
    // Only a written and flushed response confirms injection and starts a turn.
    finalize_claimed(claimed, INJECTED);
    clear_terminated_batch(registry, &context.instance);
    turn_starts(registry, context, conversation);
    Ok(())
}

fn finalize_claimed(claimed: &[(Ticket, Pending)], kind: &str) {
    for (ticket, _) in claimed {
        let _ = ticket.confirm(kind);
        ticket.wake();
    }
}

fn reject(output: &mut impl Write, reason: &str) -> Result<()> {
    reply(
        output,
        &json!({"terminationBehavior":"terminate","injectSteps":[{"errorMessage":{"userMessage":reason}}]}),
    )
}

fn reply(output: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}
