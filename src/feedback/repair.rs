//! Explicit quarantine and repair for corrupt feedback journals (Issue #61).
use super::{
    journal::{
        Event, REJECTED, REJECTED_MARKER, is_hook_rejection, journal_path, now, strip_line_ending,
        validate_event_shape,
    },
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

type ParsedEvent<'a> = (&'a [u8], Event);

struct LineSplit<'a> {
    recovered: Vec<ParsedEvent<'a>>,
    unrecovered: Option<&'a [u8]>,
}

enum Fragment {
    SplicedPrefix {
        line: usize,
        raw: Vec<u8>,
        recovered_bytes: usize,
        recovered_events: Vec<String>,
    },
    SplicedBoundary {
        line: usize,
        recovered_bytes: usize,
        recovered_events: Vec<String>,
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

impl Fragment {
    fn unrecovered_rejection_line(&self) -> Option<usize> {
        let (line, raw) = match self {
            Self::SplicedPrefix { line, raw, .. }
            | Self::CorruptLine { line, raw }
            | Self::UnterminatedTail { line, raw } => (*line, raw.as_slice()),
            Self::SplicedBoundary { .. } => return None,
        };
        has_top_level_rejection_source(raw).then_some(line)
    }
}

pub(super) struct TailPlan {
    pub recovered_bytes: Vec<u8>,
    pub unrecovered: Option<Vec<u8>>,
    pub blocks_without_flag: bool,
}

pub(super) fn plan_unterminated_tail(tail: &[u8]) -> TailPlan {
    let split = split_spliced_line(strip_line_ending(tail));
    let mut recovered_bytes = Vec::new();
    let mut has_hook_rejection = false;
    for (slice, event) in split.recovered {
        recovered_bytes.extend_from_slice(slice);
        recovered_bytes.push(b'\n');
        has_hook_rejection |= is_hook_rejection(&event);
    }
    let blocks_without_flag = !has_hook_rejection
        && split
            .unrecovered
            .is_some_and(has_top_level_rejection_source);
    TailPlan {
        recovered_bytes,
        unrecovered: split.unrecovered.map(ToOwned::to_owned),
        blocks_without_flag,
    }
}

#[derive(Default)]
struct RepairPlan {
    repaired: Vec<u8>,
    unchanged: usize,
    recovered: usize,
    has_hook_rejection: bool,
    fragments: Vec<Fragment>,
}

impl RepairPlan {
    fn keep_intact(&mut self, raw: &[u8], event: &Event) {
        self.repaired.extend_from_slice(raw);
        self.unchanged += 1;
        self.has_hook_rejection |= is_hook_rejection(event);
    }

    fn record_recovered(&mut self, recovered: Vec<ParsedEvent<'_>>) -> (usize, Vec<String>) {
        let mut bytes = 0usize;
        let mut names = Vec::with_capacity(recovered.len());
        for (slice, event) in recovered {
            self.repaired.extend_from_slice(slice);
            self.repaired.push(b'\n');
            self.recovered += 1;
            self.has_hook_rejection |= is_hook_rejection(&event);
            bytes += slice.len();
            names.push(event.event);
        }
        (bytes, names)
    }
}

/// Explicitly inspect, quarantine corrupt fragments/tails, recover verbatim spliced complete
/// events, and atomically replace + fsync `events.jsonl` under `operation.lock`.
/// Clean or missing journals return `repaired: false` with zero writes and no lock creation.
/// Never modifies `context.json`, `native-session.json`, `session-rejected.flag`, or bindings.
pub fn repair(registry: &Path, instance: &str) -> Result<Value> {
    let _context = model::load(registry, instance)?;
    let root = model::instance_dir(registry, instance)?;
    repair_if_needed(&root)
}

fn repair_if_needed(root: &Path) -> Result<Value> {
    let journal = journal_path(root);
    if let Some(clean) = check_clean_readonly(&journal)? {
        return Ok(clean);
    }
    let _lock = crate::record::Lock::acquire(root, Duration::from_millis(100))?;
    repair_locked(root)
}

/// Quarantine raw bytes of an unterminated trailing fragment before the next normal append.
pub(super) fn quarantine_partial_tail(root: &Path, tail: &[u8]) -> Result<PathBuf> {
    let dir = root.join("quarantine");
    model::private_dir(&dir)?;
    let ts = now()?;
    let name = format!(
        "partial-tail-{ts}-{}.raw",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let path = dir.join(name);
    crate::fs_util::write_new_atomic_synced(&path, tail)?;
    Ok(path)
}

fn check_clean_readonly(journal: &Path) -> Result<Option<Value>> {
    let Some(raw) = read_regular_optional(journal)? else {
        return Ok(Some(clean_report(journal, 0, 0)));
    };
    let plan = analyze_journal(&raw);
    Ok(plan
        .fragments
        .is_empty()
        .then(|| clean_report(journal, raw.len(), plan.unchanged)))
}

fn repair_locked(root: &Path) -> Result<Value> {
    let journal = journal_path(root);
    let raw = read_regular_optional(&journal)?.unwrap_or_default();
    let plan = analyze_journal(&raw);
    apply_plan(root, &journal, &raw, plan)
}

fn read_regular_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(meta) = symlink_meta_optional(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err("feedback journal must be a regular file to repair".into());
    }
    Ok(Some(fs::read(path)?))
}

fn symlink_meta_optional(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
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
        classify_unterminated_tail(plan, line_no, slice.body, slice.raw);
        return;
    }
    if let Some(event) = parse_valid_event(slice.body) {
        plan.keep_intact(slice.raw, &event);
        return;
    }
    classify_corrupt_line(plan, line_no, slice.body);
}

fn classify_unterminated_tail(plan: &mut RepairPlan, line_no: usize, body: &[u8], raw: &[u8]) {
    let split = split_spliced_line(body);
    if split.recovered.is_empty() {
        plan.fragments.push(Fragment::UnterminatedTail {
            line: line_no,
            raw: raw.to_vec(),
        });
        return;
    }
    let (recovered_bytes, recovered_events) = plan.record_recovered(split.recovered);
    plan.fragments.push(fragment_from_split(
        line_no,
        split.unrecovered,
        recovered_bytes,
        recovered_events,
    ));
}

fn classify_corrupt_line(plan: &mut RepairPlan, line_no: usize, body: &[u8]) {
    let split = split_spliced_line(body);
    let (recovered_bytes, recovered_events) = plan.record_recovered(split.recovered);
    plan.fragments.push(fragment_from_split(
        line_no,
        split.unrecovered,
        recovered_bytes,
        recovered_events,
    ));
}

fn fragment_from_split(
    line: usize,
    unrecovered: Option<&[u8]>,
    recovered_bytes: usize,
    recovered_events: Vec<String>,
) -> Fragment {
    match (unrecovered, recovered_events.is_empty()) {
        (None, _) => Fragment::SplicedBoundary {
            line,
            recovered_bytes,
            recovered_events,
        },
        (Some(raw), false) => Fragment::SplicedPrefix {
            line,
            raw: raw.to_vec(),
            recovered_bytes,
            recovered_events,
        },
        (Some(raw), true) => Fragment::CorruptLine {
            line,
            raw: raw.to_vec(),
        },
    }
}

fn split_spliced_line(body: &[u8]) -> LineSplit<'_> {
    let (mut recovered, pos) = take_leading_events(body);
    if pos == body.len() {
        return LineSplit {
            recovered,
            unrecovered: None,
        };
    }
    if let Some((tail_start, trailing)) = find_trailing_events(body, pos) {
        recovered.extend(trailing);
        return LineSplit {
            recovered,
            unrecovered: Some(&body[pos..tail_start]),
        };
    }
    LineSplit {
        recovered,
        unrecovered: Some(&body[pos..]),
    }
}

fn take_leading_events(slice: &[u8]) -> (Vec<ParsedEvent<'_>>, usize) {
    let mut events = Vec::new();
    let mut pos = 0usize;
    while let Some((raw, event)) = next_leading_event(&slice[pos..]) {
        pos += raw.len();
        events.push((raw, event));
    }
    (events, pos)
}

fn next_leading_event(slice: &[u8]) -> Option<ParsedEvent<'_>> {
    if slice.first() != Some(&b'{') {
        return None;
    }
    let mut stream = serde_json::Deserializer::from_slice(slice).into_iter::<Event>();
    let event = stream.next()?.ok()?;
    validate_event_shape(&event).ok()?;
    Some((&slice[..stream.byte_offset()], event))
}

fn find_trailing_events(body: &[u8], start: usize) -> Option<(usize, Vec<ParsedEvent<'_>>)> {
    for idx in (start + 1)..body.len() {
        if body[idx] == b'{'
            && let Some(events) = parse_all_consecutive(&body[idx..])
        {
            return Some((idx, events));
        }
    }
    None
}

fn parse_all_consecutive(slice: &[u8]) -> Option<Vec<ParsedEvent<'_>>> {
    let (events, consumed) = take_leading_events(slice);
    (!events.is_empty() && consumed == slice.len()).then_some(events)
}

fn parse_valid_event(bytes: &[u8]) -> Option<Event> {
    let text = std::str::from_utf8(bytes).ok()?;
    let event: Event = serde_json::from_str(text).ok()?;
    validate_event_shape(&event).ok()?;
    Some(event)
}

enum ObjectScan {
    Rejection,
    Resume(usize),
}

enum FieldStep {
    Rejection,
    Comma(usize),
    Done(usize),
}

fn has_top_level_rejection_source(raw: &[u8]) -> bool {
    let root = skip_ws(raw, 0);
    let mut pos = 0usize;
    while let Some(offset) = raw[pos..].iter().position(|b| *b == b'{') {
        let obj_start = pos + offset;
        match scan_object_fields(raw, obj_start + 1, obj_start == root) {
            ObjectScan::Rejection => return true,
            ObjectScan::Resume(next) => pos = next,
        }
    }
    false
}

fn scan_object_fields(raw: &[u8], mut pos: usize, mut allow_source: bool) -> ObjectScan {
    while let Some((key, val_pos)) = next_object_field(raw, pos) {
        if is_rejection_field(raw, &key, val_pos, allow_source) {
            return ObjectScan::Rejection;
        }
        allow_source |= key == "received_ms";
        match step_after_value(raw, val_pos) {
            FieldStep::Rejection => return ObjectScan::Rejection,
            FieldStep::Comma(next) => pos = next,
            FieldStep::Done(next) => return ObjectScan::Resume(next),
        }
    }
    ObjectScan::Resume(pos)
}

fn is_rejection_field(raw: &[u8], key: &str, val_pos: usize, allow_source: bool) -> bool {
    allow_source && key == "source" && is_rejection_source_value(raw, val_pos)
}

fn next_object_field(raw: &[u8], pos: usize) -> Option<(String, usize)> {
    let key_start = skip_ws(raw, pos);
    let (key, after_key) = parse_closed_string(raw, key_start)?;
    let colon = skip_ws(raw, after_key);
    (raw.get(colon) == Some(&b':')).then(|| (key, skip_ws(raw, colon + 1)))
}

fn is_rejection_source_value(raw: &[u8], pos: usize) -> bool {
    if raw.get(pos) != Some(&b'"') {
        return false;
    }
    match find_string_end(raw, pos) {
        Some(end) => decode_string(&raw[pos..=end]).is_some_and(|s| s == REJECTED),
        None => REJECTED.as_bytes().starts_with(&raw[pos + 1..]),
    }
}

fn parse_closed_string(raw: &[u8], pos: usize) -> Option<(String, usize)> {
    if raw.get(pos) != Some(&b'"') {
        return None;
    }
    let end = find_string_end(raw, pos)?;
    Some((decode_string(&raw[pos..=end])?, end + 1))
}

fn decode_string(slice: &[u8]) -> Option<String> {
    serde_json::from_slice(slice).ok()
}

fn find_string_end(raw: &[u8], quote_pos: usize) -> Option<usize> {
    let mut idx = quote_pos + 1;
    while idx < raw.len() {
        match raw[idx] {
            b'\\' => idx += 2,
            b'"' => return Some(idx),
            _ => idx += 1,
        }
    }
    None
}

fn step_after_value(raw: &[u8], val_pos: usize) -> FieldStep {
    let Some(end) = skip_json_value(raw, val_pos) else {
        return FieldStep::Done(val_pos);
    };
    if is_complete_rejection_event(&raw[val_pos..end]) {
        return FieldStep::Rejection;
    }
    after_value_sep(raw, val_pos, end)
}

fn after_value_sep(raw: &[u8], val_pos: usize, end: usize) -> FieldStep {
    let sep = skip_ws(raw, end);
    match raw.get(sep) {
        Some(b',') => FieldStep::Comma(sep + 1),
        Some(b'}') => FieldStep::Done(sep + 1),
        _ => FieldStep::Done(val_pos),
    }
}

fn is_complete_rejection_event(slice: &[u8]) -> bool {
    slice.first() == Some(&b'{')
        && parse_valid_event(slice).is_some_and(|event| event.source == REJECTED)
}

fn skip_json_value(raw: &[u8], pos: usize) -> Option<usize> {
    let mut stream =
        serde_json::Deserializer::from_slice(&raw[pos..]).into_iter::<serde::de::IgnoredAny>();
    stream.next()?.ok()?;
    Some(pos + stream.byte_offset())
}

fn skip_ws(raw: &[u8], mut pos: usize) -> usize {
    while raw.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    pos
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
    let (qdir, backup, entries) = stage_quarantine(root, raw, &plan)?;
    if let Some(line) = blocked_rejection_line(root, &plan) {
        return refuse_blocked_repair(journal, &qdir, &backup, raw.len(), &plan, entries, line);
    }
    crate::fs_util::replace_atomic(root, "events.jsonl", &plan.repaired, true)?;
    let report = build_repair_report(journal, &qdir, &backup, raw.len(), &plan, entries);
    write_report_file(&qdir, &report)?;
    Ok(report)
}

fn blocked_rejection_line(root: &Path, plan: &RepairPlan) -> Option<usize> {
    if root.join(REJECTED_MARKER).exists() || plan.has_hook_rejection {
        return None;
    }
    plan.fragments
        .iter()
        .find_map(Fragment::unrecovered_rejection_line)
}

fn refuse_blocked_repair(
    journal: &Path,
    qdir: &Path,
    backup: &Path,
    original_bytes: usize,
    plan: &RepairPlan,
    entries: Vec<Value>,
    line: usize,
) -> Result<Value> {
    let mut report = build_repair_report(journal, qdir, backup, original_bytes, plan, entries);
    report["repaired"] = json!(false);
    report["repaired_bytes"] = json!(original_bytes);
    report["blocked_reason"] = json!("unrecoverable-session-rejection");
    write_report_file(qdir, &report)?;
    Err(format!(
        "refusing to commit repair: unrecoverable fragment at line {line} may contain session-rejected halt evidence without session-rejected.flag; original journal preserved and evidence saved to {}",
        qdir.display()
    )
    .into())
}

fn stage_quarantine(
    root: &Path,
    raw: &[u8],
    plan: &RepairPlan,
) -> Result<(PathBuf, PathBuf, Vec<Value>)> {
    let qdir = create_quarantine_dir(root)?;
    let backup = qdir.join("original-events.jsonl");
    crate::fs_util::write_new_atomic_synced(&backup, raw)?;
    let entries = write_fragments(&qdir, &plan.fragments)?;
    Ok((qdir, backup, entries))
}

fn write_report_file(qdir: &Path, report: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)?;
    crate::fs_util::write_new_atomic_synced(&qdir.join("report.json"), &bytes)
}

fn create_quarantine_dir(root: &Path) -> Result<PathBuf> {
    let parent = root.join("quarantine");
    model::private_dir(&parent)?;
    let ts = now()?;
    let dir = parent.join(format!(
        "repair-{ts}-{}",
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

struct FragmentView<'a> {
    line: usize,
    kind: &'static str,
    raw: Option<&'a [u8]>,
    recovered_bytes: Option<usize>,
    recovered_events: Vec<String>,
}

fn write_fragment(qdir: &Path, fragment: &Fragment) -> Result<Value> {
    let view = fragment_view(fragment);
    let (raw_file, raw_bytes) = write_raw_fragment(qdir, view.line, view.raw)?;
    let recovered_event = view.recovered_events.first().cloned();
    Ok(json!({
        "line": view.line,
        "kind": view.kind,
        "raw_file": raw_file,
        "raw_bytes": raw_bytes,
        "recovered_bytes": view.recovered_bytes,
        "recovered_event": recovered_event,
        "recovered_events": view.recovered_events,
    }))
}

fn write_raw_fragment(
    qdir: &Path,
    line: usize,
    raw: Option<&[u8]>,
) -> Result<(Option<PathBuf>, usize)> {
    let Some(bytes) = raw else {
        return Ok((None, 0));
    };
    let path = qdir.join(format!("line-{line}.raw"));
    crate::fs_util::write_new_atomic_synced(&path, bytes)?;
    Ok((Some(path), bytes.len()))
}

fn fragment_view(fragment: &Fragment) -> FragmentView<'_> {
    match fragment {
        Fragment::SplicedPrefix {
            line,
            raw,
            recovered_bytes,
            recovered_events,
        } => FragmentView {
            line: *line,
            kind: "spliced-prefix",
            raw: Some(raw.as_slice()),
            recovered_bytes: Some(*recovered_bytes),
            recovered_events: recovered_events.clone(),
        },
        Fragment::SplicedBoundary {
            line,
            recovered_bytes,
            recovered_events,
        } => FragmentView {
            line: *line,
            kind: "spliced-boundary",
            raw: None,
            recovered_bytes: Some(*recovered_bytes),
            recovered_events: recovered_events.clone(),
        },
        Fragment::CorruptLine { line, raw } => FragmentView {
            line: *line,
            kind: "corrupt-line",
            raw: Some(raw.as_slice()),
            recovered_bytes: None,
            recovered_events: Vec::new(),
        },
        Fragment::UnterminatedTail { line, raw } => FragmentView {
            line: *line,
            kind: "unterminated-tail",
            raw: Some(raw.as_slice()),
            recovered_bytes: None,
            recovered_events: Vec::new(),
        },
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
