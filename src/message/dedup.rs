//! Verifiable receiver-side `(binding_id, message_id)` accepted-intake idempotency ledger (Issue #155).
//!
//! Stores append-only acceptance facts under `<feedback_registry>/instances/<recipient_instance>/intake-ledger.jsonl`
//! protected by advisory lock `intake-ledger.lock`, ensuring duplicate delivery of the same
//! `(binding_id, message_id)` is accepted at most once across controllable receiver entrypoints.

use super::{Binding, Message};
use crate::{
    Result,
    authority::sha256::Sha256,
    feedback::{journal, model},
    fs_util,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const LEDGER_FILENAME: &str = "intake-ledger.jsonl";
const LOCK_FILENAME: &str = "intake-ledger.lock";
const LOCK_WAIT: Duration = Duration::from_millis(200);
const MAX_LEDGER_BYTES: u64 = 16 * 1024 * 1024;

/// Canonical deterministic identifier for one bound `(team, dispatcher_instance, worker_instance)` pair.
pub fn binding_id(binding: &Binding) -> String {
    format!(
        "{}:{}:{}",
        binding.team, binding.dispatcher.context.instance, binding.worker.context.instance
    )
}

/// Deterministic SHA-256 hex digest of a message's business payload fields
/// (`from`, `to`, `reply_to`, `content`, `handoff`) for resend conflict detection.
pub fn payload_sha256(message: &Message) -> Result<String> {
    let canonical = serde_json::json!({
        "from": message.from,
        "to": message.to,
        "reply_to": message.reply_to,
        "content": message.content,
        "handoff": message.handoff,
    });
    let bytes = serde_json::to_vec(&canonical)?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hasher.finalize_hex())
}

/// One append-only accepted-intake record keyed by `(binding_id, message_id)`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IntakeLedgerEntry {
    pub recorded_ms: u64,
    pub binding_id: String,
    pub message_id: String,
    pub channel: String,
    pub session_id: String,
    pub payload_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
}

/// Result of attempting to commit `(binding_id, message_id)` to the receiver intake ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    Accepted,
    AlreadyAccepted(IntakeLedgerEntry),
}

/// Path to `intake-ledger.jsonl` for one recipient instance.
pub fn ledger_path(registry: &Path, recipient_instance: &str) -> Result<PathBuf> {
    Ok(model::instance_dir(registry, recipient_instance)?.join(LEDGER_FILENAME))
}

fn lock_path(registry: &Path, recipient_instance: &str) -> Result<PathBuf> {
    Ok(model::instance_dir(registry, recipient_instance)?.join(LOCK_FILENAME))
}

/// Atomically check-and-commit `(binding_id, message_id)` under the recipient instance's ledger lock.
/// Guarantees at-most-once acceptance across concurrent deliveries.
pub fn commit_accepted(
    registry: &Path,
    recipient_instance: &str,
    entry: IntakeLedgerEntry,
) -> Result<CommitOutcome> {
    validate_entry(&entry)?;
    let path = ledger_path(registry, recipient_instance)?;
    let _lock = fs_util::acquire_advisory_lock(
        &lock_path(registry, recipient_instance)?,
        LOCK_WAIT,
        "intake ledger lock",
    )?;
    append_if_absent(&path, &entry)
}

fn append_if_absent(path: &Path, entry: &IntakeLedgerEntry) -> Result<CommitOutcome> {
    let mut file = open_ledger_for_append(path)?;
    if let Some(existing) = find_in_ledger(path, &entry.binding_id, &entry.message_id)? {
        return Ok(CommitOutcome::AlreadyAccepted(existing));
    }
    let line = encode_line(entry)?;
    append_line(path, &mut file, &line)?;
    Ok(CommitOutcome::Accepted)
}

/// Strictly zero-write, lock-free, FIFO-safe lookup for `(binding_id, message_id)`.
pub fn is_accepted(
    registry: &Path,
    recipient_instance: &str,
    binding_id: &str,
    message_id: &str,
) -> Result<Option<IntakeLedgerEntry>> {
    let path = ledger_path(registry, recipient_instance)?;
    find_in_ledger(&path, binding_id, message_id)
}

fn validate_entry(entry: &IntakeLedgerEntry) -> Result<()> {
    if entry.binding_id.is_empty() || entry.session_id.is_empty() || entry.channel.is_empty() {
        return Err("intake ledger entry missing binding_id, channel, or session_id".into());
    }
    model::identifier(&entry.message_id)?;
    Ok(())
}

fn find_in_ledger(
    path: &Path,
    binding_id: &str,
    message_id: &str,
) -> Result<Option<IntakeLedgerEntry>> {
    if !is_regular_nofollow_optional(path)? {
        return Ok(None);
    }
    let mut found: Option<IntakeLedgerEntry> = None;
    let _ = journal::scan_completed_lines(path, |line_no, raw| {
        let entry = parse_line(path, line_no, raw)?;
        if found.is_none() && entry.binding_id == binding_id && entry.message_id == message_id {
            found = Some(entry);
        }
        Ok(())
    })?;
    Ok(found)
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
            "intake ledger is not a regular file (symlink/FIFO rejected): {}",
            path.display()
        )
        .into());
    }
    Ok(true)
}

fn parse_line(path: &Path, line_no: usize, raw: &[u8]) -> Result<IntakeLedgerEntry> {
    let text = std::str::from_utf8(raw).map_err(|_| {
        format!(
            "corrupt intake ledger {} at line {line_no}: invalid UTF-8",
            path.display()
        )
    })?;
    serde_json::from_str(text).map_err(|e| {
        format!(
            "corrupt intake ledger {} at line {line_no}: {e}",
            path.display()
        )
        .into()
    })
}

fn open_ledger_for_append(path: &Path) -> Result<File> {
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

fn encode_line(entry: &IntakeLedgerEntry) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    Ok(line)
}

fn append_line(path: &Path, file: &mut File, line: &[u8]) -> Result<()> {
    let start_len = reconcile_tail(path, file)?;
    file.seek(SeekFrom::Start(start_len))?;
    if let Err(err) = file.write_all(line) {
        let _ = file.set_len(start_len);
        return Err(err.into());
    }
    file.sync_data()?;
    Ok(())
}

fn reconcile_tail(path: &Path, file: &mut File) -> Result<u64> {
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 || read_last_byte(file, len)? == b'\n' {
        return Ok(len);
    }
    quarantine_tail(path, file)
}

fn quarantine_tail(path: &Path, file: &mut File) -> Result<u64> {
    file.seek(SeekFrom::Start(0))?;
    let all = fs_util::read_bounded(&mut *file, MAX_LEDGER_BYTES, "intake ledger")?;
    let complete = all.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let fragment = &all[complete..];
    let quarantine = quarantine_path(path)?;
    fs_util::write_new_atomic_synced(&quarantine, fragment)?;
    file.set_len(complete as u64)?;
    file.sync_all()?;
    Ok(complete as u64)
}

fn quarantine_path(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().ok_or("intake ledger parent missing")?;
    let ms = now_ms()?;
    let id = uuid::Uuid::new_v4().simple();
    Ok(parent.join(format!("{LEDGER_FILENAME}.quarantine.{ms}.{id}.frag")))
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
