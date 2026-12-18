//! Explicit quarantine and repair for corrupt feedback journals (Issue #61).
use super::{
    journal::{Event, journal_path, now, strip_line_ending},
    model,
};
use crate::Result;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

struct LineSlice<'a> {
    raw: &'a [u8],
    body: &'a [u8],
    terminated: bool,
}

enum Fragment {
    SplicedPrefix {
        line: usize,
        raw: Vec<u8>,
        recovered_bytes: usize,
        recovered_event: String,
    },
    CorruptLine {
        line: usize,
        raw: Vec<u8>,
    },
    UnterminatedTail {
        line: usize,
        raw: Vec<u8>,
    },
}

#[derive(Default)]
struct RepairPlan {
    repaired: Vec<u8>,
    unchanged: usize,
    recovered: usize,
    fragments: Vec<Fragment>,
}

/// Explicitly inspect, quarantine corrupt fragments/tails, recover verbatim spliced complete
/// events, and atomically replace + fsync `events.jsonl` under `operation.lock`.
/// Never modifies `context.json`, `native-session.json`, `session-rejected.flag`, or bindings.
pub fn repair(registry: &Path, instance: &str) -> Result<Value> {
    let _context = model::load(registry, instance)?;
    let root = model::instance_dir(registry, instance)?;
    let _lock = crate::record::Lock::acquire(&root, Duration::from_millis(100))?;
    repair_locked(&root)
}

/// Quarantine raw bytes of an unterminated trailing fragment before the next normal append.
pub(super) fn quarantine_partial_tail(root: &Path, tail: &[u8]) -> Result<PathBuf> {
    let dir = root.join("quarantine");
    model::private_dir(&dir)?;
    let name = format!(
        "partial-tail-{}-{}.raw",
        now()?,
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let path = dir.join(name);
    crate::fs_util::write_new_atomic_synced(&path, tail)?;
    Ok(path)
}

fn repair_locked(root: &Path) -> Result<Value> {
    let journal = journal_path(root);
    let raw = read_optional_bytes(&journal)?;
    let plan = analyze_journal(&raw);
    apply_plan(root, &journal, &raw, plan)
}

fn read_optional_bytes(path: &Path) -> Result<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn analyze_journal(raw: &[u8]) -> RepairPlan {
    let mut plan = RepairPlan::default();
    for (index, slice) in split_physical_lines(raw).into_iter().enumerate() {
        classify_line(&mut plan, index + 1, slice);
    }
    plan
}

fn split_physical_lines(raw: &[u8]) -> Vec<LineSlice<'_>> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < raw.len() {
        let slice = next_physical_line(raw, start);
        start += slice.raw.len();
        out.push(slice);
    }
    out
}

fn next_physical_line(raw: &[u8], start: usize) -> LineSlice<'_> {
    let rest = &raw[start..];
    match rest.iter().position(|b| *b == b'\n') {
        Some(pos) => {
            let line = &rest[..=pos];
            LineSlice {
                raw: line,
                body: strip_line_ending(line),
                terminated: true,
            }
        }
        None => LineSlice {
            raw: rest,
            body: rest,
            terminated: false,
        },
    }
}

fn classify_line(plan: &mut RepairPlan, line_no: usize, slice: LineSlice<'_>) {
    if !slice.terminated {
        plan.fragments.push(Fragment::UnterminatedTail {
            line: line_no,
            raw: slice.raw.to_vec(),
        });
        return;
    }
    if parse_valid_event(slice.body).is_some() {
        plan.repaired.extend_from_slice(slice.raw);
        plan.unchanged += 1;
        return;
    }
    classify_corrupt_line(plan, line_no, slice.body);
}

fn classify_corrupt_line(plan: &mut RepairPlan, line_no: usize, body: &[u8]) {
    if let Some((prefix, tail, event)) = recover_spliced_tail(body) {
        plan.repaired.extend_from_slice(tail);
        plan.repaired.push(b'\n');
        plan.recovered += 1;
        plan.fragments.push(Fragment::SplicedPrefix {
            line: line_no,
            raw: prefix.to_vec(),
            recovered_bytes: tail.len(),
            recovered_event: event.event,
        });
    } else {
        plan.fragments.push(Fragment::CorruptLine {
            line: line_no,
            raw: body.to_vec(),
        });
    }
}

fn recover_spliced_tail(body: &[u8]) -> Option<(&[u8], &[u8], Event)> {
    for idx in 1..body.len() {
        if body[idx] == b'{'
            && let Some(event) = parse_valid_event(&body[idx..])
        {
            return Some((&body[..idx], &body[idx..], event));
        }
    }
    None
}

fn parse_valid_event(bytes: &[u8]) -> Option<Event> {
    let event: Event = serde_json::from_slice(bytes).ok()?;
    let valid_shape = !event.source.is_empty()
        && !event.event.is_empty()
        && (event.native.is_object() || event.native.is_null());
    valid_shape.then_some(event)
}

fn apply_plan(root: &Path, journal: &Path, raw: &[u8], plan: RepairPlan) -> Result<Value> {
    if plan.fragments.is_empty() {
        return Ok(clean_report(journal, raw.len(), plan.unchanged));
    }
    commit_repair(root, journal, raw, plan)
}

fn clean_report(journal: &Path, bytes: usize, unchanged: usize) -> Value {
    json!({
        "journal": journal,
        "repaired": false,
        "quarantine_dir": Value::Null,
        "original_backup": Value::Null,
        "original_bytes": bytes,
        "repaired_bytes": bytes,
        "unchanged_records": unchanged,
        "recovered_records": 0,
        "quarantined_fragments": [],
    })
}

fn commit_repair(root: &Path, journal: &Path, raw: &[u8], plan: RepairPlan) -> Result<Value> {
    let report = write_quarantine_bundle(root, journal, raw, &plan)?;
    crate::fs_util::replace_atomic(root, "events.jsonl", &plan.repaired, true)?;
    Ok(report)
}

fn write_quarantine_bundle(
    root: &Path,
    journal: &Path,
    raw: &[u8],
    plan: &RepairPlan,
) -> Result<Value> {
    let qdir = create_quarantine_dir(root)?;
    let backup = qdir.join("original-events.jsonl");
    crate::fs_util::write_new_atomic_synced(&backup, raw)?;
    let entries = write_fragments(&qdir, &plan.fragments)?;
    let report = build_repair_report(journal, &qdir, &backup, raw.len(), plan, entries);
    write_report_file(&qdir, &report)?;
    Ok(report)
}

fn write_report_file(qdir: &Path, report: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)?;
    crate::fs_util::write_new_atomic_synced(&qdir.join("report.json"), &bytes)
}

fn create_quarantine_dir(root: &Path) -> Result<PathBuf> {
    let parent = root.join("quarantine");
    model::private_dir(&parent)?;
    let dir = parent.join(format!(
        "repair-{}-{}",
        now()?,
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    model::private_dir(&dir)?;
    Ok(dir)
}

fn write_fragments(qdir: &Path, fragments: &[Fragment]) -> Result<Vec<Value>> {
    let mut entries = Vec::with_capacity(fragments.len());
    for fragment in fragments {
        entries.push(write_fragment(qdir, fragment)?);
    }
    Ok(entries)
}

fn write_fragment(qdir: &Path, fragment: &Fragment) -> Result<Value> {
    let (line, kind, raw, recovered_bytes, recovered_event) = fragment_fields(fragment);
    let raw_file = qdir.join(format!("line-{line}.raw"));
    crate::fs_util::write_new_atomic_synced(&raw_file, raw)?;
    Ok(json!({
        "line": line,
        "kind": kind,
        "raw_file": raw_file,
        "raw_bytes": raw.len(),
        "recovered_bytes": recovered_bytes,
        "recovered_event": recovered_event,
    }))
}

fn fragment_fields(
    fragment: &Fragment,
) -> (usize, &'static str, &[u8], Option<usize>, Option<&str>) {
    match fragment {
        Fragment::SplicedPrefix {
            line,
            raw,
            recovered_bytes,
            recovered_event,
        } => (
            *line,
            "spliced-prefix",
            raw,
            Some(*recovered_bytes),
            Some(recovered_event.as_str()),
        ),
        Fragment::CorruptLine { line, raw } => (*line, "corrupt-line", raw, None, None),
        Fragment::UnterminatedTail { line, raw } => (*line, "unterminated-tail", raw, None, None),
    }
}

fn build_repair_report(
    journal: &Path,
    qdir: &Path,
    backup: &Path,
    original_bytes: usize,
    plan: &RepairPlan,
    entries: Vec<Value>,
) -> Value {
    json!({
        "journal": journal,
        "repaired": true,
        "quarantine_dir": qdir,
        "original_backup": backup,
        "original_bytes": original_bytes,
        "repaired_bytes": plan.repaired.len(),
        "unchanged_records": plan.unchanged,
        "recovered_records": plan.recovered,
        "quarantined_fragments": entries,
    })
}
