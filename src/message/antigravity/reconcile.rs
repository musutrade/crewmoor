//! Safe reconciliation and atomic revocation of orphan Antigravity `.pending` tickets.
//!
//! Preserves `at-most-once`: every check before `fs::remove_file(<token>.pending)` is read-only.
//! A ticket is revoked only after its `draft_wait` window has elapsed, the bound terminal/process
//! and native session still match, the receiver is not `working` (nor `blocked`/unknown), and no
//! in-flight `PreInvocation` exists for that session. If a Hook claims the ticket first, `NotFound`
//! is observed and reported honestly without claiming revocation.
use super::{
    active_invocation_ms, now_ms,
    ticket::{PENDING, Pending, TICKET_DIRECTORY, Ticket, private, read_scannable_pending},
};
use crate::{
    Result,
    config::{AgentKind, Runtime},
    feedback::{self, journal},
    message::{Binding, Config, Member, Transport, binding, core, receipt, transport, tui},
};
use serde::Serialize;
use serde_json::Value;
use std::{fs, io, path::Path, time::Duration};

/// Minimum age before reconciling a TUI Antigravity `.pending` ticket (10s CLI timeout + 5s margin).
const TUI_RECONCILE_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Serialize)]
pub struct ReconcileReport {
    pub team: String,
    pub message_id: String,
    pub from: String,
    pub to: String,
    pub recipient_instance: String,
    pub expected_conversation_id: String,
    pub handle: String,
    pub ticket_token: String,
    pub created_ms: u64,
    pub revoked_ms: u64,
    pub elapsed_ms: u64,
    pub required_wait_ms: u64,
    pub terminal_state: String,
    pub receipt_recorded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_error: Option<String>,
    pub note: &'static str,
}

struct MatchedTicket {
    ticket: Ticket,
    pending: Pending,
}

struct Timing {
    checked_ms: u64,
    required_wait_ms: u64,
}

struct AuditReceipt {
    recorded: bool,
    error: Option<String>,
}

struct Prepared<'a> {
    sender: &'a Member,
    recipient: &'a Member,
    matched: MatchedTicket,
    timing: Timing,
}

/// Safely reconcile and atomically revoke one orphan `.pending` Antigravity ticket for `message_id`.
pub fn reconcile(
    binding_path: &Path,
    binding: &Binding,
    message_id: &str,
    transport_impl: &impl Transport,
) -> Result<ReconcileReport> {
    let prepared = prepare_reconcile(binding, message_id)?;
    let terminal_state = verify_idle_target(
        binding,
        prepared.recipient,
        &prepared.matched.pending,
        transport_impl,
    )?;
    revoke_atomically(&prepared.matched.ticket)?;
    let revoked_ms = now_ms().unwrap_or(prepared.timing.checked_ms);
    let audit = record_audit_receipt(binding_path, binding, message_id, &prepared);
    Ok(build_report(
        binding,
        &prepared,
        revoked_ms,
        terminal_state,
        audit,
    ))
}

fn prepare_reconcile<'a>(binding: &'a Binding, message_id: &str) -> Result<Prepared<'a>> {
    feedback::model::identifier(message_id)?;
    let matched = find_unique_pending(binding, message_id)?;
    let (sender, recipient) = resolve_pair(binding, &matched.pending)?;
    let timing = check_wait_or_expired(&binding.config.runtime, message_id, &matched.pending)?;
    Ok(Prepared {
        sender,
        recipient,
        matched,
        timing,
    })
}

/// Concise human-readable single-line summary for `crewmoor message reconcile --compact`.
pub fn format_reconcile_compact(report: &ReconcileReport) -> String {
    let receipt_note = if report.receipt_recorded {
        "回执已记录"
    } else {
        "回执未写入（票据已撤销）"
    };
    format!(
        "{} → {}  {}  已安全撤销孤儿票据（{}，终端 {}，已等待 {}s >= {}s，{}；任务未释放）",
        report.from,
        report.to,
        report.message_id,
        report.handle,
        report.terminal_state,
        report.elapsed_ms / 1000,
        report.required_wait_ms.div_ceil(1000),
        receipt_note
    )
}

fn build_report(
    binding: &Binding,
    prepared: &Prepared<'_>,
    revoked_ms: u64,
    terminal_state: String,
    audit: AuditReceipt,
) -> ReconcileReport {
    let created_ms = prepared.matched.pending.created_ms;
    ReconcileReport {
        team: binding.team.clone(),
        message_id: prepared.matched.pending.message_id.clone(),
        from: prepared.sender.context.registration.role.clone(),
        to: prepared.recipient.context.registration.role.clone(),
        recipient_instance: prepared.recipient.context.instance.clone(),
        expected_conversation_id: prepared.matched.pending.expected_conversation_id.clone(),
        handle: prepared.recipient.handle.clone(),
        ticket_token: prepared.matched.ticket.token.clone(),
        created_ms,
        revoked_ms,
        elapsed_ms: revoked_ms.saturating_sub(created_ms),
        required_wait_ms: prepared.timing.required_wait_ms,
        terminal_state,
        receipt_recorded: audit.recorded,
        receipt_error: audit.error,
        note: "unclaimed Antigravity pending ticket atomically revoked after draft_wait and native idle verification; task not released",
    }
}

fn find_unique_pending(binding: &Binding, message_id: &str) -> Result<MatchedTicket> {
    let directory = binding.config.feedback_registry.join(TICKET_DIRECTORY);
    if !directory.exists() {
        return Err(missing_ticket_error(message_id));
    }
    private(&directory)?;
    let matches = scan_matching_pending(&directory, binding, message_id)?;
    select_single_match(matches, message_id)
}

fn scan_matching_pending(
    directory: &Path,
    binding: &Binding,
    message_id: &str,
) -> Result<Vec<MatchedTicket>> {
    let mut matches = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if let Some(item) = match_pending_entry(directory, &path, binding, message_id)? {
            matches.push(item);
        }
    }
    Ok(matches)
}

fn match_pending_entry(
    directory: &Path,
    path: &Path,
    binding: &Binding,
    message_id: &str,
) -> Result<Option<MatchedTicket>> {
    let Some(token) = pending_token(path) else {
        return Ok(None);
    };
    let Some(pending) = read_scannable_pending(path) else {
        return Ok(None);
    };
    build_matched(directory, token, pending, binding, message_id)
}

fn build_matched(
    directory: &Path,
    token: String,
    pending: Pending,
    binding: &Binding,
    message_id: &str,
) -> Result<Option<MatchedTicket>> {
    if pending.message_id != message_id {
        return Ok(None);
    }
    if !belongs_to_binding_pair(&pending, binding)? {
        return Ok(None);
    }
    Ok(Some(MatchedTicket {
        ticket: Ticket {
            directory: directory.to_path_buf(),
            token,
        },
        pending,
    }))
}

fn pending_token(path: &Path) -> Option<String> {
    if !path.extension().is_some_and(|ext| ext == PENDING) {
        return None;
    }
    path.file_stem()?.to_str().map(str::to_owned)
}

fn belongs_to_binding_pair(pending: &Pending, binding: &Binding) -> Result<bool> {
    let disp = binding.dispatcher.context.instance.as_str();
    let work = binding.worker.context.instance.as_str();
    let Some(sender) = pending.sender_instance.as_deref() else {
        return reject_unproven_recipient(&pending.recipient_instance, disp, work);
    };
    Ok(is_bound_endpoints(
        sender,
        pending.recipient_instance.as_str(),
        disp,
        work,
    ))
}

fn is_bound_endpoints(sender: &str, recipient: &str, disp: &str, work: &str) -> bool {
    [(disp, work), (work, disp)].contains(&(sender, recipient))
}

fn reject_unproven_recipient(recipient: &str, disp: &str, work: &str) -> Result<bool> {
    if [disp, work].contains(&recipient) {
        return Err(
            "pending Antigravity ticket lacks sender instance provenance; refusing reconciliation"
                .into(),
        );
    }
    Ok(false)
}

fn select_single_match(mut matches: Vec<MatchedTicket>, message_id: &str) -> Result<MatchedTicket> {
    match matches.len() {
        0 => Err(missing_ticket_error(message_id)),
        1 => Ok(matches.remove(0)),
        _ => Err(format!(
            "multiple pending Antigravity tickets match message {message_id} in this binding; refusing ambiguous reconciliation"
        )
        .into()),
    }
}

fn missing_ticket_error(message_id: &str) -> Box<dyn std::error::Error> {
    format!("no pending Antigravity ticket found for message {message_id} in this binding").into()
}

fn resolve_pair<'a>(binding: &'a Binding, pending: &Pending) -> Result<(&'a Member, &'a Member)> {
    let (sender, recipient) = if pending.recipient_instance == binding.worker.context.instance {
        (&binding.dispatcher, &binding.worker)
    } else {
        (&binding.worker, &binding.dispatcher)
    };
    verify_antigravity_recipient(recipient, pending)?;
    Ok((sender, recipient))
}

fn verify_antigravity_recipient(recipient: &Member, pending: &Pending) -> Result<()> {
    if recipient.context.registration.agent != AgentKind::Antigravity {
        return Err("matched pending ticket recipient is not an Antigravity role".into());
    }
    if recipient.native_session.as_deref() != Some(pending.expected_conversation_id.as_str()) {
        return Err(
            "pending ticket conversation disagrees with bound Antigravity session; refusing reconciliation"
                .into(),
        );
    }
    Ok(())
}

fn check_wait_or_expired(runtime: &Runtime, message_id: &str, pending: &Pending) -> Result<Timing> {
    let checked_ms = now_ms()?;
    let required_wait_ms = wait_window_ms(runtime)?;
    if checked_ms >= pending.expires_ms {
        return Ok(Timing {
            checked_ms,
            required_wait_ms,
        });
    }
    let elapsed_ms = checked_ms.saturating_sub(pending.created_ms);
    if elapsed_ms < required_wait_ms {
        let elapsed_s = elapsed_ms / 1000;
        let required_s = required_wait_ms.div_ceil(1000);
        return Err(format!(
            "Antigravity pending ticket for message {message_id} is only {elapsed_s}s old; wait at least {required_s}s for draft_wait window to elapse before reconciling"
        )
        .into());
    }
    Ok(Timing {
        checked_ms,
        required_wait_ms,
    })
}

fn wait_window_ms(runtime: &Runtime) -> Result<u64> {
    let wait = match runtime {
        Runtime::Core => transport::core_reconcile_wait()?,
        Runtime::Tui => TUI_RECONCILE_WAIT,
    };
    Ok(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
}

fn verify_idle_target(
    binding: &Binding,
    recipient: &Member,
    pending: &Pending,
    transport_impl: &impl Transport,
) -> Result<String> {
    let session = &pending.expected_conversation_id;
    check_binding_guards(binding, recipient, session, transport_impl)?;
    let state = verify_receiver_admissible(binding, recipient, pending, transport_impl)?;
    recheck_binding_guards(binding, recipient, session)?;
    Ok(state)
}

fn verify_receiver_admissible(
    binding: &Binding,
    recipient: &Member,
    pending: &Pending,
    transport_impl: &impl Transport,
) -> Result<String> {
    use crate::decisions::message_protocol::ReconcileVerdict;
    let now = now_ms()?;
    let required_wait_ms = wait_window_ms(&binding.config.runtime)?;
    if now >= pending.expires_ms {
        return check_expired_admissibility(now, pending, required_wait_ms);
    }
    let snapshot = verify_terminal_identity(binding, recipient, transport_impl)?;
    let state = require_not_working(
        &binding.config,
        recipient,
        &pending.expected_conversation_id,
        &snapshot,
    )?;
    let verdict = eval_live_reconcile_verdict(binding, recipient, pending, now, required_wait_ms)?;
    match verdict {
        ReconcileVerdict::AllowCoreIdle
        | ReconcileVerdict::AllowTuiIdle
        | ReconcileVerdict::AllowExpired => Ok(state),
        _ => Err(
            "Antigravity session has an in-flight PreInvocation; refusing reconciliation".into(),
        ),
    }
}

fn check_expired_admissibility(
    now: u64,
    pending: &Pending,
    required_wait_ms: u64,
) -> Result<String> {
    let facts = crate::decisions::message_protocol::ReconcileFacts {
        now_ms: now,
        created_ms: pending.created_ms,
        expires_ms: pending.expires_ms,
        required_wait_ms,
        is_core_runtime: true,
        core_reports_idle_or_done: false,
        tui_reports_idle: false,
        has_active_invocation: true,
        invocation_received_ms: now,
        latest_stop_non_idle: false,
    };
    let verdict = crate::authority::runtime::decide_reconcile_admissibility(facts)?;
    if verdict == crate::decisions::message_protocol::ReconcileVerdict::AllowExpired {
        return Ok("expired".into());
    }
    Err("expired ticket reconciliation denied".into())
}

fn eval_live_reconcile_verdict(
    binding: &Binding,
    recipient: &Member,
    pending: &Pending,
    now: u64,
    required_wait_ms: u64,
) -> Result<crate::decisions::message_protocol::ReconcileVerdict> {
    let registry = &binding.config.feedback_registry;
    let instance = &recipient.context.instance;
    let session = &pending.expected_conversation_id;
    check_latest_stop_idle(registry, instance, session)?;
    let stop_ms = journal::latest_idle_stop(registry, instance, session)?.unwrap_or(0);
    let active_ms = active_invocation_ms(registry, instance, session, stop_ms)?;
    let is_core = binding.config.runtime == Runtime::Core;
    let facts = crate::decisions::message_protocol::ReconcileFacts {
        now_ms: now,
        created_ms: pending.created_ms,
        expires_ms: pending.expires_ms,
        required_wait_ms,
        is_core_runtime: is_core,
        core_reports_idle_or_done: is_core,
        tui_reports_idle: !is_core,
        has_active_invocation: active_ms.is_some(),
        invocation_received_ms: active_ms.unwrap_or(0),
        latest_stop_non_idle: false,
    };
    Ok(crate::authority::runtime::decide_reconcile_admissibility(
        facts,
    )?)
}

fn check_binding_guards(
    binding: &Binding,
    recipient: &Member,
    session: &str,
    transport_impl: &impl Transport,
) -> Result<()> {
    binding.guard()?;
    core::instance(&binding.config, transport_impl)?;
    verify_session_intact(&binding.config.feedback_registry, recipient, session)
}

fn recheck_binding_guards(binding: &Binding, recipient: &Member, session: &str) -> Result<()> {
    binding.guard()?;
    verify_session_intact(&binding.config.feedback_registry, recipient, session)
}

fn verify_terminal_identity(
    binding: &Binding,
    recipient: &Member,
    transport_impl: &impl Transport,
) -> Result<Value> {
    let snapshot = binding::get(&binding.config, &recipient.handle, transport_impl)?;
    binding.verify(recipient, &snapshot)?;
    tui::check_process(&binding.config, recipient, transport_impl)?;
    Ok(snapshot)
}

fn verify_session_intact(registry: &Path, recipient: &Member, expected: &str) -> Result<()> {
    feedback::require_unchanged(registry, &recipient.context)?;
    let registered = feedback::registered_session(registry, &recipient.context)?;
    if registered.as_deref() != Some(expected) {
        return Err(
            "registered Antigravity session differs from bound ticket; refusing reconciliation"
                .into(),
        );
    }
    Ok(())
}

fn require_not_working(
    config: &Config,
    recipient: &Member,
    session: &str,
    snapshot: &Value,
) -> Result<String> {
    match config.runtime {
        Runtime::Core => require_core_not_working(snapshot),
        Runtime::Tui => {
            require_tui_not_working(&config.feedback_registry, recipient, session, snapshot)
        }
    }
}

fn require_core_not_working(snapshot: &Value) -> Result<String> {
    if snapshot["state"] != "live" {
        return Err("bound Antigravity core terminal is not live; refusing reconciliation".into());
    }
    if snapshot["reported"] != true {
        return Err(
            "bound Antigravity core terminal has no native status report; refusing reconciliation"
                .into(),
        );
    }
    require_core_reported_state(snapshot["status"]["state"].as_str())
}

fn require_core_reported_state(state: Option<&str>) -> Result<String> {
    match state {
        Some(idle @ ("idle" | "done")) => Ok(idle.into()),
        Some("working") => {
            Err("bound Antigravity core terminal reports working; refusing reconciliation".into())
        }
        Some("blocked") => {
            Err("bound Antigravity core terminal reports blocked; refusing reconciliation".into())
        }
        _ => {
            Err("bound Antigravity core terminal state is unknown; refusing reconciliation".into())
        }
    }
}

fn require_tui_not_working(
    registry: &Path,
    recipient: &Member,
    session: &str,
    snapshot: &Value,
) -> Result<String> {
    if snapshot["screen_detection_skipped"] == true {
        return require_tui_native_state(snapshot);
    }
    let event = journal::latest_native_event(registry, &recipient.context.instance, session)?
        .ok_or(
            "Antigravity TUI state is unknown (no native Hook event); refusing reconciliation",
        )?;
    require_idle_stop_event(&event)?;
    Ok("hook-idle".into())
}

fn require_tui_native_state(snapshot: &Value) -> Result<String> {
    match snapshot["agent_status"].as_str() {
        Some(state @ ("idle" | "done")) => Ok(state.into()),
        Some("working" | "blocked") => Err(
            "bound Antigravity TUI agent reports working or blocked; refusing reconciliation"
                .into(),
        ),
        _ => Err("bound Antigravity TUI agent state is unknown; refusing reconciliation".into()),
    }
}

fn require_idle_stop_event(event: &journal::Event) -> Result<()> {
    if event.event != "Stop" {
        return Err(format!(
            "latest Antigravity native event is {} (not idle Stop); refusing reconciliation",
            event.event
        )
        .into());
    }
    if event.native.get("fully_idle").and_then(Value::as_bool) != Some(true) {
        return Err(
            "latest Antigravity native Stop does not report fullyIdle=true; refusing reconciliation"
                .into(),
        );
    }
    Ok(())
}

fn check_latest_stop_idle(registry: &Path, instance: &str, session: &str) -> Result<()> {
    let Some(event) = journal::latest_native_event(registry, instance, session)? else {
        return Ok(());
    };
    if event.event == "Stop" {
        require_idle_stop_event(&event)?;
    }
    Ok(())
}

fn revoke_atomically(ticket: &Ticket) -> Result<()> {
    match fs::remove_file(ticket.path(PENDING)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            describe_concurrent_settlement(ticket)
        }
        Err(error) => Err(format!("failed to revoke Antigravity pending ticket: {error}").into()),
    }
}

fn describe_concurrent_settlement(ticket: &Ticket) -> Result<()> {
    match ticket.settled() {
        Ok(Some(_)) => {
            Err("Antigravity ticket was already claimed and injected by Hook; not revoked".into())
        }
        Ok(None) => {
            Err("Antigravity pending ticket disappeared concurrently before revocation".into())
        }
        Err(error) => {
            Err(format!("Antigravity ticket already settled concurrently: {error}").into())
        }
    }
}

fn record_audit_receipt(
    binding_path: &Path,
    binding: &Binding,
    message_id: &str,
    prepared: &Prepared<'_>,
) -> AuditReceipt {
    let from = &prepared.sender.context.registration.role;
    let to = &prepared.recipient.context.registration.role;
    match receipt::record_ticket_revoked(binding_path, binding, message_id, from, to) {
        Ok(()) => AuditReceipt {
            recorded: true,
            error: None,
        },
        Err(error) => AuditReceipt {
            recorded: false,
            error: Some(error.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::antigravity::ticket::{CLAIMED, INJECTED, REFUSED, TOKEN_LENGTH};

    fn make_ticket(dir: &Path, ch: &str) -> Ticket {
        Ticket {
            directory: dir.to_path_buf(),
            token: ch.repeat(TOKEN_LENGTH),
        }
    }

    fn sample_pending() -> Pending {
        Pending {
            sender_instance: Some("inst-sender".into()),
            recipient_instance: "inst-a".into(),
            expected_conversation_id: "conv-a".into(),
            message_id: "msg-1".into(),
            envelope: "body".into(),
            created_ms: 1,
            expires_ms: u64::MAX,
        }
    }

    #[test]
    fn revoke_atomically_handles_pending_and_concurrent_settlements() {
        let dir = tempfile::tempdir().unwrap();
        let ok = make_ticket(dir.path(), "1");
        ok.publish(&sample_pending()).unwrap();
        revoke_atomically(&ok).unwrap();
        assert!(!ok.path(PENDING).exists());

        let injected = make_ticket(dir.path(), "2");
        injected.publish(&sample_pending()).unwrap();
        assert!(injected.finish(CLAIMED));
        assert!(injected.confirm(INJECTED));
        let inj_err = revoke_atomically(&injected).unwrap_err().to_string();
        assert!(
            inj_err.contains("already claimed and injected"),
            "{inj_err}"
        );

        let refused = make_ticket(dir.path(), "3");
        refused.publish(&sample_pending()).unwrap();
        assert!(refused.finish(REFUSED));
        let ref_err = revoke_atomically(&refused).unwrap_err().to_string();
        assert!(
            ref_err.contains("already settled concurrently"),
            "{ref_err}"
        );

        let gone = make_ticket(dir.path(), "4");
        let gone_err = revoke_atomically(&gone).unwrap_err().to_string();
        assert!(gone_err.contains("disappeared concurrently"), "{gone_err}");
    }
}
