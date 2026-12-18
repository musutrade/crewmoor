//! Minimal per-binding message receipt persistence and read-only ID query (Issue #74).
//!
//! Records only structured delivery facts (never message bodies or raw stderr) in a sibling
//! JSONL log scoped to the binding's exact team and endpoint instances. Queries are strictly
//! read-only: zero writes, zero lock files, zero container/Hook calls, and FIFO-safe.
use super::{Binding, Message, NotStarted, Receipt, SUBMISSION_UNCONFIRMED, SubmissionError};
use crate::{
    Result, config,
    feedback::{journal, model},
    transport::SpawnError,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LOCK_WAIT: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    ChannelAccepted,
    RejectedBeforeSubmit,
    Unconfirmed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptRecord {
    pub recorded_ms: u64,
    pub team: String,
    pub dispatcher_instance: String,
    pub worker_instance: String,
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub delivery: DeliveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct QueryReport {
    pub team: String,
    pub binding: BindingRoles,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub delivery: DeliveryFact,
    pub reply: ReplyFact,
    pub business_completion: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unterminated_trailing_line: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct BindingRoles {
    pub dispatcher: String,
    pub dispatcher_instance: String,
    pub worker: String,
    pub worker_instance: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeliveryFact {
    pub status: &'static str,
    pub summary: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_ms: Option<u64>,
    pub receipts: Vec<ReceiptEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReplyFact {
    pub status: &'static str,
    pub summary: &'static str,
    pub count: usize,
    pub replies: Vec<ReceiptEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReceiptEntry {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub recorded_ms: u64,
    pub delivery: DeliveryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
}

impl From<ReceiptRecord> for ReceiptEntry {
    fn from(record: ReceiptRecord) -> Self {
        Self {
            id: record.id,
            from: record.from,
            to: record.to,
            reply_to: record.reply_to,
            recorded_ms: record.recorded_ms,
            delivery: record.delivery,
            transport: record.transport,
            failure_kind: record.failure_kind,
        }
    }
}

/// Path to the sibling receipt JSONL log associated with `binding_path`.
pub fn log_path(binding_path: &Path) -> Result<PathBuf> {
    sibling_path(binding_path, ".receipts.jsonl")
}

fn lock_path(binding_path: &Path) -> Result<PathBuf> {
    sibling_path(binding_path, ".receipts.lock")
}

fn sibling_path(binding_path: &Path, suffix: &str) -> Result<PathBuf> {
    let parent = binding_path.parent().ok_or("binding parent missing")?;
    let name = binding_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid binding filename")?;
    Ok(parent.join(format!("{name}{suffix}")))
}

/// Persist the minimal delivery fact for one `message::send` attempt under the sibling lock.
/// Skips recording if the message lacks a valid identifier or role names.
pub fn record_outcome(
    binding_path: &Path,
    binding: &Binding,
    message: &Message,
    result: &Result<Receipt<'_>>,
) -> Result<()> {
    let Some(record) = build_record(binding, message, result)? else {
        return Ok(());
    };
    append_record(binding_path, &record)
}

fn build_record(
    binding: &Binding,
    message: &Message,
    result: &Result<Receipt<'_>>,
) -> Result<Option<ReceiptRecord>> {
    if !valid_record_message(message) {
        return Ok(None);
    }
    let (delivery, transport, failure_kind) = classify_outcome(result);
    Ok(Some(ReceiptRecord {
        recorded_ms: now_ms()?,
        team: binding.team.clone(),
        dispatcher_instance: binding.dispatcher.context.instance.clone(),
        worker_instance: binding.worker.context.instance.clone(),
        id: message.id.clone(),
        from: message.from.clone(),
        to: message.to.clone(),
        reply_to: sanitized_reply_to(message),
        delivery,
        transport,
        failure_kind,
    }))
}

fn valid_record_message(message: &Message) -> bool {
    model::identifier(&message.id).is_ok()
        && config::name(&message.from).is_ok()
        && config::name(&message.to).is_ok()
}

fn sanitized_reply_to(message: &Message) -> Option<String> {
    let reply = message.reply_to.as_deref()?;
    if model::identifier(reply).is_ok() && reply != message.id {
        Some(reply.to_owned())
    } else {
        None
    }
}

fn classify_outcome(
    result: &Result<Receipt<'_>>,
) -> (DeliveryStatus, Option<String>, Option<String>) {
    match result {
        Ok(receipt) => (
            DeliveryStatus::ChannelAccepted,
            Some(receipt.transport.into()),
            None,
        ),
        Err(error) => classify_error(error.as_ref()),
    }
}

fn classify_error(
    error: &(dyn std::error::Error + 'static),
) -> (DeliveryStatus, Option<String>, Option<String>) {
    if is_pre_write_refusal(error) {
        return (
            DeliveryStatus::RejectedBeforeSubmit,
            None,
            Some("agent_blocked".into()),
        );
    }
    let text = error.to_string();
    if text.starts_with(SUBMISSION_UNCONFIRMED) {
        return (
            DeliveryStatus::Unconfirmed,
            None,
            Some(classify_unconfirmed(&text).into()),
        );
    }
    (
        DeliveryStatus::RejectedBeforeSubmit,
        None,
        Some(classify_refusal(error, &text).into()),
    )
}

fn is_pre_write_refusal(error: &(dyn std::error::Error + 'static)) -> bool {
    error
        .downcast_ref::<SubmissionError>()
        .and_then(SubmissionError::pre_write_refusal)
        .is_some()
}

const UNCONFIRMED_PATTERNS: &[(&str, &str)] = &[
    ("timed out", "timeout"),
    ("session", "post_submit_identity_changed"),
    ("changed", "post_submit_identity_changed"),
];

fn classify_unconfirmed(text: &str) -> &'static str {
    UNCONFIRMED_PATTERNS
        .iter()
        .find(|&&(needle, _)| text.contains(needle))
        .map_or("submission_unconfirmed", |&(_, kind)| kind)
}

const REFUSAL_PATTERNS: &[(&str, &str)] = &[
    ("corrupt feedback journal", "journal_corrupt"),
    ("session", "session_changed"),
    ("conversation", "session_changed"),
    ("socket", "socket_changed"),
    ("role", "role_invalid"),
    ("message content", "message_invalid"),
    ("reply_to", "message_invalid"),
    ("NUL", "message_invalid"),
    ("ESC[201~", "message_invalid"),
    ("process", "process_or_location_mismatch"),
    ("location", "process_or_location_mismatch"),
    ("core", "process_or_location_mismatch"),
];

fn classify_refusal(error: &(dyn std::error::Error + 'static), text: &str) -> &'static str {
    if error.is::<NotStarted>() {
        return "not_started";
    }
    if error.is::<SpawnError>() {
        return "spawn_failed";
    }
    REFUSAL_PATTERNS
        .iter()
        .find(|&&(needle, _)| text.contains(needle))
        .map_or("rejected_before_submit", |&(_, kind)| kind)
}

fn append_record(binding_path: &Path, record: &ReceiptRecord) -> Result<()> {
    let line = encode_record_line(record)?;
    let (_lock, mut file) = lock_and_open_log(binding_path)?;
    append_line_with(&mut file, &line, |f, b| f.write_all(b))
}

fn lock_and_open_log(binding_path: &Path) -> Result<(File, File)> {
    let lock = acquire_lock(&lock_path(binding_path)?)?;
    let file = open_log_for_append(&log_path(binding_path)?)?;
    Ok((lock, file))
}

fn encode_record_line(record: &ReceiptRecord) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    Ok(line)
}

fn open_log_for_append(path: &Path) -> Result<File> {
    if ensure_regular_if_present(path, "message receipt log")? {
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

fn acquire_lock(path: &Path) -> Result<File> {
    ensure_regular_if_present(path, "message receipt lock")?;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    lock_with_retry(&file, LOCK_WAIT)?;
    Ok(file)
}

fn lock_with_retry(file: &File, wait: Duration) -> Result<()> {
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => return Err(format!("message receipt log is locked: {error}").into()),
        }
    }
}

fn append_line_with(
    file: &mut File,
    line: &[u8],
    write_fn: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    let start_len = file.seek(SeekFrom::End(0))?;
    ensure_newline_boundary(file, start_len)?;
    write_or_rollback(file, start_len, line, write_fn)?;
    file.sync_data()?;
    Ok(())
}

fn write_or_rollback(
    file: &mut File,
    start_len: u64,
    line: &[u8],
    write_fn: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    if let Err(error) = write_fn(file, line) {
        return Err(rollback_write(file, start_len, error));
    }
    Ok(())
}

fn ensure_newline_boundary(file: &mut File, len: u64) -> Result<()> {
    if len == 0 {
        return Ok(());
    }
    if read_last_byte(file, len)? != b'\n' {
        return Err("receipt log ends with an unterminated line; refusing to splice".into());
    }
    Ok(())
}

fn read_last_byte(file: &mut File, len: u64) -> Result<u8> {
    file.seek(SeekFrom::Start(len - 1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    file.seek(SeekFrom::End(0))?;
    Ok(last[0])
}

fn rollback_write(
    file: &mut File,
    start_len: u64,
    write_error: std::io::Error,
) -> Box<dyn std::error::Error> {
    if let Err(rollback_error) = file.set_len(start_len) {
        return format!(
            "receipt log write failed: {write_error}; rollback also failed: {rollback_error}"
        )
        .into();
    }
    write_error.into()
}

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

/// Read a binding file strictly read-only after confirming it is a regular file (FIFO-safe).
pub fn load_binding_readonly(binding_path: &Path) -> Result<Binding> {
    ensure_regular_required(binding_path, "binding")?;
    let bytes = fs::read(binding_path).map_err(|e| format_io_error("binding", binding_path, &e))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| format_json_error("binding", binding_path, &e).into())
}

/// Read-only query by binding and original message ID: zero writes, zero lock files,
/// zero container or Hook calls.
pub fn query(binding_path: &Path, binding: &Binding, message_id: &str) -> Result<QueryReport> {
    model::identifier(message_id)?;
    let path = log_path(binding_path)?;
    let (records, unterminated) = scan_receipt_log(&path, binding)?;
    Ok(build_report(binding, message_id, records, unterminated))
}

fn ensure_regular_required(path: &Path, label: &str) -> Result<()> {
    let meta = fs::metadata(path).map_err(|e| format_io_error(label, path, &e))?;
    require_regular_meta(&meta, path, label)
}

fn ensure_regular_if_present(path: &Path, label: &str) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => require_regular_meta(&meta, path, label).map(|()| true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format_io_error(label, path, &error).into()),
    }
}

fn require_regular_meta(meta: &fs::Metadata, path: &Path, label: &str) -> Result<()> {
    if !meta.is_file() {
        return Err(format!("{label} is not a regular file: {}", path.display()).into());
    }
    Ok(())
}

fn scan_receipt_log(path: &Path, binding: &Binding) -> Result<(Vec<ReceiptRecord>, bool)> {
    if !ensure_regular_if_present(path, "message receipt log")? {
        return Ok((Vec::new(), false));
    }
    let mut records = Vec::new();
    let unterminated = journal::scan_completed_lines(path, |line_no, raw| {
        let record = parse_receipt_line(path, line_no, raw)?;
        if matches_binding(&record, binding) {
            records.push(record);
        }
        Ok(())
    })?;
    Ok((records, unterminated))
}

fn parse_receipt_line(path: &Path, line_no: usize, raw: &[u8]) -> Result<ReceiptRecord> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        format!(
            "corrupt message receipt log {} at line {line_no}: invalid UTF-8",
            path.display()
        )
    })?;
    let record: ReceiptRecord = serde_json::from_str(text).map_err(|e| {
        format!(
            "corrupt message receipt log {} at line {line_no}: {}",
            path.display(),
            json_error_kind(&e)
        )
    })?;
    validate_receipt_record(&record).map_err(|detail| {
        format!(
            "corrupt message receipt log {} at line {line_no}: {detail}",
            path.display()
        )
    })?;
    Ok(record)
}

fn validate_receipt_record(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    if !has_binding_ids(record) || !has_message_ids(record) {
        return Err("missing or invalid team/binding/message identity");
    }
    validate_receipt_reply(record)?;
    validate_receipt_delivery(record)
}

fn has_binding_ids(record: &ReceiptRecord) -> bool {
    !record.team.is_empty()
        && !record.dispatcher_instance.is_empty()
        && !record.worker_instance.is_empty()
}

fn has_message_ids(record: &ReceiptRecord) -> bool {
    model::identifier(&record.id).is_ok()
        && config::name(&record.from).is_ok()
        && config::name(&record.to).is_ok()
}

fn validate_receipt_reply(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    let Some(reply) = record.reply_to.as_deref() else {
        return Ok(());
    };
    if model::identifier(reply).is_err() || reply == record.id {
        return Err("invalid reply_to identifier");
    }
    Ok(())
}

fn validate_receipt_delivery(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    match record.delivery {
        DeliveryStatus::ChannelAccepted => validate_accepted_delivery(record),
        DeliveryStatus::RejectedBeforeSubmit | DeliveryStatus::Unconfirmed => {
            if record.transport.is_some() {
                return Err("non-accepted receipt record must not carry transport");
            }
            Ok(())
        }
    }
}

fn validate_accepted_delivery(record: &ReceiptRecord) -> std::result::Result<(), &'static str> {
    if record.transport.as_deref().is_none_or(str::is_empty) || record.failure_kind.is_some() {
        return Err("channel_accepted record must carry non-empty transport without failure_kind");
    }
    Ok(())
}

fn matches_binding(record: &ReceiptRecord, binding: &Binding) -> bool {
    record.team == binding.team
        && record.dispatcher_instance == binding.dispatcher.context.instance
        && record.worker_instance == binding.worker.context.instance
}

fn build_report(
    binding: &Binding,
    message_id: &str,
    records: Vec<ReceiptRecord>,
    unterminated_trailing_line: bool,
) -> QueryReport {
    let origin: Vec<ReceiptEntry> = records
        .iter()
        .filter(|r| r.id == message_id)
        .cloned()
        .map(ReceiptEntry::from)
        .collect();
    let direction = origin_direction(&origin, binding);
    let replies: Vec<ReceiptEntry> = records
        .into_iter()
        .filter(|r| is_correlated_reply(r, message_id, direction.as_ref()))
        .map(ReceiptEntry::from)
        .collect();
    let (from, to) = split_direction(direction);
    QueryReport {
        team: binding.team.clone(),
        binding: binding_roles(binding),
        message_id: message_id.into(),
        from,
        to,
        delivery: build_delivery_fact(origin),
        reply: build_reply_fact(replies),
        business_completion: "unknown",
        unterminated_trailing_line,
    }
}

fn origin_direction(origin: &[ReceiptEntry], binding: &Binding) -> Option<(String, String)> {
    let chosen = origin
        .iter()
        .rev()
        .find(|entry| is_bound_pair(entry, binding))
        .or_else(|| origin.last())?;
    Some((chosen.from.clone(), chosen.to.clone()))
}

fn is_bound_pair(entry: &ReceiptEntry, binding: &Binding) -> bool {
    let disp = &binding.dispatcher.context.registration.role;
    let work = &binding.worker.context.registration.role;
    (entry.from == *disp && entry.to == *work) || (entry.from == *work && entry.to == *disp)
}

fn binding_roles(binding: &Binding) -> BindingRoles {
    BindingRoles {
        dispatcher: binding.dispatcher.context.registration.role.clone(),
        dispatcher_instance: binding.dispatcher.context.instance.clone(),
        worker: binding.worker.context.registration.role.clone(),
        worker_instance: binding.worker.context.instance.clone(),
    }
}

fn split_direction(direction: Option<(String, String)>) -> (Option<String>, Option<String>) {
    match direction {
        Some((from, to)) => (Some(from), Some(to)),
        None => (None, None),
    }
}

fn is_correlated_reply(
    record: &ReceiptRecord,
    message_id: &str,
    direction: Option<&(String, String)>,
) -> bool {
    let Some((orig_from, orig_to)) = direction else {
        return false;
    };
    is_reply_id_match(record, message_id) && is_opposite_direction(record, orig_from, orig_to)
}

fn is_opposite_direction(record: &ReceiptRecord, orig_from: &str, orig_to: &str) -> bool {
    orig_from != orig_to && record.from == orig_to && record.to == orig_from
}

fn is_reply_id_match(record: &ReceiptRecord, message_id: &str) -> bool {
    record.delivery == DeliveryStatus::ChannelAccepted
        && record.id != message_id
        && record.reply_to.as_deref() == Some(message_id)
}

fn build_delivery_fact(receipts: Vec<ReceiptEntry>) -> DeliveryFact {
    let Some(latest) = receipts.last() else {
        return DeliveryFact {
            status: "no_record",
            summary: "无可用记录（不推断成功或失败）",
            transport: None,
            failure_kind: None,
            recorded_ms: None,
            receipts,
        };
    };
    let (status, summary) = delivery_labels(latest.delivery);
    DeliveryFact {
        status,
        summary,
        transport: latest.transport.clone(),
        failure_kind: latest.failure_kind.clone(),
        recorded_ms: Some(latest.recorded_ms),
        receipts,
    }
}

fn delivery_labels(delivery: DeliveryStatus) -> (&'static str, &'static str) {
    match delivery {
        DeliveryStatus::ChannelAccepted => (
            "channel_accepted",
            "原生通道已接收（不代表已读、执行或完成）",
        ),
        DeliveryStatus::RejectedBeforeSubmit => (
            "rejected_before_submit",
            "提交前明确拒绝（未提交至原生通道）",
        ),
        DeliveryStatus::Unconfirmed => ("unconfirmed", "投递未确认（结果未知，切勿自动重发）"),
    }
}

fn build_reply_fact(replies: Vec<ReceiptEntry>) -> ReplyFact {
    let count = replies.len();
    let (status, summary) = if count > 0 {
        ("found", "已找到关联回复（不代表业务完成或验收通过）")
    } else {
        ("not_found", "未找到关联回复")
    };
    ReplyFact {
        status,
        summary,
        count,
        replies,
    }
}

/// Concise human-readable multi-line rendering for `crewmoor message query --compact`.
pub fn format_query_compact(report: &QueryReport) -> String {
    let mut lines = vec![
        format!(
            "团队 {} · 消息 {} · {}",
            report.team,
            report.message_id,
            format_direction(report)
        ),
        format_delivery_line(&report.delivery),
        format_reply_line(&report.reply),
        format!(
            "业务完成：{}（不从投递或回复推断）",
            report.business_completion
        ),
    ];
    if report.unterminated_trailing_line {
        lines.push("提示：回执日志末尾存在未换行写入中片段，未纳入本次查询".into());
    }
    lines.join("\n")
}

fn format_direction(report: &QueryReport) -> String {
    match (&report.from, &report.to) {
        (Some(from), Some(to)) => format!("{from} → {to}"),
        _ => "方向未知".into(),
    }
}

fn format_delivery_line(delivery: &DeliveryFact) -> String {
    if let Some(transport) = &delivery.transport {
        return format!("投递：{} [{transport}]", delivery.summary);
    }
    if let Some(kind) = &delivery.failure_kind {
        return format!("投递：{} [{kind}]", delivery.summary);
    }
    format!("投递：{}", delivery.summary)
}

fn format_reply_line(reply: &ReplyFact) -> String {
    if reply.replies.is_empty() {
        return format!("回复：{}", reply.summary);
    }
    let items: Vec<String> = reply
        .replies
        .iter()
        .map(|entry| format!("{} ({} → {})", entry.id, entry.from, entry.to))
        .collect();
    format!("回复：{} · {}", reply.summary, items.join(", "))
}

fn format_io_error(label: &str, path: &Path, error: &std::io::Error) -> String {
    format!("{label} {} I/O error ({:?})", path.display(), error.kind())
}

fn format_json_error(label: &str, path: &Path, error: &serde_json::Error) -> String {
    format!("{label} {} {}", path.display(), json_error_kind(error))
}

fn json_error_kind(error: &serde_json::Error) -> String {
    format!(
        "invalid JSON ({:?} at line {} column {})",
        error.classify(),
        error.line(),
        error.column()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_line_with_rolls_back_on_partial_write_and_rejects_unterminated_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binding.json.receipts.jsonl");
        let mut file = open_log_for_append(&path).unwrap();
        append_line_with(&mut file, b"{\"ok\":1}\n", |f, b| f.write_all(b)).unwrap();
        let err = append_line_with(&mut file, b"{\"ok\":2}\n", |f, b| {
            f.write_all(&b[..4])?;
            Err(std::io::Error::other("simulated ENOSPC"))
        })
        .unwrap_err();
        assert!(err.to_string().contains("simulated ENOSPC"));
        assert_eq!(fs::read(&path).unwrap(), b"{\"ok\":1}\n");

        fs::write(&path, b"{\"partial\":true").unwrap();
        let mut reopened = open_log_for_append(&path).unwrap();
        let splice_err =
            append_line_with(&mut reopened, b"{\"next\":1}\n", |f, b| f.write_all(b)).unwrap_err();
        assert!(splice_err.to_string().contains("unterminated"));
        assert_eq!(fs::read(&path).unwrap(), b"{\"partial\":true");
    }

    #[test]
    fn classify_helpers_cover_not_started_spawn_and_unconfirmed_variants() {
        let not_started: Box<dyn std::error::Error> = NotStarted.into();
        assert_eq!(classify_refusal(not_started.as_ref(), ""), "not_started");
        let spawn = crate::transport::output_piped(
            &mut std::process::Command::new("/nonexistent/crewmoor-missing-bin"),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert_eq!(classify_refusal(spawn.as_ref(), ""), "spawn_failed");
        assert_eq!(classify_unconfirmed("timed out"), "timeout");
        assert_eq!(
            classify_unconfirmed("session changed"),
            "post_submit_identity_changed"
        );
        assert_eq!(classify_unconfirmed("eof"), "submission_unconfirmed");
    }
}
