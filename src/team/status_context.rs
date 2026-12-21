//! Zero-write, bounded tail-read native session context observation for `team status`.
//!
//! Reads only the registered native session's deterministic non-enumerated log tail within
//! a fixed byte window. Never enumerates session directories, never follows symlinks, never
//! opens non-regular files (such as FIFOs), never scrapes terminal screens, and never
//! estimates current occupancy ratios or universal safety thresholds.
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
const MAX_NATIVE_TEXT_LEN: usize = 64;
const CONTEXT_SCOPE: &str = "single_step_native_request_fields_only";

#[derive(Clone, Debug, Default)]
pub(super) struct ContextRoots {
    pub(super) antigravity_app_data: Option<PathBuf>,
}

impl ContextRoots {
    pub(super) fn from_env() -> Self {
        let home = env_absolute_dir("HOME");
        Self {
            antigravity_app_data: env_absolute_dir("ANTIGRAVITY_APP_DATA_DIR")
                .or_else(|| home.as_ref().map(|h| h.join(".gemini/antigravity-cli"))),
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
}

impl ContextSummary {
    fn unknown(detail: &str) -> Self {
        Self {
            status: "unknown",
            scope: CONTEXT_SCOPE,
            source: None,
            detail: Some(detail.into()),
            antigravity: None,
        }
    }

    fn antigravity_observed(data: AntigravityContext) -> Self {
        Self {
            status: "observed",
            scope: CONTEXT_SCOPE,
            source: Some("antigravity_transcript"),
            detail: None,
            antigravity: Some(data),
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

#[derive(Clone, Copy)]
struct PlannerTokens {
    input_tokens: u64,
    cache_read_tokens: Option<u64>,
    output_tokens: u64,
}

#[derive(Clone, Copy)]
struct PlannerRecord {
    line_pos: usize,
    step_index: Option<u64>,
    tokens: Option<PlannerTokens>,
}

#[derive(Default)]
struct AntigravityScan {
    planner: Option<PlannerRecord>,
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
        AgentKind::Codex | AgentKind::Claude | AgentKind::OpenCode => ContextSummary::unknown(
            "native context observation unavailable without deterministic non-enumerated log path",
        ),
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
    let Some(path) = checked_antigravity_transcript_path(root, session) else {
        return ContextSummary::unknown("antigravity transcript unavailable");
    };
    let Some(tail) = read_regular_tail(&path, max_tail_bytes) else {
        return ContextSummary::unknown("antigravity transcript unavailable");
    };
    summarize_antigravity_tail(&tail)
}

fn checked_antigravity_transcript_path(root: &Path, session: &str) -> Option<PathBuf> {
    let mut current = root.to_path_buf();
    for segment in ["brain", session, ".system_generated", "logs"] {
        current.push(segment);
        if !is_real_dir(&current) {
            return None;
        }
    }
    current.push("transcript.jsonl");
    Some(current)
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
        update_latest_planner(&mut scan.planner, planner);
    } else if let Some(checkpoint) = parse_checkpoint(&value) {
        update_latest_checkpoint(&mut scan.checkpoint, pos, checkpoint);
    }
}

fn update_latest_planner(slot: &mut Option<PlannerRecord>, candidate: PlannerRecord) {
    let replace = slot.is_none_or(|prev| {
        is_newer(
            candidate.line_pos,
            candidate.step_index,
            prev.line_pos,
            prev.step_index,
        )
    });
    if replace {
        *slot = Some(candidate);
    }
}

fn update_latest_checkpoint(
    slot: &mut Option<(usize, AntigravityCheckpoint)>,
    pos: usize,
    candidate: AntigravityCheckpoint,
) {
    let replace = slot.as_ref().is_none_or(|(prev_pos, prev)| {
        is_newer(pos, candidate.step_index, *prev_pos, prev.step_index)
    });
    if replace {
        *slot = Some((pos, candidate));
    }
}

fn build_antigravity_summary(scan: AntigravityScan) -> ContextSummary {
    match (scan.planner, scan.checkpoint) {
        (Some(planner), Some((ckpt_pos, ckpt)))
            if is_newer(
                ckpt_pos,
                ckpt.step_index,
                planner.line_pos,
                planner.step_index,
            ) =>
        {
            ContextSummary::antigravity_compacted(ckpt)
        }
        (None, Some((_, ckpt))) => ContextSummary::antigravity_compacted(ckpt),
        (Some(planner), ckpt) => build_planner_summary(planner, ckpt.map(|(_, value)| value)),
        (None, None) => {
            ContextSummary::unknown("no PLANNER_RESPONSE or CHECKPOINT within bounded tail window")
        }
    }
}

fn build_planner_summary(
    planner: PlannerRecord,
    checkpoint: Option<AntigravityCheckpoint>,
) -> ContextSummary {
    let Some(tokens) = planner.tokens else {
        return ContextSummary::unknown("latest PLANNER_RESPONSE missing required token fields");
    };
    ContextSummary::antigravity_observed(AntigravityContext {
        step_index: planner.step_index,
        input_tokens: Some(tokens.input_tokens),
        cache_read_tokens: tokens.cache_read_tokens,
        output_tokens: Some(tokens.output_tokens),
        checkpoint,
    })
}

fn is_newer(
    candidate_pos: usize,
    candidate_step: Option<u64>,
    current_pos: usize,
    current_step: Option<u64>,
) -> bool {
    if let (Some(c_step), Some(p_step)) = (candidate_step, current_step) {
        return c_step > p_step || (c_step == p_step && candidate_pos > current_pos);
    }
    candidate_pos > current_pos
}

fn parse_planner_response(pos: usize, value: &Value) -> Option<PlannerRecord> {
    if value.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
        return None;
    }
    if value.get("status").and_then(Value::as_str) != Some("DONE") {
        return None;
    }
    Some(PlannerRecord {
        line_pos: pos,
        step_index: value.get("step_index").and_then(Value::as_u64),
        tokens: parse_planner_tokens(value),
    })
}

fn parse_planner_tokens(value: &Value) -> Option<PlannerTokens> {
    Some(PlannerTokens {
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
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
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
    match (ctx.status, &ctx.antigravity) {
        ("compacted_awaiting_request", Some(agy)) => format_compact_compacted(agy),
        ("observed", Some(agy)) => format_compact_antigravity(agy),
        _ => "unknown".into(),
    }
}

fn format_compact_compacted(agy: &AntigravityContext) -> String {
    let status = agy
        .checkpoint
        .as_ref()
        .and_then(|c| c.status.as_deref())
        .unwrap_or("unknown");
    format!("compacted({status},awaiting_request)")
}

fn format_compact_antigravity(agy: &AntigravityContext) -> String {
    let mut parts = Vec::new();
    if let Some(step) = agy.step_index {
        parts.push(format!("idx={step}"));
    }
    if let Some(input) = agy.input_tokens {
        parts.push(format!("in={input}"));
    }
    if let Some(cache) = agy.cache_read_tokens {
        parts.push(format!("cache_read={cache}"));
    }
    if let Some(output) = agy.output_tokens {
        parts.push(format!("out={output}"));
    }
    if let Some(status) = agy.checkpoint.as_ref().and_then(|c| c.status.as_deref()) {
        parts.push(format!("ckpt={status}"));
    }
    format!("step({})", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn mkfifo(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let status = Command::new("mkfifo").arg(path).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn antigravity_tail_handles_planner_checkpoint_compacted_and_window_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ContextRoots {
            antigravity_app_data: Some(dir.path().to_path_buf()),
        };
        let path = dir
            .path()
            .join("brain/conv-1/.system_generated/logs/transcript.jsonl");

        assert_eq!(
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096).status,
            "unknown"
        );

        let line1 = json!({
            "step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 1200, "cache_read_tokens": 20000, "output_tokens": 300
        });
        let incomplete_planner = json!({
            "step_index": 6, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "RUNNING",
            "input_tokens": 999999, "output_tokens": 1
        });
        let unrelated = json!({"step_index": 6, "source": "USER", "type": "USER_INPUT"});
        write_file(
            &path,
            &format!("{line1}\n{incomplete_planner}\n{unrelated}\n{{\"partial\":"),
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
            "step(idx=5,in=1200,cache_read=20000,out=300)"
        );

        let no_step_line = json!({
            "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 700, "output_tokens": 90
        });
        write_file(&path, &format!("{no_step_line}\n"));
        let obs_no_step =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(format_compact_context(&obs_no_step), "step(in=700,out=90)");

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
            "step(idx=8,in=500,cache_read=14000,out=120,ckpt=DONE)"
        );

        write_file(&path, &format!("{ckpt}\n"));
        let ckpt_only =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-1"), &roots, 4096);
        assert_eq!(ckpt_only.status, "compacted_awaiting_request");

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
    fn antigravity_never_falls_back_to_older_planner_when_latest_lacks_tokens_or_out_of_order() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ContextRoots {
            antigravity_app_data: Some(dir.path().to_path_buf()),
        };
        let path = dir
            .path()
            .join("brain/conv-stale/.system_generated/logs/transcript.jsonl");

        let valid_old = json!({
            "step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 1200, "cache_read_tokens": 20000, "output_tokens": 300
        });
        let missing_input = json!({
            "step_index": 6, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "output_tokens": 45
        });
        let missing_output = json!({
            "step_index": 6, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 1500
        });

        // Chronological: valid old planner followed by newer planner missing input_tokens -> unknown.
        write_file(&path, &format!("{valid_old}\n{missing_input}\n"));
        let res_in =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-stale"), &roots, 4096);
        assert_eq!(res_in.status, "unknown");
        assert!(res_in.antigravity.is_none());

        // Chronological: valid old planner followed by newer planner missing output_tokens -> unknown.
        write_file(&path, &format!("{valid_old}\n{missing_output}\n"));
        let res_out =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-stale"), &roots, 4096);
        assert_eq!(res_out.status, "unknown");
        assert!(res_out.antigravity.is_none());

        // Reverse step_index: newer missing-token planner before older valid planner -> still unknown.
        write_file(&path, &format!("{missing_input}\n{valid_old}\n"));
        let res_rev =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-stale"), &roots, 4096);
        assert_eq!(res_rev.status, "unknown");

        // Reverse step_index: newer CHECKPOINT before older valid planner -> compacted_awaiting_request.
        let newer_ckpt = json!({
            "step_index": 8, "source": "SYSTEM", "type": "CHECKPOINT",
            "status": "DONE", "created_at": "2026-12-21T09:15:00Z"
        });
        let older_ckpt = json!({
            "step_index": 4, "source": "SYSTEM", "type": "CHECKPOINT",
            "status": "OLD", "created_at": "2026-12-21T08:00:00Z"
        });
        write_file(&path, &format!("{newer_ckpt}\n{older_ckpt}\n{valid_old}\n"));
        let res_ckpt =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-stale"), &roots, 4096);
        assert_eq!(res_ckpt.status, "compacted_awaiting_request");
        assert_eq!(
            res_ckpt
                .antigravity
                .as_ref()
                .and_then(|a| a.checkpoint.as_ref())
                .and_then(|c| c.status.as_deref()),
            Some("DONE")
        );
    }

    #[test]
    fn antigravity_rejects_symlinks_fifos_and_non_regular_files_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ContextRoots {
            antigravity_app_data: Some(dir.path().to_path_buf()),
        };

        let foreign_log = dir
            .path()
            .join("brain/foreign-conv/.system_generated/logs/transcript.jsonl");
        let valid_line = json!({
            "step_index": 10, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "input_tokens": 9999, "output_tokens": 888
        });
        write_file(&foreign_log, &format!("{valid_line}\n"));

        // 1. Session dir symlink pointing to another valid session -> unknown.
        let sym_session_dir = dir.path().join("brain/conv-sym-dir");
        symlink(dir.path().join("brain/foreign-conv"), &sym_session_dir).unwrap();
        let res_dir =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-sym-dir"), &roots, 4096);
        assert_eq!(res_dir.status, "unknown");
        assert!(res_dir.antigravity.is_none());

        // 2. Intermediate `.system_generated` symlink -> unknown.
        let sym_sub_root = dir.path().join("brain/conv-sym-sub");
        fs::create_dir_all(&sym_sub_root).unwrap();
        symlink(
            dir.path().join("brain/foreign-conv/.system_generated"),
            sym_sub_root.join(".system_generated"),
        )
        .unwrap();
        let res_sub =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-sym-sub"), &roots, 4096);
        assert_eq!(res_sub.status, "unknown");

        // 3. `transcript.jsonl` symlink pointing to foreign transcript -> unknown.
        let sym_file_logs = dir
            .path()
            .join("brain/conv-sym-file/.system_generated/logs");
        fs::create_dir_all(&sym_file_logs).unwrap();
        symlink(&foreign_log, sym_file_logs.join("transcript.jsonl")).unwrap();
        let res_file =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-sym-file"), &roots, 4096);
        assert_eq!(res_file.status, "unknown");
        assert!(res_file.antigravity.is_none());

        // 4. Unpaired FIFO at `transcript.jsonl` -> non-blocking unknown.
        let fifo_path = dir
            .path()
            .join("brain/conv-fifo/.system_generated/logs/transcript.jsonl");
        mkfifo(&fifo_path);
        let res_fifo =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-fifo"), &roots, 4096);
        assert_eq!(res_fifo.status, "unknown");

        // 5. Directory at `transcript.jsonl` -> unknown.
        let dir_as_file = dir
            .path()
            .join("brain/conv-dirfile/.system_generated/logs/transcript.jsonl");
        fs::create_dir_all(&dir_as_file).unwrap();
        let res_dirfile =
            inspect_role_context_in(&AgentKind::Antigravity, Some("conv-dirfile"), &roots, 4096);
        assert_eq!(res_dirfile.status, "unknown");
    }

    #[test]
    fn non_antigravity_agents_missing_session_and_edge_helpers_return_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let roots = ContextRoots {
            antigravity_app_data: Some(dir.path().to_path_buf()),
        };

        for agent in [AgentKind::Codex, AgentKind::Claude, AgentKind::OpenCode] {
            let res = inspect_role_context_in(&agent, Some("s1"), &roots, 4096);
            assert_eq!(res.status, "unknown");
            assert_eq!(format_compact_context(&res), "unknown");
        }
        assert_eq!(
            inspect_role_context_in(&AgentKind::Antigravity, None, &roots, 4096).status,
            "unknown"
        );
        assert_eq!(
            inspect_role_context_in(&AgentKind::Antigravity, Some("../escape"), &roots, 4096)
                .status,
            "unknown"
        );
        let no_roots = ContextRoots::default();
        assert_eq!(
            inspect_role_context_in(&AgentKind::Antigravity, Some("a1"), &no_roots, 4096).status,
            "unknown"
        );

        assert_eq!(slice_complete_lines(b"no-newline-at-all", true), b"");
        assert_eq!(slice_complete_lines(b"no-newline-at-all", false), b"");
        assert_eq!(slice_complete_lines(b"drop\nkeep\npartial", true), b"keep");
        assert!(parse_json_line(b"").is_none());
        assert!(parse_json_line(b"\r").is_none());
        assert!(parse_json_line(b"{bad").is_none());
        assert!(sanitized_text(Some(&json!(""))).is_none());
        assert!(sanitized_text(Some(&json!("bad\nline"))).is_none());
        assert_eq!(
            sanitized_text(Some(&json!("DONE"))).as_deref(),
            Some("DONE")
        );
        assert!(!is_safe_session_component(""));
        assert!(!is_safe_session_component(".hidden"));
        assert!(!is_safe_session_component("a/b"));
        assert!(is_safe_session_component("abc-123_XYZ"));
    }
}
