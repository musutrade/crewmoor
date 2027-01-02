//! The terminal receives a ticket. Only the native PreInvocation Hook can claim its body.
//!
//! A ticket is a one-shot `<token>.pending` file under `<feedback_registry>/agy-tickets/`.
//! The Hook claims it at most once with an atomic `rename` to `<token>.claimed`; the sender
//! revokes it with an atomic `remove_file`. Exactly one of the two can win.
mod hook;
mod reconcile;
mod ticket;
mod wake;

use super::{Binding, Member, NotStarted, Transport};
use crate::{Result, feedback, native::strings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, path::Path, time::Duration};
use ticket::{Pending, Ticket, sweep, ticket_directory};
use wake::Wake;

pub(crate) use hook::hook;
pub use reconcile::{ReconcileReport, format_reconcile_compact, reconcile};
pub(crate) use ticket::has_pending_tickets;
pub use ticket::{TICKET_DIRECTORY, revoke_instance};

const INPUT_LIMIT: u64 = 1_048_576;
/// Written by the native PreInvocation Hook when a model turn starts.
const INVOCATION_FILE: &str = "agy-invocation.json";
/// Written by the native PreInvocation Hook when an unavailable ticket batch terminates a turn.
const TERMINATED_FILE: &str = "agy-terminated.json";

/// Honest result of one Antigravity submission.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The matching Hook claimed the ticket and wrote its injection response.
    Injected,
    /// The receiver was working; the ticket stays claimable until it expires.
    Queued,
}
impl Outcome {
    pub(super) fn transport(&self) -> &'static str {
        match self {
            Self::Injected => "hook-injected",
            Self::Queued => "ticket-queued",
        }
    }
}

/// Latest turn start reported by this instance's own PreInvocation Hook.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    conversation_id: String,
    received_ms: u64,
}

/// Last unavailable ticket batch terminated by this instance's PreInvocation Hook.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminatedBatch {
    conversation_id: String,
    tokens: Vec<String>,
}

pub(super) fn send(
    binding: &Binding,
    recipient: &Member,
    message_id: &str,
    envelope: &str,
    transport: &impl Transport,
) -> Result<Outcome> {
    send_with_hash(binding, recipient, message_id, envelope, None, transport)
}

pub(super) fn send_with_hash(
    binding: &Binding,
    recipient: &Member,
    message_id: &str,
    envelope: &str,
    payload_sha256: Option<String>,
    transport: &impl Transport,
) -> Result<Outcome> {
    if transport.remaining().is_zero() {
        return Err(NotStarted.into());
    }
    let session = recipient
        .native_session
        .as_deref()
        .ok_or("missing bound Antigravity conversation")?;
    let directory = ticket_directory(&binding.config.feedback_registry)?;
    sweep(&directory);
    // Keep the literal ticket free of agy's y/n tool-confirmation keys.
    let ticket = Ticket {
        directory,
        token: uuid::Uuid::new_v4().simple().to_string(),
    };
    let wake = Wake::bind(&ticket)?;
    let created_ms = now_ms()?;
    let sender = sender_member(binding, recipient);
    ticket.publish(&Pending {
        sender_instance: Some(sender.context.instance.clone()),
        binding_id: Some(super::dedup::binding_id(binding)),
        payload_sha256,
        recipient_instance: recipient.context.instance.clone(),
        expected_conversation_id: session.into(),
        message_id: message_id.into(),
        envelope: envelope.into(),
        created_ms,
        expires_ms: expiry(created_ms, transport.ticket_ttl()),
    })?;
    submit(binding, recipient, &ticket, &wake, transport)
}

fn sender_member<'a>(binding: &'a Binding, recipient: &Member) -> &'a Member {
    if recipient.context.instance == binding.worker.context.instance {
        &binding.dispatcher
    } else {
        &binding.worker
    }
}

fn expiry(created_ms: u64, lifetime: Duration) -> u64 {
    let lifetime = u64::try_from(lifetime.as_millis()).unwrap_or(u64::MAX);
    created_ms.saturating_add(lifetime)
}

/// Trigger failure phase used to decide whether `.pending` may be revoked safely.
pub(crate) enum TriggerFailure {
    /// Failed before any trigger bytes were written, or the container explicitly refused submission.
    PreWrite(Box<dyn std::error::Error>),
    /// Trigger submission may already be in flight (post-write read timeout, EOF, malformed reply,
    /// missing receipt turn, or post-prompt verification/timeout error).
    Ambiguous(Box<dyn std::error::Error>),
}

fn submit(
    binding: &Binding,
    recipient: &Member,
    ticket: &Ticket,
    wake: &Wake,
    transport: &impl Transport,
) -> Result<Outcome> {
    match trigger(binding, recipient, &ticket.prompt(), transport) {
        Ok(()) => finish_submitted(binding, recipient, ticket, wake, transport)
            .map_err(super::PostSubmitError::wrap),
        Err(TriggerFailure::PreWrite(error)) => ticket.withdraw(error),
        Err(TriggerFailure::Ambiguous(error)) => {
            settle_ambiguous(ticket, wake, transport.claim_window(), error)
                .map_err(super::PostSubmitError::wrap)
        }
    }
}

fn finish_submitted(
    binding: &Binding,
    recipient: &Member,
    ticket: &Ticket,
    wake: &Wake,
    transport: &impl Transport,
) -> Result<Outcome> {
    // The window starts after submission; route checks never shorten it.
    if let Err(error) = wake.wait(ticket, transport.claim_window()) {
        return ticket.withdraw(error);
    }
    if let Some(outcome) = ticket.settled()? {
        return Ok(outcome);
    }
    match receiver_working(binding, recipient, transport) {
        Ok(current) => ticket.settle(current),
        Err(error) => ticket.withdraw_recheck(error),
    }
}

fn settle_ambiguous(
    ticket: &Ticket,
    wake: &Wake,
    window: Duration,
    error: Box<dyn std::error::Error>,
) -> Result<Outcome> {
    // Even if waiting fails, never revoke a ticket whose trigger may already be in flight.
    let _ = wake.wait(ticket, window);
    ticket.unconfirmed_trigger(error.as_ref())
}

/// Only a native report of `working` may keep an unclaimed ticket; anything else is unknown.
fn receiver_working(
    binding: &Binding,
    recipient: &Member,
    transport: &impl Transport,
) -> Result<bool> {
    let value = verify_receiver(binding, recipient, transport)?;
    Ok(binding
        .adapter()
        .is_receiver_working(&binding.config.feedback_registry, recipient, &value))
}

fn verify_receiver(
    binding: &Binding,
    recipient: &Member,
    transport: &impl Transport,
) -> Result<Value> {
    binding.guard()?;
    feedback::require_unchanged(&binding.config.feedback_registry, &recipient.context)?;
    let value = super::binding::get(&binding.config, &recipient.handle, transport)?;
    binding
        .adapter()
        .verify_member(&binding.config, recipient, &value, transport)?;
    Ok(value)
}

pub(crate) fn tui_working(registry: &Path, recipient: &Member, agent: &Value) -> bool {
    // Herdr 0.9.5 AgentInfo: agent_status is a native report only with full hook authority.
    // Its Antigravity integration reports no state, so this is otherwise screen detection.
    if agent["screen_detection_skipped"] == true {
        return agent["agent_status"] == "working";
    }
    recipient
        .native_session
        .as_deref()
        .is_some_and(|session| hook_working(registry, &recipient.context.instance, session))
}

/// CrewMoor's own Antigravity Hooks: a PreInvocation newer than the last Stop of the bound
/// conversation means a turn is running. Missing or unreadable facts are unknown.
pub(crate) fn hook_working(registry: &Path, instance: &str, session: &str) -> bool {
    let Ok(invocation) = last_invocation(registry, instance) else {
        return false;
    };
    let stopped = feedback::journal::latest_idle_stop(registry, instance, session);
    invocation.conversation_id == session
        && stopped.is_ok_and(|stop| stop.is_none_or(|stop| invocation.received_ms > stop))
}

/// Whether this Antigravity instance recorded a `PreInvocation` turn start newer than `stop_ms`
/// or belonging to a different conversation (foreign activity must never be treated as bound idle).
pub(crate) fn has_active_invocation(
    registry: &Path,
    instance: &str,
    session: &str,
    stop_ms: u64,
) -> Result<bool> {
    Ok(active_invocation_ms(registry, instance, session, stop_ms)?.is_some())
}

/// Returns `Some(received_ms)` when an active `PreInvocation` exists for `instance` newer than
/// `stop_ms` or from a foreign conversation, or `None` when no active invocation is recorded.
pub(super) fn active_invocation_ms(
    registry: &Path,
    instance: &str,
    session: &str,
    stop_ms: u64,
) -> Result<Option<u64>> {
    let path = feedback::model::instance_dir(registry, instance)?.join(INVOCATION_FILE);
    let Some(bytes) = read_optional(&path)? else {
        return Ok(None);
    };
    let invocation: Invocation = serde_json::from_slice(&bytes)?;
    if invocation.received_ms > stop_ms || invocation.conversation_id != session {
        Ok(Some(invocation.received_ms))
    } else {
        Ok(None)
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn last_invocation(registry: &Path, instance: &str) -> Result<Invocation> {
    let path = feedback::model::instance_dir(registry, instance)?.join(INVOCATION_FILE);
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Atomically replace the instance's turn-start fact.
fn note_invocation(registry: &Path, instance: &str, conversation: &str) -> Result<()> {
    let root = feedback::model::instance_dir(registry, instance)?;
    let mut file = tempfile::NamedTempFile::new_in(&root)?;
    let invocation = Invocation {
        conversation_id: conversation.into(),
        received_ms: now_ms()?,
    };
    serde_json::to_writer(&mut file, &invocation)?;
    file.persist(root.join(INVOCATION_FILE))?;
    Ok(())
}

/// The model turn proceeds: record its start before answering the Hook.
pub(super) fn turn_starts(registry: &Path, context: &feedback::Context, conversation: &str) {
    if let Err(error) = note_invocation(registry, &context.instance, conversation) {
        eprintln!("CrewMoor could not record the Antigravity turn start: {error}");
    }
}

fn last_terminated(registry: &Path, instance: &str) -> Result<TerminatedBatch> {
    let path = feedback::model::instance_dir(registry, instance)?.join(TERMINATED_FILE);
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(super) fn same_terminated_batch(
    registry: &Path,
    instance: &str,
    conversation: &str,
    tokens: &[String],
) -> bool {
    last_terminated(registry, instance)
        .is_ok_and(|saved| saved.conversation_id == conversation && saved.tokens == tokens)
}

fn write_terminated(
    registry: &Path,
    instance: &str,
    conversation: &str,
    tokens: &[String],
) -> Result<()> {
    let root = feedback::model::instance_dir(registry, instance)?;
    let mut file = tempfile::NamedTempFile::new_in(&root)?;
    let batch = TerminatedBatch {
        conversation_id: conversation.into(),
        tokens: tokens.to_vec(),
    };
    serde_json::to_writer(&mut file, &batch)?;
    file.persist(root.join(TERMINATED_FILE))?;
    Ok(())
}

pub(super) fn note_terminated_batch(
    registry: &Path,
    instance: &str,
    conversation: &str,
    tokens: &[String],
) {
    let _ = write_terminated(registry, instance, conversation, tokens);
}

pub(super) fn clear_terminated_batch(registry: &Path, instance: &str) {
    if let Ok(root) = feedback::model::instance_dir(registry, instance) {
        let _ = fs::remove_file(root.join(TERMINATED_FILE));
    }
}

fn trigger(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport: &impl Transport,
) -> std::result::Result<(), TriggerFailure> {
    binding
        .adapter()
        .trigger_antigravity(binding, recipient, ticket, transport)
}

pub(crate) fn tui_trigger(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport: &impl Transport,
) -> std::result::Result<(), TriggerFailure> {
    let reply = transport
        .call(
            &binding.config,
            &strings(&["agent", "prompt", &recipient.handle, ticket]),
        )
        .map_err(classify_tui_error)?;
    if reply["type"] != "agent_prompted" {
        return Err(TriggerFailure::Ambiguous(
            "Herdr did not acknowledge the Antigravity ticket".into(),
        ));
    }
    binding
        .verify(recipient, &reply["agent"])
        .map_err(TriggerFailure::Ambiguous)
}

fn classify_tui_error(error: Box<dyn std::error::Error>) -> TriggerFailure {
    if error.is::<NotStarted>()
        || error.is::<crate::transport::SpawnError>()
        || super::pre_write_refusal(error.as_ref()).is_some()
    {
        TriggerFailure::PreWrite(error)
    } else {
        TriggerFailure::Ambiguous(error)
    }
}

pub(super) fn now_ms() -> Result<u64> {
    feedback::journal::now()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hook::ticket_batch;
    use std::{io, time::SystemTime};
    use ticket::{
        CLAIMED, EXPIRED_DURING_WAIT, FAILED, INJECTED, PENDING, REFUSED, REFUSED_ERROR, RETENTION,
        REVOKED_DURING_WAIT, SOCKET, TOKEN_LENGTH, UNCLAIMED,
    };
    use wake::interrupted;

    fn pending(instance: &str, expires_ms: u64) -> Pending {
        Pending {
            sender_instance: Some("sender".into()),
            binding_id: None,
            payload_sha256: None,
            recipient_instance: instance.into(),
            expected_conversation_id: "conversation".into(),
            message_id: "m1".into(),
            envelope: "{}".into(),
            created_ms: 1,
            expires_ms,
        }
    }

    fn ticket(directory: &Path, token: &str) -> Ticket {
        Ticket {
            directory: directory.into(),
            token: token.into(),
        }
    }

    #[test]
    fn deep_registry_keeps_a_short_socket_address() {
        let root = tempfile::tempdir().unwrap();
        let deep = root.path().join("d".repeat(120));
        fs::create_dir(&deep).unwrap();
        let directory = ticket_directory(&deep).unwrap();
        let ticket = ticket(&directory, &"a".repeat(TOKEN_LENGTH));
        let wake = Wake::bind(&ticket).unwrap();
        assert!(ticket.path(SOCKET).exists());
        ticket.wake();
        wake.poll(Duration::from_secs(5)).unwrap();
        drop(wake);
        assert!(!ticket.path(SOCKET).exists());
    }

    #[test]
    fn ticket_directory_refuses_a_shared_location() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(TICKET_DIRECTORY);
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        let error = ticket_directory(root.path()).unwrap_err().to_string();
        assert!(error.contains("not private"));
        let file = root.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(ticket_directory(&file).is_err());
    }

    #[test]
    fn revoke_instance_removes_only_that_instance_pending_tickets() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(revoke_instance(root.path(), "a").unwrap(), 0);
        let directory = ticket_directory(root.path()).unwrap();
        let first = ticket(&directory, &"1".repeat(TOKEN_LENGTH));
        let other = ticket(&directory, &"2".repeat(TOKEN_LENGTH));
        let claimed = ticket(&directory, &"3".repeat(TOKEN_LENGTH));
        first.publish(&pending("a", u64::MAX)).unwrap();
        other.publish(&pending("b", u64::MAX)).unwrap();
        claimed.publish(&pending("a", u64::MAX)).unwrap();
        assert!(claimed.finish(CLAIMED));
        assert!(claimed.confirm(INJECTED));
        assert_eq!(revoke_instance(root.path(), "a").unwrap(), 1);
        assert!(!first.path(PENDING).exists());
        assert!(other.path(PENDING).exists());
        assert!(claimed.path(INJECTED).exists());
        assert_eq!(first.settle(false).unwrap_err().to_string(), UNCLAIMED);
        assert_eq!(
            first.settle(true).unwrap_err().to_string(),
            REVOKED_DURING_WAIT
        );
    }

    #[test]
    fn revoke_instance_skips_malformed_pending_while_revoking_valid_ones_and_rejects_oversized_write()
     {
        let root = tempfile::tempdir().unwrap();
        let directory = ticket_directory(root.path()).unwrap();
        let valid = ticket(&directory, &"7".repeat(TOKEN_LENGTH));
        let other = ticket(&directory, &"8".repeat(TOKEN_LENGTH));
        valid.publish(&pending("a", u64::MAX)).unwrap();
        other.publish(&pending("b", u64::MAX)).unwrap();
        fs::write(directory.join("junk.pending"), b"not json").unwrap();
        assert_eq!(revoke_instance(root.path(), "a").unwrap(), 1);
        assert!(!valid.path(PENDING).exists());
        assert!(other.path(PENDING).exists());
        assert!(!has_pending_tickets(root.path(), "a").unwrap());
        assert!(has_pending_tickets(root.path(), "b").unwrap());

        let huge_ticket = ticket(&directory, &"9".repeat(TOKEN_LENGTH));
        let mut oversized = pending("a", u64::MAX);
        oversized.envelope = "x".repeat(INPUT_LIMIT as usize + 64);
        let err = huge_ticket.publish(&oversized).unwrap_err().to_string();
        assert!(err.contains("exceeds"), "{err}");
        assert!(!huge_ticket.path(PENDING).exists());
    }

    #[test]
    fn settlement_prefers_the_hook_evidence() {
        let root = tempfile::tempdir().unwrap();
        let directory = ticket_directory(root.path()).unwrap();
        let injected = ticket(&directory, &"4".repeat(TOKEN_LENGTH));
        injected.publish(&pending("a", u64::MAX)).unwrap();
        assert!(injected.finish(CLAIMED));
        assert!(
            injected
                .settle(false)
                .unwrap_err()
                .to_string()
                .starts_with(super::super::SUBMISSION_UNCONFIRMED)
        );
        assert!(injected.confirm(INJECTED));
        assert_eq!(injected.settle(false).unwrap(), Outcome::Injected);
        assert_eq!(
            injected.withdraw("synthetic".into()).unwrap(),
            Outcome::Injected
        );
        let failed = ticket(&directory, &"9".repeat(TOKEN_LENGTH));
        failed.publish(&pending("a", u64::MAX)).unwrap();
        assert!(failed.finish(CLAIMED));
        assert!(failed.confirm(FAILED));
        assert!(
            failed
                .settle(true)
                .unwrap_err()
                .to_string()
                .starts_with(super::super::SUBMISSION_UNCONFIRMED)
        );
        let refused = ticket(&directory, &"5".repeat(TOKEN_LENGTH));
        refused.publish(&pending("a", u64::MAX)).unwrap();
        assert!(refused.finish(REFUSED));
        assert_eq!(refused.settle(true).unwrap_err().to_string(), REFUSED_ERROR);
        let queued = ticket(&directory, &"6".repeat(TOKEN_LENGTH));
        queued.publish(&pending("a", u64::MAX)).unwrap();
        assert_eq!(queued.settle(true).unwrap(), Outcome::Queued);
        assert!(queued.path(PENDING).exists());
        let error = queued.withdraw(NotStarted.into()).unwrap_err();
        assert!(error.is::<NotStarted>());
        assert!(!queued.path(PENDING).exists());
        let expired = ticket(&directory, &"a".repeat(TOKEN_LENGTH));
        expired.publish(&pending("a", 1)).unwrap();
        assert_eq!(
            expired.settle(true).unwrap_err().to_string(),
            EXPIRED_DURING_WAIT
        );
        assert!(!expired.path(PENDING).exists());
    }

    #[test]
    fn sweep_removes_only_files_past_retention() {
        let root = tempfile::tempdir().unwrap();
        let directory = ticket_directory(root.path()).unwrap();
        let old = directory.join("old.claimed");
        let fresh = directory.join("fresh.claimed");
        fs::write(&old, b"").unwrap();
        fs::write(&fresh, b"").unwrap();
        let past = SystemTime::now() - RETENTION - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(past)
            .unwrap();
        sweep(&directory);
        assert!(!old.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn batch_parsing_accepts_only_pure_ticket_lines() {
        let a = format!("CM-{}", "a".repeat(TOKEN_LENGTH));
        let b = format!("CM-{}", "b".repeat(TOKEN_LENGTH));
        assert_eq!(
            ticket_batch(&format!(" {a}\n\n{b} \n")).unwrap(),
            ["a".repeat(TOKEN_LENGTH), "b".repeat(TOKEN_LENGTH)]
        );
        assert!(ticket_batch(&format!("{a}\nplease")).is_none());
        assert!(ticket_batch("CM-ABCDEF").is_none());
        assert!(ticket_batch(&format!("CM-{}", "A".repeat(TOKEN_LENGTH))).is_none());
        assert!(ticket_batch(" \n ").is_none());
        assert!(interrupted(io::Error::from(io::ErrorKind::Interrupted)).is_ok());
        assert!(interrupted(io::Error::from(io::ErrorKind::Other)).is_err());
    }

    #[test]
    fn unconfirmed_trigger_settles_hook_evidence_or_keeps_pending() {
        let root = tempfile::tempdir().unwrap();
        let directory = ticket_directory(root.path()).unwrap();
        let timeout = io::Error::from(io::ErrorKind::WouldBlock);

        let pending_ticket = ticket(&directory, &"b".repeat(TOKEN_LENGTH));
        pending_ticket.publish(&pending("a", u64::MAX)).unwrap();
        let err = pending_ticket
            .unconfirmed_trigger(&timeout)
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with(super::super::SUBMISSION_UNCONFIRMED),
            "{err}"
        );
        assert!(err.contains("do not automatically resend"), "{err}");
        assert!(!err.contains("ticket revoked"), "{err}");
        assert!(!err.contains("task not released"), "{err}");
        assert!(pending_ticket.path(PENDING).exists());

        let injected = ticket(&directory, &"c".repeat(TOKEN_LENGTH));
        injected.publish(&pending("a", u64::MAX)).unwrap();
        assert!(injected.finish(CLAIMED));
        assert!(injected.confirm(INJECTED));
        assert_eq!(
            injected.unconfirmed_trigger(&timeout).unwrap(),
            Outcome::Injected
        );

        let refused = ticket(&directory, &"d".repeat(TOKEN_LENGTH));
        refused.publish(&pending("a", u64::MAX)).unwrap();
        assert!(refused.finish(REFUSED));
        assert_eq!(
            refused
                .unconfirmed_trigger(&timeout)
                .unwrap_err()
                .to_string(),
            REFUSED_ERROR
        );
    }
}
