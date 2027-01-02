//! Platform-agnostic Operator Escalation Queue (`escalations.jsonl`) and one-shot Sink (Issue #155).
//!
//! Append-only local escalation log co-located with `TEAM_DIR` (or standalone binding directory),
//! with deterministic open-`dedup_key` deduplication, append-only explicit `ack`, zero-write
//! lock-free read-only queries, and strictly failure-isolated one-shot external command sinks.

pub mod cli;
pub mod sink;

use crate::{
    Result, config,
    feedback::{journal, model},
    fs_util,
    message::Binding,
    team::Team,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const LOG_FILENAME: &str = "escalations.jsonl";
const LOCK_FILENAME: &str = "escalations.lock";
const LOCK_WAIT: Duration = Duration::from_millis(200);
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SUMMARY_CHARS: usize = 512;
const MAX_DEDUP_KEY_LEN: usize = 256;
pub const DEFAULT_SINK_TIMEOUT_MS: u64 = 5_000;
pub const MIN_SINK_TIMEOUT_MS: u64 = 100;
pub const MAX_SINK_TIMEOUT_MS: u64 = 30_000;

/// Structured operator escalation category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationKind {
    SessionRejected,
    UnconfirmedDelivery,
    OpencodePermission,
    OpencodeForm,
    OrcaPromptBlocked,
    DeliveryBlocker,
}

impl EscalationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionRejected => "session_rejected",
            Self::UnconfirmedDelivery => "unconfirmed_delivery",
            Self::OpencodePermission => "opencode_permission",
            Self::OpencodeForm => "opencode_form",
            Self::OrcaPromptBlocked => "orca_prompt_blocked",
            Self::DeliveryBlocker => "delivery_blocker",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "session_rejected" | "session-rejected" => Ok(Self::SessionRejected),
            "unconfirmed_delivery" | "unconfirmed" => Ok(Self::UnconfirmedDelivery),
            "opencode_permission" => Ok(Self::OpencodePermission),
            "opencode_form" => Ok(Self::OpencodeForm),
            "orca_prompt_blocked" | "agent_prompt_blocked" => Ok(Self::OrcaPromptBlocked),
            "delivery_blocker" => Ok(Self::DeliveryBlocker),
            other => Err(format!("unknown escalation kind: {other}").into()),
        }
    }
}

impl fmt::Display for EscalationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Pluggable one-shot external command sink declared explicitly in Schema v2 team config.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EscalationSinkConfig {
    Command {
        argv: Vec<String>,
        #[serde(default = "default_sink_timeout_ms")]
        timeout_ms: u64,
    },
}

fn default_sink_timeout_ms() -> u64 {
    DEFAULT_SINK_TIMEOUT_MS
}

impl EscalationSinkConfig {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Command { argv, timeout_ms } => validate_command_sink(argv, *timeout_ms),
        }
    }
}

fn validate_command_sink(argv: &[String], timeout_ms: u64) -> Result<()> {
    let Some(program) = argv.first() else {
        return Err("escalation_sink.argv must not be empty".into());
    };
    if program.trim().is_empty() || program.starts_with('-') {
        return Err("escalation_sink.argv[0] must be a non-empty command name or path".into());
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err("escalation_sink.argv must not contain NUL bytes".into());
    }
    if !(MIN_SINK_TIMEOUT_MS..=MAX_SINK_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(format!(
            "escalation_sink.timeout_ms must be in {MIN_SINK_TIMEOUT_MS}..={MAX_SINK_TIMEOUT_MS}"
        )
        .into());
    }
    Ok(())
}

/// Structured outcome of one bounded external sink invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SinkDeliveryStatus {
    Delivered,
    Failed,
    TimedOut,
    SpawnError,
}

impl SinkDeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::SpawnError => "spawn_error",
        }
    }
}

/// One newly raised escalation record appended to `escalations.jsonl`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EscalationRecord {
    pub escalation_id: String,
    pub recorded_ms: u64,
    pub team: String,
    pub kind: EscalationKind,
    pub dedup_key: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub summary: String,
    pub detail: Value,
}

/// Explicit append-only operator acknowledgment of an open escalation.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AckRecord {
    pub escalation_id: String,
    pub acked_ms: u64,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Append-only audit record capturing one-shot external sink delivery outcome.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SinkResultRecord {
    pub escalation_id: String,
    pub attempted_ms: u64,
    pub status: SinkDeliveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Tagged append-only entry stored per line in `escalations.jsonl`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "entry", rename_all = "snake_case", deny_unknown_fields)]
pub enum EscalationEntry {
    Raised(EscalationRecord),
    Acked(AckRecord),
    SinkResult(SinkResultRecord),
}

/// Materialized view of one escalation assembled by replaying `escalations.jsonl`.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct EscalationView {
    pub escalation_id: String,
    pub recorded_ms: u64,
    pub team: String,
    pub kind: EscalationKind,
    pub dedup_key: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub summary: String,
    pub detail: Value,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack: Option<AckRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sink_deliveries: Vec<SinkResultRecord>,
}

/// Read-only query report for `crewmoor escalation list/query`.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct EscalationReport {
    pub team_dir: PathBuf,
    pub total: usize,
    pub open_count: usize,
    pub acked_count: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unterminated_trailing_line: bool,
    pub escalations: Vec<EscalationView>,
}

/// Inputs for raising an escalation.
#[derive(Clone, Debug)]
pub struct RaiseInput {
    pub team: String,
    pub kind: EscalationKind,
    pub dedup_key: String,
    pub role: String,
    pub instance: Option<String>,
    pub message_id: Option<String>,
    pub summary: String,
    pub detail: Value,
}

/// Outcome of [`raise`]: either newly persisted (with optional sink result) or deduplicated.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RaiseOutcome {
    Raised {
        record: Box<EscalationRecord>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sink_result: Option<SinkResultRecord>,
    },
    Deduplicated {
        existing_escalation_id: String,
        dedup_key: String,
    },
}

/// Path to `escalations.jsonl` inside a team or store directory.
pub fn log_path(dir: &Path) -> PathBuf {
    dir.join(LOG_FILENAME)
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join(LOCK_FILENAME)
}

/// Raise one escalation with deterministic open-`dedup_key` deduplication and optional
/// failure-isolated one-shot external sink delivery.
pub fn raise(
    dir: &Path,
    input: RaiseInput,
    sink_cfg: Option<&EscalationSinkConfig>,
) -> Result<RaiseOutcome> {
    validate_raise_input(&input)?;
    let raised = persist_if_not_open(dir, input)?;
    let RaiseOutcome::Raised { record, .. } = raised else {
        return Ok(raised);
    };
    let sink_result = dispatch_and_record_sink(dir, &record, sink_cfg);
    Ok(RaiseOutcome::Raised {
        record,
        sink_result,
    })
}

fn persist_if_not_open(dir: &Path, input: RaiseInput) -> Result<RaiseOutcome> {
    let log = log_path(dir);
    let (_lock, mut file) = lock_and_open_log(dir, &log)?;
    let state = replay_existing_locked(&log)?;
    if let Some(existing_id) = state.open_by_dedup.get(&input.dedup_key) {
        return Ok(RaiseOutcome::Deduplicated {
            existing_escalation_id: existing_id.clone(),
            dedup_key: input.dedup_key,
        });
    }
    let record = build_escalation_record(input)?;
    let line = encode_entry_line(&EscalationEntry::Raised(record.clone()))?;
    append_line(&log, &mut file, &line)?;
    Ok(RaiseOutcome::Raised {
        record: Box::new(record),
        sink_result: None,
    })
}

fn build_escalation_record(input: RaiseInput) -> Result<EscalationRecord> {
    Ok(EscalationRecord {
        escalation_id: format!("esc-{}", uuid::Uuid::new_v4().simple()),
        recorded_ms: now_ms()?,
        team: input.team,
        kind: input.kind,
        dedup_key: input.dedup_key,
        role: input.role,
        instance: input.instance,
        message_id: input.message_id,
        summary: input.summary,
        detail: input.detail,
    })
}

fn dispatch_and_record_sink(
    dir: &Path,
    record: &EscalationRecord,
    sink_cfg: Option<&EscalationSinkConfig>,
) -> Option<SinkResultRecord> {
    let cfg = sink_cfg?;
    let outcome = sink::deliver(cfg, record);
    if let Err(err) = append_sink_result(dir, &outcome) {
        eprintln!(
            "crewmoor warning: failed to append escalation sink outcome for {}: {err}",
            record.escalation_id
        );
    }
    Some(outcome)
}

fn append_sink_result(dir: &Path, outcome: &SinkResultRecord) -> Result<()> {
    let log = log_path(dir);
    let (_lock, mut file) = lock_and_open_log(dir, &log)?;
    let line = encode_entry_line(&EscalationEntry::SinkResult(outcome.clone()))?;
    append_line(&log, &mut file, &line)
}

/// Append an explicit operator acknowledgment for an existing open escalation.
pub fn ack(
    dir: &Path,
    escalation_id: &str,
    actor: &str,
    note: Option<String>,
) -> Result<AckRecord> {
    validate_ack_args(escalation_id, actor, note.as_deref())?;
    append_ack_record(dir, escalation_id, actor, note)
}

fn validate_ack_args(escalation_id: &str, actor: &str, note: Option<&str>) -> Result<()> {
    model::identifier(escalation_id)?;
    validate_single_line(actor, "actor", 64)?;
    if let Some(text) = note {
        validate_single_line(text, "note", MAX_SUMMARY_CHARS)?;
    }
    Ok(())
}

fn append_ack_record(
    dir: &Path,
    escalation_id: &str,
    actor: &str,
    note: Option<String>,
) -> Result<AckRecord> {
    let log = log_path(dir);
    let (_lock, mut file) = lock_and_open_log(dir, &log)?;
    let state = replay_existing_locked(&log)?;
    ensure_ackable(&state, escalation_id)?;
    let record = AckRecord {
        escalation_id: escalation_id.to_owned(),
        acked_ms: now_ms()?,
        actor: actor.to_owned(),
        note,
    };
    let line = encode_entry_line(&EscalationEntry::Acked(record.clone()))?;
    append_line(&log, &mut file, &line)?;
    Ok(record)
}

fn ensure_ackable(state: &ReplayState, escalation_id: &str) -> Result<()> {
    let Some(view) = state.views.get(escalation_id) else {
        return Err(format!("escalation not found: {escalation_id}").into());
    };
    if view.ack.is_some() {
        return Err(format!("escalation already acknowledged: {escalation_id}").into());
    }
    Ok(())
}

/// Strictly zero-write, lock-free, FIFO-safe read-only query of `escalations.jsonl`.
pub fn list(dir: &Path, pending_only: bool) -> Result<EscalationReport> {
    let (entries, unterminated) = read_entries_readonly(dir)?;
    let state = replay_entries(entries);
    let total = state.order.len();
    let open_count = state.open_by_dedup.len();
    let acked_count = total.saturating_sub(open_count);
    let escalations = collect_views(state, pending_only);
    Ok(EscalationReport {
        team_dir: dir.to_path_buf(),
        total,
        open_count,
        acked_count,
        unterminated_trailing_line: unterminated,
        escalations,
    })
}

fn collect_views(mut state: ReplayState, pending_only: bool) -> Vec<EscalationView> {
    state
        .order
        .into_iter()
        .filter_map(|id| state.views.remove(&id))
        .filter(|view| !pending_only || view.status == "open")
        .collect()
}

/// Tolerant read-only pending escalation summary for `team status` (zero writes, zero locks).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingCountsReport {
    pub total_open: usize,
    pub by_role: BTreeMap<String, usize>,
    pub warnings: Vec<String>,
}

/// Strictly zero-write pending escalation counts that skip corrupt lines rather than hiding
/// valid open escalations, surfacing any corrupt/unterminated/unreadable issues in `warnings`.
pub fn pending_counts_tolerant_readonly(dir: &Path) -> PendingCountsReport {
    let path = log_path(dir);
    let mut warnings = Vec::new();
    let entries = scan_entries_tolerant(&path, &mut warnings);
    let (total_open, by_role) = count_open_by_role(replay_entries(entries));
    PendingCountsReport {
        total_open,
        by_role,
        warnings,
    }
}

fn scan_entries_tolerant(path: &Path, warnings: &mut Vec<String>) -> Vec<EscalationEntry> {
    match is_regular_nofollow_optional(path) {
        Ok(false) => return Vec::new(),
        Err(err) => {
            warnings.push(err.to_string());
            return Vec::new();
        }
        Ok(true) => {}
    }
    let mut entries = Vec::new();
    let scan = journal::scan_completed_lines(path, |line_no, raw| {
        match parse_entry_line(path, line_no, raw) {
            Ok(entry) => entries.push(entry),
            Err(err) => warnings.push(err.to_string()),
        }
        Ok(())
    });
    record_tolerant_scan_outcome(path, scan, warnings);
    entries
}

fn record_tolerant_scan_outcome(path: &Path, scan: Result<bool>, warnings: &mut Vec<String>) {
    match scan {
        Ok(true) => warnings.push(format!("unterminated trailing line in {}", path.display())),
        Ok(false) => {}
        Err(err) => warnings.push(format!("failed reading {}: {err}", path.display())),
    }
}

fn count_open_by_role(state: ReplayState) -> (usize, BTreeMap<String, usize>) {
    let mut by_role: BTreeMap<String, usize> = BTreeMap::new();
    let mut total = 0usize;
    for view in state.views.values() {
        if view.status == "open" {
            total += 1;
            *by_role.entry(view.role.clone()).or_insert(0) += 1;
        }
    }
    (total, by_role)
}

/// Strictly zero-write pending escalation counts `(total_open, per_role_open)` for `team status`.
pub fn pending_counts_readonly(dir: &Path) -> Result<(usize, BTreeMap<String, usize>)> {
    let (entries, _) = read_entries_readonly(dir)?;
    Ok(count_open_by_role(replay_entries(entries)))
}

/// Strictly zero-write, symlink-safe, FIFO-safe scan of completed entries in `escalations.jsonl`.
pub fn read_entries_readonly(dir: &Path) -> Result<(Vec<EscalationEntry>, bool)> {
    let path = log_path(dir);
    if !is_regular_nofollow_optional(&path)? {
        return Ok((Vec::new(), false));
    }
    let mut entries = Vec::new();
    let unterminated = journal::scan_completed_lines(&path, |line_no, raw| {
        entries.push(parse_entry_line(&path, line_no, raw)?);
        Ok(())
    })?;
    Ok((entries, unterminated))
}

/// Best-effort emit escalation from a binding operation (never fails or reverses primary action).
pub fn emit_for_binding(binding_path: &Path, binding: &Binding, input: RaiseInput) {
    let (dir, sink) = resolve_team_target(binding_path, binding);
    if let Err(err) = raise(&dir, input, sink.as_ref()) {
        eprintln!(
            "crewmoor warning: failed to record escalation in {}: {err}",
            dir.display()
        );
    }
}

/// Best-effort emit escalation for a bound worker instance (e.g. session-rejected or OpenCode SSE).
pub fn emit_for_worker_instance(registry: &Path, instance: &str, input: RaiseInput) {
    let Ok(Some(binding_ref)) = model::load_binding_ref(registry, instance) else {
        return;
    };
    let Ok(binding) = crate::message::receipt::load_binding_readonly(&binding_ref.binding) else {
        return;
    };
    emit_for_binding(&binding_ref.binding, &binding, input);
}

fn resolve_team_target(
    binding_path: &Path,
    binding: &Binding,
) -> (PathBuf, Option<EscalationSinkConfig>) {
    if let Some(team_cfg_path) = &binding.config.team_config
        && let Some(team_dir) = team_cfg_path.parent()
    {
        let sink = load_team_sink_readonly(team_cfg_path);
        return (team_dir.to_path_buf(), sink);
    }
    let fallback = binding_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    (fallback, None)
}

/// Load optional `escalation_sink` from `team.json` strictly read-only.
pub fn load_team_sink_readonly(team_json_path: &Path) -> Option<EscalationSinkConfig> {
    let bytes =
        fs_util::read_regular_bounded_optional(team_json_path, 1_048_576, "team.json").ok()??;
    let team: Team = serde_json::from_slice(&bytes).ok()?;
    team.escalation_sink
}

/// Format a concise human-readable report for `--compact`.
pub fn format_list_compact(report: &EscalationReport) -> String {
    if report.escalations.is_empty() {
        return format!(
            "无匹配升级记录（总计 {}，待审 {}，已确认 {}）",
            report.total, report.open_count, report.acked_count
        );
    }
    let mut lines = vec![format!(
        "升级队列：总计 {} · 待审 {} · 已确认 {}",
        report.total, report.open_count, report.acked_count
    )];
    for view in &report.escalations {
        lines.push(format_view_line(view));
    }
    lines.join("\n")
}

fn format_view_line(view: &EscalationView) -> String {
    let msg = view
        .message_id
        .as_deref()
        .map_or_else(String::new, |id| format!(" msg={id}"));
    let sink = view
        .sink_deliveries
        .last()
        .map_or_else(String::new, |s| format!(" sink={}", s.status.as_str()));
    format!(
        "  [{}] {} role={} kind={}{}{} | {}",
        view.status, view.escalation_id, view.role, view.kind, msg, sink, view.summary
    )
}

#[derive(Default)]
struct ReplayState {
    order: Vec<String>,
    seen: BTreeSet<String>,
    views: BTreeMap<String, EscalationView>,
    open_by_dedup: BTreeMap<String, String>,
}

fn replay_entries(entries: Vec<EscalationEntry>) -> ReplayState {
    let mut state = ReplayState::default();
    for entry in entries {
        apply_entry(&mut state, entry);
    }
    state
}

fn apply_entry(state: &mut ReplayState, entry: EscalationEntry) {
    match entry {
        EscalationEntry::Raised(rec) => apply_raised(state, rec),
        EscalationEntry::Acked(ack) => apply_acked(state, ack),
        EscalationEntry::SinkResult(res) => apply_sink_result(state, res),
    }
}

fn apply_raised(state: &mut ReplayState, rec: EscalationRecord) {
    let id = rec.escalation_id.clone();
    let dedup = rec.dedup_key.clone();
    if state.seen.insert(id.clone()) {
        state.order.push(id.clone());
    }
    state.open_by_dedup.insert(dedup, id.clone());
    state.views.insert(id, view_from_record(rec));
}

fn view_from_record(rec: EscalationRecord) -> EscalationView {
    EscalationView {
        escalation_id: rec.escalation_id,
        recorded_ms: rec.recorded_ms,
        team: rec.team,
        kind: rec.kind,
        dedup_key: rec.dedup_key,
        role: rec.role,
        instance: rec.instance,
        message_id: rec.message_id,
        summary: rec.summary,
        detail: rec.detail,
        status: "open",
        ack: None,
        sink_deliveries: Vec::new(),
    }
}

fn apply_acked(state: &mut ReplayState, ack: AckRecord) {
    if let Some(view) = state.views.get_mut(&ack.escalation_id) {
        view.status = "acked";
        if state.open_by_dedup.get(&view.dedup_key).map(String::as_str)
            == Some(ack.escalation_id.as_str())
        {
            state.open_by_dedup.remove(&view.dedup_key);
        }
        view.ack = Some(ack);
    }
}

fn apply_sink_result(state: &mut ReplayState, res: SinkResultRecord) {
    if let Some(view) = state.views.get_mut(&res.escalation_id) {
        view.sink_deliveries.push(res);
    }
}

fn validate_raise_input(input: &RaiseInput) -> Result<()> {
    config::name(&input.team)?;
    config::name(&input.role)?;
    validate_dedup_key(&input.dedup_key)?;
    validate_single_line(&input.summary, "summary", MAX_SUMMARY_CHARS)?;
    if let Some(ref msg_id) = input.message_id {
        model::identifier(msg_id)?;
    }
    Ok(())
}

fn validate_dedup_key(key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > MAX_DEDUP_KEY_LEN
        || key.trim() != key
        || key.chars().any(char::is_control)
    {
        return Err(
            "escalation dedup_key must be 1..=256 non-control chars without edge whitespace".into(),
        );
    }
    Ok(())
}

fn validate_single_line(text: &str, label: &str, max_chars: usize) -> Result<()> {
    if text.trim().is_empty()
        || text.chars().count() > max_chars
        || text.chars().any(char::is_control)
    {
        return Err(
            format!("escalation {label} must be 1..={max_chars} non-control characters").into(),
        );
    }
    Ok(())
}

fn replay_existing_locked(log: &Path) -> Result<ReplayState> {
    if !is_regular_nofollow_optional(log)? {
        return Ok(ReplayState::default());
    }
    let mut entries = Vec::new();
    let _ = journal::scan_completed_lines(log, |line_no, raw| {
        entries.push(parse_entry_line(log, line_no, raw)?);
        Ok(())
    })?;
    Ok(replay_entries(entries))
}

fn is_regular_nofollow_optional(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure_regular_meta(path, &meta),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn ensure_regular_meta(path: &Path, meta: &fs::Metadata) -> Result<bool> {
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "escalation log is not a regular file (symlink/FIFO rejected): {}",
            path.display()
        )
        .into());
    }
    Ok(true)
}

fn parse_entry_line(path: &Path, line_no: usize, raw: &[u8]) -> Result<EscalationEntry> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        format!(
            "corrupt escalation log {} at line {line_no}: invalid UTF-8",
            path.display()
        )
    })?;
    serde_json::from_str(text).map_err(|e| {
        format!(
            "corrupt escalation log {} at line {line_no}: {e}",
            path.display()
        )
        .into()
    })
}

fn lock_and_open_log(dir: &Path, log: &Path) -> Result<(File, File)> {
    let lock = fs_util::acquire_advisory_lock(&lock_path(dir), LOCK_WAIT, "escalation lock")?;
    let file = open_log_for_append(log)?;
    Ok((lock, file))
}

fn open_log_for_append(path: &Path) -> Result<File> {
    if is_regular_nofollow_optional(path)? {
        return Ok(OpenOptions::new().read(true).write(true).open(path)?);
    }
    Ok(OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?)
}

fn encode_entry_line(entry: &EscalationEntry) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    Ok(line)
}

fn append_line(path: &Path, file: &mut File, line: &[u8]) -> Result<()> {
    let start_len = reconcile_unterminated_tail(path, file)?;
    file.seek(SeekFrom::Start(start_len))?;
    if let Err(err) = file.write_all(line) {
        let _ = file.set_len(start_len);
        return Err(err.into());
    }
    file.sync_data()?;
    Ok(())
}

fn reconcile_unterminated_tail(path: &Path, file: &mut File) -> Result<u64> {
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 || read_last_byte(file, len)? == b'\n' {
        return Ok(len);
    }
    quarantine_tail(path, file)
}

fn quarantine_tail(path: &Path, file: &mut File) -> Result<u64> {
    let all = read_full_log(file)?;
    let complete = all.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    write_quarantine_fragment(path, &all[complete..])?;
    truncate_and_sync(file, complete as u64)
}

fn read_full_log(file: &mut File) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    fs_util::read_bounded(&mut *file, MAX_LOG_BYTES, "escalation log")
}

fn write_quarantine_fragment(path: &Path, fragment: &[u8]) -> Result<()> {
    let quarantine = quarantine_path(path)?;
    fs_util::write_new_atomic_synced(&quarantine, fragment)
}

fn truncate_and_sync(file: &mut File, len: u64) -> Result<u64> {
    file.set_len(len)?;
    file.sync_all()?;
    Ok(len)
}

fn quarantine_path(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or("escalation log parent missing")?;
    let ms = now_ms()?;
    let id = uuid::Uuid::new_v4().simple();
    Ok(parent.join(format!("{LOG_FILENAME}.quarantine.{ms}.{id}.frag")))
}

fn read_last_byte(file: &mut File, len: u64) -> Result<u8> {
    file.seek(SeekFrom::Start(len - 1))?;
    let mut buf = [0u8; 1];
    file.read_exact(&mut buf)?;
    file.seek(SeekFrom::End(0))?;
    Ok(buf[0])
}

pub(crate) fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}
