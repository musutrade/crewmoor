//! Explicit quarantine and repair for corrupt feedback journals (Issue #61, #142).
//!
//! All single-pass `O(N)` object boundary scanning, complementary unrecovered gap
//! extraction, `session-rejected` fragment detection, repair verdicts, and blocked
//! quarantine deduplication route through the verified `CMRA` v3 `//journal_repair`
//! authority kernel (with zero silent fallback on authority errors).

use super::{
    journal::{
        Event, REJECTED_MARKER, is_hook_rejection, journal_path, now, strip_line_ending,
        validate_event_shape,
    },
    model,
};
use crate::{
    Result,
    authority::{runtime as authority, sha256::Sha256},
    decisions::journal_repair::{BlockedQuarantineAction, RepairDecisionFacts, RepairVerdict},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Upper bound for bounded `events.jsonl` reads inside `operation.lock` (16 MiB).
pub(super) const MAX_JOURNAL_BYTES: u64 = 16 * 1024 * 1024;

struct LineSlice<'a> {
    raw: &'a [u8],
    body: &'a [u8],
    terminated: bool,
}

type ParsedEvent<'a> = (&'a [u8], Event);

struct LineSplit<'a> {
    recovered: Vec<ParsedEvent<'a>>,
    unrecovered: Vec<&'a [u8]>,
}

enum Fragment {
    SplicedPrefix {
        line: usize,
        raw_chunks: Vec<Vec<u8>>,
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
    fn unrecovered_rejection_line(&self) -> Result<Option<usize>> {
        match self {
            Self::SplicedPrefix {
                line, raw_chunks, ..
            } => any_chunk_has_rejection(raw_chunks).map(|found| found.then_some(*line)),
            Self::CorruptLine { line, raw } | Self::UnterminatedTail { line, raw } => {
                Ok(authority::has_rejection_fragment(raw)?.then_some(*line))
            }
            Self::SplicedBoundary { .. } => Ok(None),
        }
    }
}

fn any_chunk_has_rejection(chunks: &[Vec<u8>]) -> Result<bool> {
    for chunk in chunks {
        if authority::has_rejection_fragment(chunk)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) struct TailPlan {
    pub recovered_bytes: Vec<u8>,
    pub unrecovered: Option<Vec<u8>>,
    pub blocks_without_flag: bool,
}

pub(super) fn plan_unterminated_tail(tail: &[u8]) -> Result<TailPlan> {
    let split = split_spliced_line(strip_line_ending(tail))?;
    let mut recovered_bytes = Vec::new();
    let mut has_hook_rejection = false;
    for (slice, event) in split.recovered {
        recovered_bytes.extend_from_slice(slice);
        recovered_bytes.push(b'\n');
        has_hook_rejection |= is_hook_rejection(&event);
    }
    let any_rej = any_slice_has_rejection(&split.unrecovered)?;
    let blocks_without_flag = !has_hook_rejection && any_rej;
    Ok(TailPlan {
        recovered_bytes,
        unrecovered: join_unrecovered_slices(&split.unrecovered),
        blocks_without_flag,
    })
}

fn any_slice_has_rejection(slices: &[&[u8]]) -> Result<bool> {
    for slice in slices {
        if authority::has_rejection_fragment(slice)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn join_unrecovered_slices(slices: &[&[u8]]) -> Option<Vec<u8>> {
    if slices.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for (idx, slice) in slices.iter().enumerate() {
        if idx > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(slice);
    }
    Some(out)
}

fn join_owned_chunks(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        if idx > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(chunk);
    }
    out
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
    let plan = analyze_journal(&raw)?;
    Ok(plan
        .fragments
        .is_empty()
        .then(|| clean_report(journal, raw.len(), plan.unchanged)))
}

fn repair_locked(root: &Path) -> Result<Value> {
    let journal = journal_path(root);
    let raw = read_regular_optional(&journal)?.unwrap_or_default();
    let plan = analyze_journal(&raw)?;
    apply_plan(root, &journal, &raw, plan)
}

fn read_regular_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    crate::fs_util::read_regular_bounded_optional(path, MAX_JOURNAL_BYTES, "feedback journal")
}

fn analyze_journal(raw: &[u8]) -> Result<RepairPlan> {
    let mut plan = RepairPlan::default();
    for (index, slice) in split_physical_lines(raw).into_iter().enumerate() {
        classify_line(&mut plan, index + 1, slice)?;
    }
    Ok(plan)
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

fn classify_line(plan: &mut RepairPlan, line_no: usize, slice: LineSlice<'_>) -> Result<()> {
    if !slice.terminated {
        return classify_unterminated_tail(plan, line_no, slice.body, slice.raw);
    }
    if let Some(event) = parse_valid_event(slice.body) {
        plan.keep_intact(slice.raw, &event);
        return Ok(());
    }
    classify_corrupt_line(plan, line_no, slice.body)
}

fn classify_unterminated_tail(
    plan: &mut RepairPlan,
    line_no: usize,
    body: &[u8],
    raw: &[u8],
) -> Result<()> {
    let split = split_spliced_line(body)?;
    if split.recovered.is_empty() {
        plan.fragments.push(Fragment::UnterminatedTail {
            line: line_no,
            raw: raw.to_vec(),
        });
        return Ok(());
    }
    let (recovered_bytes, recovered_events) = plan.record_recovered(split.recovered);
    plan.fragments.push(fragment_from_split(
        line_no,
        split.unrecovered,
        recovered_bytes,
        recovered_events,
    ));
    Ok(())
}

fn classify_corrupt_line(plan: &mut RepairPlan, line_no: usize, body: &[u8]) -> Result<()> {
    let split = split_spliced_line(body)?;
    let (recovered_bytes, recovered_events) = plan.record_recovered(split.recovered);
    plan.fragments.push(fragment_from_split(
        line_no,
        split.unrecovered,
        recovered_bytes,
        recovered_events,
    ));
    Ok(())
}

fn fragment_from_split(
    line: usize,
    unrecovered: Vec<&[u8]>,
    recovered_bytes: usize,
    recovered_events: Vec<String>,
) -> Fragment {
    if unrecovered.is_empty() {
        return Fragment::SplicedBoundary {
            line,
            recovered_bytes,
            recovered_events,
        };
    }
    if recovered_events.is_empty() {
        return Fragment::CorruptLine {
            line,
            raw: join_unrecovered_slices(&unrecovered).unwrap_or_default(),
        };
    }
    Fragment::SplicedPrefix {
        line,
        raw_chunks: unrecovered.into_iter().map(ToOwned::to_owned).collect(),
        recovered_bytes,
        recovered_events,
    }
}

fn split_spliced_line(body: &[u8]) -> Result<LineSplit<'_>> {
    let candidate_spans = authority::scan_object_spans(body)?;
    let mut valid_spans = Vec::with_capacity(candidate_spans.len());
    let mut recovered = Vec::with_capacity(candidate_spans.len());
    for span in candidate_spans {
        let slice = &body[span.start..span.end];
        if let Some(event) = parse_valid_event(slice) {
            valid_spans.push(span);
            recovered.push((slice, event));
        }
    }
    let gap_spans = authority::compute_unrecovered_gaps(body.len(), &valid_spans)?;
    let unrecovered = gap_spans
        .into_iter()
        .map(|g| &body[g.start..g.end])
        .collect();
    Ok(LineSplit {
        recovered,
        unrecovered,
    })
}

fn parse_valid_event(bytes: &[u8]) -> Option<Event> {
    let text = std::str::from_utf8(bytes).ok()?;
    let event: Event = serde_json::from_str(text).ok()?;
    validate_event_shape(&event).ok()?;
    Some(event)
}

fn apply_plan(root: &Path, journal: &Path, raw: &[u8], plan: RepairPlan) -> Result<Value> {
    let rej_line = first_unrecovered_rejection_line(&plan.fragments)?;
    let facts = RepairDecisionFacts {
        has_corrupt_fragments: !plan.fragments.is_empty(),
        has_rejection_flag: root.join(REJECTED_MARKER).exists(),
        has_recovered_hook_rejection: plan.has_hook_rejection,
        any_unrecovered_has_rejection_fragment: rej_line.is_some(),
    };
    match authority::decide_repair_verdict(facts)? {
        RepairVerdict::CleanNoOp => Ok(clean_report(journal, raw.len(), plan.unchanged)),
        RepairVerdict::BlockedRejectionFragment => {
            refuse_blocked_repair(root, journal, raw, &plan, rej_line.unwrap_or(1))
        }
        RepairVerdict::CommitRepair => commit_repair(root, journal, raw, plan),
    }
}

fn first_unrecovered_rejection_line(fragments: &[Fragment]) -> Result<Option<usize>> {
    for fragment in fragments {
        if let Some(line) = fragment.unrecovered_rejection_line()? {
            return Ok(Some(line));
        }
    }
    Ok(None)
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
    let qdir = create_repair_quarantine_dir(root)?;
    let (backup, entries) = write_quarantine_contents(&qdir, raw, &plan)?;
    crate::fs_util::replace_atomic(root, "events.jsonl", &plan.repaired, true)?;
    let report = build_repair_report(journal, &qdir, &backup, raw.len(), &plan, entries);
    write_report_file(&qdir, &report)?;
    Ok(report)
}

fn refuse_blocked_repair(
    root: &Path,
    journal: &Path,
    raw: &[u8],
    plan: &RepairPlan,
    line: usize,
) -> Result<Value> {
    let qdir = blocked_quarantine_dir(root, raw);
    let existing = qdir.join("report.json").is_file();
    if authority::decide_blocked_quarantine_action(existing)? == BlockedQuarantineAction::WriteOnce
    {
        write_blocked_evidence(root, &qdir, journal, raw, plan)?;
    }
    Err(format!(
        "refusing to commit repair: unrecoverable fragment at line {line} may contain session-rejected halt evidence without session-rejected.flag; original journal preserved and evidence saved to {}",
        qdir.display()
    )
    .into())
}

fn blocked_quarantine_dir(root: &Path, raw: &[u8]) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(raw);
    let hex = hasher.finalize_hex();
    root.join("quarantine")
        .join(format!("blocked-{}", &hex[..16]))
}

fn write_blocked_evidence(
    root: &Path,
    qdir: &Path,
    journal: &Path,
    raw: &[u8],
    plan: &RepairPlan,
) -> Result<()> {
    model::private_dir(&root.join("quarantine"))?;
    model::private_dir(qdir)?;
    let (backup, entries) = write_quarantine_contents(qdir, raw, plan)?;
    let mut report = build_repair_report(journal, qdir, &backup, raw.len(), plan, entries);
    report["repaired"] = json!(false);
    report["repaired_bytes"] = json!(raw.len());
    report["blocked_reason"] = json!("unrecoverable-session-rejection");
    write_report_file(qdir, &report)
}

fn write_quarantine_contents(
    qdir: &Path,
    raw: &[u8],
    plan: &RepairPlan,
) -> Result<(PathBuf, Vec<Value>)> {
    let backup = qdir.join("original-events.jsonl");
    write_if_missing_atomic_synced(&backup, raw)?;
    let entries = write_fragments(qdir, &plan.fragments)?;
    Ok((backup, entries))
}

fn write_if_missing_atomic_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    crate::fs_util::write_new_atomic_synced(path, bytes)
}

fn write_report_file(qdir: &Path, report: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)?;
    crate::fs_util::write_new_atomic_synced(&qdir.join("report.json"), &bytes)
}

fn create_repair_quarantine_dir(root: &Path) -> Result<PathBuf> {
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

struct FragmentView {
    line: usize,
    kind: &'static str,
    raw: Option<Vec<u8>>,
    recovered_bytes: Option<usize>,
    recovered_events: Vec<String>,
}

fn write_fragment(qdir: &Path, fragment: &Fragment) -> Result<Value> {
    let view = fragment_view(fragment);
    let (raw_file, raw_bytes) = write_raw_fragment(qdir, view.line, view.raw.as_deref())?;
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
    write_if_missing_atomic_synced(&path, bytes)?;
    Ok((Some(path), bytes.len()))
}

fn fragment_view(fragment: &Fragment) -> FragmentView {
    match fragment {
        Fragment::SplicedPrefix {
            line,
            raw_chunks,
            recovered_bytes,
            recovered_events,
        } => FragmentView {
            line: *line,
            kind: "spliced-prefix",
            raw: Some(join_owned_chunks(raw_chunks)),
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
            raw: Some(raw.clone()),
            recovered_bytes: None,
            recovered_events: Vec::new(),
        },
        Fragment::UnterminatedTail { line, raw } => FragmentView {
            line: *line,
            kind: "unterminated-tail",
            raw: Some(raw.clone()),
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
