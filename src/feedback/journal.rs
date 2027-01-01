use super::{Context, model};
use crate::Result;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Event {
    pub received_ms: u64,
    pub source: String,
    pub event: String,
    pub native_session_id: String,
    pub native: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}
pub const REJECTED: &str = "session-rejected";
pub const HOOK_REJECTED: &str = "hook-rejected";
pub(super) const REJECTED_MARKER: &str = "session-rejected.flag";
/// What one append wrote while holding the journal lock.
pub enum Appended {
    Recorded(Event),
    /// The session differed; only this rejection notice was written.
    Rejected(Event),
    /// Input was refused; this sanitized notice establishes no session and is not a halt.
    Refused,
}

pub(crate) fn journal_path(root: &Path) -> PathBuf {
    root.join("events.jsonl")
}

pub(crate) fn strip_line_ending(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    bytes.strip_suffix(b"\r").unwrap_or(bytes)
}

pub(crate) fn corrupt_line_error(path: &Path, line_no: usize, detail: &str) -> String {
    format!(
        "corrupt feedback journal {} at line {line_no}: {detail}; session state unknown; run `crewmoor feedback repair REGISTRY INSTANCE` to quarantine/recover",
        path.display()
    )
}

pub(crate) fn utf8_journal_line<'a>(path: &Path, line_no: usize, raw: &'a [u8]) -> Result<&'a str> {
    std::str::from_utf8(raw)
        .map_err(|error| corrupt_line_error(path, line_no, &error.to_string()).into())
}

pub(crate) fn parse_journal_line<T: DeserializeOwned>(
    path: &Path,
    line_no: usize,
    raw: &[u8],
) -> Result<T> {
    let text = utf8_journal_line(path, line_no, raw)?;
    serde_json::from_str(text)
        .map_err(|error| corrupt_line_error(path, line_no, &error.to_string()).into())
}

pub(crate) fn parse_validated_event(path: &Path, line_no: usize, raw: &[u8]) -> Result<Event> {
    let event: Event = parse_journal_line(path, line_no, raw)?;
    validate_event_shape(&event).map_err(|detail| corrupt_line_error(path, line_no, detail))?;
    Ok(event)
}

pub(crate) fn validate_event_shape(event: &Event) -> std::result::Result<(), &'static str> {
    if !has_valid_event_fields(event) {
        return Err("missing event source/name or invalid native field");
    }
    if event.source == REJECTED {
        validate_rejection_from(&event.native)?;
    }
    Ok(())
}

fn has_valid_event_fields(event: &Event) -> bool {
    !event.source.is_empty()
        && !event.event.is_empty()
        && (event.native.is_object() || event.native.is_null())
}

fn validate_rejection_from(native: &Value) -> std::result::Result<(), &'static str> {
    match native.get("from").and_then(Value::as_str) {
        Some(from) if !from.is_empty() => Ok(()),
        _ => Err("session-rejected record missing string native.from"),
    }
}

pub(crate) fn is_hook_rejection(event: &Event) -> bool {
    event.source == REJECTED
        && event.native.get("from").and_then(Value::as_str) == Some("native-hook")
}

/// Stream completed (`\n`-terminated) lines from `path` without taking any lock.
/// Returns `Ok(true)` if an unterminated trailing fragment exists at EOF.
pub(crate) fn scan_completed_lines(
    path: &Path,
    mut visit: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<bool> {
    let Some(file) = open_optional_read(path)? else {
        return Ok(false);
    };
    scan_reader(BufReader::new(file), &mut visit)
}

fn open_optional_read(path: &Path) -> Result<Option<fs::File>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn scan_reader(
    mut reader: impl BufRead,
    visit: &mut impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<bool> {
    let mut buf = Vec::new();
    let mut line_no = 0usize;
    while let Some(terminated) = read_next_line(&mut reader, &mut buf)? {
        if !terminated {
            return Ok(true);
        }
        line_no += 1;
        visit(line_no, strip_line_ending(&buf))?;
    }
    Ok(false)
}

fn read_next_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<Option<bool>> {
    buf.clear();
    let read = reader.read_until(b'\n', buf)?;
    if read == 0 {
        return Ok(None);
    }
    Ok(Some(buf.ends_with(b"\n")))
}

pub fn append(registry: &Path, context: &Context, event: &Event, enroll: bool) -> Result<()> {
    match record(registry, context, event, enroll)? {
        Appended::Recorded(_) => Ok(()),
        Appended::Rejected(_) => {
            Err("native session differs; feedback not associated; rejection recorded".into())
        }
        Appended::Refused => Err("native Hook refused; rejection recorded".into()),
    }
}

pub fn record(registry: &Path, context: &Context, event: &Event, enroll: bool) -> Result<Appended> {
    record_with_writer(registry, context, event, enroll, &mut |file, bytes| {
        file.write_all(bytes)
    })
}

pub(crate) fn has_rejected_marker(registry: &Path, context: &Context) -> bool {
    model::instance_dir(registry, &context.instance)
        .is_ok_and(|root| root.join(REJECTED_MARKER).exists())
}

/// Record one event with a caller-supplied write step (for bounded short-write/ENOSPC testing).
pub fn record_with_writer(
    registry: &Path,
    context: &Context,
    event: &Event,
    enroll: bool,
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<Appended> {
    let root = model::instance_dir(registry, &context.instance)?;
    let _lock = crate::record::Lock::acquire(&root, std::time::Duration::from_millis(100))?;
    record_locked(&root, context, event, enroll, write_fn)
}

fn record_locked(
    root: &Path,
    context: &Context,
    event: &Event,
    enroll: bool,
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<Appended> {
    model::identifier(&event.native_session_id)?;
    if let Some(expected) = differing(root, context, &event.native_session_id)? {
        return record_rejection_with(root, event, &expected, write_fn);
    }
    write_associated(root, context, event, enroll, write_fn)
}

fn write_associated(
    root: &Path,
    context: &Context,
    event: &Event,
    enroll: bool,
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<Appended> {
    bind(root, context, &event.native_session_id, enroll)?;
    write_event_with(root, event, write_fn)?;
    Ok(Appended::Recorded(event.clone()))
}

fn record_rejection_with(
    root: &Path,
    event: &Event,
    expected: &str,
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<Appended> {
    // On regular files, persist the halt marker before writing so ENOSPC cannot leave dispatch
    // open; on streams (e.g. FIFO tests), write first so the concurrent reader opens the stream.
    let notice = rejection(event, expected)?;
    let stream = is_non_regular_existing(&journal_path(root));
    if !stream {
        mark_hook_rejection(root, event);
    }
    write_event_with(root, &notice, write_fn)?;
    if stream {
        mark_hook_rejection(root, event);
    }
    Ok(Appended::Rejected(notice))
}

fn mark_hook_rejection(root: &Path, event: &Event) {
    if event.source == "native-hook" {
        let _ = ensure_rejected_marker(root);
    }
}

fn ensure_rejected_marker(root: &Path) -> Result<()> {
    let flag = root.join(REJECTED_MARKER);
    if let Err(error) = model::write_new(&flag, b"1")
        && !flag.exists()
    {
        return Err(error);
    }
    Ok(())
}

/// Mark the instance halted via `session-rejected.flag` without needing the journal lock.
pub(crate) fn mark_rejected(registry: &Path, context: &Context) -> Result<()> {
    let root = model::instance_dir(registry, &context.instance)?;
    ensure_rejected_marker(&root)
}

/// Append a fact about this callback's own forward, outside any session association.
pub fn note(registry: &Path, instance: &str, event: &Event) -> Result<()> {
    let root = model::instance_dir(registry, instance)?;
    let _lock = crate::record::Lock::acquire(&root, std::time::Duration::from_millis(100))?;
    write_event(&root, event)
}

pub fn refuse(registry: &Path, instance: &str, event: &str, reason: &str) -> Result<Appended> {
    let notice = Event {
        received_ms: now()?,
        source: HOOK_REJECTED.into(),
        event: event.into(),
        native_session_id: String::new(),
        native: json!({"reason":reason}),
        summary: None,
    };
    note(registry, instance, &notice)?;
    Ok(Appended::Refused)
}

fn write_event(root: &Path, event: &Event) -> Result<()> {
    write_event_with(root, event, &mut |file, bytes| file.write_all(bytes))
}

fn write_event_with(
    root: &Path,
    event: &Event,
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(event)?;
    bytes.push(b'\n');
    let path = journal_path(root);
    if is_non_regular_existing(&path) {
        return append_stream(&path, &bytes, write_fn);
    }
    let mut file = open_journal_rw(&path)?;
    let start_len = reconcile_unterminated_tail(root, &path, &mut file)?;
    commit_bytes(&mut file, start_len, &bytes, write_fn)
}

fn is_non_regular_existing(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| !meta.is_file())
}

fn append_stream(
    path: &Path,
    bytes: &[u8],
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    let mut file = fs::OpenOptions::new().append(true).open(path)?;
    write_fn(&mut file, bytes).map_err(|e| format!("feedback journal append failed: {e}").into())
}

fn open_journal_rw(path: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?)
}

fn reconcile_unterminated_tail(root: &Path, path: &Path, file: &mut fs::File) -> Result<u64> {
    let len = file.metadata()?.len();
    if len == 0 || ends_with_newline(file, len)? {
        return Ok(len);
    }
    apply_unterminated_tail(root, path, file)
}

fn ends_with_newline(file: &mut fs::File, len: u64) -> Result<bool> {
    file.seek(SeekFrom::Start(len - 1))?;
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte)?;
    Ok(byte[0] == b'\n')
}

fn apply_unterminated_tail(root: &Path, path: &Path, file: &mut fs::File) -> Result<u64> {
    let (all, complete) = read_journal_with_tail(file)?;
    let plan = super::repair::plan_unterminated_tail(&all[complete..])?;
    ensure_tail_safe(root, path, &plan)?;
    quarantine_tail_if_needed(root, plan.unrecovered.as_deref())?;
    rewrite_tail_boundary(root, path, file, &all[..complete], &plan.recovered_bytes)
}

fn ensure_tail_safe(root: &Path, path: &Path, plan: &super::repair::TailPlan) -> Result<()> {
    if plan.blocks_without_flag && !root.join(REJECTED_MARKER).exists() {
        return Err(format!(
            "refusing to truncate unterminated feedback journal tail in {}: fragment may contain session-rejected halt evidence without session-rejected.flag; run `crewmoor feedback repair REGISTRY INSTANCE` to inspect",
            path.display()
        )
        .into());
    }
    Ok(())
}

fn quarantine_tail_if_needed(root: &Path, raw: Option<&[u8]>) -> Result<()> {
    if let Some(bytes) = raw {
        super::repair::quarantine_partial_tail(root, bytes)?;
    }
    Ok(())
}

fn rewrite_tail_boundary(
    root: &Path,
    path: &Path,
    file: &mut fs::File,
    prefix: &[u8],
    recovered: &[u8],
) -> Result<u64> {
    if recovered.is_empty() {
        return truncate_tail(file, prefix.len() as u64);
    }
    replace_tail_with_recovered(root, path, file, prefix, recovered)
}

fn truncate_tail(file: &mut fs::File, len: u64) -> Result<u64> {
    file.set_len(len)?;
    file.sync_all()?;
    Ok(len)
}

fn replace_tail_with_recovered(
    root: &Path,
    path: &Path,
    file: &mut fs::File,
    prefix: &[u8],
    recovered: &[u8],
) -> Result<u64> {
    let mut updated = Vec::with_capacity(prefix.len() + recovered.len());
    updated.extend_from_slice(prefix);
    updated.extend_from_slice(recovered);
    crate::fs_util::replace_atomic(root, "events.jsonl", &updated, true)?;
    *file = open_journal_rw(path)?;
    Ok(updated.len() as u64)
}

fn read_journal_with_tail(file: &mut fs::File) -> Result<(Vec<u8>, usize)> {
    file.seek(SeekFrom::Start(0))?;
    let all = crate::fs_util::read_bounded(
        file,
        super::repair::MAX_JOURNAL_BYTES,
        "feedback journal",
    )?;
    let complete = last_newline_end(&all);
    Ok((all, complete))
}

fn last_newline_end(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |end| end + 1)
}

fn commit_bytes(
    file: &mut fs::File,
    start_len: u64,
    bytes: &[u8],
    write_fn: &mut impl FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    file.seek(SeekFrom::Start(start_len))?;
    if let Err(error) = write_fn(file, bytes) {
        return Err(append_failure(file, start_len, error).into());
    }
    Ok(())
}

fn append_failure(file: &mut fs::File, start_len: u64, write_error: std::io::Error) -> String {
    match rollback_partial_write(file, start_len) {
        Ok(()) => format!("feedback journal append failed: {write_error}"),
        Err(rollback) => format!(
            "feedback journal append failed ({write_error}); rollback to {start_len} bytes also failed ({rollback})"
        ),
    }
}

fn rollback_partial_write(file: &mut fs::File, start_len: u64) -> std::io::Result<()> {
    if file.metadata()?.len() > start_len {
        file.set_len(start_len)?;
    }
    Ok(())
}

/// The already associated session when the incoming one differs from it.
fn differing(root: &Path, context: &Context, session: &str) -> Result<Option<String>> {
    let known = stored(root)?.or_else(|| context.registration.native_session_id.clone());
    Ok(known.filter(|expected| expected != session))
}

fn rejection(event: &Event, expected: &str) -> Result<Event> {
    Ok(Event {
        received_ms: now()?,
        source: REJECTED.into(),
        event: event.event.clone(),
        native_session_id: event.native_session_id.clone(),
        native: json!({"source":event.native.get("source"),"from":event.source,
            "associated_session":expected}),
        summary: None,
    })
}

fn stored(root: &Path) -> Result<Option<String>> {
    match fs::read(root.join("native-session.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Session established by the Agent's own SessionStart, or the explicit registration.
pub fn registered_session(registry: &Path, context: &Context) -> Result<Option<String>> {
    let root = model::instance_dir(registry, &context.instance)?;
    Ok(stored(&root)?.or_else(|| context.registration.native_session_id.clone()))
}

/// Refuse when the Agent's own Hook already reported a different session for this
/// instance. Read-only: the association is kept and the new session is never adopted.
/// Takes no lock, so a concurrent Hook append is never refused because of this check.
pub fn require_unchanged(registry: &Path, context: &Context) -> Result<()> {
    let root = model::instance_dir(registry, &context.instance)?;
    if root.join(REJECTED_MARKER).exists() || has_hook_rejection(&journal_path(&root))? {
        return Err("Hook reported a changed native session; team halted, binding kept".into());
    }
    Ok(())
}

fn has_hook_rejection(path: &Path) -> Result<bool> {
    let mut changed = false;
    scan_completed_lines(path, |line_no, raw| {
        let event = parse_validated_event(path, line_no, raw)?;
        changed |= is_hook_rejection(&event);
        Ok(())
    })?;
    Ok(changed)
}

fn bind(root: &Path, context: &Context, session: &str, enroll: bool) -> Result<()> {
    let path = root.join("native-session.json");
    if path.exists() {
        return Ok(());
    }
    enroll_session(&path, context, session, enroll)
}

fn check_session(expected: &str, actual: &str) -> Result<()> {
    if expected != actual {
        return Err("native session differs; feedback not associated".into());
    }
    Ok(())
}

fn enroll_session(path: &Path, context: &Context, session: &str, enroll: bool) -> Result<()> {
    if let Some(expected) = &context.registration.native_session_id {
        check_session(expected, session)?;
    } else if !enroll {
        return Err("native session unknown; wait for associated SessionStart".into());
    }
    model::write_new(path, &serde_json::to_vec(session)?)
}

/// Latest native Hook event the Agent reported for `session`.
pub(crate) fn latest_native_event(
    registry: &Path,
    instance: &str,
    session: &str,
) -> Result<Option<Event>> {
    let path = journal_path(&model::instance_dir(registry, instance)?);
    let mut latest = None;
    scan_completed_lines(&path, |line_no, raw| {
        let event = parse_validated_event(&path, line_no, raw)?;
        if matches_native_session(&event, session) {
            latest = Some(event);
        }
        Ok(())
    })?;
    Ok(latest)
}

fn matches_native_session(event: &Event, session: &str) -> bool {
    event.source == "native-hook" && event.native_session_id == session
}

/// Time of the latest completed idle native Hook `Stop` the Agent reported for `session`.
pub(crate) fn latest_idle_stop(
    registry: &Path,
    instance: &str,
    session: &str,
) -> Result<Option<u64>> {
    let path = journal_path(&model::instance_dir(registry, instance)?);
    let mut latest = None;
    scan_completed_lines(&path, |line_no, raw| {
        let event = parse_validated_event(&path, line_no, raw)?;
        if is_idle_native_stop(&event, session) {
            latest = Some(event.received_ms);
        }
        Ok(())
    })?;
    Ok(latest)
}

fn is_idle_native_stop(event: &Event, session: &str) -> bool {
    event.source == "native-hook"
        && event.event == "Stop"
        && event.native_session_id == session
        && !super::is_non_idle_stop(event)
}

pub fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

pub fn show(registry: &Path, instance: &str) -> Result<Value> {
    let context = model::load(registry, instance)?;
    let root = model::instance_dir(registry, instance)?;
    let _lock = crate::record::Lock::acquire(&root, std::time::Duration::from_millis(100))?;
    let events = read_events(&root)?;
    let last_hook = events.iter().rev().find(|e| {
        matches!(
            e.source.as_str(),
            "native-hook" | "native-api" | "native-sse"
        )
    });
    let last_report = events.iter().rev().find(|e| e.source.ends_with("-report"));
    let rejected = events.iter().rev().find(|e| e.source == REJECTED);
    let hook_rejected = events.iter().rev().find(|e| e.source == HOOK_REJECTED);
    Ok(
        json!({"context":context,"agent_state":"unknown","latest_native_event":last_hook,
        "latest_business_report":last_report,"latest_session_rejection":rejected,
        "latest_hook_rejection":hook_rejected,"events":events}),
    )
}

fn read_events(root: &Path) -> Result<Vec<Event>> {
    let path = journal_path(root);
    let mut events = Vec::new();
    let mut count = 0usize;
    let has_tail = scan_completed_lines(&path, |line_no, raw| {
        count = line_no;
        events.push(parse_validated_event(&path, line_no, raw)?);
        Ok(())
    })?;
    if has_tail {
        return Err(corrupt_line_error(&path, count + 1, "unterminated trailing line").into());
    }
    Ok(events)
}
