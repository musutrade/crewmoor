use super::{Context, model};
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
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
const REJECTED_MARKER: &str = "session-rejected.flag";
/// What one append wrote while holding the journal lock.
pub enum Appended {
    Recorded(Event),
    /// The session differed; only this rejection notice was written.
    Rejected(Event),
    /// Input was refused; this sanitized notice establishes no session and is not a halt.
    Refused,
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
    let root = model::instance_dir(registry, &context.instance)?;
    let _lock = crate::record::Lock::acquire(&root, std::time::Duration::from_millis(100))?;
    model::identifier(&event.native_session_id)?;
    if let Some(expected) = differing(&root, context, &event.native_session_id)? {
        return record_rejection(&root, event, &expected);
    }
    bind(&root, context, &event.native_session_id, enroll)?;
    write_event(&root, event)?;
    Ok(Appended::Recorded(event.clone()))
}
fn record_rejection(root: &Path, event: &Event, expected: &str) -> Result<Appended> {
    // Team halts: record only the minimal notice fact, never adopt the new session.
    let notice = rejection(event, expected)?;
    write_event(root, &notice)?;
    if event.source == "native-hook" {
        let _ = model::write_new(&root.join(REJECTED_MARKER), b"1");
    }
    Ok(Appended::Rejected(notice))
}
/// Mark the instance halted via `session-rejected.flag` without needing the journal lock.
pub(crate) fn mark_rejected(registry: &Path, context: &Context) -> Result<()> {
    let root = model::instance_dir(registry, &context.instance)?;
    let flag = root.join(REJECTED_MARKER);
    if let Err(error) = model::write_new(&flag, b"1")
        && !flag.exists()
    {
        return Err(error);
    }
    Ok(())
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
    let mut bytes = serde_json::to_vec(event)?;
    bytes.push(b'\n');
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(root.join("events.jsonl"))?
        .write_all(&bytes)?;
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
#[derive(Deserialize)]
struct LineCheck {
    source: String,
    #[serde(default)]
    native: NativeFrom,
}
#[derive(Default, Deserialize)]
struct NativeFrom {
    from: Option<String>,
}
pub fn require_unchanged(registry: &Path, context: &Context) -> Result<()> {
    let root = model::instance_dir(registry, &context.instance)?;
    if root.join(REJECTED_MARKER).exists() || has_hook_rejection(&completed_bytes(&root)?)? {
        return Err("Hook reported a changed native session; team halted, binding kept".into());
    }
    Ok(())
}
fn has_hook_rejection(bytes: &[u8]) -> Result<bool> {
    let mut changed = false;
    for line in std::str::from_utf8(bytes)?.lines() {
        let entry: LineCheck = serde_json::from_str(line)?;
        changed |= entry.source == REJECTED && entry.native.from.as_deref() == Some("native-hook");
    }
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
    let root = model::instance_dir(registry, instance)?;
    let bytes = completed_bytes(&root)?;
    find_latest_native(std::str::from_utf8(&bytes)?, session)
}
fn find_latest_native(text: &str, session: &str) -> Result<Option<Event>> {
    for line in text.lines().rev() {
        if let Some(event) = parse_native_for_session(line, session)? {
            return Ok(Some(event));
        }
    }
    Ok(None)
}
fn parse_native_for_session(line: &str, session: &str) -> Result<Option<Event>> {
    if !line.contains("\"native-hook\"") || !line.contains(session) {
        return Ok(None);
    }
    let event: Event = serde_json::from_str(line)?;
    Ok((event.source == "native-hook" && event.native_session_id == session).then_some(event))
}
/// Time of the latest completed idle native Hook `Stop` the Agent reported for `session`.
pub(crate) fn latest_idle_stop(
    registry: &Path,
    instance: &str,
    session: &str,
) -> Result<Option<u64>> {
    let root = model::instance_dir(registry, instance)?;
    let bytes = completed_bytes(&root)?;
    for line in std::str::from_utf8(&bytes)?.lines().rev() {
        if !is_stop_candidate(line, session) {
            continue;
        }
        let event: Event = serde_json::from_str(line)?;
        if is_idle_native_stop(&event, session) {
            return Ok(Some(event.received_ms));
        }
    }
    Ok(None)
}
fn is_stop_candidate(line: &str, session: &str) -> bool {
    line.contains("\"native-hook\"") && line.contains("\"Stop\"") && line.contains(session)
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
/// Snapshot of fully appended bytes: an unterminated last line is an append still in
/// progress and is left for the next read.
fn completed_bytes(root: &Path) -> Result<Vec<u8>> {
    let mut bytes = match fs::read(root.join("events.jsonl")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let complete = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |end| end + 1);
    bytes.truncate(complete);
    Ok(bytes)
}
fn read_events(root: &Path) -> Result<Vec<Event>> {
    match fs::read_to_string(root.join("events.jsonl")) {
        Ok(text) => text
            .lines()
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}
