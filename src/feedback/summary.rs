//! Zero-write, lock-free streaming summary for one registered feedback instance.
use super::{Context, Evidence, journal, model};
use crate::{Result, config::AgentKind};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(crate) const SUMMARY_NOTE: &str = "read-only local facts; exit 0 means query completed, not dispatch permission; Stop does not prove business completion";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct EventBrief {
    pub event: String,
    pub source: String,
    pub received_ms: u64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct NativeEventBrief {
    pub event: String,
    pub source: String,
    pub received_ms: u64,
    pub fully_idle: Option<bool>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RejectionBrief {
    pub event: String,
    pub source: String,
    pub from: String,
    pub received_ms: u64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct HookRejectionBrief {
    pub event: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub received_ms: u64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct HaltSummary {
    pub status: &'static str,
    pub session_rejected_flag: Option<bool>,
    pub native_hook_session_rejected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_halt_rejection: Option<RejectionBrief>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct JournalSummary {
    pub exists: bool,
    pub completed_lines: usize,
    pub unterminated_trailing_line: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrupt_line: Option<usize>,
    pub corrupt_line_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FeedbackSummary {
    pub instance: String,
    pub team: String,
    pub role: String,
    pub task: String,
    pub agent: AgentKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    pub evidence: Evidence,
    pub cwd: PathBuf,
    pub agent_state: &'static str,
    pub note: &'static str,
    pub native_session: Option<String>,
    pub session_registered: bool,
    pub latest_native_event: Option<NativeEventBrief>,
    pub latest_business_report: Option<EventBrief>,
    pub halt: HaltSummary,
    pub latest_report_session_rejection: Option<RejectionBrief>,
    pub latest_hook_rejection: Option<HookRejectionBrief>,
    pub journal: JournalSummary,
    pub incomplete: bool,
    pub errors: Vec<String>,
}

#[derive(Default)]
struct ScanState {
    exists: bool,
    completed_lines: usize,
    unterminated_trailing_line: bool,
    corrupt_line: Option<usize>,
    corrupt_line_count: usize,
    error: Option<String>,
    native_hook_session_rejected: bool,
    latest_native_event: Option<NativeEventBrief>,
    latest_business_report: Option<EventBrief>,
    latest_halt_rejection: Option<RejectionBrief>,
    latest_report_session_rejection: Option<RejectionBrief>,
    latest_hook_rejection: Option<HookRejectionBrief>,
}

/// Produce a strictly read-only, lock-free streaming summary for one feedback instance.
pub fn show_summary(registry: &Path, instance: &str) -> Result<FeedbackSummary> {
    let root = model::instance_dir(registry, instance)?;
    let context = load_sanitized_context(&root, instance)?;
    Ok(summarize_context(registry, &root, &context))
}

pub(crate) fn load_sanitized_context(root: &Path, instance: &str) -> Result<Context> {
    let path = root.join("context.json");
    require_regular_file(&path, "feedback context")?;
    let bytes =
        fs::read(&path).map_err(|error| format_io_error("feedback context", &path, &error))?;
    let context: Context = serde_json::from_slice(&bytes)
        .map_err(|error| format_json_error("feedback context", &path, &error))?;
    if context.instance != instance {
        return Err("feedback context changed".into());
    }
    Ok(context)
}

pub(crate) fn summarize_context(
    registry: &Path,
    root: &Path,
    context: &Context,
) -> FeedbackSummary {
    let mut errors = Vec::new();
    let native_session = read_session(registry, root, context, &mut errors);
    let flag = read_rejected_flag(root, &mut errors);
    let scan = scan_journal(root, native_session.as_deref(), &mut errors);
    build_summary(context, native_session, flag, scan, errors)
}

pub(crate) fn serde_error_kind(category: serde_json::error::Category) -> &'static str {
    match category {
        serde_json::error::Category::Io => "JSON I/O error",
        serde_json::error::Category::Syntax => "invalid JSON syntax",
        serde_json::error::Category::Data => "invalid JSON schema or type",
        serde_json::error::Category::Eof => "unexpected EOF in JSON",
    }
}

pub(crate) fn format_json_error(label: &str, path: &Path, error: &serde_json::Error) -> String {
    let kind = serde_error_kind(error.classify());
    let line = error.line();
    let column = error.column();
    format!(
        "{label} {} invalid JSON ({kind} at line {line} column {column})",
        path.display()
    )
}

pub(crate) fn format_io_error(label: &str, path: &Path, error: &std::io::Error) -> String {
    let kind = error.kind();
    format!("{label} {} unreadable ({kind:?})", path.display())
}

fn require_regular_file(path: &Path, label: &str) -> Result<()> {
    let meta = fs::metadata(path).map_err(|error| format_io_error(label, path, &error))?;
    require_file_meta(&meta, path, label)
}

fn require_file_meta(meta: &fs::Metadata, path: &Path, label: &str) -> Result<()> {
    if !meta.is_file() {
        return Err(format!("{label} is not a regular file: {}", path.display()).into());
    }
    Ok(())
}

fn ensure_regular_if_present(path: &Path, label: &str) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => require_file_meta(&meta, path, label).map(|()| true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format_io_error(label, path, &error).into()),
    }
}

fn read_session(
    registry: &Path,
    root: &Path,
    context: &Context,
    errors: &mut Vec<String>,
) -> Option<String> {
    let session_path = root.join("native-session.json");
    if let Err(error) = ensure_regular_if_present(&session_path, "native-session") {
        errors.push(error.to_string());
        return None;
    }
    match journal::registered_session(registry, context) {
        Ok(session) => session,
        Err(_) => {
            errors.push(format!(
                "native-session {} unreadable or invalid JSON",
                session_path.display()
            ));
            None
        }
    }
}

fn read_rejected_flag(root: &Path, errors: &mut Vec<String>) -> Option<bool> {
    let path = root.join(journal::REJECTED_MARKER);
    match fs::metadata(&path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Some(false),
        Err(error) => {
            errors.push(format_io_error("session-rejected.flag", &path, &error));
            None
        }
    }
}

fn scan_journal(root: &Path, session: Option<&str>, errors: &mut Vec<String>) -> ScanState {
    let path = journal::journal_path(root);
    match ensure_regular_if_present(&path, "feedback journal") {
        Ok(false) => ScanState::default(),
        Ok(true) => stream_journal(&path, session, errors),
        Err(error) => {
            let message = error.to_string();
            errors.push(message.clone());
            ScanState {
                exists: true,
                error: Some(message),
                ..ScanState::default()
            }
        }
    }
}

fn stream_journal(path: &Path, session: Option<&str>, errors: &mut Vec<String>) -> ScanState {
    let mut state = ScanState {
        exists: true,
        ..ScanState::default()
    };
    let scanned = journal::scan_completed_lines(path, |line_no, raw| {
        state.visit_line(path, line_no, raw, session);
        Ok(())
    });
    finish_scan(path, &mut state, scanned, errors);
    state
}

fn finish_scan(
    path: &Path,
    state: &mut ScanState,
    scanned: Result<bool>,
    errors: &mut Vec<String>,
) {
    match scanned {
        Ok(has_tail) => state.unterminated_trailing_line = has_tail,
        Err(_) => {
            if state.error.is_none() {
                state.error = Some(format!("feedback journal {} unreadable", path.display()));
            }
        }
    }
    if let Some(error) = &state.error {
        errors.push(error.clone());
    }
}

fn parse_summary_event(
    path: &Path,
    line_no: usize,
    raw: &[u8],
) -> std::result::Result<journal::Event, String> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| journal::corrupt_line_error(path, line_no, "invalid UTF-8"))?;
    let event: journal::Event = serde_json::from_str(text)
        .map_err(|error| sanitized_journal_parse_error(path, line_no, &error))?;
    journal::validate_event_shape(&event)
        .map_err(|detail| journal::corrupt_line_error(path, line_no, detail))?;
    Ok(event)
}

fn sanitized_journal_parse_error(path: &Path, line_no: usize, error: &serde_json::Error) -> String {
    let kind = serde_error_kind(error.classify());
    let column = error.column();
    let detail = format!("{kind} at column {column}");
    journal::corrupt_line_error(path, line_no, &detail)
}

impl ScanState {
    fn visit_line(&mut self, path: &Path, line_no: usize, raw: &[u8], session: Option<&str>) {
        self.completed_lines += 1;
        match parse_summary_event(path, line_no, raw) {
            Ok(event) => self.observe_event(&event, session),
            Err(detail) => self.record_corrupt(line_no, detail),
        }
    }

    fn record_corrupt(&mut self, line_no: usize, detail: String) {
        self.corrupt_line_count += 1;
        if self.corrupt_line.is_none() {
            self.corrupt_line = Some(line_no);
            self.error = Some(detail);
        }
    }

    fn observe_event(&mut self, event: &journal::Event, session: Option<&str>) {
        if is_native_source(&event.source) {
            self.observe_native(event, session);
        } else if event.source.ends_with("-report") {
            self.observe_report(event, session);
        } else {
            self.observe_rejection(event);
        }
    }

    fn observe_native(&mut self, event: &journal::Event, session: Option<&str>) {
        if session == Some(event.native_session_id.as_str()) {
            self.latest_native_event = Some(native_event_brief(event));
        }
    }

    fn observe_report(&mut self, event: &journal::Event, session: Option<&str>) {
        if session == Some(event.native_session_id.as_str()) {
            self.latest_business_report = Some(event_brief(event));
        }
    }

    fn observe_rejection(&mut self, event: &journal::Event) {
        if event.source == journal::REJECTED {
            self.observe_session_rejection(event);
        } else if event.source == journal::HOOK_REJECTED {
            self.observe_hook_rejection(event);
        }
    }

    fn observe_session_rejection(&mut self, event: &journal::Event) {
        let from = event
            .native
            .get("from")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let brief = RejectionBrief {
            event: event.event.clone(),
            source: event.source.clone(),
            from: from.into(),
            received_ms: event.received_ms,
        };
        if journal::is_hook_rejection(event) {
            self.native_hook_session_rejected = true;
            self.latest_halt_rejection = Some(brief);
        } else {
            self.latest_report_session_rejection = Some(brief);
        }
    }

    fn observe_hook_rejection(&mut self, event: &journal::Event) {
        let reason = event
            .native
            .get("reason")
            .and_then(Value::as_str)
            .map(String::from);
        self.latest_hook_rejection = Some(HookRejectionBrief {
            event: event.event.clone(),
            source: event.source.clone(),
            reason,
            received_ms: event.received_ms,
        });
    }
}

fn is_native_source(source: &str) -> bool {
    matches!(source, "native-hook" | "native-api" | "native-sse")
}

fn event_brief(event: &journal::Event) -> EventBrief {
    EventBrief {
        event: event.event.clone(),
        source: event.source.clone(),
        received_ms: event.received_ms,
    }
}

fn native_event_brief(event: &journal::Event) -> NativeEventBrief {
    NativeEventBrief {
        event: event.event.clone(),
        source: event.source.clone(),
        received_ms: event.received_ms,
        fully_idle: native_stop_fully_idle(event),
    }
}

fn native_stop_fully_idle(event: &journal::Event) -> Option<bool> {
    if event.source != "native-hook" || event.event != "Stop" {
        return None;
    }
    event.native.get("fully_idle").and_then(Value::as_bool)
}

fn build_summary(
    context: &Context,
    native_session: Option<String>,
    flag: Option<bool>,
    scan: ScanState,
    errors: Vec<String>,
) -> FeedbackSummary {
    let journal_bad = scan.error.is_some();
    let halt_status = compute_halt_status(flag, scan.native_hook_session_rejected, journal_bad);
    let incomplete = !errors.is_empty();
    let session_registered = native_session.is_some();
    FeedbackSummary {
        instance: context.instance.clone(),
        team: context.registration.team.clone(),
        role: context.registration.role.clone(),
        task: context.registration.task.clone(),
        agent: context.registration.agent.clone(),
        agent_version: context.registration.agent_version.clone(),
        evidence: context.registration.evidence.clone(),
        cwd: context.registration.cwd.clone(),
        agent_state: "unknown",
        note: SUMMARY_NOTE,
        native_session,
        session_registered,
        latest_native_event: scan.latest_native_event,
        latest_business_report: scan.latest_business_report,
        halt: HaltSummary {
            status: halt_status,
            session_rejected_flag: flag,
            native_hook_session_rejected: scan.native_hook_session_rejected,
            latest_halt_rejection: scan.latest_halt_rejection,
        },
        latest_report_session_rejection: scan.latest_report_session_rejection,
        latest_hook_rejection: scan.latest_hook_rejection,
        journal: JournalSummary {
            exists: scan.exists,
            completed_lines: scan.completed_lines,
            unterminated_trailing_line: scan.unterminated_trailing_line,
            corrupt_line: scan.corrupt_line,
            corrupt_line_count: scan.corrupt_line_count,
            error: scan.error,
        },
        incomplete,
        errors,
    }
}

fn compute_halt_status(flag: Option<bool>, hook_rejected: bool, journal_bad: bool) -> &'static str {
    if is_confirmed_halted(flag, hook_rejected) {
        return "halted";
    }
    if is_halt_unknown(flag, journal_bad) {
        return "unknown";
    }
    "not_halted"
}

fn is_confirmed_halted(flag: Option<bool>, hook_rejected: bool) -> bool {
    flag == Some(true) || hook_rejected
}

fn is_halt_unknown(flag: Option<bool>, journal_bad: bool) -> bool {
    flag.is_none() || journal_bad
}
