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
    fn is_subagent(&self) -> Result<bool> {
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
    let is_subagent = input.is_subagent()?;
    let Some(tokens) = input.last_user_input.as_deref().and_then(ticket_batch) else {
        observe_ordinary(registry, context, &input, is_subagent, transport);
        return reply(output, &json!({}));
    };
    // A pure ticket batch never reaches the model as text.
    handle_ticket_batch(
        registry,
        context,
        &input,
        is_subagent,
        &tokens,
        output,
        transport,
    )
}

fn handle_ticket_batch(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    tokens: &[String],
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    let tickets = open_batch(registry, tokens);
    let (matching, mismatched) = partition_tickets(tickets, context, input);
    let live_count = (matching.len() + mismatched.len()) as u64;
    let session_changed = feedback::require_unchanged(registry, context).is_err();
    let session_differs =
        feedback::session_differs_readonly(registry, context, &input.conversation_id);
    let plan = crate::authority::runtime::decide_pre_invocation_ticket_batch(
        is_subagent,
        live_count,
        matching.len() as u64,
        mismatched.len() as u64,
        session_changed,
        session_differs,
    )?;
    let ctx = HookRun {
        registry,
        context,
        input,
        is_subagent,
        tokens,
    };
    execute_ticket_plan(plan, &ctx, matching, mismatched, output, transport)
}

struct HookRun<'a> {
    registry: &'a Path,
    context: &'a feedback::Context,
    input: &'a PreInvocation,
    is_subagent: bool,
    tokens: &'a [String],
}

fn execute_ticket_plan(
    plan: crate::decisions::message_protocol::TicketBatchPlan,
    ctx: &HookRun<'_>,
    mut matching: Vec<(Ticket, Pending)>,
    mismatched: Vec<(Ticket, Pending)>,
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    use crate::decisions::message_protocol::TicketBatchPlan;
    match plan {
        TicketBatchPlan::HandleUnavailable => handle_unavailable(
            ctx.registry,
            ctx.context,
            ctx.input,
            ctx.is_subagent,
            ctx.tokens,
            output,
            transport,
        ),
        TicketBatchPlan::RefuseAllAndTerminateFirst => {
            matching.extend(mismatched);
            refuse_all_and_terminate_first(ctx, &matching, output, transport)
        }
        TicketBatchPlan::IsolateRefuseMismatchedAndClaimValid => {
            settle_all(&mismatched, REFUSED);
            claim_and_inject(
                ctx.registry,
                ctx.context,
                ctx.input,
                ctx.is_subagent,
                ctx.tokens,
                matching,
                output,
            )
        }
        TicketBatchPlan::ClaimAllAndInject => {
            observe_root_session(
                ctx.registry,
                ctx.context,
                ctx.input,
                ctx.is_subagent,
                transport,
            );
            claim_and_inject(
                ctx.registry,
                ctx.context,
                ctx.input,
                ctx.is_subagent,
                ctx.tokens,
                matching,
                output,
            )
        }
    }
}

fn refuse_all_and_terminate_first(
    ctx: &HookRun<'_>,
    tickets: &[(Ticket, Pending)],
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    // 1. Refuse every live ticket (.refused + wake) BEFORE any blocking observation/forward.
    settle_all(tickets, REFUSED);
    // 2. Emit and flush the termination response BEFORE any blocking halt forward.
    let reply_result = reject(
        output,
        "CrewMoor task refused because the Antigravity conversation changed.",
    );
    // 3. Record root session mismatch / halt only after wait-waking and terminating.
    observe_root_session(
        ctx.registry,
        ctx.context,
        ctx.input,
        ctx.is_subagent,
        transport,
    );
    if crate::authority::runtime::should_remember_terminated_batch(
        ctx.is_subagent,
        crate::decisions::message_protocol::TerminateReason::Refused,
    )? {
        remember_terminated(
            ctx.registry,
            ctx.context,
            ctx.input,
            ctx.is_subagent,
            ctx.tokens,
        );
    }
    reply_result
}

type TicketList = Vec<(Ticket, Pending)>;

fn partition_tickets(
    tickets: TicketList,
    context: &feedback::Context,
    input: &PreInvocation,
) -> (TicketList, TicketList) {
    tickets
        .into_iter()
        .partition(|(_, pending)| pending.matches(&context.instance, &input.conversation_id))
}

fn claim_and_inject(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    tokens: &[String],
    tickets: Vec<(Ticket, Pending)>,
    output: &mut impl Write,
) -> Result<()> {
    let claimed: Vec<_> = tickets
        .into_iter()
        .filter(|(ticket, _)| ticket.finish(CLAIMED))
        .collect();
    if claimed.is_empty() {
        remember_unavailable_if_allowed(registry, context, input, is_subagent, tokens)?;
        return reject(
            output,
            "CrewMoor task unavailable. The delivery can no longer be claimed.",
        );
    }
    let accepted = admit_claimed_dedup(registry, context, &input.conversation_id, claimed);
    if accepted.is_empty() {
        return reject(
            output,
            "CrewMoor task deduplicated: message was already accepted.",
        );
    }
    inject(registry, context, &input.conversation_id, output, &accepted)
}

fn admit_claimed_dedup(
    registry: &Path,
    context: &feedback::Context,
    conversation: &str,
    claimed: Vec<(Ticket, Pending)>,
) -> Vec<(Ticket, Pending)> {
    let mut accepted = Vec::new();
    for (ticket, pending) in claimed {
        if try_commit_ticket_intake(registry, context, conversation, &ticket, &pending) {
            accepted.push((ticket, pending));
        } else {
            let _ = ticket.confirm(REFUSED);
            ticket.wake();
        }
    }
    accepted
}

fn try_commit_ticket_intake(
    registry: &Path,
    context: &feedback::Context,
    conversation: &str,
    ticket: &Ticket,
    pending: &Pending,
) -> bool {
    let bid = pending.binding_id.clone().unwrap_or_else(|| {
        format!(
            "{}:{}",
            pending.sender_instance.as_deref().unwrap_or("unknown"),
            pending.recipient_instance
        )
    });
    let entry = crate::message::dedup::IntakeLedgerEntry {
        recorded_ms: now_ms().unwrap_or(0),
        binding_id: bid,
        message_id: pending.message_id.clone(),
        channel: "antigravity_hook".into(),
        session_id: conversation.to_owned(),
        payload_sha256: pending
            .payload_sha256
            .clone()
            .unwrap_or_else(|| "legacy".into()),
        native_id: Some(ticket.token.clone()),
    };
    match crate::message::dedup::commit_accepted(registry, &context.instance, entry) {
        Ok(crate::message::dedup::CommitOutcome::Accepted) => true,
        Ok(crate::message::dedup::CommitOutcome::AlreadyAccepted(_)) => false,
        Err(err) => {
            eprintln!(
                "CrewMoor intake ledger error for ticket {}: {err}",
                ticket.token
            );
            false
        }
    }
}

fn handle_unavailable(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    tokens: &[String],
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    if allow_stale_batch(registry, context, input, is_subagent, tokens)? {
        return pass_stale_batch(registry, context, input, is_subagent, output, transport);
    }
    let reply_result = reject(
        output,
        "CrewMoor task unavailable. The delivery can no longer be claimed.",
    );
    observe_root_session(registry, context, input, is_subagent, transport);
    remember_unavailable_if_allowed(registry, context, input, is_subagent, tokens)?;
    reply_result
}

fn remember_unavailable_if_allowed(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    tokens: &[String],
) -> Result<()> {
    let refused = any_token_refused(registry, tokens);
    let session_changed = feedback::require_unchanged(registry, context).is_err();
    let reason = if refused || session_changed {
        crate::decisions::message_protocol::TerminateReason::Refused
    } else {
        crate::decisions::message_protocol::TerminateReason::Unavailable
    };
    if crate::authority::runtime::should_remember_terminated_batch(is_subagent, reason)? {
        remember_terminated(registry, context, input, is_subagent, tokens);
    }
    Ok(())
}

fn pass_stale_batch(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    output: &mut impl Write,
    transport: &impl Transport,
) -> Result<()> {
    if feedback::require_unchanged(registry, context).is_ok() {
        observe_root_session(registry, context, input, is_subagent, transport);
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
    is_subagent: bool,
    tokens: &[String],
) -> Result<bool> {
    let same_term =
        same_terminated_batch(registry, &context.instance, &input.conversation_id, tokens);
    let any_refused = any_token_refused(registry, tokens);
    let session_changed = feedback::require_unchanged(registry, context).is_err();
    Ok(crate::authority::runtime::allow_stale_ticket_batch(
        is_subagent,
        input.invocation_num,
        same_term,
        any_refused,
        session_changed,
    )?)
}

fn any_token_refused(registry: &Path, tokens: &[String]) -> bool {
    let directory = registry.join(TICKET_DIRECTORY);
    tokens
        .iter()
        .any(|token| directory.join(format!("{token}.{REFUSED}")).exists())
}

fn remember_terminated(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    tokens: &[String],
) {
    if !is_subagent {
        note_terminated_batch(registry, &context.instance, &input.conversation_id, tokens);
    }
}

fn observe_ordinary(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    transport: &impl Transport,
) {
    if is_subagent {
        return;
    }
    clear_terminated_batch(registry, &context.instance);
    observe_root_session(registry, context, input, is_subagent, transport);
    turn_starts(registry, context, &input.conversation_id);
}

fn observe_root_session(
    registry: &Path,
    context: &feedback::Context,
    input: &PreInvocation,
    is_subagent: bool,
    transport: &impl Transport,
) {
    if is_subagent {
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
