//! Zero-write, bounded tail-read native session context observation for `team status`.
//!
//! Reads only the registered native session's own log tail within a fixed byte window.
//! Never opens foreign sessions, never scrapes terminal screens, and never estimates
//! current occupancy ratios or universal safety thresholds.
use crate::config::AgentKind;
use serde::Serialize;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(crate) const CONTEXT_TAIL_BYTES: u64 = 1_048_576;
const MAX_CODEX_DATE_DIRS: usize = 64;
const MAX_NATIVE_TEXT_LEN: usize = 64;
const CONTEXT_SCOPE: &str = "single_step_native_request_fields_only";

#[derive(Clone, Debug, Default)]
pub(super) struct ContextRoots {
    pub(super) antigravity_app_data: Option<PathBuf>,
    pub(super) codex_home: Option<PathBuf>,
}

impl ContextRoots {
    pub(super) fn from_env() -> Self {
        let home = env_absolute_dir("HOME");
        Self {
            antigravity_app_data: env_absolute_dir("ANTIGRAVITY_APP_DATA_DIR")
                .or_else(|| home.as_ref().map(|h| h.join(".gemini/antigravity-cli"))),
            codex_home: env_absolute_dir("CODEX_HOME")
                .or_else(|| home.as_ref().map(|h| h.join(".codex"))),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ContextSummary {
    pub status: &'static str,
    pub scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub antigravity: Option<AntigravityContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexContext>,
}

impl ContextSummary {
    fn unknown(detail: &str) -> Self {
        Self {
            status: "unknown",
            scope: CONTEXT_SCOPE,
            source: None,
            detail: Some(detail.into()),
            antigravity: None,
            codex: None,
        }
    }

    fn antigravity_observed(data: AntigravityContext) -> Self {
        Self {
            status: "observed",
            scope: CONTEXT_SCOPE,
            source: Some("antigravity_transcript"),
            detail: None,
            antigravity: Some(data),
            codex: None,
        }
    }

    fn antigravity_compacted(checkpoint: AntigravityCheckpoint) -> Self {
        Self {
            status: "compacted_awaiting_request",
            scope: CONTEXT_SCOPE,
            source: Some("antigravity_transcript"),
            detail: Some(
                "latest SYSTEM/CHECKPOINT is newer than latest PLANNER_RESPONSE; awaiting next request"
                    .into(),
            ),
            antigravity: Some(AntigravityContext {
                step_index: None,
                input_tokens: None,
                cache_read_tokens: None,
                output_tokens: None,
                checkpoint: Some(checkpoint),
            }),
            codex: None,
        }
    }

    fn codex_observed(data: CodexContext) -> Self {
        Self {
            status: "observed",
            scope: CONTEXT_SCOPE,
            source: Some("codex_rollout"),
            detail: None,
            antigravity: None,
            codex: Some(data),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AntigravityContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<AntigravityCheckpoint>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AntigravityCheckpoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CodexContext {
    pub last_token_usage: CodexTokenUsage,
    pub model_context_window: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CodexTokenUsage {
    pub input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

#[derive(Clone, Copy)]
struct PlannerSample {
    line_pos: usize,
    step_index: Option<u64>,
    input_tokens: u64,
    cache_read_tokens: Option<u64>,
    output_tokens: u64,
}

#[derive(Default)]
struct AntigravityScan {
    planner: Option<PlannerSample>,
    checkpoint: Option<(usize, AntigravityCheckpoint)>,
}

pub(super) fn inspect_role_context(agent: &AgentKind, session: Option<&str>) -> ContextSummary {
    let roots = ContextRoots::from_env();
    inspect_role_context_in(agent, session, &roots, CONTEXT_TAIL_BYTES)
}

pub(super) fn inspect_role_context_in(
    agent: &AgentKind,
    session: Option<&str>,
    roots: &ContextRoots,
    max_tail_bytes: u64,
) -> ContextSummary {
    match agent {
        AgentKind::Antigravity => inspect_for_session(session, |sid| {
            inspect_antigravity(sid, roots.antigravity_app_data.as_deref(), max_tail_bytes)
        }),
        AgentKind::Codex => inspect_for_session(session, |sid| {
            inspect_codex(sid, roots.codex_home.as_deref(), max_tail_bytes)
        }),
        AgentKind::Claude | AgentKind::OpenCode => {
            ContextSummary::unknown("native context observation not covered for this agent")
        }
    }
}

fn inspect_for_session(
    session: Option<&str>,
    inspect: impl FnOnce(&str) -> ContextSummary,
) -> ContextSummary {
    let Some(session) = session else {
        return ContextSummary::unknown("native session not registered");
    };
    if !is_safe_session_component(session) {
        return ContextSummary::unknown("native session identifier is not a safe path component");
    }
    inspect(session)
}

fn inspect_antigravity(
    session: &str,
    app_data: Option<&Path>,
    max_tail_bytes: u64,
) -> ContextSummary {
    let Some(root) = app_data else {
        return ContextSummary::unknown("antigravity app data dir unavailable");
    };
    let path = root
        .join("brain")
        .join(session)
        .join(".system_generated/logs/transcript.jsonl");
    let Some(tail) = read_regular_tail(&path, max_tail_bytes) else {
        return ContextSummary::unknown("antigravity transcript unavailable");
    };
    summarize_antigravity_tail(&tail)
}

fn summarize_antigravity_tail(tail: &[u8]) -> ContextSummary {
    let mut scan = AntigravityScan::default();
    for (pos, line) in tail.split(|&b| b == b'\n').enumerate() {
        visit_antigravity_line(pos, line, &mut scan);
    }
    build_antigravity_summary(scan)
}

fn visit_antigravity_line(pos: usize, raw: &[u8], scan: &mut AntigravityScan) {
    let Some(value) = parse_json_line(raw) else {
        return;
    };
    if let Some(planner) = parse_planner_response(pos, &value) {
        scan.planner = Some(planner);
    } else if let Some(checkpoint) = parse_checkpoint(&value) {
        scan.checkpoint = Some((pos, checkpoint));
    }
}

fn build_antigravity_summary(scan: AntigravityScan) -> ContextSummary {
    match (scan.planner, scan.checkpoint) {
        (Some(planner), Some((ckpt_pos, ckpt))) if checkpoint_newer(ckpt_pos, &ckpt, &planner) => {
            ContextSummary::antigravity_compacted(ckpt)
        }
        (None, Some((_, ckpt))) => ContextSummary::antigravity_compacted(ckpt),
        (Some(planner), ckpt) => ContextSummary::antigravity_observed(AntigravityContext {
            step_index: planner.step_index,
            input_tokens: Some(planner.input_tokens),
            cache_read_tokens: planner.cache_read_tokens,
            output_tokens: Some(planner.output_tokens),
            checkpoint: ckpt.map(|(_, value)| value),
        }),
        (None, None) => {
            ContextSummary::unknown("no PLANNER_RESPONSE or CHECKPOINT within bounded tail window")
        }
    }
}

fn checkpoint_newer(
    ckpt_pos: usize,
    ckpt: &AntigravityCheckpoint,
    planner: &PlannerSample,
) -> bool {
    if let (Some(c_step), Some(p_step)) = (ckpt.step_index, planner.step_index) {
        return c_step > p_step || (c_step == p_step && ckpt_pos > planner.line_pos);
    }
    ckpt_pos > planner.line_pos
}

fn parse_planner_response(pos: usize, value: &Value) -> Option<PlannerSample> {
    if value.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
        return None;
    }
    if value.get("status").and_then(Value::as_str) != Some("DONE") {
        return None;
    }
    Some(PlannerSample {
        line_pos: pos,
        step_index: value.get("step_index").and_then(Value::as_u64),
        input_tokens: value.get("input_tokens").and_then(Value::as_u64)?,
        cache_read_tokens: value.get("cache_read_tokens").and_then(Value::as_u64),
        output_tokens: value.get("output_tokens").and_then(Value::as_u64)?,
    })
}

fn parse_checkpoint(value: &Value) -> Option<AntigravityCheckpoint> {
    if value.get("source").and_then(Value::as_str) != Some("SYSTEM") {
        return None;
    }
    if value.get("type").and_then(Value::as_str) != Some("CHECKPOINT") {
        return None;
    }
    Some(AntigravityCheckpoint {
        step_index: value.get("step_index").and_then(Value::as_u64),
        status: sanitized_text(value.get("status")),
        created_at: sanitized_text(value.get("created_at")),
    })
}

fn inspect_codex(session: &str, codex_home: Option<&Path>, max_tail_bytes: u64) -> ContextSummary {
    let Some(root) = codex_home else {
        return ContextSummary::unknown("codex home unavailable");
    };
    let Some(path) = locate_codex_rollout(&root.join("sessions"), session) else {
        return ContextSummary::unknown("codex rollout unavailable");
    };
    let Some(tail) = read_regular_tail(&path, max_tail_bytes) else {
        return ContextSummary::unknown("codex rollout unavailable");
    };
    summarize_codex_tail(&tail)
}

fn summarize_codex_tail(tail: &[u8]) -> ContextSummary {
    let mut latest = None;
    for line in tail.split(|&b| b == b'\n') {
        if let Some(sample) = parse_json_line(line).and_then(|v| parse_codex_token_count(&v)) {
            latest = Some(sample);
        }
    }
    match latest {
        Some(sample) => ContextSummary::codex_observed(sample),
        None => ContextSummary::unknown("no token_count record within bounded tail window"),
    }
}

fn parse_codex_token_count(value: &Value) -> Option<CodexContext> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("token_count") {
        return None;
    }
    let info = payload.get("info")?.as_object()?;
    let usage = parse_codex_usage(info.get("last_token_usage")?.as_object()?)?;
    Some(CodexContext {
        last_token_usage: usage,
        model_context_window: info.get("model_context_window").and_then(Value::as_u64),
    })
}

fn parse_codex_usage(last: &serde_json::Map<String, Value>) -> Option<CodexTokenUsage> {
    Some(CodexTokenUsage {
        input_tokens: last.get("input_tokens").and_then(Value::as_u64)?,
        cached_input_tokens: last.get("cached_input_tokens").and_then(Value::as_u64),
        output_tokens: last.get("output_tokens").and_then(Value::as_u64)?,
        reasoning_output_tokens: last.get("reasoning_output_tokens").and_then(Value::as_u64),
        total_tokens: last.get("total_tokens").and_then(Value::as_u64),
    })
}

fn locate_codex_rollout(sessions_root: &Path, session: &str) -> Option<PathBuf> {
    locate_codex_rollout_bounded(sessions_root, session, MAX_CODEX_DATE_DIRS)
}

fn locate_codex_rollout_bounded(
    sessions_root: &Path,
    session: &str,
    max_days: usize,
) -> Option<PathBuf> {
    if !is_real_dir(sessions_root) {
        return None;
    }
    let suffix = format!("-{session}.jsonl");
    let mut visited_days = 0usize;
    for year in numeric_subdirs_desc(sessions_root, 4) {
        if let Some(found) = search_codex_year(&year, &suffix, &mut visited_days, max_days) {
            return Some(found);
        }
        if visited_days >= max_days {
            return None;
        }
    }
    None
}

fn search_codex_year(
    year: &Path,
    suffix: &str,
    visited_days: &mut usize,
    max_days: usize,
) -> Option<PathBuf> {
    for month in numeric_subdirs_desc(year, 2) {
        if let Some(found) = search_codex_month(&month, suffix, visited_days, max_days) {
            return Some(found);
        }
        if *visited_days >= max_days {
            return None;
        }
    }
    None
}

fn search_codex_month(
    month: &Path,
    suffix: &str,
    visited_days: &mut usize,
    max_days: usize,
) -> Option<PathBuf> {
    for day in numeric_subdirs_desc(month, 2) {
        *visited_days += 1;
        if let Some(found) = find_rollout_in_day(&day, suffix) {
            return Some(found);
        }
        if *visited_days >= max_days {
            return None;
        }
    }
    None
}

fn find_rollout_in_day(day: &Path, suffix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(day).ok()?;
    let mut best: Option<(String, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_str().map(String::from);
        if let Some(name) = name
            && is_rollout_name(&name, suffix)
        {
            update_latest_match(&mut best, name, entry.path());
        }
    }
    best.map(|(_, path)| path)
}

fn is_rollout_name(name: &str, suffix: &str) -> bool {
    name.starts_with("rollout-") && name.ends_with(suffix)
}

fn update_latest_match(best: &mut Option<(String, PathBuf)>, name: String, path: PathBuf) {
    if best.as_ref().is_none_or(|(prev, _)| name > *prev) {
        *best = Some((name, path));
    }
}

fn numeric_subdirs_desc(dir: &Path, width: usize) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| numeric_subdir_entry(&entry, width))
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    dirs.into_iter().map(|(_, path)| path).collect()
}

fn numeric_subdir_entry(entry: &fs::DirEntry, width: usize) -> Option<(String, PathBuf)> {
    let name = entry.file_name().to_str()?.to_owned();
    if name.len() != width || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let path = entry.path();
    is_real_dir(&path).then_some((name, path))
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
}

fn read_regular_tail(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut file = open_regular_readonly(path)?;
    read_complete_tail_lines(&mut file, max_bytes)
}

fn open_regular_readonly(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then_some(file)
}

fn read_complete_tail_lines(file: &mut File, max_bytes: u64) -> Option<Vec<u8>> {
    let len = file.metadata().ok()?.len();
    let truncated_head = len > max_bytes;
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some(slice_complete_lines(&buf, truncated_head).to_vec())
}

fn slice_complete_lines(buf: &[u8], truncated_head: bool) -> &[u8] {
    let start = if truncated_head {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => pos + 1,
            None => return &[],
        }
    } else {
        0
    };
    let tail = &buf[start..];
    match tail.iter().rposition(|&b| b == b'\n') {
        Some(end) => &tail[..end],
        None => &[],
    }
}

fn parse_json_line(raw: &[u8]) -> Option<Value> {
    let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
    if trimmed.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(trimmed).ok()?;
    serde_json::from_str(text).ok()
}

fn sanitized_text(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    if text.is_empty() || text.len() > MAX_NATIVE_TEXT_LEN || text.chars().any(char::is_control) {
        return None;
    }
    Some(text.to_owned())
}

fn is_safe_session_component(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 128
        && !session.starts_with('.')
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn env_absolute_dir(key: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os(key).filter(|v| !v.is_empty())?);
    path.is_absolute().then_some(path)
}

pub(super) fn format_compact_context(ctx: &ContextSummary) -> String {
    match ctx.status {
        "compacted_awaiting_request" => format_compact_compacted(ctx),
        "observed" => format_compact_observed(ctx),
        _ => "unknown".into(),
    }
}

fn format_compact_compacted(ctx: &ContextSummary) -> String {
    let status = ctx
        .antigravity
        .as_ref()
        .and_then(|a| a.checkpoint.as_ref())
        .and_then(|c| c.status.as_deref())
        .unwrap_or("unknown");
    format!("compacted({status},awaiting_request)")
}

fn format_compact_observed(ctx: &ContextSummary) -> String {
    if let Some(agy) = &ctx.antigravity {
        return format_compact_antigravity(agy);
    }
    if let Some(codex) = &ctx.codex {
        return format_compact_codex(codex);
    }
    "unknown".into()
}

fn format_compact_antigravity(agy: &AntigravityContext) -> String {
    let mut parts = Vec::new();
    if let Some(step) = agy.step_index {
        parts.push(format!("step={step}"));
    }
    if let Some(input) = agy.input_tokens {
        parts.push(format!("in={input}"));
    }
    if let Some(cache) = agy.cache_read_tokens {
        parts.push(format!("cache={cache}"));
    }
    if let Some(output) = agy.output_tokens {
        parts.push(format!("out={output}"));
    }
    if let Some(status) = agy.checkpoint.as_ref().and_then(|c| c.status.as_deref()) {
        parts.push(format!("ckpt={status}"));
    }
    parts.join(",")
}

fn format_compact_codex(codex: &CodexContext) -> String {
    let u = &codex.last_token_usage;
    let mut parts = vec![format!("in={}", u.input_tokens)];
    if let Some(cached) = u.cached_input_tokens {
        parts.push(format!("cached={cached}"));
    }
    parts.push(format!("out={}", u.output_tokens));
    let win = codex
        .model_context_window
        .map_or_else(|| "unknown".into(), |w| w.to_string());
    parts.push(format!("win={win}"));
    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn antigravity_tail_handles_planner_checkpoint_compacted_and_window_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ContextRoots {
            antigravity_app_data: Some(dir.path().to_path_buf()),
            codex_home: None,
        };
        let path = dir
            .path()
            .join("brain/conv-1/.system_generated/logs/transcript.jsonl");

        // Missing file -> unknown
        let missing =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(missing.status, "unknown");

        // PLANNER_RESPONSE -> observed
        let line1 = json!({
            "step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 1200, "cache_read_tokens": 20000, "output_tokens": 300
        });
        let incomplete_planner = json!({
            "step_index": 6, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "RUNNING",
            "input_tokens": 999999, "output_tokens": 1
        });
        write_file(
            &path,
            &format!("{line1}\n{incomplete_planner}\n{{\"partial\":"),
        );
        let obs = inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(obs.status, "observed");
        assert_eq!(obs.source, Some("antigravity_transcript"));
        let agy = obs.antigravity.as_ref().unwrap();
        assert_eq!(agy.step_index, Some(5));
        assert_eq!(agy.input_tokens, Some(1200));
        assert_eq!(agy.cache_read_tokens, Some(20000));
        assert_eq!(agy.output_tokens, Some(300));
        assert_eq!(
            format_compact_context(&obs),
            "step=5,in=1200,cache=20000,out=300"
        );

        // CHECKPOINT newer than PLANNER_RESPONSE -> compacted_awaiting_request (does NOT reuse old tokens)
        let ckpt = json!({
            "step_index": 7, "source": "SYSTEM", "type": "CHECKPOINT",
            "status": "DONE", "created_at": "2026-12-21T09:00:00Z"
        });
        write_file(&path, &format!("{line1}\n{ckpt}\n"));
        let compacted =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(compacted.status, "compacted_awaiting_request");
        let agy_c = compacted.antigravity.as_ref().unwrap();
        assert!(agy_c.input_tokens.is_none());
        assert!(agy_c.cache_read_tokens.is_none());
        assert!(agy_c.output_tokens.is_none());
        assert!(agy_c.step_index.is_none());
        assert_eq!(
            agy_c.checkpoint.as_ref().unwrap().status.as_deref(),
            Some("DONE")
        );
        assert_eq!(
            format_compact_context(&compacted),
            "compacted(DONE,awaiting_request)"
        );

        // New PLANNER_RESPONSE after CHECKPOINT -> observed with both token fields & checkpoint
        let line2 = json!({
            "step_index": 8, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 500, "cache_read_tokens": 14000, "output_tokens": 120
        });
        write_file(&path, &format!("{line1}\n{ckpt}\n{line2}\n"));
        let post = inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(post.status, "observed");
        let agy_p = post.antigravity.as_ref().unwrap();
        assert_eq!(agy_p.step_index, Some(8));
        assert_eq!(agy_p.input_tokens, Some(500));
        assert_eq!(
            agy_p.checkpoint.as_ref().unwrap().status.as_deref(),
            Some("DONE")
        );
        assert_eq!(
            format_compact_context(&post),
            "step=8,in=500,cache=14000,out=120,ckpt=DONE"
        );

        // CHECKPOINT alone in tail window -> compacted_awaiting_request
        write_file(&path, &format!("{ckpt}\n"));
        let ckpt_only =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(ckpt_only.status, "compacted_awaiting_request");

        // Outside bounded tail window -> unknown
        let pad = format!(
            "{{\"step_index\":9,\"type\":\"GENERIC\",\"content\":\"{}\"}}\n",
            "x".repeat(300)
        );
        write_file(&path, &format!("{line1}\n{pad}{pad}{pad}"));
        let outside = inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 256);
        assert_eq!(outside.status, "unknown");
        assert_eq!(format_compact_context(&outside), "unknown");
    }

    #[test]
    fn codex_rollout_locator_and_tail_parser_cover_observed_missing_and_safety_checks() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ContextRoots {
            antigravity_app_data: None,
            codex_home: Some(dir.path().to_path_buf()),
        };

        // Unsupported agents, missing session, unsafe session ID, missing roots -> unknown
        assert_eq!(
            inspect_role_context_in(&AgentKind::Claude, Some("s1"), &roots, 4096).status,
            "unknown"
        );
        assert_eq!(
            inspect_role_context_in(&AgentKind::OpenCode, Some("s1"), &roots, 4096).status,
            "unknown"
        );
        assert_eq!(
            inspect_role_context_in(&AgentKind::Codex, None, &roots, 4096).status,
            "unknown"
        );
        assert_eq!(
            inspect_role_context_in(&AgentKind::Codex, Some("../escape"), &roots, 4096).status,
            "unknown"
        );
        let no_roots = ContextRoots::default();
        assert_eq!(
            inspect_role_context_in(&AgentKind::Antigravity, Some("a1"), &no_roots, 4096).status,
            "unknown"
        );
        assert_eq!(
            inspect_role_context_in(&AgentKind::Codex, Some("c1"), &no_roots, 4096).status,
            "unknown"
        );

        // Missing sessions dir -> unknown
        assert_eq!(
            inspect_role_context_in(&AgentKind::Codex, Some("codex-ses-1"), &roots, 4096).status,
            "unknown"
        );

        let rollout = dir
            .path()
            .join("sessions/2026/12/21/rollout-2026-12-21T08-00-00-codex-ses-1.jsonl");
        let foreign = dir
            .path()
            .join("sessions/2026/12/21/rollout-2026-12-21T09-00-00-other-ses.jsonl");
        let null_info =
            json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}});
        let tok = json!({
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "last_token_usage": {
                        "input_tokens": 15000,
                        "cached_input_tokens": 11000,
                        "output_tokens": 420,
                        "reasoning_output_tokens": 120,
                        "total_tokens": 15420
                    },
                    "model_context_window": 272000
                }
            }
        });
        write_file(&foreign, "not-read\n");
        write_file(&rollout, &format!("{null_info}\n{tok}\n"));

        let obs = inspect_role_context_in(&AgentKind::Codex, Some("codex-ses-1"), &roots, 4096);
        assert_eq!(obs.status, "observed");
        assert_eq!(obs.source, Some("codex_rollout"));
        let cx = obs.codex.as_ref().unwrap();
        assert_eq!(cx.last_token_usage.input_tokens, 15000);
        assert_eq!(cx.last_token_usage.cached_input_tokens, Some(11000));
        assert_eq!(cx.last_token_usage.output_tokens, 420);
        assert_eq!(cx.model_context_window, Some(272000));
        assert_eq!(
            format_compact_context(&obs),
            "in=15000,cached=11000,out=420,win=272000"
        );

        // Missing model_context_window -> null / win=unknown
        let tok_no_win = json!({
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "last_token_usage": {"input_tokens": 900, "output_tokens": 50}
                }
            }
        });
        write_file(&rollout, &format!("{tok_no_win}\n"));
        let obs2 = inspect_role_context_in(&AgentKind::Codex, Some("codex-ses-1"), &roots, 4096);
        assert_eq!(obs2.codex.as_ref().unwrap().model_context_window, None);
        assert_eq!(format_compact_context(&obs2), "in=900,out=50,win=unknown");

        // Null info only -> unknown
        write_file(&rollout, &format!("{null_info}\n"));
        assert_eq!(
            inspect_role_context_in(&AgentKind::Codex, Some("codex-ses-1"), &roots, 4096).status,
            "unknown"
        );
    }

    #[test]
    fn helpers_cover_tail_slicing_sanitization_and_checkpoint_ordering() {
        assert_eq!(slice_complete_lines(b"abc", true), b"");
        assert_eq!(slice_complete_lines(b"abc", false), b"");
        assert_eq!(slice_complete_lines(b"part1\nline2\npart3", true), b"line2");
        assert_eq!(sanitized_text(Some(&json!(""))), None);
        assert_eq!(sanitized_text(Some(&json!("bad\nline"))), None);
        assert_eq!(sanitized_text(Some(&json!("DONE"))), Some("DONE".into()));

        let planner_no_step = PlannerSample {
            line_pos: 1,
            step_index: None,
            input_tokens: 10,
            cache_read_tokens: None,
            output_tokens: 5,
        };
        let ckpt_no_step = AntigravityCheckpoint {
            step_index: None,
            status: Some("DONE".into()),
            created_at: None,
        };
        assert!(checkpoint_newer(2, &ckpt_no_step, &planner_no_step));
        assert!(!checkpoint_newer(0, &ckpt_no_step, &planner_no_step));

        let empty_observed = ContextSummary {
            status: "observed",
            scope: CONTEXT_SCOPE,
            source: None,
            detail: None,
            antigravity: None,
            codex: None,
        };
        assert_eq!(format_compact_context(&empty_observed), "unknown");

        // Exercise bounded date-dir cap across year/month/day traversal.
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        write_file(
            &sessions.join("2025/11/10/rollout-2025-11-10-target-ses.jsonl"),
            "{}\n",
        );
        write_file(
            &sessions.join("2026/12/20/rollout-2026-12-20-other-a.jsonl"),
            "{}\n",
        );
        write_file(
            &sessions.join("2026/12/21/rollout-2026-12-21-other-b.jsonl"),
            "{}\n",
        );
        write_file(
            &sessions.join("2026/11/01/rollout-2026-11-01-other-c.jsonl"),
            "{}\n",
        );
        fs::create_dir_all(sessions.join("not-a-year")).unwrap();
        assert!(locate_codex_rollout_bounded(&sessions, "target-ses", 1).is_none());
        assert!(locate_codex_rollout_bounded(&sessions, "target-ses", 2).is_none());
        assert!(locate_codex_rollout_bounded(&sessions, "target-ses", 3).is_none());
        assert!(locate_codex_rollout_bounded(&sessions, "target-ses", 4).is_some());
        assert!(numeric_subdirs_desc(&dir.path().join("nonexistent"), 4).is_empty());

        // Exercise minimal AntigravityContext without optional fields.
        let bare = AntigravityContext {
            step_index: None,
            input_tokens: Some(42),
            cache_read_tokens: None,
            output_tokens: Some(7),
            checkpoint: None,
        };
        assert_eq!(format_compact_antigravity(&bare), "in=42,out=7");
    }
}
