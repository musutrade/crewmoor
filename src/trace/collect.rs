//! Lock-free, FIFO-safe, symlink-safe collection and causal chain stitching for `crewmoor trace`.

use super::{CausalChain, RoleInstance, TraceEvent, TraceRoleSummary};
use crate::{
    Result,
    escalation::{AckRecord, EscalationEntry, EscalationRecord, SinkResultRecord},
    feedback::{Context, Event, journal},
    message::{DeliveryStatus, ReceiptRecord},
    record::Record,
    team::Team,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::Path,
    time::UNIX_EPOCH,
};

const MAX_JSON_BYTES: u64 = 1_048_576;

pub(super) struct Collector {
    pub(super) sanitize: bool,
    pub(super) instances: Vec<RoleInstance>,
    pub(super) seen_instances: BTreeSet<String>,
    pub(super) events: Vec<TraceEvent>,
    pub(super) warnings: Vec<String>,
}

impl Collector {
    pub(super) fn new(sanitize: bool) -> Self {
        Self {
            sanitize,
            instances: Vec::new(),
            seen_instances: BTreeSet::new(),
            events: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub(super) fn collect_role(
        &mut self,
        team_dir: &Path,
        team: &Team,
        role: &str,
    ) -> TraceRoleSummary {
        let role_root = team_dir.join("roles").join(role);
        let current_instance = self.read_role_context(&role_root, role, None);
        self.collect_receipts(&role_root.join("binding.json.receipts.jsonl"), role, None);
        let rotated_generations = self.collect_rotations(&role_root, role);
        let rejected = current_instance
            .as_deref()
            .is_some_and(|inst| has_rejected_flag(&team.feedback_registry, inst));
        TraceRoleSummary {
            role: role.into(),
            is_dispatcher: role == team.dispatcher,
            current_instance: current_instance.map(|i| redact_instance(&i, self.sanitize)),
            rotated_generations,
            session_rejected_flag: rejected,
        }
    }

    fn read_role_context(
        &mut self,
        dir: &Path,
        role: &str,
        generation: Option<u64>,
    ) -> Option<String> {
        let ctx_path = dir.join("context.json");
        match read_optional_regular_json::<Context>(&ctx_path, "role context") {
            Ok(Some(ctx)) => {
                self.record_instance(role, &ctx.instance, generation);
                Some(ctx.instance)
            }
            Ok(None) => None,
            Err(err) => {
                self.warnings.push(err.to_string());
                None
            }
        }
    }

    fn record_instance(&mut self, role: &str, instance: &str, generation: Option<u64>) {
        if self.seen_instances.insert(instance.to_owned()) {
            self.instances.push(RoleInstance {
                role: role.to_owned(),
                instance: instance.to_owned(),
                generation,
            });
        }
    }

    fn collect_rotations(&mut self, role_root: &Path, role: &str) -> Vec<u64> {
        let rotations_dir = role_root.join("rotations");
        let seqs = match list_rotation_seqs(&rotations_dir) {
            Ok(list) => list,
            Err(err) => {
                self.warnings.push(err);
                return Vec::new();
            }
        };
        for &seq in &seqs {
            self.collect_one_rotation(&rotations_dir.join(seq.to_string()), role, seq);
        }
        seqs
    }

    fn collect_one_rotation(&mut self, archive_dir: &Path, role: &str, seq: u64) {
        let archived_inst = self.read_role_context(archive_dir, role, Some(seq));
        let before_len = self.events.len();
        self.collect_receipts(
            &archive_dir.join("binding.json.receipts.jsonl"),
            role,
            Some(seq),
        );
        let phase_label = read_archived_phase(archive_dir, &mut self.warnings);
        let ts = rotation_timestamp_ms(archive_dir, &self.events[before_len..]);
        let inst_label = archived_inst
            .as_deref()
            .map(|i| redact_instance(i, self.sanitize));
        let detail = format!(
            "archived generation #{seq} (phase={phase_label}, instance={})",
            inst_label.as_deref().unwrap_or("unknown")
        );
        self.events.push(TraceEvent {
            seq: 0,
            timestamp_ms: ts,
            kind: "rotation",
            role: role.into(),
            host_id: None,
            session_ref: None,
            target_host_id: None,
            target_role: None,
            target_session_ref: None,
            instance: inst_label.clone(),
            generation: Some(seq),
            message_id: None,
            reply_to: None,
            causal_parent: inst_label,
            delivery: None,
            transport: None,
            failure_kind: None,
            handoff_kind: None,
            handoff_verdict: None,
            handoff_verification: None,
            event_name: Some("team_rotate".into()),
            detail,
            phase_rank: 4,
        });
    }

    fn collect_receipts(&mut self, path: &Path, role: &str, generation: Option<u64>) {
        let parsed: Vec<ReceiptRecord> = self.scan_jsonl_lines(path, "receipt log", "receipt");
        for rec in parsed {
            self.events.push(receipt_to_trace_event(
                &rec,
                role,
                generation,
                self.sanitize,
            ));
        }
    }

    pub(super) fn collect_all_feedback(&mut self, registry: &Path) {
        let list: Vec<(String, String, Option<u64>)> = self
            .instances
            .iter()
            .map(|i| (i.role.clone(), i.instance.clone(), i.generation))
            .collect();
        for (role, instance, generation) in list {
            self.collect_instance_events(registry, &role, &instance, generation);
        }
    }

    pub(super) fn collect_escalations(&mut self, team_dir: &Path) -> usize {
        let path = crate::escalation::log_path(team_dir);
        let parsed: Vec<EscalationEntry> =
            self.scan_jsonl_lines(&path, "escalation log", "escalation");
        let mut open = BTreeSet::new();
        let mut roles = BTreeMap::new();
        for entry in parsed {
            self.push_escalation_entry(entry, &mut open, &mut roles);
        }
        open.len()
    }

    fn push_escalation_entry(
        &mut self,
        entry: EscalationEntry,
        open: &mut BTreeSet<String>,
        roles: &mut BTreeMap<String, String>,
    ) {
        match entry {
            EscalationEntry::Raised(rec) => {
                open.insert(rec.escalation_id.clone());
                roles.insert(rec.escalation_id.clone(), rec.role.clone());
                self.events
                    .push(escalation_raised_event(&rec, self.sanitize));
            }
            EscalationEntry::Acked(ack) => {
                open.remove(&ack.escalation_id);
                let role = roles
                    .get(&ack.escalation_id)
                    .map_or("operator", String::as_str);
                self.events
                    .push(escalation_acked_event(&ack, role, self.sanitize));
            }
            EscalationEntry::SinkResult(res) => {
                let role = roles
                    .get(&res.escalation_id)
                    .map_or("operator", String::as_str);
                self.events.push(escalation_sink_event(&res, role));
            }
        }
    }

    fn collect_instance_events(
        &mut self,
        registry: &Path,
        role: &str,
        instance: &str,
        generation: Option<u64>,
    ) {
        let path = registry
            .join("instances")
            .join(instance)
            .join("events.jsonl");
        let parsed: Vec<Event> = self.scan_jsonl_lines(&path, "feedback journal", "feedback");
        for ev in parsed {
            self.events.push(feedback_to_trace_event(
                &ev,
                role,
                instance,
                generation,
                self.sanitize,
            ));
        }
    }

    fn scan_jsonl_lines<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &Path,
        label: &str,
        kind_label: &str,
    ) -> Vec<T> {
        let regular = match ensure_regular_if_present(path, label) {
            Ok(flag) => flag,
            Err(err) => {
                self.warnings.push(err);
                return Vec::new();
            }
        };
        if !regular {
            return Vec::new();
        }
        let mut parsed = Vec::new();
        let sanitize = self.sanitize;
        let scan = journal::scan_completed_lines(path, |line_no, raw| {
            match serde_json::from_slice::<T>(raw) {
                Ok(item) => parsed.push(item),
                Err(err) => self.warnings.push(format!(
                    "corrupt {kind_label} line {}:{} ({})",
                    display_path(path, sanitize),
                    line_no,
                    err.classify_label()
                )),
            }
            Ok(())
        });
        self.record_scan_outcome(path, scan);
        parsed
    }

    fn record_scan_outcome(&mut self, path: &Path, scan: Result<bool>) {
        match scan {
            Ok(true) => self.warnings.push(format!(
                "unterminated trailing line in {}",
                display_path(path, self.sanitize)
            )),
            Ok(false) => {}
            Err(err) => self.warnings.push(format!(
                "failed reading {}: {err}",
                display_path(path, self.sanitize)
            )),
        }
    }
}

trait SerdeClassifyExt {
    fn classify_label(&self) -> &'static str;
}

impl SerdeClassifyExt for serde_json::Error {
    fn classify_label(&self) -> &'static str {
        match self.classify() {
            serde_json::error::Category::Io => "io",
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "data",
            serde_json::error::Category::Eof => "eof",
        }
    }
}

fn receipt_to_trace_event(
    rec: &ReceiptRecord,
    role: &str,
    generation: Option<u64>,
    sanitize: bool,
) -> TraceEvent {
    let is_revoked = rec.delivery == DeliveryStatus::TicketRevoked;
    let kind = if is_revoked {
        "ticket_revoked"
    } else {
        "message_receipt"
    };
    let causal_parent = if is_revoked {
        Some(rec.id.clone())
    } else {
        rec.reply_to.clone()
    };
    let phase_rank = if is_revoked { 3 } else { 1 };
    let inst = if role == rec.from || role == rec.to {
        Some(redact_instance(&rec.worker_instance, sanitize))
    } else {
        None
    };
    let detail = format_receipt_detail(rec);
    TraceEvent {
        seq: 0,
        timestamp_ms: rec.recorded_ms,
        kind,
        role: rec.from.clone(),
        host_id: rec.from_host.clone(),
        session_ref: rec
            .from_session_ref
            .as_deref()
            .map(|s| redact_instance(s, sanitize)),
        target_host_id: rec.to_host.clone(),
        target_role: Some(rec.to.clone()),
        target_session_ref: rec
            .to_session_ref
            .as_deref()
            .map(|s| redact_instance(s, sanitize)),
        instance: inst,
        generation,
        message_id: Some(rec.id.clone()),
        reply_to: rec.reply_to.clone(),
        causal_parent,
        delivery: Some(rec.delivery),
        transport: rec.transport.clone(),
        failure_kind: rec.failure_kind.clone(),
        handoff_kind: rec.handoff_kind,
        handoff_verdict: rec.handoff_verdict,
        handoff_verification: rec.handoff_verification,
        event_name: None,
        detail,
        phase_rank,
    }
}

fn format_receipt_detail(rec: &ReceiptRecord) -> String {
    let from = crate::remote::format_endpoint(rec.from_host.as_deref(), &rec.from);
    let to = crate::remote::format_endpoint(rec.to_host.as_deref(), &rec.to);
    let mut parts = format!("{from} -> {to} id={}", rec.id);
    if let Some(tr) = &rec.transport {
        parts.push_str(&format!(" [{tr}]"));
    } else if let Some(fk) = &rec.failure_kind {
        parts.push_str(&format!(" [{fk}]"));
    }
    if let Some(hk) = rec.handoff_kind {
        parts.push_str(&format!(" handoff={hk}"));
    }
    if let Some(hv) = rec.handoff_verification {
        parts.push_str(&format!(" verify={hv}"));
    }
    parts
}

fn feedback_to_trace_event(
    ev: &Event,
    role: &str,
    instance: &str,
    generation: Option<u64>,
    sanitize: bool,
) -> TraceEvent {
    let kind = classify_feedback_kind(&ev.source);
    let summary_part = format_feedback_summary(ev, sanitize);
    let detail = format!("{} ({}){}", ev.event, ev.source, summary_part);
    TraceEvent {
        seq: 0,
        timestamp_ms: ev.received_ms,
        kind,
        role: role.into(),
        host_id: None,
        session_ref: (!ev.native_session_id.is_empty())
            .then(|| redact_instance(&ev.native_session_id, sanitize)),
        target_host_id: None,
        target_role: None,
        target_session_ref: None,
        instance: Some(redact_instance(instance, sanitize)),
        generation,
        message_id: None,
        reply_to: None,
        causal_parent: None,
        delivery: None,
        transport: None,
        failure_kind: None,
        handoff_kind: None,
        handoff_verdict: None,
        handoff_verification: None,
        event_name: Some(ev.event.clone()),
        detail,
        phase_rank: 2,
    }
}

fn escalation_raised_event(rec: &EscalationRecord, sanitize: bool) -> TraceEvent {
    let summary = if sanitize {
        "<redacted-summary>"
    } else {
        rec.summary.as_str()
    };
    let detail = format!(
        "{} [{}] {} | {summary}",
        rec.escalation_id, rec.kind, rec.role
    );
    TraceEvent {
        seq: 0,
        timestamp_ms: rec.recorded_ms,
        kind: "escalation_raised",
        role: rec.role.clone(),
        host_id: None,
        session_ref: None,
        target_host_id: None,
        target_role: None,
        target_session_ref: None,
        instance: rec
            .instance
            .as_deref()
            .map(|i| redact_instance(i, sanitize)),
        generation: None,
        message_id: rec.message_id.clone(),
        reply_to: None,
        causal_parent: rec.message_id.clone(),
        delivery: None,
        transport: None,
        failure_kind: None,
        handoff_kind: None,
        handoff_verdict: None,
        handoff_verification: None,
        event_name: Some(rec.kind.as_str().into()),
        detail,
        phase_rank: 5,
    }
}

fn escalation_acked_event(ack: &AckRecord, role: &str, sanitize: bool) -> TraceEvent {
    let note_part = match ack.note.as_deref() {
        Some(_) if sanitize => " <redacted-note>".to_owned(),
        Some(note) => format!(" {note}"),
        None => String::new(),
    };
    TraceEvent {
        seq: 0,
        timestamp_ms: ack.acked_ms,
        kind: "escalation_acked",
        role: role.to_owned(),
        host_id: None,
        session_ref: None,
        target_host_id: None,
        target_role: None,
        target_session_ref: None,
        instance: None,
        generation: None,
        message_id: None,
        reply_to: None,
        causal_parent: Some(ack.escalation_id.clone()),
        delivery: None,
        transport: None,
        failure_kind: None,
        handoff_kind: None,
        handoff_verdict: None,
        handoff_verification: None,
        event_name: Some("escalation_ack".into()),
        detail: format!("{} acked by {}{note_part}", ack.escalation_id, ack.actor),
        phase_rank: 6,
    }
}

fn escalation_sink_event(res: &SinkResultRecord, role: &str) -> TraceEvent {
    let detail = format!("{} sink={}", res.escalation_id, res.status.as_str());
    TraceEvent {
        seq: 0,
        timestamp_ms: res.attempted_ms,
        kind: "escalation_sink",
        role: role.to_owned(),
        host_id: None,
        session_ref: None,
        target_host_id: None,
        target_role: None,
        target_session_ref: None,
        instance: None,
        generation: None,
        message_id: None,
        reply_to: None,
        causal_parent: Some(res.escalation_id.clone()),
        delivery: None,
        transport: None,
        failure_kind: None,
        handoff_kind: None,
        handoff_verdict: None,
        handoff_verification: None,
        event_name: Some(res.status.as_str().into()),
        detail,
        phase_rank: 5,
    }
}

fn classify_feedback_kind(source: &str) -> &'static str {
    match source {
        "native-hook" => "native_hook",
        "session-rejected" => "session_rejected",
        "hook-rejected" => "hook_rejected",
        "native-hook-unconfirmed" => "forward_unconfirmed",
        _ => "business_report",
    }
}

fn format_feedback_summary(ev: &Event, sanitize: bool) -> String {
    let Some(summary) = ev.summary.as_deref() else {
        return String::new();
    };
    if sanitize {
        return " <redacted-summary>".into();
    }
    format!(" {summary}")
}

fn read_archived_phase(archive_dir: &Path, warnings: &mut Vec<String>) -> String {
    let record_path = archive_dir.join("launch").join("record.json");
    match read_optional_regular_json::<Record>(&record_path, "archived launch record") {
        Ok(Some(rec)) => format!("{:?}", rec.phase),
        Ok(None) => "missing".into(),
        Err(err) => {
            warnings.push(err.to_string());
            "unreadable".into()
        }
    }
}

fn rotation_timestamp_ms(archive_dir: &Path, archived_events: &[TraceEvent]) -> u64 {
    if let Some(max_ts) = archived_events.iter().map(|e| e.timestamp_ms).max() {
        return max_ts.saturating_add(1);
    }
    fs::symlink_metadata(archive_dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn list_rotation_seqs(rotations_dir: &Path) -> std::result::Result<Vec<u64>, String> {
    let Some(meta) = rotation_dir_meta(rotations_dir)? else {
        return Ok(Vec::new());
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(format!(
            "rotations entry is not a real directory: {}",
            rotations_dir.display()
        ));
    }
    collect_numeric_dirs(rotations_dir)
}

fn rotation_dir_meta(rotations_dir: &Path) -> std::result::Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(rotations_dir) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("cannot stat {}: {err}", rotations_dir.display())),
    }
}

fn collect_numeric_dirs(rotations_dir: &Path) -> std::result::Result<Vec<u64>, String> {
    let entries = fs::read_dir(rotations_dir)
        .map_err(|e| format!("cannot read {}: {e}", rotations_dir.display()))?;
    let mut seqs: Vec<u64> = entries
        .flatten()
        .filter_map(|e| parse_numeric_dir_entry(&e))
        .collect();
    seqs.sort_unstable();
    Ok(seqs)
}

fn parse_numeric_dir_entry(entry: &fs::DirEntry) -> Option<u64> {
    let ft = entry.file_type().ok()?;
    if !ft.is_dir() || ft.is_symlink() {
        return None;
    }
    entry.file_name().to_str()?.parse::<u64>().ok()
}

fn has_rejected_flag(registry: &Path, instance: &str) -> bool {
    let flag = registry
        .join("instances")
        .join(instance)
        .join("session-rejected.flag");
    fs::symlink_metadata(flag).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

pub(super) fn read_regular_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    label: &str,
) -> Result<T> {
    let file = crate::fs_util::open_regular_nofollow(path)?;
    let bytes = crate::fs_util::read_bounded(file, MAX_JSON_BYTES, label)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn read_optional_regular_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    label: &str,
) -> Result<Option<T>> {
    if !ensure_regular_if_present(path, label)? {
        return Ok(None);
    }
    let file = crate::fs_util::open_regular_nofollow(path)?;
    let bytes = crate::fs_util::read_bounded(file, MAX_JSON_BYTES, label)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn ensure_regular_if_present(path: &Path, label: &str) -> std::result::Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Err(format!(
            "{label} skipped (symlink/FIFO/non-regular): {}",
            path.display()
        )),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("cannot stat {label} {}: {err}", path.display())),
    }
}

fn redact_instance(instance: &str, sanitize: bool) -> String {
    if !sanitize {
        return instance.to_owned();
    }
    let prefix = instance.get(..8).unwrap_or(instance);
    format!("{prefix}..redacted")
}

fn display_path(path: &Path, sanitize: bool) -> String {
    if sanitize {
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<redacted>")
            .to_owned()
    } else {
        path.display().to_string()
    }
}

/// Deterministically sorts events into monotonic causal order and assigns 1-based `seq`.
pub(super) fn sort_and_number_events(events: &mut [TraceEvent]) {
    events.sort_by(|a, b| {
        a.timestamp_ms
            .cmp(&b.timestamp_ms)
            .then_with(|| a.phase_rank.cmp(&b.phase_rank))
            .then_with(|| a.reply_to.is_some().cmp(&b.reply_to.is_some()))
            .then_with(|| a.role.cmp(&b.role))
            .then_with(|| a.message_id.cmp(&b.message_id))
            .then_with(|| a.kind.cmp(b.kind))
    });
    for (idx, ev) in events.iter_mut().enumerate() {
        ev.seq = idx + 1;
    }
}

/// Groups message receipts and revocations into root-anchored causal chains via `reply_to`.
pub(super) fn build_causal_chains(events: &[TraceEvent]) -> Vec<CausalChain> {
    let mut parent_map: BTreeMap<String, String> = BTreeMap::new();
    for ev in events {
        if let (Some(id), Some(reply)) = (&ev.message_id, &ev.reply_to) {
            parent_map
                .entry(id.clone())
                .or_insert_with(|| reply.clone());
        }
    }
    let mut grouped: BTreeMap<String, ChainAcc> = BTreeMap::new();
    for ev in events {
        if let Some(id) = &ev.message_id {
            let root = resolve_chain_root(id, &parent_map);
            let acc = grouped.entry(root).or_default();
            acc.record(id, ev.delivery);
        }
    }
    grouped
        .into_iter()
        .map(|(root, acc)| acc.into_chain(root))
        .collect()
}

fn resolve_chain_root(start: &str, parent_map: &BTreeMap<String, String>) -> String {
    let mut cur = start;
    let mut hops = 0usize;
    while let Some(parent) = parent_map.get(cur) {
        if parent == cur || hops >= 64 {
            break;
        }
        cur = parent.as_str();
        hops += 1;
    }
    cur.to_owned()
}

#[derive(Default)]
struct ChainAcc {
    ids: Vec<String>,
    seen: BTreeSet<String>,
    had_accepted: bool,
    had_unconfirmed: bool,
    had_revoked: bool,
}

impl ChainAcc {
    fn record(&mut self, id: &str, delivery: Option<DeliveryStatus>) {
        if self.seen.insert(id.to_owned()) {
            self.ids.push(id.to_owned());
        }
        match delivery {
            Some(DeliveryStatus::ChannelAccepted) => self.had_accepted = true,
            Some(DeliveryStatus::Unconfirmed) => self.had_unconfirmed = true,
            Some(DeliveryStatus::TicketRevoked) => self.had_revoked = true,
            _ => {}
        }
    }

    fn into_chain(self, root_message_id: String) -> CausalChain {
        CausalChain {
            root_message_id,
            message_ids: self.ids,
            had_accepted: self.had_accepted,
            had_unconfirmed: self.had_unconfirmed,
            had_revoked: self.had_revoked,
            business_completion: "unknown",
        }
    }
}
