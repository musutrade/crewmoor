//! Zero-write, lock-free, FIFO-safe objective liveness aggregation for `crewmoor team status` (Issue #155).
//!
//! Computes objective wall-clock facts only (`elapsed_ms`, `reply_to` match status,
//! `reply_by_overdue`, and pending escalations). Never infers Agent business state,
//! "idle", or "stuck".

use super::{Role, Team, role_dir};
use crate::{
    Result,
    feedback::journal,
    fs_util,
    message::{Binding, DeliveryStatus, ReceiptRecord, receipt_log_path},
};
use serde::Serialize;
use std::{fs, io::ErrorKind, path::Path};

const MAX_BINDING_BYTES: u64 = 1_048_576;

/// Objective poll-free liveness facts aggregated from local receipts and escalation queue.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct LivenessSummary {
    /// Objective dispatch state: `no_dispatch` | `awaiting_reply` | `replied` | `unconfirmed` | `revoked`.
    pub dispatch_status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_dispatch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_dispatch_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    pub reply_received: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_reply_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_reply_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_by: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sla_hint: Option<String>,
    /// Objective wall-clock fact (`now_ms > reply_by` while unreplied); never implies "idle" or "stuck".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_by_overdue: Option<bool>,
    pub pending_escalations: usize,
}

impl LivenessSummary {
    pub fn no_dispatch(pending_escalations: usize) -> Self {
        Self {
            dispatch_status: "no_dispatch",
            latest_dispatch_id: None,
            latest_dispatch_ms: None,
            elapsed_ms: None,
            reply_received: false,
            latest_reply_id: None,
            latest_reply_ms: None,
            reply_by: None,
            sla_hint: None,
            reply_by_overdue: None,
            pending_escalations,
        }
    }
}

/// Inspect objective liveness for one role strictly read-only (zero writes, zero locks).
pub(super) fn inspect_role_liveness(
    team: &Team,
    team_dir: &Path,
    role: &Role,
    now_ms: u64,
    pending_escalations: usize,
) -> LivenessSummary {
    if role.role == team.dispatcher {
        return LivenessSummary::no_dispatch(pending_escalations);
    }
    let binding_path = role_dir(team_dir, &role.role).join("binding.json");
    let Ok(Some(binding)) = read_binding_nofollow(&binding_path) else {
        return LivenessSummary::no_dispatch(pending_escalations);
    };
    let Ok(records) = read_matching_receipts(&binding_path, &binding) else {
        return LivenessSummary::no_dispatch(pending_escalations);
    };
    summarize_receipts(
        &records,
        &team.dispatcher,
        &role.role,
        now_ms,
        pending_escalations,
    )
}

/// Format compact liveness tokens for `crewmoor team status --compact`.
pub(super) fn format_compact_liveness(liveness: &LivenessSummary) -> String {
    let mut parts = Vec::new();
    if liveness.dispatch_status != "no_dispatch" {
        parts.push(format_dispatch_token(liveness));
    }
    if liveness.pending_escalations > 0 {
        parts.push(format!("esc={}", liveness.pending_escalations));
    }
    parts.join(" ")
}

fn format_dispatch_token(liveness: &LivenessSummary) -> String {
    let secs = liveness.elapsed_ms.unwrap_or(0) / 1000;
    let mut flags = vec![format!("{secs}s")];
    if liveness.reply_by_overdue == Some(true) {
        flags.push("overdue".into());
    }
    if let Some(hint) = &liveness.sla_hint {
        flags.push(format!("sla={hint}"));
    }
    format!("dispatch={}({})", liveness.dispatch_status, flags.join(","))
}

fn summarize_receipts(
    records: &[ReceiptRecord],
    dispatcher: &str,
    worker: &str,
    now_ms: u64,
    pending_escalations: usize,
) -> LivenessSummary {
    let Some(latest) = find_latest_dispatch(records, dispatcher, worker) else {
        return LivenessSummary::no_dispatch(pending_escalations);
    };
    let dispatch_id = latest.id.as_str();
    let reply = find_matching_reply(records, dispatch_id, worker, dispatcher);
    let reply_by = latest_reply_by(records, dispatch_id, dispatcher, worker);
    let sla_hint = latest_sla_hint(records, dispatch_id, dispatcher, worker);
    let dispatch_status =
        classify_dispatch_status(records, dispatch_id, dispatcher, worker, reply.is_some());
    let reply_by_overdue = compute_overdue(reply_by, reply.is_some(), now_ms);
    LivenessSummary {
        dispatch_status,
        latest_dispatch_id: Some(latest.id.clone()),
        latest_dispatch_ms: Some(latest.recorded_ms),
        elapsed_ms: Some(now_ms.saturating_sub(latest.recorded_ms)),
        reply_received: reply.is_some(),
        latest_reply_id: reply.map(|r| r.id.clone()),
        latest_reply_ms: reply.map(|r| r.recorded_ms),
        reply_by,
        sla_hint,
        reply_by_overdue,
        pending_escalations,
    }
}

fn find_latest_dispatch<'a>(
    records: &'a [ReceiptRecord],
    dispatcher: &str,
    worker: &str,
) -> Option<&'a ReceiptRecord> {
    records
        .iter()
        .filter(|r| is_outbound_dispatch(r, dispatcher, worker))
        .max_by_key(|r| r.recorded_ms)
}

fn is_outbound_dispatch(rec: &ReceiptRecord, dispatcher: &str, worker: &str) -> bool {
    rec.from == dispatcher
        && rec.to == worker
        && rec.delivery != DeliveryStatus::RejectedBeforeSubmit
}

fn find_matching_reply<'a>(
    records: &'a [ReceiptRecord],
    dispatch_id: &str,
    worker: &str,
    dispatcher: &str,
) -> Option<&'a ReceiptRecord> {
    records
        .iter()
        .filter(|r| {
            r.reply_to.as_deref() == Some(dispatch_id)
                && r.from == worker
                && r.to == dispatcher
                && r.delivery == DeliveryStatus::ChannelAccepted
        })
        .max_by_key(|r| r.recorded_ms)
}

fn latest_reply_by(
    records: &[ReceiptRecord],
    dispatch_id: &str,
    dispatcher: &str,
    worker: &str,
) -> Option<u64> {
    records
        .iter()
        .rev()
        .filter(|r| r.id == dispatch_id && is_outbound_dispatch(r, dispatcher, worker))
        .find_map(|r| r.reply_by)
}

fn latest_sla_hint(
    records: &[ReceiptRecord],
    dispatch_id: &str,
    dispatcher: &str,
    worker: &str,
) -> Option<String> {
    records
        .iter()
        .rev()
        .filter(|r| r.id == dispatch_id && is_outbound_dispatch(r, dispatcher, worker))
        .find_map(|r| r.sla_hint.clone())
}

fn classify_dispatch_status(
    records: &[ReceiptRecord],
    dispatch_id: &str,
    dispatcher: &str,
    worker: &str,
    replied: bool,
) -> &'static str {
    if replied {
        return "replied";
    }
    let matching = records
        .iter()
        .filter(|r| r.id == dispatch_id && is_outbound_dispatch(r, dispatcher, worker));
    classify_unreplied_deliveries(matching)
}

fn classify_unreplied_deliveries<'a>(
    records: impl Iterator<Item = &'a ReceiptRecord>,
) -> &'static str {
    let mut has_accepted = false;
    let mut latest: Option<(u64, DeliveryStatus)> = None;
    for rec in records {
        if rec.delivery == DeliveryStatus::ChannelAccepted {
            has_accepted = true;
        }
        if latest.is_none_or(|(ts, _)| rec.recorded_ms >= ts) {
            latest = Some((rec.recorded_ms, rec.delivery));
        }
    }
    if has_accepted {
        return "awaiting_reply";
    }
    match latest.map(|(_, status)| status) {
        Some(DeliveryStatus::TicketRevoked) => "revoked",
        _ => "unconfirmed",
    }
}

fn compute_overdue(reply_by: Option<u64>, replied: bool, now_ms: u64) -> Option<bool> {
    let deadline = reply_by?;
    Some(!replied && now_ms > deadline)
}

fn read_binding_nofollow(path: &Path) -> Result<Option<Binding>> {
    let Some(bytes) = fs_util::read_regular_bounded_optional(path, MAX_BINDING_BYTES, "binding")?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn read_matching_receipts(binding_path: &Path, binding: &Binding) -> Result<Vec<ReceiptRecord>> {
    let log = receipt_log_path(binding_path)?;
    if !is_regular_nofollow_optional(&log)? {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    let _ = journal::scan_completed_lines(&log, |_, raw| {
        if let Ok(rec) = serde_json::from_slice::<ReceiptRecord>(raw)
            && matches_binding(&rec, binding)
        {
            records.push(rec);
        }
        Ok(())
    })?;
    Ok(records)
}

fn matches_binding(rec: &ReceiptRecord, binding: &Binding) -> bool {
    rec.team == binding.team
        && rec.dispatcher_instance == binding.dispatcher.context.instance
        && rec.worker_instance == binding.worker.context.instance
}

fn is_regular_nofollow_optional(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure_regular_meta(&meta),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn ensure_regular_meta(meta: &fs::Metadata) -> Result<bool> {
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("receipt log is not a regular file".into());
    }
    Ok(true)
}
