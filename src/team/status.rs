//! Zero-write, lock-free read-only team status snapshot (`crewmoor team status`).
use super::{
    Role, Team,
    cli::{OutputFormat, parse_positional_and_format},
    launch_root, role_dir,
    status_checks::{PeerSnapshot, inspect_binding, inspect_session_store},
    status_context::{ContextSummary, format_compact_context, inspect_role_context},
    status_liveness::{LivenessSummary, format_compact_liveness, inspect_role_liveness},
};
use crate::{
    Result,
    config::{AgentKind, Runtime},
    feedback::{
        self, Context, FeedbackSummary,
        summary::{format_io_error, format_json_error, load_sanitized_context, summarize_context},
    },
    record::{Phase, Record},
};
use serde::Serialize;
use std::{
    ffi::OsStr,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const STATUS_USAGE: &str = "usage: crewmoor team status TEAM_DIR [--compact|--json]";
const STATUS_NOTE: &str = "read-only local facts; exit 0 means query completed, not dispatch permission; consistent binding does not prove live channel deliverability; Stop does not prove business completion";
const CHECKER_ENV: &str = "TOOL_RULE_HOOK_EXECUTABLE";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TeamStatus {
    pub team_dir: PathBuf,
    pub team: String,
    pub task: String,
    pub runtime: Runtime,
    pub dispatcher: String,
    pub feedback_registry: PathBuf,
    pub note: &'static str,
    pub incomplete: bool,
    pub pending_escalations: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub escalation_errors: Vec<String>,
    pub roles: Vec<RoleStatus>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RoleStatus {
    pub role: String,
    pub is_dispatcher: bool,
    pub agent: AgentKind,
    pub capabilities: crate::decisions::capability_matrix::CapabilityMatrix,
    #[serde(
        default,
        skip_serializing_if = "crate::config::WorkspaceMode::is_default"
    )]
    pub workspace_mode: crate::config::WorkspaceMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_read_only_clean: Option<bool>,
    pub agent_state: &'static str,
    pub instance: Option<String>,
    pub launch: LaunchSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<FeedbackSummary>,
    pub context: ContextSummary,
    pub binding: BindingSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub antigravity_pending_tickets: Option<PendingTicketsSummary>,
    pub liveness: LivenessSummary,
    pub session_store: SessionStoreSummary,
    pub errors: Vec<RoleFailure>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RoleFailure {
    pub stage: &'static str,
    pub error: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct LaunchSummary {
    pub status: &'static str,
    pub facts_scope: &'static str,
    pub phase: Option<Phase>,
    pub handle: Option<String>,
    pub accepted: Option<bool>,
    pub process_verified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_agent_cli_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_error: Option<String>,
}

impl LaunchSummary {
    fn not_launched() -> Self {
        Self {
            status: "not_launched",
            facts_scope: "recorded_at_launch",
            phase: None,
            handle: None,
            accepted: None,
            process_verified: None,
            observed_agent_cli_version: None,
            request_error: None,
        }
    }

    fn error() -> Self {
        Self {
            status: "error",
            ..Self::not_launched()
        }
    }

    fn from_record(record: &Record) -> Self {
        Self {
            status: "recorded",
            facts_scope: "recorded_at_launch",
            phase: Some(record.phase),
            handle: record.handle.clone(),
            accepted: record.accepted,
            process_verified: Some(record.process_verified),
            observed_agent_cli_version: record.observed_agent_cli_version.clone(),
            request_error: record.request_error.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct BindingSummary {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_binding_file: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_binding_ref: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl BindingSummary {
    pub(super) fn not_applicable() -> Self {
        Self {
            status: "not_applicable",
            has_binding_file: None,
            has_binding_ref: None,
            detail: None,
        }
    }

    pub(super) fn unbound() -> Self {
        Self {
            status: "unbound",
            has_binding_file: Some(false),
            has_binding_ref: Some(false),
            detail: None,
        }
    }

    pub(super) fn partial(has_binding_file: bool, has_binding_ref: bool, detail: &str) -> Self {
        Self {
            status: "partial",
            has_binding_file: Some(has_binding_file),
            has_binding_ref: Some(has_binding_ref),
            detail: Some(detail.into()),
        }
    }

    pub(super) fn consistent() -> Self {
        Self {
            status: "consistent",
            has_binding_file: Some(true),
            has_binding_ref: Some(true),
            detail: None,
        }
    }

    pub(super) fn conflict(detail: String) -> Self {
        Self {
            status: "conflict",
            has_binding_file: Some(true),
            has_binding_ref: Some(true),
            detail: Some(detail),
        }
    }

    pub(super) fn unreadable(
        has_binding_file: bool,
        has_binding_ref: bool,
        detail: String,
    ) -> Self {
        Self {
            status: "unreadable",
            has_binding_file: Some(has_binding_file),
            has_binding_ref: Some(has_binding_ref),
            detail: Some(detail),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PendingTicketsSummary {
    pub status: &'static str,
    pub has_pending: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PendingTicketsSummary {
    fn not_launched() -> Self {
        Self {
            status: "not_launched",
            has_pending: None,
            error: None,
        }
    }

    fn known(has_pending: bool) -> Self {
        let status = if has_pending { "present" } else { "none" };
        Self {
            status,
            has_pending: Some(has_pending),
            error: None,
        }
    }

    fn error(error: String) -> Self {
        Self {
            status: "error",
            has_pending: None,
            error: Some(error),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SessionStoreSummary {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl SessionStoreSummary {
    pub(super) fn not_configured() -> Self {
        Self {
            status: "not_configured",
            revision: None,
            detail: None,
        }
    }

    pub(super) fn not_launched() -> Self {
        Self {
            status: "not_launched",
            revision: None,
            detail: None,
        }
    }

    pub(super) fn awaiting_session() -> Self {
        Self {
            status: "awaiting_session",
            revision: None,
            detail: None,
        }
    }

    pub(super) fn unknown(detail: &str) -> Self {
        Self {
            status: "unknown",
            revision: None,
            detail: Some(detail.into()),
        }
    }

    pub(super) fn unbound() -> Self {
        Self {
            status: "unbound",
            revision: None,
            detail: None,
        }
    }

    pub(super) fn bound(revision: u64) -> Self {
        Self {
            status: "bound",
            revision: Some(revision),
            detail: None,
        }
    }

    pub(super) fn ended(revision: u64) -> Self {
        Self {
            status: "ended",
            revision: Some(revision),
            detail: None,
        }
    }

    pub(super) fn config_mismatch(detail: String) -> Self {
        Self {
            status: "config_mismatch",
            revision: None,
            detail: Some(detail),
        }
    }

    pub(super) fn query_failed(detail: String) -> Self {
        Self {
            status: "query_failed",
            revision: None,
            detail: Some(detail),
        }
    }
}

#[derive(Default)]
struct DispatcherFacts {
    context: Option<Context>,
    handle: Option<String>,
    session: Option<String>,
}

impl DispatcherFacts {
    fn snapshot(&self) -> PeerSnapshot<'_> {
        PeerSnapshot {
            context: self.context.as_ref(),
            handle: self.handle.as_deref(),
            session: self.session.as_deref(),
        }
    }
}

/// Produce a zero-write, lock-free snapshot of `TEAM_DIR`, using `TOOL_RULE_HOOK_EXECUTABLE`
/// (if set) as the only independent trust anchor for external `session_store` queries.
pub fn status(dir: &Path) -> Result<TeamStatus> {
    let trusted = std::env::var_os(CHECKER_ENV).map(PathBuf::from);
    status_with_trusted_checker(dir, trusted.as_deref())
}

/// Produce a zero-write, lock-free snapshot of `TEAM_DIR` with an explicit trusted checker anchor.
pub fn status_with_trusted_checker(
    dir: &Path,
    trusted_checker: Option<&Path>,
) -> Result<TeamStatus> {
    let now_ms = crate::escalation::now_ms()?;
    status_with_clock(dir, trusted_checker, now_ms)
}

/// Produce a zero-write, lock-free snapshot of `TEAM_DIR` with an explicit clock (`now_ms`)
/// for deterministic liveness and `reply_by` overdue evaluation.
pub fn status_with_clock(
    dir: &Path,
    trusted_checker: Option<&Path>,
    now_ms: u64,
) -> Result<TeamStatus> {
    let (canonical_dir, team) = load_owned_team(dir)?;
    let esc_report = crate::escalation::pending_counts_tolerant_readonly(&canonical_dir);
    let roles = inspect_all_roles(
        &team,
        &canonical_dir,
        trusted_checker,
        now_ms,
        &esc_report.by_role,
    );
    let incomplete =
        roles.iter().any(|role| !role.errors.is_empty()) || !esc_report.warnings.is_empty();
    Ok(TeamStatus {
        team_dir: dir.to_path_buf(),
        team: team.team,
        task: team.task,
        runtime: team.runtime,
        dispatcher: team.dispatcher,
        feedback_registry: team.feedback_registry,
        note: STATUS_NOTE,
        incomplete,
        pending_escalations: esc_report.total_open,
        escalation_errors: esc_report.warnings,
        roles,
    })
}

fn load_owned_team(dir: &Path) -> Result<(PathBuf, Team)> {
    let canonical = canonical_team_dir(dir)?;
    let team = load_sanitized_team(&canonical)?;
    verify_team_dir_ownership(&canonical, &team)?;
    Ok((canonical, team))
}

fn load_sanitized_team(dir: &Path) -> Result<Team> {
    let path = dir.join("team.json");
    let bytes = fs::read(&path).map_err(|error| format_io_error("team.json", &path, &error))?;
    let team: Team = serde_json::from_slice(&bytes)
        .map_err(|error| format_json_error("team.json", &path, &error))?;
    team.validate_schema()?;
    Ok(team)
}

fn canonical_team_dir(dir: &Path) -> Result<PathBuf> {
    require_directory(dir, "team directory")?;
    let canonical = dir.canonicalize()?;
    require_regular_file(&canonical.join("team.json"), "team.json")?;
    Ok(canonical)
}

fn require_directory(path: &Path, label: &str) -> Result<()> {
    let meta = fs::metadata(path)?;
    if !meta.is_dir() {
        return Err(format!("{label} is not a directory: {}", path.display()).into());
    }
    Ok(())
}

fn require_regular_file(path: &Path, label: &str) -> Result<()> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(format!("{label} is not a regular file: {}", path.display()).into());
    }
    Ok(())
}

fn verify_team_dir_ownership(canonical_dir: &Path, team: &Team) -> Result<()> {
    if canonical_dir.file_name() != Some(OsStr::new(&team.team)) {
        return Err(format!(
            "team directory {} does not match team.json team {}",
            canonical_dir.display(),
            team.team
        )
        .into());
    }
    require_directory(&canonical_dir.join("roles"), "team roles directory")
}

fn inspect_all_roles(
    team: &Team,
    dir: &Path,
    trusted_checker: Option<&Path>,
    now_ms: u64,
    esc_by_role: &std::collections::BTreeMap<String, usize>,
) -> Vec<RoleStatus> {
    let mut roles = Vec::new();
    let mut dispatcher = DispatcherFacts::default();
    for role in team.ordered() {
        let role_esc = esc_by_role.get(&role.role).copied().unwrap_or(0);
        let (summary, updated) = inspect_role(
            team,
            dir,
            role,
            &dispatcher.snapshot(),
            trusted_checker,
            now_ms,
            role_esc,
        );
        if role.role == team.dispatcher {
            dispatcher = updated;
        }
        roles.push(summary);
    }
    roles
}

fn inspect_role(
    team: &Team,
    dir: &Path,
    role: &Role,
    dispatcher: &PeerSnapshot<'_>,
    trusted_checker: Option<&Path>,
    now_ms: u64,
    role_pending_escalations: usize,
) -> (RoleStatus, DispatcherFacts) {
    let mut errors = Vec::new();
    let (context, context_failed) = load_role_context(team, dir, role, &mut errors);
    let (launch, record) = load_role_launch(
        team,
        dir,
        role,
        context.as_ref(),
        context_failed,
        &mut errors,
    );
    let feedback = load_role_feedback(team, context.as_ref(), &mut errors);
    let session = feedback.as_ref().and_then(|f| f.native_session.as_deref());
    let role_context = inspect_role_context(&role.agent, session);
    let worker_peer = PeerSnapshot {
        context: context.as_ref(),
        handle: launch.handle.as_deref(),
        session,
    };
    let binding = inspect_binding(team, dir, role, dispatcher, &worker_peer, &mut errors);
    let tickets = inspect_antigravity_tickets(team, role, context.as_ref(), &mut errors);
    let liveness = inspect_role_liveness(team, dir, role, now_ms, role_pending_escalations);
    let store = inspect_session_store(
        role,
        launch.status,
        record.as_ref(),
        session,
        trusted_checker,
        &mut errors,
    );
    let captured = build_dispatcher_facts(role.role == team.dispatcher, &context, &launch, session);
    let workspace_read_only_clean = inspect_read_only_workspace(role, &mut errors);
    let status = RoleStatus {
        role: role.role.clone(),
        is_dispatcher: role.role == team.dispatcher,
        agent: role.agent.clone(),
        capabilities: team
            .adapter()
            .capabilities_for_record(&role.agent, record.as_ref()),
        workspace_mode: role.workspace_mode,
        workspace_read_only_clean,
        agent_state: "unknown",
        instance: context.map(|ctx| ctx.instance),
        launch,
        feedback,
        context: role_context,
        binding,
        antigravity_pending_tickets: tickets,
        liveness,
        session_store: store,
        errors,
    };
    (status, captured)
}

fn inspect_read_only_workspace(role: &Role, errors: &mut Vec<RoleFailure>) -> Option<bool> {
    if role.workspace_mode != crate::config::WorkspaceMode::ReadOnly {
        return None;
    }
    match check_git_clean(&role.cwd) {
        Ok(true) => Some(true),
        Ok(false) => {
            push_ro_error(
                errors,
                "read_only role worktree has dirty or untracked writes".into(),
            );
            Some(false)
        }
        Err(msg) => {
            push_ro_error(errors, msg);
            Some(false)
        }
    }
}

fn check_git_clean(cwd: &Path) -> std::result::Result<bool, String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(cwd).args(["status", "--porcelain"]);
    let out = crate::transport::output_piped(&mut cmd, std::time::Duration::from_secs(5))
        .map_err(|err| format!("git status failed: {err}"))?;
    if !out.status.success() {
        return Err(format!("git status exited with {}", out.status));
    }
    Ok(out.stdout.is_empty())
}

fn push_ro_error(errors: &mut Vec<RoleFailure>, error: String) {
    errors.push(RoleFailure {
        stage: "workspace_read_only",
        error,
    });
}

fn build_dispatcher_facts(
    is_dispatcher: bool,
    context: &Option<Context>,
    launch: &LaunchSummary,
    session: Option<&str>,
) -> DispatcherFacts {
    if !is_dispatcher {
        return DispatcherFacts::default();
    }
    DispatcherFacts {
        context: context.clone(),
        handle: launch.handle.clone(),
        session: session.map(String::from),
    }
}

fn load_role_context(
    team: &Team,
    dir: &Path,
    role: &Role,
    errors: &mut Vec<RoleFailure>,
) -> (Option<Context>, bool) {
    let path = role_dir(dir, &role.role).join("context.json");
    match read_optional_regular(&path, "role context") {
        Ok(None) => (None, false),
        Ok(Some(bytes)) => validate_role_context(team, role, &path, &bytes, errors),
        Err(error) => {
            errors.push(RoleFailure {
                stage: "context",
                error: error.to_string(),
            });
            (None, true)
        }
    }
}

fn validate_role_context(
    team: &Team,
    role: &Role,
    path: &Path,
    bytes: &[u8],
    errors: &mut Vec<RoleFailure>,
) -> (Option<Context>, bool) {
    match parse_and_verify_context(team, role, path, bytes) {
        Ok(context) => (Some(context), false),
        Err(error) => {
            errors.push(RoleFailure {
                stage: "context",
                error: error.to_string(),
            });
            (None, true)
        }
    }
}

fn parse_and_verify_context(
    team: &Team,
    role: &Role,
    path: &Path,
    bytes: &[u8],
) -> Result<Context> {
    let context: Context = serde_json::from_slice(bytes)
        .map_err(|error| format_json_error("role context", path, &error))?;
    verify_context_team(team, role, &context)?;
    verify_registered_context(team, &context)?;
    Ok(context)
}

fn verify_registered_context(team: &Team, context: &Context) -> Result<()> {
    let root = feedback::model::instance_dir(&team.feedback_registry, &context.instance)?;
    let registered = load_sanitized_context(&root, &context.instance)?;
    if registered != *context {
        return Err("role context disagrees with feedback registry registration".into());
    }
    Ok(())
}

fn verify_context_team(team: &Team, role: &Role, context: &Context) -> Result<()> {
    let actual = (
        context.registration.team.as_str(),
        context.registration.role.as_str(),
        &context.registration.agent,
    );
    let expected = (team.team.as_str(), role.role.as_str(), &role.agent);
    if actual != expected {
        return Err("role context disagrees with team.json (cross-team or role mismatch)".into());
    }
    Ok(())
}

fn load_role_launch(
    team: &Team,
    dir: &Path,
    role: &Role,
    context: Option<&Context>,
    context_failed: bool,
    errors: &mut Vec<RoleFailure>,
) -> (LaunchSummary, Option<Record>) {
    let root = launch_root(dir, &role.role);
    let record_path = root.join("record.json");
    match exists_as_regular_file(&record_path, "launch record") {
        Ok(false) => (LaunchSummary::not_launched(), None),
        Ok(true) => read_verified_record(team, &root, role, context, context_failed, errors),
        Err(error) => {
            errors.push(RoleFailure {
                stage: "launch",
                error: error.to_string(),
            });
            (LaunchSummary::error(), None)
        }
    }
}

fn read_verified_record(
    team: &Team,
    root: &Path,
    role: &Role,
    context: Option<&Context>,
    context_failed: bool,
    errors: &mut Vec<RoleFailure>,
) -> (LaunchSummary, Option<Record>) {
    match load_and_verify_record(team, root, role, context, context_failed) {
        Ok(record) => (LaunchSummary::from_record(&record), Some(record)),
        Err(error) => {
            errors.push(RoleFailure {
                stage: "launch",
                error: error.to_string(),
            });
            (LaunchSummary::error(), None)
        }
    }
}

fn load_and_verify_record(
    team: &Team,
    root: &Path,
    role: &Role,
    context: Option<&Context>,
    context_failed: bool,
) -> Result<Record> {
    let record = load_sanitized_record(root)?;
    verify_record_team(team, role, &record)?;
    verify_record_instance(&record, context, context_failed)?;
    verify_active_binding(&record)?;
    Ok(record)
}

fn load_sanitized_record(root: &Path) -> Result<Record> {
    let path = root.join("record.json");
    let bytes = fs::read(&path).map_err(|error| format_io_error("launch record", &path, &error))?;
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|error| format_json_error("launch record", &path, &error))?;
    let canonical = root
        .canonicalize()
        .map_err(|error| format_io_error("launch root", root, &error))?;
    if record.root != canonical {
        return Err("state root mismatch".into());
    }
    Ok(record)
}

fn verify_active_binding(record: &Record) -> Result<()> {
    if !record.phase.is_stopped() {
        record.verify_binding_readonly()?;
    }
    Ok(())
}

fn verify_record_team(team: &Team, role: &Role, record: &Record) -> Result<()> {
    let actual = (
        record.config.team.as_str(),
        record.config.role.as_str(),
        &record.config.runtime,
        &record.config.agent,
        record.config.feedback_registry.as_deref(),
    );
    let expected = (
        team.team.as_str(),
        role.role.as_str(),
        &team.runtime,
        &role.agent,
        Some(team.feedback_registry.as_path()),
    );
    if actual != expected {
        return Err("launch record disagrees with team.json (cross-team or role mismatch)".into());
    }
    Ok(())
}

fn verify_record_instance(
    record: &Record,
    context: Option<&Context>,
    context_failed: bool,
) -> Result<()> {
    match context {
        Some(ctx) => check_instance_matches(record, ctx),
        None => check_missing_context_instance(record, context_failed),
    }
}

fn check_instance_matches(record: &Record, ctx: &Context) -> Result<()> {
    if record.config.feedback_instance.as_deref() != Some(ctx.instance.as_str()) {
        return Err("launch record feedback_instance disagrees with role context".into());
    }
    Ok(())
}

fn check_missing_context_instance(record: &Record, context_failed: bool) -> Result<()> {
    if !context_failed && record.config.feedback_instance.is_some() {
        return Err("launch record has feedback_instance but role context.json is missing".into());
    }
    Ok(())
}

fn load_role_feedback(
    team: &Team,
    context: Option<&Context>,
    errors: &mut Vec<RoleFailure>,
) -> Option<FeedbackSummary> {
    let context = context?;
    let root = match feedback::model::instance_dir(&team.feedback_registry, &context.instance) {
        Ok(root) => root,
        Err(_) => {
            errors.push(RoleFailure {
                stage: "feedback",
                error: "invalid feedback instance identifier".into(),
            });
            return None;
        }
    };
    let summary = summarize_context(&team.feedback_registry, &root, context);
    if summary.incomplete {
        errors.push(RoleFailure {
            stage: "feedback",
            error: summary.errors.join("; "),
        });
    }
    Some(summary)
}

fn inspect_antigravity_tickets(
    team: &Team,
    role: &Role,
    context: Option<&Context>,
    errors: &mut Vec<RoleFailure>,
) -> Option<PendingTicketsSummary> {
    if role.agent != AgentKind::Antigravity {
        return None;
    }
    let Some(ctx) = context else {
        return Some(PendingTicketsSummary::not_launched());
    };
    Some(check_antigravity_tickets(
        &team.feedback_registry,
        &ctx.instance,
        errors,
    ))
}

fn check_antigravity_tickets(
    registry: &Path,
    instance: &str,
    errors: &mut Vec<RoleFailure>,
) -> PendingTicketsSummary {
    match crate::message::antigravity::has_pending_tickets(registry, instance) {
        Ok(has_pending) => PendingTicketsSummary::known(has_pending),
        Err(_) => {
            let detail = "antigravity pending ticket unreadable or invalid".to_owned();
            errors.push(RoleFailure {
                stage: "antigravity_tickets",
                error: detail.clone(),
            });
            PendingTicketsSummary::error(detail)
        }
    }
}

fn read_optional_regular(path: &Path, label: &str) -> Result<Option<Vec<u8>>> {
    if !exists_as_regular_file(path, label)? {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|error| format_io_error(label, path, &error))?;
    Ok(Some(bytes))
}

fn exists_as_regular_file(path: &Path, label: &str) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => require_file_meta(&meta, path, label).map(|()| true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format_io_error(label, path, &error).into()),
    }
}

fn require_file_meta(meta: &fs::Metadata, path: &Path, label: &str) -> Result<()> {
    if !meta.is_file() {
        return Err(format!("{label} is not a regular file: {}", path.display()).into());
    }
    Ok(())
}

/// Format a team status snapshot into one compact key-fact line per role in team order.
pub fn format_compact(status: &TeamStatus) -> String {
    status
        .roles
        .iter()
        .map(format_role_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_role_line(role: &RoleStatus) -> String {
    let agent = agent_label(&role.agent);
    let handle = role.launch.handle.as_deref().unwrap_or("-");
    let phase = compact_phase(&role.launch);
    let session = role_session(role).unwrap_or("-");
    let event = compact_event(&role.agent, role.feedback.as_ref());
    let halt = role.feedback.as_ref().map_or("-", |f| f.halt.status);
    let mut line = format!(
        "{} ({agent}) handle={handle} phase={phase} session={session} event={event} halt={halt} binding={}",
        role.role, role.binding.status
    );
    append_optional_fields(&mut line, role);
    line
}

fn append_optional_fields(line: &mut String, role: &RoleStatus) {
    if role.session_store.status != "not_configured" {
        let store = compact_store(&role.session_store);
        line.push_str(&format!(" store={store}"));
    }
    if let Some(tickets) = &role.antigravity_pending_tickets {
        line.push_str(&format!(" tickets={}", tickets.status));
    }
    let liveness = format_compact_liveness(&role.liveness);
    if !liveness.is_empty() {
        line.push(' ');
        line.push_str(&liveness);
    }
    line.push_str(&format!(" ctx={}", format_compact_context(&role.context)));
    append_feedback_flags(line, role.feedback.as_ref());
    append_role_errors(line, &role.errors);
}

fn append_feedback_flags(line: &mut String, feedback: Option<&FeedbackSummary>) {
    let Some(fb) = feedback else {
        return;
    };
    if fb.journal.unterminated_trailing_line {
        line.push_str(" tail=unterminated");
    }
    if let Some(corrupt) = fb.journal.corrupt_line {
        line.push_str(&format!(" corrupt_line={corrupt}"));
    }
}

fn append_role_errors(line: &mut String, errors: &[RoleFailure]) {
    if errors.is_empty() {
        return;
    }
    let stages: Vec<&str> = errors.iter().map(|e| e.stage).collect();
    line.push_str(&format!(" err={}", stages.join(",")));
}

fn agent_label(agent: &AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::OpenCode => "opencode",
        AgentKind::Antigravity => "antigravity",
    }
}

fn compact_phase(launch: &LaunchSummary) -> String {
    let Some(phase) = launch.phase else {
        return launch.status.into();
    };
    serde_json::to_value(phase)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| launch.status.into())
}

fn role_session(role: &RoleStatus) -> Option<&str> {
    role.feedback.as_ref()?.native_session.as_deref()
}

fn compact_event(agent: &AgentKind, feedback: Option<&FeedbackSummary>) -> String {
    let Some(event) = feedback.and_then(|f| f.latest_native_event.as_ref()) else {
        return "none".into();
    };
    match compact_stop_idle_tag(agent, event) {
        Some(tag) => format!("{}({},{tag})", event.event, event.source),
        None => format!("{}({})", event.event, event.source),
    }
}

fn compact_stop_idle_tag(
    agent: &AgentKind,
    event: &crate::feedback::NativeEventBrief,
) -> Option<&'static str> {
    if event.source != "native-hook" || event.event != "Stop" {
        return None;
    }
    match event.fully_idle {
        Some(true) => Some("fully_idle=true"),
        Some(false) => Some("fully_idle=false"),
        None if *agent == AgentKind::Antigravity => Some("fully_idle=unknown"),
        None => None,
    }
}

fn compact_store(store: &SessionStoreSummary) -> String {
    match store.revision {
        Some(rev) => format!("{}(rev={rev})", store.status),
        None => store.status.into(),
    }
}

pub(super) fn cli(args: &[String]) -> Result<()> {
    let (dir, format) = parse_args(args)?;
    let snapshot = status(Path::new(dir))?;
    emit_status(&snapshot, format)?;
    if snapshot.incomplete {
        return Err("team status incomplete; see role errors".into());
    }
    Ok(())
}

fn emit_status(snapshot: &TeamStatus, format: OutputFormat) -> Result<()> {
    match format {
        OutputFormat::Json => {
            let encoded = serde_json::to_string_pretty(snapshot)?;
            println!("{encoded}");
        }
        OutputFormat::Compact => {
            let rendered = format_compact(snapshot);
            println!("{rendered}");
        }
    }
    Ok(())
}

fn parse_args(args: &[String]) -> Result<(&str, OutputFormat)> {
    let (positional, format) = parse_positional_and_format(args, "status")?;
    let [dir] = positional.as_slice() else {
        return Err(STATUS_USAGE.into());
    };
    Ok((dir, format))
}
